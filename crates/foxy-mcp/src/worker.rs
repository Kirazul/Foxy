//! The eyes live on one dedicated thread (UI Automation objects are not `Send`); async code sends it jobs.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use foxy_core::Scene;
use foxy_eyes::{Eyes, SnapshotOptions};

type Job = Box<dyn FnOnce(&mut Result<Eyes, String>) + Send>;

/// When text read from pixels (Windows OCR) is merged into a scene.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OcrMode {
    /// Only when the UI Automation table is thin (canvases, games, remote desktops).
    #[default]
    Auto,
    On,
    Off,
}

/// A table this small (named elements, notes aside) probably misses what is on screen.
const THIN_SCENE: usize = 8;

impl OcrMode {
    pub fn from_flag(flag: Option<bool>) -> OcrMode {
        match flag {
            None => OcrMode::Auto,
            Some(true) => OcrMode::On,
            Some(false) => OcrMode::Off,
        }
    }

    /// Whether `scene` should get OCR text.
    pub fn wants(self, scene: &Scene) -> bool {
        match self {
            OcrMode::On => true,
            OcrMode::Off => false,
            OcrMode::Auto => {
                !scene.window_rect.is_empty()
                    && scene.elements.iter().filter(|e| e.role != "note" && !e.name.is_empty()).count() < THIN_SCENE
            }
        }
    }
}

/// What to look at: a window (`Some(hwnd)`) or whatever is in front, and how.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub window: Option<isize>,
    pub opts: SnapshotOptions,
    pub ocr: OcrMode,
}

/// Handle to the eyes thread. Jobs run one at a time, in order.
pub struct EyesWorker {
    tx: mpsc::Sender<Job>,
}

impl EyesWorker {
    pub fn start() -> EyesWorker {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("foxy-mcp-eyes".into())
            .spawn(move || {
                let mut eyes = Eyes::new().map_err(|e| format!("{e:#}"));
                for job in rx {
                    job(&mut eyes);
                }
            })
            .expect("spawn the eyes thread");
        EyesWorker { tx }
    }

    /// Run `f` on the eyes thread without needing UI Automation (screenshots, OCR, window lists).
    pub async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> Result<R> + Send + 'static) -> Result<R> {
        self.with(move |_| f()).await
    }

    /// Run `f` with the UI Automation client.
    pub async fn eyes<R: Send + 'static>(&self, f: impl FnOnce(&mut Eyes) -> Result<R> + Send + 'static) -> Result<R> {
        self.with(move |eyes| match eyes {
            Ok(e) => f(e),
            Err(msg) => Err(anyhow!("UI Automation is unavailable: {msg}")),
        })
        .await
    }

    async fn with<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Result<Eyes, String>) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(Box::new(move |eyes| {
                let _ = tx.send(f(eyes));
            }))
            .map_err(|_| anyhow!("the eyes thread has stopped"))?;
        rx.await.map_err(|_| anyhow!("the eyes thread has stopped"))?
    }

    /// A scene without OCR (fast): for resolving targets.
    pub async fn snapshot(&self, window: Option<isize>, opts: SnapshotOptions) -> Result<Scene> {
        self.eyes(move |e| plain(e, window, &opts)).await
    }

    /// A scene, with OCR text merged in when `look.ocr` wants it.
    pub async fn look(&self, look: Look) -> Result<Scene> {
        self.eyes(move |e| {
            let mut scene = plain(e, look.window, &look.opts)?;
            add_ocr(e, &mut scene, &look);
            Ok(scene)
        })
        .await
    }

    /// Re-snapshot until two consecutive fingerprints 60 ms apart match (at most 1.5 s), and return the last (with
    /// OCR text when wanted).
    pub async fn settle(&self, look: Look) -> Result<Scene> {
        self.eyes(move |e| {
            let mut scene = settle(e, look.window, &look.opts, Duration::from_millis(1500))?;
            add_ocr(e, &mut scene, &look);
            Ok(scene)
        })
        .await
    }
}

fn plain(eyes: &mut Eyes, window: Option<isize>, opts: &SnapshotOptions) -> Result<Scene> {
    match window {
        Some(h) => eyes.snapshot_window(h, opts),
        None => eyes.snapshot(opts),
    }
}

/// OCR reads pixels, so only a window in front is read (a covered one would give the text on top of it).
fn add_ocr(eyes: &mut Eyes, scene: &mut Scene, look: &Look) {
    let in_front = look.window.is_none() || foxy_eyes::target_window().map(|w| w.hwnd) == look.window;
    if in_front
        && look.ocr.wants(scene)
        && let Ok(lines) = foxy_eyes::ocr(Some(scene.window_rect))
    {
        eyes.add_ocr(scene, &lines);
    }
}

fn settle(eyes: &mut Eyes, window: Option<isize>, opts: &SnapshotOptions, max: Duration) -> Result<Scene> {
    let deadline = Instant::now() + max;
    std::thread::sleep(Duration::from_millis(30));
    let mut prev = plain(eyes, window, opts)?;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(60));
        let cur = plain(eyes, window, opts)?;
        if cur.fingerprint() == prev.fingerprint() {
            return Ok(cur);
        }
        prev = cur;
    }
    Ok(prev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use foxy_core::{Element, Rect};

    #[test]
    fn ocr_auto_only_for_thin_tables() {
        let mut s = Scene { window_rect: Rect::new(0, 0, 800, 600), ..Default::default() };
        assert!(OcrMode::Auto.wants(&s));
        for i in 0..THIN_SCENE as u32 {
            s.elements.push(Element { id: i, role: "button".into(), name: format!("b{i}"), ..Default::default() });
        }
        assert!(!OcrMode::Auto.wants(&s));
        assert!(OcrMode::On.wants(&s));
        assert!(!OcrMode::Off.wants(&Scene::default()));
        assert!(!OcrMode::Auto.wants(&Scene::default()), "no window: nothing to read");
        assert_eq!(OcrMode::from_flag(Some(false)), OcrMode::Off);
    }
}
