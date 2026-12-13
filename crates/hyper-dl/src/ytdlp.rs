//! The backup. When our own extractors are refused, yt-dlp finds the links and hyper-dl still does the
//! downloading. Only streams that come in fragments are downloaded by yt-dlp itself.

use crate::{
    download::Progress,
    manifest::{Entry, MediaManifest, Resolved, Stream, StreamKind, Subtitle},
    mux::hide_window,
    util::tool_path,
    Error, Result,
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
};

/// Streams carrying this note have no plain address: yt-dlp has to fetch them.
pub(crate) const FRAGMENTS: &str = "fragments";

/// yt-dlp rewrites the cookie file it is given, so it gets a copy that is deleted afterwards.
struct CookieCopy(PathBuf);

impl Drop for CookieCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn command(cookies: Option<&Path>) -> (Command, Option<CookieCopy>) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);

    let mut cmd = Command::new(tool_path("yt-dlp", "HYPERDL_YTDLP"));
    cmd.args(["--ignore-config", "--no-warnings", "--no-playlist", "--encoding", "utf-8"]);
    let copy = cookies.and_then(|c| {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let to = std::env::temp_dir().join(format!("hyper-dl-{}-{n}.cookies", std::process::id()));
        std::fs::copy(c, &to).ok()?;
        Some(CookieCopy(to))
    });
    if let Some(c) = &copy {
        cmd.arg("--cookies").arg(&c.0);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    hide_window(&mut cmd);
    (cmd, copy)
}

fn missing(e: std::io::Error) -> Error {
    match e.kind() {
        std::io::ErrorKind::NotFound => Error::YtDlp("not installed, and it is the backup for links hyper-dl cannot open itself".into()),
        _ => e.into(),
    }
}

fn failure(stderr: &[u8]) -> Error {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().rev().find_map(|l| l.strip_prefix("ERROR: ")).or(text.lines().last());
    let line = line.unwrap_or("stopped without saying why");
    // The rest asks to report this to yt-dlp, which is not for our users to do.
    Error::YtDlp(line.split("; please report").next().unwrap_or(line).to_string())
}

pub async fn resolve(url: &str, cookies: Option<&Path>) -> Result<Resolved> {
    let (mut cmd, _copy) = command(cookies);
    let out = cmd.args(["--flat-playlist", "-J", "--"]).arg(url).output().await.map_err(missing)?;
    if !out.status.success() {
        return Err(failure(&out.stderr));
    }
    let v: Value = serde_json::from_slice(&out.stdout)?;
    let Some(entries) = v["entries"].as_array() else {
        return Ok(Resolved::media(url, vec![manifest(&v, url)?]));
    };
    // Some posts come with everything already looked up, others are only a list of links.
    let entries: Vec<Entry> = entries
        .iter()
        .filter_map(|e| {
            if e["formats"].is_array() {
                return Some(Entry::ready(url, manifest(e, url).ok()?));
            }
            let link = e["url"].as_str().or(e["webpage_url"].as_str())?;
            Some(Entry {
                url: link.into(),
                title: e["title"].as_str().unwrap_or(link).into(),
                duration: e["duration"].as_f64(),
                thumb: e["thumbnails"][0]["url"].as_str().map(String::from),
                media: None,
            })
        })
        .collect();
    if entries.is_empty() {
        return Err(Error::YtDlp("there is nothing to download behind this link".into()));
    }
    let title = v["title"].as_str().unwrap_or("Playlist").to_string();
    Ok(Resolved { title, uploader: v["uploader"].as_str().map(String::from), list: true, entries })
}

