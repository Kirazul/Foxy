//! The eyes live on one dedicated thread (UI Automation objects are not `Send`); async code sends it jobs.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use foxy_core::Scene;
use foxy_eyes::{Eyes, SnapshotOptions};

type Job = Box<dyn FnOnce(&mut Result<Eyes, String>) + Send>;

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

    pub async fn snapshot(&self, opts: SnapshotOptions) -> Result<Scene> {
        self.eyes(move |e| e.snapshot(&opts)).await
    }

    /// Re-snapshot until two consecutive fingerprints 60 ms apart match (at most 1.5 s), and return the last.
    pub async fn settle(&self, opts: SnapshotOptions) -> Result<Scene> {
        self.eyes(move |e| settle(e, &opts, Duration::from_millis(1500))).await
    }
}

fn settle(eyes: &mut Eyes, opts: &SnapshotOptions, max: Duration) -> Result<Scene> {
    let deadline = Instant::now() + max;
    std::thread::sleep(Duration::from_millis(30));
    let mut prev = eyes.snapshot(opts)?;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(60));
        let cur = eyes.snapshot(opts)?;
        if cur.fingerprint() == prev.fingerprint() {
            return Ok(cur);
        }
        prev = cur;
    }
    Ok(prev)
}
