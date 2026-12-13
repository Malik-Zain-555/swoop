//! Swoop needs ffmpeg to join picture and sound, and yt-dlp for sites it does not know itself. What is not on
//! the computer is downloaded at the start, so that nobody has to install anything else.

use crate::core::Core;
use hyper_dl::{tools, Progress};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, PartialEq)]
pub enum Helpers {
    Ready,
    /// What is being downloaded, and how much of it is there, from 0 to 1.
    Getting(&'static str, f32),
    /// What went wrong. It is tried again after a while.
    Failed(String),
}

/// Must be called before anything is downloaded, so that the downloads know to wait.
pub fn start(core: &Arc<Core>) {
    if let Some(first) = tools::missing().first() {
        core.set_helpers(Helpers::Getting(first, 0.0));
    }
    core.spawn(run(core.clone()));
}

async fn run(core: Arc<Core>) {
    const DAY: Duration = Duration::from_secs(24 * 3600);
    let client = core.engine.http.client.clone();
    loop {
        match get_all(&core).await {
            Ok(()) => {
                core.set_helpers(Helpers::Ready);
                // The sites change, and yt-dlp with them. Without a connection the one that is there has to do.
                let _ = tools::update(&client).await;
                tokio::time::sleep(DAY).await;
            }
            Err(e) => {
                core.set_helpers(Helpers::Failed(e));
                let _ = tokio::time::timeout(Duration::from_secs(60), core.try_helpers.notified()).await;
            }
        }
    }
}

async fn get_all(core: &Arc<Core>) -> Result<(), String> {
    for name in tools::missing() {
        core.set_helpers(Helpers::Getting(name, 0.0));
        let progress = Arc::new(Bar { core: core.clone(), name, done: AtomicU64::new(0), total: AtomicU64::new(0), drawn: Mutex::new(Instant::now()) });
        tools::get(&core.engine.http.client, name, progress).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Tells the window how far a download is, a few times a second.
struct Bar {
    core: Arc<Core>,
    name: &'static str,
    done: AtomicU64,
    total: AtomicU64,
    drawn: Mutex<Instant>,
}

impl Progress for Bar {
    fn set_total(&self, total: Option<u64>) {
        self.total.store(total.unwrap_or(0), Relaxed);
    }
    fn advance(&self, bytes: u64) {
        let done = self.done.fetch_add(bytes, Relaxed) + bytes;
        let mut drawn = self.drawn.lock().unwrap();
        if drawn.elapsed() > Duration::from_millis(100) {
            *drawn = Instant::now();
            let part = done as f32 / self.total.load(Relaxed).max(1) as f32;
            self.core.set_helpers(Helpers::Getting(self.name, part.min(1.0)));
        }
    }
}