fn manifest(v: &Value, url: &str) -> Result<MediaManifest> {
    let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(String::from);
    let id = text("id").unwrap_or_else(|| "video".into());
    let mut m = MediaManifest::new("yt-dlp", id.clone(), text("title").unwrap_or(id));
    m.uploader = text("uploader").or_else(|| text("channel"));
    m.meta.artist = text("artist");
    m.meta.album = text("album");
    m.meta.track = text("track");
    m.meta.description = text("description");
    m.meta.date = text("upload_date").filter(|d| d.len() == 8 && d.is_ascii()).map(|d| format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..]));
    m.meta.duration = v["duration"].as_f64();
    m.meta.views = v["view_count"].as_u64();
    m.meta.likes = v["like_count"].as_u64();
    m.meta.category = v["categories"][0].as_str().map(String::from);
    m.meta.tags = v["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(String::from)).collect();
    m.meta.page = text("webpage_url").or_else(|| Some(url.into()));
    m.covers = text("thumbnail").into_iter().collect();

    let formats = v["formats"].as_array().into_iter().flatten().filter(|f| f["has_drm"].as_bool() != Some(true));
    let all: Vec<Stream> = formats.filter_map(stream).collect();
    let (plain, fragments): (Vec<_>, Vec<_>) = all.into_iter().partition(|s| s.note.as_deref() != Some(FRAGMENTS));
    let sound = plain.iter().any(|s| s.kind != StreamKind::Video);
    m.streams = if sound { plain } else { fragments.into_iter().chain(plain).collect() };
    let original = v["formats"].as_array().into_iter().flatten().filter(|f| f["language"].is_string() && f["vcodec"] == "none");
    let original = original.max_by_key(|f| f["language_preference"].as_i64().unwrap_or(-1)).and_then(|f| f["language"].as_str());
    m.split_dubs(original);
    for (language, files) in v["subtitles"].as_object().into_iter().flatten() {
        let usable = |f: &&Value| matches!(f["ext"].as_str(), Some("vtt" | "srt"));
        let url = files.as_array().and_then(|f| f.iter().find(usable)).and_then(|f| f["url"].as_str()).filter(|u| !u.contains(".m3u8"));
        m.subtitles.extend(url.map(|u| Subtitle { language: language.clone(), generated: false, url: u.into() }));
    }
    if m.streams.is_empty() {
        return Err(Error::YtDlp("no formats it can download".into()));
    }
    Ok(m)
}

fn stream(f: &Value) -> Option<Stream> {
    let has = |k: &str| f[k].as_str() != Some("none");
    let kind = match (has("vcodec"), has("acodec")) {
        (true, true) => StreamKind::Muxed,
        (true, false) => StreamKind::Video,
        (false, true) => StreamKind::Audio,
        (false, false) => return None, // storyboards
    };
    let mut s = Stream::new(f["url"].as_str()?, kind, f["ext"].as_str().unwrap_or("mp4"));
    s.width = f["width"].as_u64().map(|x| x as u32);
    s.height = f["height"].as_u64().map(|x| x as u32);
    s.fps = f["fps"].as_f64().map(|x| x as f32);
    s.bitrate = (f["tbr"].as_f64().unwrap_or(0.0) * 1000.0) as u64;
    s.filesize = f["filesize"].as_u64();
    s.vcodec = f["vcodec"].as_str().filter(|c| *c != "none").map(String::from);
    s.acodec = f["acodec"].as_str().filter(|c| *c != "none").map(String::from);
    let plain = matches!(f["protocol"].as_str(), Some("https" | "http")) && f["fragments"].is_null();
    s.note = if plain { f["format_id"].as_str().map(String::from) } else { Some(FRAGMENTS.into()) };
    for (k, v) in f["http_headers"].as_object().into_iter().flatten() {
        // The cookie belongs to the link, not to the jar.
        s.headers.extend(v.as_str().map(|v| (k.clone(), v.to_string())));
    }
    s.language = f["language"].as_str().map(String::from);
    s.format_id = f["format_id"].as_str().map(String::from);
    s.available_at = f["available_at"].as_f64().map(|t| t as u64);
    Some(s)
}

/// Some links only start working a few seconds after they were handed out.
pub(crate) async fn wait_until_ready(s: &Stream) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Some(wait) = s.available_at.and_then(|t| t.checked_sub(now)).filter(|w| *w > 0) {
        tokio::time::sleep(Duration::from_secs(wait.min(60))).await;
    }
}

