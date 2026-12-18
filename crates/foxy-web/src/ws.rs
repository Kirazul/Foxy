//! A minimal WebSocket client (RFC 6455) over a plain TCP stream to 127.0.0.1: the handshake (with the
//! `Sec-WebSocket-Accept` check), masked client frames, fragmented messages, ping/pong and close. Enough for the
//! DevTools protocol, nothing more: no TLS, no extensions, no subprotocols.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

/// The reading half: one thread reads messages with [`Reader::next`].
pub struct Reader {
    /// Bytes read past the handshake, then the socket.
    stream: BufReader<std::io::Chain<std::io::Cursor<Vec<u8>>, TcpStream>>,
    /// Pongs are written by the reader thread through its own handle.
    writer: Writer,
}

/// The writing half; clone the stream to share it.
pub struct Writer {
    stream: TcpStream,
    seed: u64,
}

/// What came in.
#[derive(Debug, PartialEq)]
pub enum Message {
    Text(String),
    /// The server closed the connection.
    Closed,
}

/// Opens `ws://host:port/path` (127.0.0.1 only: the DevTools endpoint never leaves this PC).
pub fn connect(url: &str, timeout: Duration) -> Result<(Reader, Writer)> {
    let rest = url.strip_prefix("ws://").ok_or_else(|| anyhow!("not a ws:// address: {url}"))?;
    let (host, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, "/".into()));
    let addr: std::net::SocketAddr = host.replace("localhost", "127.0.0.1").parse().with_context(|| format!("bad address {host}"))?;
    if !addr.ip().is_loopback() {
        bail!("the DevTools connection must stay on this PC (got {host})");
    }
    let stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_nodelay(true)?;
    let seed = seed();
    let key = crate::b64::encode(&seed.to_le_bytes().repeat(2));
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    (&stream).write_all(request.as_bytes())?;
    // The handshake reads with a timeout; the connection after it must not have one (it idles while the model
    // thinks). On Windows a cloned socket handle keeps the timeout it was cloned with, so the reading handle is
    // cloned only once the timeout is off again.
    stream.set_read_timeout(Some(timeout))?;
    let mut reader = BufReader::new(&stream);
    let mut status = String::new();
    reader.read_line(&mut status)?;
    if !status.starts_with("HTTP/1.1 101") {
        bail!("the browser refused the DevTools connection: {}", status.trim());
    }
    let mut accept = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            bail!("the DevTools handshake ended early");
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("sec-websocket-accept")
        {
            accept = Some(v.trim().to_string());
        }
    }
    let want = crate::b64::encode(&crate::sha1::digest(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
    if accept.as_deref() != Some(want.as_str()) {
        bail!("the DevTools handshake did not check out");
    }
    // Both handles: on Windows a cloned socket keeps the timeout it was cloned with, and the reader then gave
    // up on the connection after 5 quiet seconds.
    let early = reader.buffer().to_vec();
    drop(reader);
    stream.set_read_timeout(None)?;
    let reader = BufReader::with_capacity(1 << 16, std::io::Cursor::new(early).chain(stream.try_clone()?));
    let writer = Writer { stream: stream.try_clone()?, seed: seed ^ 0x9E37_79B9_7F4A_7C15 };
    let pong = Writer { stream, seed: seed.rotate_left(17) };
    Ok((Reader { stream: reader, writer: pong }, writer))
}

fn seed() -> u64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
    let local = 0u8;
    t ^ (&local as *const u8 as u64).rotate_left(32) ^ std::process::id() as u64
}

impl Writer {
    /// Sends one text message as a single masked frame.
    pub fn send_text(&mut self, text: &str) -> Result<()> {
        self.frame(0x1, text.as_bytes())
    }

    fn frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        let mut out = Vec::with_capacity(payload.len() + 14);
        out.push(0x80 | opcode);
        let n = payload.len();
        if n < 126 {
            out.push(0x80 | n as u8);
        } else if n <= u16::MAX as usize {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
        // xorshift: masks only need to be unpredictable to proxies, which a loopback connection has none of.
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        let mask = (self.seed as u32).to_le_bytes();
        out.extend_from_slice(&mask);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
        self.stream.write_all(&out)?;
        Ok(())
    }

