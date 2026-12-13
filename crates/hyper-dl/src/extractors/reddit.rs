//! Reddit: `<post>.json` -> `reddit_video.fallback_url` (video only) + the audio track found in the DASH MPD.

use super::Extractor;
use crate::{
    download::request,
    http::{HttpContext, DESKTOP_UA},
    manifest::{MediaManifest, Resolved, Stream, StreamKind},
    util::{day, host_matches},
    Error, Result,
};
use async_trait::async_trait;
use regex::Regex;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::sync::LazyLock;
use url::Url;

const SITE: &str = "reddit";

static BASEURL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<BaseURL>([^<]+)</BaseURL>").unwrap());
static HEIGHT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"DASH_(\d+)").unwrap());
static ABR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)audio_?(\d+)").unwrap());

pub struct Reddit;

fn mk(url: String, kind: StreamKind, height: Option<u32>, bitrate: u64) -> Stream {
    let mut s = Stream::new(url, kind, "mp4");
    s.height = height;
    s.bitrate = bitrate;
    s.headers = vec![("User-Agent".into(), DESKTOP_UA.into())];
    s
}

async fn responds(client: &Client, s: &Stream) -> bool {
    matches!(
        request(client, s, Some((0, Some(1)))).send().await.map(|r| r.status()),
        Ok(StatusCode::OK | StatusCode::PARTIAL_CONTENT)
    )
}

#[async_trait]
impl Extractor for Reddit {
    fn name(&self) -> &'static str {
        SITE
    }

    fn can_handle(&self, url: &str) -> bool {
        host_matches(url, &["reddit.com", "redd.it"])
    }

    async fn extract(&self, http: &HttpContext, url: &str) -> Result<Resolved> {
        let client = &http.client;
        let parsed = Url::parse(url).map_err(|e| Error::extract(SITE, e.to_string()))?;
        let host = parsed.host_str().unwrap_or("").to_string();
        // redd.it / v.redd.it links and /s/ share links redirect to the real post.
        let mut u = if host.ends_with("redd.it") || parsed.path().contains("/s/") {
            client.get(url).send().await?.url().clone()
        } else {
            parsed
        };
        let _ = u.set_scheme("https");
        u.set_host(Some("www.reddit.com")).map_err(|e| Error::extract(SITE, e.to_string()))?;
        u.set_query(Some("raw_json=1"));
        let path = format!("{}.json", u.path().trim_end_matches('/'));
        u.set_path(&path);

        let resp = client.get(u).header("Accept", "application/json").send().await?;
        if matches!(resp.status(), StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS) {
            return Err(Error::extract(
                SITE,
                "Reddit refused the request; log in with your browser and pass --cookies cookies.txt or --cookies-from-browser firefox",
            ));
        }
        let v: Value = resp
            .error_for_status()?
            .json()
            .await?;

        let post = &v[0]["data"]["children"][0]["data"];
        let post = post["crosspost_parent_list"].get(0).filter(|x| x.is_object()).unwrap_or(post);

        let candidates = [
            &post["secure_media"]["reddit_video"],
            &post["media"]["reddit_video"],
            &post["preview"]["reddit_video_preview"],
        ];
        let Some(rv) = candidates.into_iter().find(|v| v.is_object()) else {
            let ext = post["url_overridden_by_dest"].as_str().unwrap_or("");
            return Err(Error::NoMedia { site: SITE, msg: format!("post has no Reddit-hosted video (external link: {ext})") });
        };
        let fallback = rv["fallback_url"].as_str().ok_or_else(|| Error::extract(SITE, "no fallback_url"))?;
        let height = rv["height"].as_u64().map(|x| x as u32);

        let mut streams = Vec::new();
        if rv["is_gif"].as_bool() == Some(true) {
            streams.push(mk(fallback.to_string(), StreamKind::Muxed, height, 0));
        } else {
            streams.push(mk(fallback.to_string(), StreamKind::Video, height, 0));

            let clean = fallback.split('?').next().unwrap_or(fallback);
            let dir = clean.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
            let mpd = match rv["dash_url"].as_str() {
                Some(d) => match client.get(d).send().await {
                    Ok(r) if r.status().is_success() => r.text().await.unwrap_or_default(),
                    _ => String::new(),
                },
                None => String::new(),
            };

            let mut have_audio = false;
            for c in BASEURL_RE.captures_iter(&mpd) {
                let name = c[1].trim();
                let full = if name.starts_with("http") { name.to_string() } else { format!("{dir}/{name}") };
                if name.to_ascii_lowercase().contains("audio") {
                    let br = ABR_RE.captures(name).and_then(|m| m[1].parse().ok()).unwrap_or(0);
                    streams.push(mk(full, StreamKind::Audio, None, br));
                    have_audio = true;
                } else if let Some(h) = HEIGHT_RE.captures(name).and_then(|m| m[1].parse::<u32>().ok()) {
                    if full != clean {
                        streams.push(mk(full, StreamKind::Video, Some(h), 0));
                    }
                }
            }
            if !have_audio {
                for n in ["DASH_AUDIO_128.mp4", "DASH_audio.mp4", "DASH_AUDIO_64.mp4", "audio"] {
                    let s = mk(format!("{dir}/{n}"), StreamKind::Audio, None, 128);
                    if responds(client, &s).await {
                        streams.push(s);
                        break;
                    }
                }
            }
        }

        let text = |k: &str| post[k].as_str().map(String::from);
        let mut m = MediaManifest::new(SITE, text("id").unwrap_or_else(|| "reddit".into()), text("title").unwrap_or_else(|| "reddit video".into()));
        m.uploader = text("author");
        m.streams = streams;
        m.covers = post["preview"]["images"][0]["source"]["url"].as_str().map(String::from).into_iter().collect();
        m.meta.date = post["created_utc"].as_f64().map(|t| day(t as i64));
        m.meta.duration = rv["duration"].as_f64();
        m.meta.likes = post["ups"].as_u64();
        m.meta.page = text("permalink").map(|p| format!("https://www.reddit.com{p}"));
        Ok(Resolved::media(url, vec![m]))
    }
}
