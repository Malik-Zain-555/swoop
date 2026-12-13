//! What the command line and the desktop app share: the HTTP client, the cookies and recent lookups.

use crate::{
    build_client, cookies,
    extractors::{self, web::{self, Sniff}},
    manifest::Resolved,
    pipeline::Pick,
    ytdlp, Error, HttpContext, Result,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

/// Links handed out by the sites live for hours. Staying well below that avoids dead ones.
const KEEP: Duration = Duration::from_secs(20 * 60);

/// Streams checked in advance are used within this time.
const READY: Duration = Duration::from_secs(120);

type Kept<K, V> = Arc<Mutex<HashMap<K, (Instant, Arc<OnceCell<V>>)>>>;

/// The slot for `key`, new if there is none younger than `age`.
fn slot<K: std::hash::Hash + Eq, V>(all: &Kept<K, V>, key: K, age: Duration) -> Arc<OnceCell<V>> {
    let mut all = all.lock().unwrap();
    all.retain(|_, (at, _)| at.elapsed() < age);
    all.entry(key).or_insert_with(|| (Instant::now(), Arc::default())).1.clone()
}

#[derive(Clone)]
pub struct Engine {
    pub http: HttpContext,
    cookies: Arc<Mutex<Option<PathBuf>>>,
    lookups: Kept<String, Arc<Resolved>>,
    sniffs: Kept<String, Sniff>,
    /// By item, audio only and resolution limit.
    picks: Kept<(String, bool, Option<u32>), Pick>,
    last_use: Arc<Mutex<Option<Instant>>>,
}

impl Engine {
    pub fn new(http1_only: bool) -> Result<Self> {
        Ok(Engine {
            http: build_client(http1_only)?,
            cookies: Arc::default(),
            lookups: Arc::default(),
            sniffs: Arc::default(),
            picks: Arc::default(),
            last_use: Arc::default(),
        })
    }

    /// Use a cookies.txt from now on. Returns how many cookies were in it.
    pub fn use_cookies(&self, path: PathBuf) -> Result<usize> {
        let n = cookies::load_netscape(&self.http.jar, &path)?;
        *self.cookies.lock().unwrap() = Some(path);
        self.lookups.lock().unwrap().clear();
        Ok(n)
    }

    pub(crate) fn cookie_file(&self) -> Option<PathBuf> {
        self.cookies.lock().unwrap().clone()
    }

    /// Everything behind `url`. Asking again is free, and asking twice at once is one lookup.
    pub async fn resolve(&self, url: &str) -> Result<Arc<Resolved>> {
        *self.last_use.lock().unwrap() = Some(Instant::now());
        slot(&self.lookups, url.to_string(), KEEP).get_or_try_init(|| async { self.look_up(url).await.map(Arc::new) }).await.cloned()
    }

    pub(crate) fn forget(&self, url: &str) {
        self.lookups.lock().unwrap().remove(url);
        self.picks.lock().unwrap().clear();
    }

    pub(crate) fn pick(&self, item: &str, audio_only: bool, cap: Option<u32>) -> Arc<OnceCell<Pick>> {
        slot(&self.picks, (item.to_string(), audio_only, cap), READY)
    }

    /// Open the connection to YouTube again if it was closed for lack of use.
    pub async fn warm_up(&self) {
        let idle = self.last_use.lock().unwrap().replace(Instant::now()).is_none_or(|t| t.elapsed() > Duration::from_secs(240));
        if idle {
            extractors::youtube::warm_up(&self.http.client).await;
        }
    }

    async fn sniff(&self, url: &str) -> Sniff {
        slot(&self.sniffs, url.to_string(), KEEP).get_or_init(|| web::sniff(&self.http, url)).await.clone()
    }

    /// Whether there is something to download behind a link that does not tell by itself. For sites we
    /// know this is the full lookup, for others a quick look at the page.
    pub async fn has_video(&self, url: &str) -> bool {
        match extractors::find(url) {
            Some(_) => self.resolve(url).await.is_ok(),
            None => !matches!(self.sniff(url).await, Sniff::Nothing),
        }
    }

    async fn look_up(&self, url: &str) -> Result<Resolved> {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(Error::Unsupported(url.to_string()));
        }
        let Some(ex) = extractors::find(url) else {
            return match self.sniff(url).await {
                Sniff::Media(m) => Ok(Resolved::media(url, vec![*m])),
                Sniff::Embed(e) if extractors::find(&e).is_some() => Box::pin(self.look_up(&e)).await,
                _ => self.backup(url).await,
            };
        };
        match ex.extract(&self.http, url).await {
            Err(ours @ Error::Extract { .. }) => self.backup(url).await.map_err(|theirs| Error::Both {
                ours: ours.to_string(),
                theirs: theirs.to_string(),
            }),
            other => other,
        }
    }

    pub(crate) async fn backup(&self, url: &str) -> Result<Resolved> {
        ytdlp::resolve(url, self.cookie_file().as_deref()).await
    }
}