    pub fn close(&mut self) {
        let _ = self.frame(0x8, &[]);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

impl Reader {
    /// The next whole message (blocks). Pings are answered here.
    pub fn next(&mut self) -> Result<Message> {
        let mut message: Vec<u8> = Vec::new();
        loop {
            let mut head = [0u8; 2];
            if let Err(e) = self.stream.read_exact(&mut head) {
                return if e.kind() == std::io::ErrorKind::UnexpectedEof { Ok(Message::Closed) } else { Err(e.into()) };
            }
            let fin = head[0] & 0x80 != 0;
            let opcode = head[0] & 0x0F;
            let masked = head[1] & 0x80 != 0;
            let mut len = (head[1] & 0x7F) as u64;
            if len == 126 {
                let mut b = [0u8; 2];
                self.stream.read_exact(&mut b)?;
                len = u16::from_be_bytes(b) as u64;
            } else if len == 127 {
                let mut b = [0u8; 8];
                self.stream.read_exact(&mut b)?;
                len = u64::from_be_bytes(b);
            }
            if len > 256 << 20 {
                bail!("a DevTools message of {len} bytes is too large");
            }
            let mut mask = [0u8; 4];
            if masked {
                self.stream.read_exact(&mut mask)?;
            }
            let mut payload = vec![0u8; len as usize];
            self.stream.read_exact(&mut payload)?;
            if masked {
                payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i & 3]);
            }
            match opcode {
                0x8 => return Ok(Message::Closed),
                0x9 => {
                    self.writer.frame(0xA, &payload)?;
                    continue;
                }
                0xA => continue,
                0x0..=0x2 => message.extend_from_slice(&payload),
                other => bail!("unexpected WebSocket opcode {other}"),
            }
            if fin {
                // A page's own broken text must not end the connection.
                return Ok(Message::Text(String::from_utf8(message).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_through_a_local_server() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut key = String::new();
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(v) = line.strip_prefix("Sec-WebSocket-Key:") {
                    key = v.trim().to_string();
                }
            }
            let accept = crate::b64::encode(&crate::sha1::digest(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
            (&s).write_all(format!("HTTP/1.1 101 Switching\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").as_bytes()).unwrap();
            // Read one masked frame and echo it back unmasked, split in two fragments, after a ping.
            let mut head = [0u8; 2];
            r.read_exact(&mut head).unwrap();
            let len = (head[1] & 0x7F) as usize;
            let mut len = len;
            if len == 126 {
                let mut b = [0u8; 2];
                r.read_exact(&mut b).unwrap();
                len = u16::from_be_bytes(b) as usize;
            }
            let mut mask = [0u8; 4];
            r.read_exact(&mut mask).unwrap();
            let mut p = vec![0u8; len];
            r.read_exact(&mut p).unwrap();
            p.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i & 3]);
            // Quiet for longer than the handshake timeout: an idle connection must not be dropped.
            std::thread::sleep(Duration::from_millis(600));
            let (a, b) = p.split_at(p.len() / 2);
            let mut out = vec![0x89, 0x00, 0x01, a.len() as u8];
            out.extend_from_slice(a);
            out.extend([0x80, b.len() as u8]);
            out.extend_from_slice(b);
            out.extend([0x88, 0x00]);
            (&s).write_all(&out).unwrap();
            // The client's pong for the ping.
            let mut pong = [0u8; 6];
            r.read_exact(&mut pong).unwrap();
            assert_eq!(pong[0], 0x8A);
        });
        let (mut reader, mut writer) = connect(&format!("ws://127.0.0.1:{port}/devtools/browser/x"), Duration::from_millis(250)).unwrap();
        let text = "{\"id\":1,\"method\":\"Browser.getVersion\"} with some more bytes to cross one hundred and twenty six bytes of payload....";
        writer.send_text(text).unwrap();
        assert_eq!(reader.next().unwrap(), Message::Text(text.into()));
        assert_eq!(reader.next().unwrap(), Message::Closed);
        server.join().unwrap();
    }

    #[test]
    fn refuses_anything_but_loopback() {
        assert!(connect("ws://10.0.0.1:9222/x", Duration::from_millis(50)).is_err());
        assert!(connect("wss://127.0.0.1:9222/x", Duration::from_millis(50)).is_err());
    }
}
