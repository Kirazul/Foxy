//! What the PC is playing: a call, music or a video makes plain speech an unreliable sign that the user is talking
//! to Foxy (it may be the video), so a running task is then held only by the wake word or the hotkey.
//!
//! A background thread reads the default output's peak level ([`IAudioMeterInformation`]) ten times a second; the
//! PC counts as playing for [`HANGS_ON`] after the last sound above [`AUDIBLE`] (a pause in a song is still a song).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};

/// A peak above this (0..1) is sound worth counting (about -40 dBFS).
const AUDIBLE: f32 = 0.01;
/// Playing stays true this long after the last audible peak.
const HANGS_ON: Duration = Duration::from_millis(1500);
const EVERY: Duration = Duration::from_millis(100);

fn start() -> Instant {
    static T0: OnceLock<Instant> = OnceLock::new();
    *T0.get_or_init(Instant::now)
}

/// Milliseconds since [`start`] of the last audible peak (0: never).
static LAST_HEARD: AtomicU64 = AtomicU64::new(0);

fn watch() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let t0 = start();
        let _ = std::thread::Builder::new().name("foxy-output-meter".into()).spawn(move || {
            // SAFETY: COM for this thread only; the meter lives and dies on it.
            let meter: Option<IAudioMeterInformation> = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole))
                    .and_then(|d| d.Activate(CLSCTX_ALL, None))
                    .ok()
            };
            let Some(meter) = meter else { return };
            loop {
                // SAFETY: a plain call on the meter owned by this thread.
                if let Ok(peak) = unsafe { meter.GetPeakValue() }
                    && peak > AUDIBLE
                {
                    LAST_HEARD.store(t0.elapsed().as_millis().max(1) as u64, Ordering::Relaxed);
                }
                std::thread::sleep(EVERY);
            }
        });
    });
}

/// The PC is playing sound (other than Foxy's own voice, which callers check with [`crate::speak::speaking`]).
/// The first call starts the watch and says false.
pub fn media_playing() -> bool {
    watch();
    let last = LAST_HEARD.load(Ordering::Relaxed);
    last != 0 && start().elapsed().as_millis() as u64 <= last + HANGS_ON.as_millis() as u64
}
