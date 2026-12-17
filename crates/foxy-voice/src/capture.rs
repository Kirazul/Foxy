//! Microphone capture with waveIn: 16 kHz mono 16-bit, ~100 ms buffers, on a dedicated thread.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Media::Audio::{
    CALLBACK_NULL, HWAVEIN, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE, waveInAddBuffer,
    waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart, waveInStop, waveInUnprepareHeader,
};

use crate::{SAMPLE_RATE, wav};

/// Samples per buffer: 100 ms.
const BUF_SAMPLES: usize = SAMPLE_RATE as usize / 10;
/// Buffers queued with the driver at once.
const BUF_COUNT: usize = 4;
/// Longest take.
const MAX_SAMPLES: usize = SAMPLE_RATE as usize * 60;

/// A take in progress from the default microphone. Dropping it stops recording and discards the audio.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
    samples: Arc<Mutex<Vec<i16>>>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl Recorder {
    /// Start recording the default microphone. Fails at once if no microphone can be opened.
    pub fn start() -> Result<Recorder> {
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let samples = Arc::new(Mutex::new(Vec::with_capacity(SAMPLE_RATE as usize * 10)));
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = {
            let (stop, level, samples) = (stop.clone(), level.clone(), samples.clone());
            std::thread::Builder::new()
                .name("foxy-voice-capture".into())
                .spawn(move || capture_thread(&stop, &level, &samples, ready_tx))
                .context("spawn the capture thread")?
        };
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Recorder { stop, level, samples, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => match thread.join() {
                Ok(Err(e)) => Err(e),
                _ => Err(anyhow!("the capture thread stopped unexpectedly")),
            },
        }
    }

    /// RMS of the most recent ~100 ms, 0..1 (speech is typically 0.02–0.3). For a level meter.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// A view of this take's level that another thread can watch (a level meter, the end-of-speech check).
    pub fn meter(&self) -> Meter {
        Meter { level: self.level.clone(), stop: self.stop.clone() }
    }

    /// Stop and return the take as WAV bytes with leading and trailing silence trimmed (200 ms kept).
    /// Fails with [`crate::NoSpeech`] (downcast the error) when less than 250 ms was voiced.
    pub fn stop(mut self) -> Result<Vec<u8>> {
        self.finish()?;
        let samples = std::mem::take(&mut *self.samples.lock().map_err(|_| anyhow!("capture buffer poisoned"))?);
        let voiced = wav::trim_silence(&samples)?;
        Ok(wav::encode(voiced))
    }

    fn finish(&mut self) -> Result<()> {
        self.stop.store(true, Ordering::SeqCst);
        match self.thread.take() {
            Some(t) => t.join().map_err(|_| anyhow!("the capture thread panicked"))?,
            None => Ok(()),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// The live level of a [`Recorder`], readable from any thread. It outlives the take and reads 0 once it ends.
#[derive(Clone)]
pub struct Meter {
    level: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl Meter {
    /// See [`Recorder::level`].
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// The take is still being recorded (false once it was stopped or dropped).
    pub fn recording(&self) -> bool {
        !self.stop.load(Ordering::SeqCst)
    }
}

/// `WAVEHDR` is declared packed; this wrapper keeps every header 8-byte aligned so its fields can be read with
/// plain (volatile) loads. On x64 the packed layout has no padding, so the layout itself is unchanged.
#[repr(C, align(8))]
struct Hdr(WAVEHDR);

fn check(code: u32, what: &str) -> Result<()> {
    if code == 0 { Ok(()) } else { bail!("{what} failed (MMSYSERR {code})") }
}

/// Opens the device, reports readiness, then cycles buffers until told to stop or the take is full.
fn capture_thread(
    stop: &AtomicBool,
    level: &AtomicU32,
    samples: &Mutex<Vec<i16>>,
    ready: mpsc::Sender<Result<()>>,
) -> Result<()> {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let mut hwi = HWAVEIN::default();
    // SAFETY: `format` and `hwi` outlive the call; CALLBACK_NULL means no callback is invoked.
    let code = unsafe { waveInOpen(Some(&mut hwi), WAVE_MAPPER, &format, None, None, CALLBACK_NULL) };
    if let Err(e) = check(code, "opening the microphone (waveInOpen)") {
        let msg = format!("{e}; is a microphone connected and allowed in Settings > Privacy > Microphone?");
        let _ = ready.send(Err(anyhow!(msg.clone())));
        bail!(msg);
    }

    // The driver writes into the buffers and headers while it owns them, so they are only touched through raw
    // pointers from here on, and they stay allocated (never moved) until after waveInReset/waveInUnprepareHeader.
    let mut data: Vec<Box<[i16]>> = (0..BUF_COUNT).map(|_| vec![0i16; BUF_SAMPLES].into_boxed_slice()).collect();
    let mut headers: Box<[Hdr]> = (0..BUF_COUNT).map(|_| Hdr(WAVEHDR::default())).collect();
    let bufs: Vec<*mut i16> = data.iter_mut().map(|d| d.as_mut_ptr()).collect();
    let hdrs: Vec<*mut WAVEHDR> = headers.iter_mut().map(|h| &raw mut h.0).collect();
    let hdr_size = std::mem::size_of::<WAVEHDR>() as u32;
    let mut total = 0usize;
    let mut next = 0usize; // buffers complete in queue order
    let mut started = false;

    // SAFETY (for the helpers): every pointer in `hdrs` is valid and 8-byte aligned (see `Hdr`) for this
    // function's whole run; volatile because the driver changes the fields behind our back.
    let flags = |h: *mut WAVEHDR| unsafe { (&raw const (*h).dwFlags).read_volatile() };
    let recorded = |h: *mut WAVEHDR| unsafe { (&raw const (*h).dwBytesRecorded).read_volatile() } as usize / 2;
    let take = |k: usize, n: usize| {
        // SAFETY: the buffer was handed back by the driver (WHDR_DONE) and holds at least `n` samples.
        let chunk = unsafe { std::slice::from_raw_parts(bufs[k], n) };
        if let Ok(mut s) = samples.lock() {
            s.extend_from_slice(chunk);
        }
        wav::rms(chunk)
    };

    let result = (|| -> Result<()> {
        for (&h, &b) in hdrs.iter().zip(&bufs) {
            // SAFETY: `h` and `b` are valid and pinned for the device's lifetime (see above).
            unsafe {
                (&raw mut (*h).lpData).write(windows::core::PSTR(b.cast()));
                (&raw mut (*h).dwBufferLength).write((BUF_SAMPLES * 2) as u32);
                check(waveInPrepareHeader(hwi, h, hdr_size), "waveInPrepareHeader")?;
                check(waveInAddBuffer(hwi, h, hdr_size), "waveInAddBuffer")?;
            }
        }
        // SAFETY: the device is open with buffers queued.
        check(unsafe { waveInStart(hwi) }, "waveInStart")?;
        started = true;
        let _ = ready.send(Ok(()));

        while !stop.load(Ordering::SeqCst) && total < MAX_SAMPLES {
            let h = hdrs[next];
            if flags(h) & WHDR_DONE == 0 {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let n = recorded(h).min(BUF_SAMPLES).min(MAX_SAMPLES - total);
            level.store(take(next, n).to_bits(), Ordering::Relaxed);
            total += n;
            // SAFETY: the buffer is back with us and still prepared; clear its state and requeue it.
            unsafe {
                (&raw mut (*h).dwFlags).write_volatile(flags(h) & !WHDR_DONE);
                (&raw mut (*h).dwBytesRecorded).write_volatile(0);
                check(waveInAddBuffer(hwi, h, hdr_size), "waveInAddBuffer")?;
            }
            next = (next + 1) % BUF_COUNT;
        }
        Ok(())
    })();
    if !started && let Err(e) = &result {
        let _ = ready.send(Err(anyhow!("{e:#}")));
    }

    // SAFETY: stop the device; waveInReset hands every queued buffer back, marked done (the one being filled
    // keeps its partial data).
    unsafe {
        let _ = waveInStop(hwi);
        let _ = waveInReset(hwi);
    }
    if started && result.is_ok() {
        // Keep the tail that was still in the driver's buffers, in order.
        for i in 0..BUF_COUNT {
            let k = (next + i) % BUF_COUNT;
            let n = recorded(hdrs[k]).min(BUF_SAMPLES).min(MAX_SAMPLES - total);
            if flags(hdrs[k]) & WHDR_DONE == 0 || n == 0 {
                break;
            }
            take(k, n);
            total += n;
        }
    }
    // SAFETY: every buffer is back with us; release the headers and close the device.
    unsafe {
        for &h in &hdrs {
            let _ = waveInUnprepareHeader(hwi, h, hdr_size);
        }
        let _ = waveInClose(hwi);
    }
    drop(headers);
    drop(data);
    level.store(0f32.to_bits(), Ordering::Relaxed);
    result
}