/// Let yt-dlp do the whole download. The result is `out` plus an extension.
pub async fn download(
    url: &str,
    out: &Path,
    audio_only: bool,
    max_height: Option<u32>,
    dubs: &[String],
    cookies: Option<&Path>,
    limit: u64,
    progress: Arc<dyn Progress>,
) -> Result<PathBuf> {
    let (mut cmd, _copy) = command(cookies);
    let format = match (audio_only, max_height) {
        (true, _) => "ba[ext=m4a]/ba/b".to_string(),
        (_, h) => {
            let cap = h.map(|h| format!("[height<={h}]")).unwrap_or_default();
            // Without the dubs, if they should not fit after all.
            let more: String = dubs.iter().map(|d| format!("+{d}")).collect();
            format!("bv*{cap}+ba{more}/bv*{cap}+ba/b{cap}/b")
        }
    };
    if !dubs.is_empty() {
        cmd.arg("--audio-multistreams");
    }
    cmd.args(["-f", &format, "-N", "16", "--newline", "--progress", "--quiet", "--no-part", "--progress-template"])
        .arg("download:%(progress.downloaded_bytes)s %(progress.total_bytes,progress.total_bytes_estimate)s")
        .args(["--merge-output-format", "mp4/mkv", "--print", "after_move:FILE %(filepath)s"]);
    if limit > 0 {
        cmd.args(["-r", &limit.to_string()]);
    }
    let ffmpeg = tool_path("ffmpeg", "HYPERDL_FFMPEG");
    if ffmpeg.is_file() {
        cmd.arg("--ffmpeg-location").arg(ffmpeg);
    }
    // "%" starts a template in -o.
    cmd.arg("-o").arg(format!("{}.%(ext)s", out.to_string_lossy().replace('%', "%%"))).arg("--").arg(url);
    let mut child = cmd.spawn().map_err(missing)?;

    let mut stderr = child.stderr.take().expect("piped");
    let errors = tokio::spawn(async move {
        let mut b = Vec::new();
        let _ = stderr.read_to_end(&mut b).await;
        b
    });
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    let mut last = 0u64;
    let mut file = None;
    while let Some(l) = lines.next_line().await? {
        if let Some(f) = l.strip_prefix("FILE ") {
            file = Some(PathBuf::from(f));
            continue;
        }
        let mut n = l.split_whitespace().map(|x| x.parse::<f64>().ok().map(|x| x as u64));
        let (Some(Some(done)), total) = (n.next(), n.next().flatten()) else { continue };
        if done < last {
            last = 0; // the next stream started
        }
        progress.set_total(total);
        progress.advance(done - last);
        last = done;
    }
    match file {
        Some(f) if child.wait().await?.success() => Ok(f),
        _ => Err(failure(&errors.await.unwrap_or_default())),
    }
}

/// Save subtitles as `out`.<language>.srt. The site's own ones win over generated ones.
pub async fn subtitles(url: &str, out: &Path, languages: &str, cookies: Option<&Path>) -> Result<PathBuf> {
    let (dir, stem) = (out.parent().unwrap_or(Path::new(".")), out.file_name().unwrap_or_default().to_string_lossy().to_string());
    let ours = || -> Result<Vec<PathBuf>> {
        let all = std::fs::read_dir(dir)?.flatten().map(|e| e.path());
        Ok(all.filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&stem)) && p.extension().is_some_and(|e| e == "srt")).collect())
    };
    // Those of an earlier download do not count.
    ours()?.iter().for_each(|p| drop(std::fs::remove_file(p)));
    let (mut cmd, _copy) = command(cookies);
    cmd.args(["--skip-download", "--write-subs", "--write-auto-subs", "--convert-subs", "srt", "--quiet", "--sub-langs", languages]);
    let name = out.to_string_lossy().replace('%', "%%");
    let result = cmd.arg("-o").arg(format!("{name}.%(ext)s")).arg("--").arg(url).output().await.map_err(missing)?;
    if !result.status.success() {
        return Err(failure(&result.stderr));
    }
    let found = ours()?.into_iter().next();
    found.ok_or_else(|| Error::YtDlp("this video has no subtitles in that language".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plain_links_win_over_fragments() {
        let f = |id: &str, proto: &str, v: &str, a: &str| {
            json!({"format_id": id, "protocol": proto, "url": "https://x/y", "ext": "mp4", "vcodec": v, "acodec": a, "height": 720})
        };
        let v = json!({"id": "i", "title": "t", "upload_date": "20200131", "formats": [
            f("sb", "mhtml", "none", "none"), f("hls", "m3u8_native", "avc1", "mp4a"), f("22", "https", "avc1", "mp4a")]});
        let m = manifest(&v, "u").unwrap();
        assert_eq!(m.streams.iter().map(|s| s.note.as_deref().unwrap()).collect::<Vec<_>>(), ["22"]);
        assert_eq!(m.meta.date.as_deref(), Some("2020-01-31"));
    }

    #[test]
    fn fragments_are_kept_when_there_is_nothing_else() {
        let v = json!({"id": "i", "formats": [{"protocol": "m3u8_native", "url": "https://x", "vcodec": "avc1", "acodec": "mp4a"}]});
        assert_eq!(manifest(&v, "u").unwrap().streams[0].note.as_deref(), Some(FRAGMENTS));
    }

    #[test]
    fn the_reason_is_taken_from_the_error_line() {
        assert_eq!(failure(b"noise\nERROR: [x] gone; please report this issue on https://x\n").to_string(), "yt-dlp: [x] gone");
    }
}
