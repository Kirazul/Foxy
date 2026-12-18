//! The DevTools protocol over one long-lived WebSocket: pipelined calls (send many, then wait for each), flat
//! sessions for tabs and frames, and events kept in a short ring that waits can read without polling.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::ws::{self, Message};

/// Events kept for waits that look back a little.
const RING: usize = 4096;

/// One event from the browser.
#[derive(Clone, Debug)]
pub struct Event {
    pub seq: u64,
    pub method: String,
    pub params: Value,
    pub session: Option<String>,
}

#[derive(Default)]
struct Events {
    ring: VecDeque<Event>,
    seq: u64,
    /// Requests in flight per session, and when the network of that session last did something.
    /// (request id → when it was sent), until its response arrives.
    inflight: HashMap<String, HashMap<String, Instant>>,
    net_at: HashMap<String, Instant>,
}

/// A request in flight longer than this is a long poll or a beacon, not a load the page waits for.
const BACKGROUND: Duration = Duration::from_secs(5);

/// A connection to one browser.
pub struct Cdp {
    writer: Mutex<ws::Writer>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Sender<Result<Value>>>>,
    events: Mutex<Events>,
    signal: Condvar,
    alive: AtomicBool,
    /// Bytes received, for the measurements.
    pub received: AtomicU64,
}

/// A call in flight: [`Pending::wait`] gets its answer.
pub struct Pending {
    rx: Receiver<Result<Value>>,
    method: &'static str,
}

impl Pending {
    pub fn wait(self, timeout: Duration) -> Result<Value> {
        match self.rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => bail!("the browser did not answer {} in {:.0} s", self.method, timeout.as_secs_f64()),
            Err(_) => bail!("the browser connection closed during {}", self.method),
        }
    }
}

/// The usual time a call may take.
pub const CALL: Duration = Duration::from_secs(10);

