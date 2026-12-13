use crate::Result;
use reqwest::{
    cookie::{CookieStore, Jar},
    Client,
};
use std::{sync::Arc, time::Duration};

pub const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// The one shared client plus the cookie jar it reads from.
#[derive(Clone)]
pub struct HttpContext {
    pub client: Client,
    pub jar: Arc<Jar>,
}

impl HttpContext {
    pub fn has_cookie(&self, url: &str, name: &str) -> bool {
        let Ok(url) = url.parse() else { return false };
        self.jar.cookies(&url).is_some_and(|c| {
            c.to_str().is_ok_and(|c| c.split("; ").any(|kv| kv.split('=').next() == Some(name)))
        })
    }
}

/// Build the single shared client: rustls, HTTP/2 with adaptive flow-control windows,
/// a large idle pool, TCP_NODELAY and the hickory resolver (in-process DNS cache).
///
/// With HTTP/2 every range request to one host is multiplexed over a single TCP connection.
/// Pass `http1_only = true` to force one TCP connection per range worker instead (aria2c style),
/// which helps on CDNs that cap per-connection throughput.
pub fn build_client(http1_only: bool) -> Result<HttpContext> {
    let jar = Arc::new(Jar::default());
    let mut b = Client::builder()
        .use_rustls_tls()
        .cookie_provider(jar.clone())
        .user_agent(DESKTOP_UA)
        .gzip(true)
        .brotli(true)
        .hickory_dns(true)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(300))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30));
    b = if http1_only {
        b.http1_only()
    } else {
        b.http2_adaptive_window(true)
            .http2_keep_alive_interval(Duration::from_secs(40))
            .http2_keep_alive_while_idle(true)
    };
    Ok(HttpContext { client: b.build()?, jar })
}