impl Cdp {
    pub fn connect(url: &str) -> Result<Arc<Cdp>> {
        let (mut reader, writer) = ws::connect(url, Duration::from_secs(5))?;
        let cdp = Arc::new(Cdp {
            writer: Mutex::new(writer),
            next: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            events: Mutex::new(Events::default()),
            signal: Condvar::new(),
            alive: AtomicBool::new(true),
            received: AtomicU64::new(0),
        });
        let me = Arc::downgrade(&cdp);
        std::thread::Builder::new().name("foxy-cdp".into()).spawn(move || {
            loop {
                let msg = reader.next();
                let Some(cdp) = me.upgrade() else { return };
                match msg {
                    Ok(Message::Text(text)) => {
                        cdp.received.fetch_add(text.len() as u64, Ordering::Relaxed);
                        cdp.dispatch(&text);
                    }
                    Ok(Message::Closed) | Err(_) => {
                        if std::env::var_os("FOXY_WEB_TRACE").is_some() {
                            eprintln!("DevTools connection ended: {:?}", msg.as_ref().err());
                        }
                        cdp.alive.store(false, Ordering::SeqCst);
                        for (_, tx) in cdp.pending.lock().unwrap_or_else(|e| e.into_inner()).drain() {
                            let _ = tx.send(Err(anyhow!("the browser connection closed")));
                        }
                        cdp.signal.notify_all();
                        return;
                    }
                }
            }
        })?;
        Ok(cdp)
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn dispatch(&self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else { return };
        if let Some(id) = v["id"].as_u64() {
            if let Some(tx) = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                let r = match v.get("error") {
                    Some(e) => Err(anyhow!("{}", e["message"].as_str().unwrap_or("DevTools error"))),
                    None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = tx.send(r);
            }
            return;
        }
        let Some(method) = v["method"].as_str() else { return };
        let session = v["sessionId"].as_str().map(str::to_string);
        let mut ev = self.events.lock().unwrap_or_else(|e| e.into_inner());
        let key = session.clone().unwrap_or_default();
        let params = &v["params"];
        match method {
            "Network.requestWillBeSent" => {
                if let Some(r) = params["requestId"].as_str() {
                    ev.inflight.entry(key.clone()).or_default().insert(r.to_string(), Instant::now());
                }
                ev.net_at.insert(key, Instant::now());
            }
            "Network.loadingFinished" | "Network.loadingFailed" | "Network.responseReceived" => {
                // Once its response has come the page can use it (an unread body, a stream or a long poll would
                // otherwise look busy until it is collected).
                if let (Some(r), Some(set)) = (params["requestId"].as_str(), ev.inflight.get_mut(&key)) {
                    set.remove(r);
                }
                ev.net_at.insert(key, Instant::now());
            }
            "Page.frameNavigated" if params["frame"]["parentId"].is_null() => {
                ev.inflight.remove(&key);
            }
            _ => {}
        }
        // Network chatter is counted above; of the rest only what waits read is kept (page, target and script
        // context events), not the DOM's or the accessibility tree's own (large and many).
        if method.starts_with("Page.") || method.starts_with("Target.") || method.starts_with("Runtime.") || method.starts_with("Inspector.") || method == "Input.dragIntercepted" {
            ev.seq += 1;
            let seq = ev.seq;
            ev.ring.push_back(Event { seq, method: method.to_string(), params: v["params"].clone(), session });
            if ev.ring.len() > RING {
                ev.ring.pop_front();
            }
        }
        drop(ev);
        self.signal.notify_all();
    }

    /// Sends a call without waiting (pipelining): many calls go out back to back, answers are awaited after.
    pub fn send(&self, method: &'static str, params: Value, session: Option<&str>) -> Result<Pending> {
        if !self.alive() {
            bail!("the browser connection is closed");
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let sent = self.writer.lock().unwrap_or_else(|e| e.into_inner()).send_text(&msg.to_string());
        if let Err(e) = sent {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(e);
        }
        Ok(Pending { rx, method })
    }

    /// One call, waited for.
    pub fn call(&self, method: &'static str, params: Value, session: Option<&str>) -> Result<Value> {
        self.send(method, params, session)?.wait(CALL)
    }

    /// The sequence number of the latest event (events after it are "new").
    pub fn mark(&self) -> u64 {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).seq
    }

    /// Waits for the first event after `since` that `want` accepts, until `deadline`. Wakes on each new event,
    /// never polls.
    pub fn wait_event(&self, since: u64, deadline: Instant, mut want: impl FnMut(&Event) -> bool) -> Option<Event> {
        let mut seen = since;
        let mut ev = self.events.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(e) = ev.ring.iter().filter(|e| e.seq > seen).find(|e| want(e)) {
                return Some(e.clone());
            }
            seen = ev.seq;
            let now = Instant::now();
            if now >= deadline || !self.alive() {
                return None;
            }
            ev = self.signal.wait_timeout(ev, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Waits until the network of `session` has had no request in flight for `quiet`, or `deadline`. True when idle.
    pub fn wait_network_idle(&self, session: &str, quiet: Duration, deadline: Instant) -> bool {
        let mut ev = self.events.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            // Requests waiting longer than BACKGROUND are long polls or beacons: not what the page waits for.
            let busy = ev.inflight.get(session).and_then(|s| s.values().map(Instant::elapsed).filter(|a| *a < BACKGROUND).min());
            let since = ev.net_at.get(session).map_or(quiet, |t| t.elapsed());
            let now = Instant::now();
            if busy.is_none() && since >= quiet {
                return true;
            }
            if now >= deadline || !self.alive() {
                return false;
            }
            let wake = match busy {
                Some(age) => (BACKGROUND - age).min(deadline - now),
                None => (quiet - since).min(deadline - now),
            };
            ev = self.signal.wait_timeout(ev, wake).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Requests in flight in `session` now.
    pub fn inflight(&self, session: &str) -> usize {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).inflight.get(session).map_or(0, |s| s.values().filter(|t| t.elapsed() < BACKGROUND).count())
    }

    /// Events after `since` (for diffs of what happened during an action).
    pub fn events_since(&self, since: u64) -> Vec<Event> {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).ring.iter().filter(|e| e.seq > since).cloned().collect()
    }

    pub fn close(&self) {
        self.writer.lock().unwrap_or_else(|e| e.into_inner()).close();
    }
}
