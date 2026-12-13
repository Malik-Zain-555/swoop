//! Choose streams, download them together with the cover, then put everything into one tagged file.

use crate::{
    download::{download, playable, serves_byte, DownloadOptions, Progress, RemoveOnDrop},
    engine::Engine,
    language::wanted,
    manifest::{merge_ext, Entry, MediaManifest, Resolved, Selection, Stream, StreamKind},
    mux,
    util::{host_matches, sanitize_filename, suffixed, truncate_chars, unique_path},
    ytdlp, Error, Result,
};
use futures::{stream, StreamExt};
use reqwest::Client;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Want {
    #[default]
    Video,
    /// The sound as the site has it, without conversion.
    Audio,
    Mp3,
    /// Only the cover picture.
    Cover,
    /// Only the subtitles, as .srt.
    Subtitles,
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub output_dir: PathBuf,
    pub want: Want,
    pub max_height: Option<u32>,
    /// Write title, artist, date, cover and so on into the file.
    pub embed: bool,
    /// Also save the cover and all details as separate files.
    pub sidecar: bool,
    /// Files downloaded at the same time when a link leads to several.
    pub jobs: usize,
    /// Languages for `Want::Subtitles`, like "en,ur" or "all".
    pub subtitles: String,
    pub extras: Extras,
    pub download: DownloadOptions,
}

impl FetchOptions {
    /// Many files at once share the line, so each needs fewer connections of its own.
    pub fn for_many(&self) -> Self {
        let mut o = self.clone();
        o.download.connections = o.download.connections.min(6);
        o
    }
}

/// Wishes for a single download. Lists of languages are like "en,ur" or "all", and empty for none.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    /// File name without extension, instead of the title.
    pub name: Option<String>,
    /// Subtitles to put into the video.
    pub subtitles: String,
    /// Other languages of the sound to put into the video.
    pub dubs: String,
    /// Keep only this part, in seconds. It starts at the key frame before.
    pub cut: Option<(f64, Option<f64>)>,
}

/// Hooks the UI layer implements (the CLI uses indicatif).
pub trait Reporter: Send + Sync {
    fn stream_progress(&self, label: &str) -> Arc<dyn Progress>;
    /// Downloading is over and the file is being put together.
    fn finishing(&self) {}
    fn info(&self, _msg: &str) {}
}

/// Download everything behind `url`. One failing does not stop the rest.
pub async fn fetch(engine: &Engine, url: &str, opts: &FetchOptions, rep: &dyn Reporter) -> Vec<Result<PathBuf>> {
    let found = match engine.resolve(url).await {
        Ok(r) => r,
        Err(e) => return vec![Err(e)],
    };
    let found = &*found;
    let opts = &if found.entries.len() > 1 { opts.for_many() } else { opts.clone() };
    stream::iter(found.entries.iter().enumerate())
        .map(|(i, e)| async move { fetch_entry(engine, e, &place(found, i, &opts.output_dir), opts, rep).await })
        .buffered(opts.jobs.max(1))
        .collect()
        .await
}

/// Where an entry goes: the folder, and what its name starts with.
#[derive(Debug, Clone)]
pub struct Place {
    pub dir: PathBuf,
    pub prefix: String,
    /// Leave files alone that are already there, so an interrupted playlist can be continued.
    pub keep_existing: bool,
}

/// Lists get a folder of their own with numbered files.
pub fn place(r: &Resolved, index: usize, output_dir: &Path) -> Place {
    if !r.list {
        return Place { dir: output_dir.into(), prefix: String::new(), keep_existing: false };
    }
    let digits = r.entries.len().to_string().len().max(2);
    Place {
        dir: output_dir.join(sanitize_filename(&r.title)),
        prefix: format!("{:0digits$} - ", index + 1),
        keep_existing: true,
    }
}

pub async fn fetch_entry(
    engine: &Engine,
    entry: &Entry,
    place: &Place,
    opts: &FetchOptions,
    rep: &dyn Reporter,
) -> Result<PathBuf> {
    tokio::fs::create_dir_all(&place.dir).await?;
    let m = media(engine, entry).await?;
    match fetch_manifest(engine, &entry.url, &m, place, opts, rep).await {
        Err(e) if link_is_dead(&e) => {
            // Links expire. Get new ones, and if those are refused too, let yt-dlp find some.
            engine.forget(&entry.url);
            let fresh = match same_item(&*engine.resolve(&entry.url).await?, &m.id) {
                Some(f) => fetch_manifest(engine, &entry.url, &f, place, opts, rep).await,
                None => Err(e),
            };
            match fresh {
                Err(e) if link_is_dead(&e) && m.site != "yt-dlp" => {
                    let found = engine.backup(&entry.url).await.map_err(|_| e)?;
                    let m = found.entries.first().and_then(|e| e.media.clone()).ok_or(Error::NoStreams("yt-dlp"))?;
                    fetch_manifest(engine, &entry.url, &m, place, opts, rep).await
                }
                r => r,
            }
        }
        r => r,
    }
}

async fn media(engine: &Engine, entry: &Entry) -> Result<Arc<MediaManifest>> {
    if let Some(m) = &entry.media {
        return Ok(m.clone());
    }
    let r = engine.resolve(&entry.url).await?;
    r.entries.first().and_then(|e| e.media.clone()).ok_or_else(|| Error::Unsupported(entry.url.clone()))
}

fn same_item(r: &Resolved, id: &str) -> Option<Arc<MediaManifest>> {
    r.entries.iter().filter_map(|e| e.media.clone()).find(|m| m.id == id)
}

fn link_is_dead(e: &Error) -> bool {
    matches!(e, Error::Status { status: 403 | 404 | 410, .. } | Error::WrongRange { .. })
}

/// The streams to download, checked as far as that is possible.
#[derive(Debug, Clone)]
pub(crate) enum Pick {
    Single(Stream),
    Merge(Stream, Stream),
}

impl Pick {
    fn tier(&self) -> u32 {
        match self {
            Pick::Single(s) | Pick::Merge(s, _) => s.tier(),
        }
    }
}

/// Do the checks for a choice that is likely to come, so that its download starts at once.
pub async fn prepare(engine: &Engine, entry: &Entry, opts: &FetchOptions) {
    struct Silent;
    impl Reporter for Silent {
        fn stream_progress(&self, _: &str) -> Arc<dyn Progress> {
            Arc::new(crate::NoProgress)
        }
    }
    if matches!(opts.want, Want::Cover | Want::Subtitles) {
        return;
    }
    if let Ok(m) = media(engine, entry).await {
        let _ = choose_once(engine, &entry.url, &m, opts, &Silent).await;
    }
}

async fn choose_once(engine: &Engine, url: &str, m: &MediaManifest, opts: &FetchOptions, rep: &dyn Reporter) -> Result<Pick> {
    let cell = engine.pick(&format!("{} {} {url}", m.site, m.id), opts.want != Want::Video, opts.max_height);
    cell.get_or_try_init(|| choose(engine, url, m, opts, rep)).await.cloned()
}

async fn choose(engine: &Engine, url: &str, m: &MediaManifest, opts: &FetchOptions, rep: &dyn Reporter) -> Result<Pick> {
    let client = &engine.http.client;
    let audio_only = opts.want != Want::Video;
    let cap = opts.max_height;
    if m.is_photo() {
        return first_playable(client, m.clone(), audio_only, cap).await;
    }
    let tiers = m.tiers();
    let fits = tiers.iter().find(|t| cap.map_or(true, |c| **t <= c)).or(tiers.last());
    let wanted = if audio_only { 0 } else { fits.copied().unwrap_or(0) };

    // When we already know that there is no link for the wanted resolution, do not check the others first.
    let ours = if m.locked.contains(&wanted) { None } else { Some(first_playable(client, m.clone(), audio_only, cap).await) };
    if m.site == "yt-dlp" || ours.as_ref().is_some_and(|r| r.as_ref().is_ok_and(|p| p.tier() >= wanted)) {
        return ours.unwrap_or(Err(Error::NoStreams(m.site)));
    }
    rep.info("asking yt-dlp for this one");
    let theirs = async {
        let found = engine.backup(url).await?;
        let theirs = found.entries.first().and_then(|e| e.media.clone()).ok_or(Error::NoStreams("yt-dlp"))?;
        first_playable(client, (*theirs).clone(), audio_only, cap).await
    };
    match theirs.await {
        Ok(p) if p.tier() >= wanted => Ok(p),
        theirs => {
            let ours = match ours {
                Some(o) => o,
                None => first_playable(client, m.clone(), audio_only, cap).await,
            };
            let best = match (ours, theirs) {
                (Ok(a), Ok(b)) => Ok(if b.tier() > a.tier() { b } else { a }),
                (Ok(a), Err(_)) | (Err(_), Ok(a)) => Ok(a),
                (Err(a), Err(_)) => Err(a),
            };
            if let Ok(p) = &best {
                rep.info(&format!("{wanted}p was refused, so this is {}p", p.tier()));
            }
            best
        }
    }
}

/// The best selection that is served in full. Only the streams about to be downloaded are checked,
/// and a refused one is replaced by the next best.
async fn first_playable(client: &Client, mut m: MediaManifest, audio_only: bool, cap: Option<u32>) -> Result<Pick> {
    let mut limited = false;
    let mut lost_audio = false;
    loop {
        let pick = match m.select(audio_only, cap) {
            Ok(Selection::Single(s)) => Pick::Single(s.clone()),
            Ok(Selection::Merge { video, audio }) => Pick::Merge(video.clone(), audio.clone()),
            Err(Error::NoStreams(_)) if limited => return Err(refused(&m, LIMITED)),
            Err(Error::NoStreams(_)) if lost_audio || m.streams.is_empty() => return Err(refused(&m, "every stream was refused")),
            Err(e) => return Err(e),
        };
        let refused_urls = match pick {
            Pick::Single(mut s) => match check(client, &mut s).await {
                Ok(()) if lost_audio && s.kind == StreamKind::Video => return Err(refused(&m, "the sound was refused")),
                Ok(()) => return Ok(Pick::Single(s)),
                Err(l) => {
                    limited |= l;
                    vec![s.url]
                }
            },
            Pick::Merge(mut v, mut a) => match tokio::join!(check(client, &mut v), check(client, &mut a)) {
                (Ok(()), Ok(())) => return Ok(Pick::Merge(v, a)),
                (rv, ra) => {
                    limited |= rv == Err(true) || ra == Err(true);
                    lost_audio |= ra.is_err();
                    [(rv, v.url), (ra, a.url)].into_iter().filter(|(r, _)| r.is_err()).map(|(_, u)| u).collect()
                }
            },
        };
        m.streams.retain(|s| !refused_urls.contains(&s.url));
    }
}

const LIMITED: &str = "YouTube only sends the beginning of this video";

fn refused(m: &MediaManifest, why: &str) -> Error {
    Error::Extract { site: m.site, msg: format!("blocked: {why}") }
}

/// `Err(true)` when only the beginning is served. Other sites serve what they list, and the
/// downloader notices if not, so asking first would only cost time.
async fn check(client: &Client, s: &mut Stream) -> std::result::Result<(), bool> {
    if !host_matches(&s.url, &["googlevideo.com"]) || s.note.as_deref() == Some(ytdlp::FRAGMENTS) {
        return Ok(());
    }
    ytdlp::wait_until_ready(s).await;
    match playable(client, s).await {
        Some(n) => {
            s.filesize = Some(n);
            s.size_checked = true;
            Ok(())
        }
        None => Err(serves_byte(client, s, 0).await),
    }
}

/// Output names in use by downloads that have not created their file yet.
static CLAIMED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

struct Claim(PathBuf);

impl Claim {
    fn new(dir: &Path, stem: &str, ext: &str) -> Self {
        let mut all = CLAIMED.lock().unwrap();
        let mut out = unique_path(dir, stem, ext);
        let mut n = 1;
        while all.contains(&out) {
            out = unique_path(dir, &format!("{stem} ({n})"), ext);
            n += 1;
        }
        all.insert(out.clone());
        Claim(out)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        CLAIMED.lock().unwrap().remove(&self.0);
    }
}

async fn fetch_manifest(
    engine: &Engine,
    url: &str,
    m: &MediaManifest,
    place: &Place,
    opts: &FetchOptions,
    rep: &dyn Reporter,
) -> Result<PathBuf> {
    let client = &engine.http.client;
    let stem = match opts.extras.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("{}{}", place.prefix, sanitize_filename(n)),
        None => format!("{}{} [{}]", place.prefix, sanitize_filename(&m.title), sanitize_filename(&m.id)),
    };
    let short = truncate_chars(&m.title, 30);
    let existing = |ext: &str| Some(place.dir.join(format!("{stem}.{ext}"))).filter(|p| place.keep_existing && p.is_file());

    if opts.want == Want::Cover {
        if let Some(p) = existing("jpg") {
            return Ok(p);
        }
        let claim = Claim::new(&place.dir, &stem, "jpg");
        let bytes = cover(client, m).await.ok_or_else(|| Error::Extract { site: m.site, msg: "there is no cover picture".into() })?;
        tokio::fs::write(&claim.0, bytes).await?;
        return Ok(claim.0.clone());
    }

    if opts.want == Want::Subtitles && !m.subtitles.is_empty() {
        return crate::subtitles::save(client, m, &opts.subtitles, &place.dir.join(&stem)).await;
    }
    if opts.want == Want::Subtitles {
        rep.info("asking yt-dlp for the subtitles");
        return ytdlp::subtitles(m.meta.page.as_deref().unwrap_or(url), &place.dir.join(&stem), &opts.subtitles, engine.cookie_file().as_deref()).await;
    }

    // The cover is small, and this way it is usually there before the streams are even chosen.
    let wants_cover = !m.is_photo() && (opts.embed || opts.sidecar);
    let cover_task = AbortOnDrop(wants_cover.then(|| {
        let (client, m) = (client.clone(), m.clone());
        tokio::spawn(async move { cover(&client, &m).await })
    }));

    let video = opts.want == Want::Video && !m.is_photo();
    let list = if video { opts.extras.subtitles.clone() } else { String::new() };
    let subtitle_task = AbortOnDrop((!list.is_empty() && !m.subtitles.is_empty()).then(|| {
        let (client, m) = (client.clone(), m.clone());
        tokio::spawn(async move { Some(crate::subtitles::load(&client, &m, &list).await) })
    }));
    let cut = opts.extras.cut.filter(|_| !m.is_photo());

    let pick = choose_once(engine, url, m, opts, rep).await?;
    let mut dubs: Vec<Stream> = m.dubs.iter().filter(|d| video && wanted(&opts.extras.dubs, d.language.as_deref().unwrap_or(""))).cloned().collect();
    // A refused language is no reason to lose the video.
    let fine = futures::future::join_all(dubs.iter_mut().map(|d| check(client, d))).await;
    let mut fine = fine.into_iter().map(|r| r.is_ok());
    dubs.retain(|_| fine.next().unwrap_or(false));
    let has_extras = !dubs.is_empty() || subtitle_task.0.is_some();
    let ext = match (&pick, opts.want) {
        (_, Want::Mp3) => "mp3",
        // WebM takes neither these subtitles nor AAC sound.
        (Pick::Merge(v, a), _) if has_extras && merge_ext(v, a) == "webm" => "mkv",
        (Pick::Single(s), Want::Video) if has_extras && !s.is_mp4_family() => "mkv",
        (Pick::Merge(v, a), _) => merge_ext(v, a),
        (Pick::Single(s), Want::Audio) if s.kind == StreamKind::Muxed => "m4a",
        (Pick::Single(s), Want::Audio) if s.ext == "webm" => "opus",
        (Pick::Single(s), _) => &s.ext,
    };
    if let Some(p) = existing(ext) {
        return Ok(p);
    }
    let claim = Claim::new(&place.dir, &stem, ext);
    let out = &claim.0;
    let (vtmp, atmp) = (suffixed(out, ".video"), suffixed(out, ".audio"));
    let mut guards = vec![RemoveOnDrop(vtmp.clone()), RemoveOnDrop(atmp.clone())];
    let label = |s: &Stream| match (s.kind, s.tier()) {
        (StreamKind::Audio, _) => format!("{short} - audio"),
        (_, 0) => format!("{short} - {}", s.ext),
        (_, t) => format!("{short} - {t}p {}", s.ext),
    };

    let ids: Vec<String> = dubs.iter().filter_map(|d| d.format_id.clone()).collect();
    let mut dub_files: Vec<(PathBuf, String)> = Vec::new();
    let mut main = vtmp.clone();
    let mut sound = None;
    match &pick {
        Pick::Single(s) if s.note.as_deref() == Some(ytdlp::FRAGMENTS) => {
            let p = rep.stream_progress(&label(s));
            main = ytdlp::download(url, &vtmp, opts.want != Want::Video, opts.max_height, &ids, engine.cookie_file().as_deref(), opts.download.limit.get(), p).await?;
            guards.push(RemoveOnDrop(main.clone()));
        }
        Pick::Merge(v, _) if v.note.as_deref() == Some(ytdlp::FRAGMENTS) => {
            let p = rep.stream_progress(&label(v));
            main = ytdlp::download(url, &vtmp, false, opts.max_height, &ids, engine.cookie_file().as_deref(), opts.download.limit.get(), p).await?;
            guards.push(RemoveOnDrop(main.clone()));
        }
        Pick::Single(s) => {
            download(client, s, &vtmp, &opts.download, rep.stream_progress(&label(s))).await?;
        }
        Pick::Merge(v, a) => {
            // Both streams download at the same time, each with its own pool of range workers.
            for d in &dubs {
                let l = d.language.clone().unwrap_or_default();
                let file = suffixed(out, &format!(".{l}.audio"));
                guards.push(RemoveOnDrop(file.clone()));
                dub_files.push((file, l));
            }
            let more = dubs.iter().zip(&dub_files).map(|(d, (file, _))| download(client, d, file, &opts.download, rep.stream_progress(&label(d))));
            tokio::try_join!(
                download(client, v, &vtmp, &opts.download, rep.stream_progress(&label(v))),
                download(client, a, &atmp, &opts.download, rep.stream_progress(&label(a))),
                futures::future::try_join_all(more),
            )?;
            sound = Some(atmp.as_path());
        }
    }
    rep.finishing();

    let picture = cover_task.finish().await;
    if opts.sidecar {
        save_details(m, out, picture.as_deref()).await;
    }
    if m.is_photo() {
        tokio::fs::rename(&main, out).await?;
        return Ok(out.clone());
    }

    let ctmp = suffixed(out, ".cover.jpg");
    guards.push(RemoveOnDrop(ctmp.clone()));
    let has_cover = match picture.filter(|_| opts.embed) {
        Some(p) => tokio::fs::write(&ctmp, p).await.is_ok(),
        None => false,
    };
    let mut subtitle_files: Vec<(PathBuf, String)> = Vec::new();
    for (l, text) in subtitle_task.finish().await.unwrap_or_default() {
        let Some(text) = text else {
            rep.info(&format!("without {} subtitles, they did not load", crate::language::name(&l)));
            continue;
        };
        let file = suffixed(out, &format!(".{l}.srt"));
        guards.push(RemoveOnDrop(file.clone()));
        tokio::fs::write(&file, text).await?;
        subtitle_files.push((file, l));
    }
    let language = match &pick {
        Pick::Merge(_, a) => a.language.clone(),
        Pick::Single(_) => None,
    };
    // ffmpeg goes by the extension, so it stays at the end.
    let done = out.with_extension(format!("part.{ext}"));
    guards.push(RemoveOnDrop(done.clone()));
    let job = mux::Job {
        main: &main,
        audio: sound,
        language: language.as_deref(),
        dubs: &dub_files,
        subtitles: &subtitle_files,
        cut,
        cover: has_cover.then_some(ctmp.as_path()),
        info: opts.embed.then_some(m),
        out: &done,
    };
    // A file that is already complete only goes through ffmpeg to be tagged, so it survives a failure there.
    let complete = matches!(&pick, Pick::Single(s) if s.ext == ext && s.note.as_deref() != Some(ytdlp::FRAGMENTS));
    if complete && !opts.embed && cut.is_none() && subtitle_files.is_empty() {
        tokio::fs::rename(&main, out).await?;
        return Ok(out.clone());
    }
    let mut made = mux::run(&job).await;
    if has_cover && matches!(made, Err(Error::Mux(_))) {
        made = mux::run(&mux::Job { cover: None, ..job }).await;
    }
    if !subtitle_files.is_empty() && matches!(made, Err(Error::Mux(_))) {
        rep.info("the subtitles did not fit into the file");
        made = mux::run(&mux::Job { cover: None, subtitles: &[], ..job }).await;
    }
    match made {
        Ok(()) => tokio::fs::rename(&done, out).await?,
        Err(e) if complete && cut.is_none() => {
            rep.info(&format!("saved without details: {e}"));
            tokio::fs::rename(&main, out).await?;
        }
        Err(e) => {
            // Nothing that was downloaded is thrown away.
            guards.drain(..2).for_each(std::mem::forget);
            return Err(match (e, sound) {
                (Error::NoFfmpeg, Some(a)) => Error::FfmpegMissing { video: main, audio: a.into() },
                (e, _) => e,
            });
        }
    }
    Ok(out.clone())
}

struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<Option<T>>>);

impl<T> AbortOnDrop<T> {
    async fn finish(mut self) -> Option<T> {
        match &mut self.0 {
            Some(t) => t.await.ok().flatten(),
            None => None,
        }
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            t.abort();
        }
    }
}

/// The best cover that exists, as a JPEG or PNG.
async fn cover(client: &Client, m: &MediaManifest) -> Option<Vec<u8>> {
    for url in &m.covers {
        let Ok(resp) = client.get(url).send().await else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(b) = resp.bytes().await else { continue };
        if b.starts_with(&[0xFF, 0xD8]) || b.starts_with(b"\x89PNG") {
            return Some(b.into());
        }
    }
    None
}

async fn save_details(m: &MediaManifest, out: &Path, picture: Option<&[u8]>) {
    if let Some(p) = picture {
        let _ = tokio::fs::write(out.with_extension("jpg"), p).await;
    }
    let mut v = serde_json::to_value(m).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        o.remove("streams"); // private, short-lived links
        o.remove("locked");
        o.remove("subtitles");
    }
    let _ = tokio::fs::write(out.with_extension("info.json"), serde_json::to_vec_pretty(&v).unwrap_or_default()).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    const M: u64 = 1 << 20;

    #[test]
    fn lists_get_a_folder_and_numbers() {
        let e = Entry { url: "u".into(), title: "t".into(), duration: None, thumb: None, media: None };
        let mut r = Resolved { title: "My: list".into(), uploader: None, list: true, entries: vec![e; 120] };
        let p = place(&r, 6, Path::new("d"));
        assert_eq!((p.dir, p.prefix.as_str()), (Path::new("d").join("My_ list"), "007 - "));
        r.list = false;
        assert_eq!(place(&r, 6, Path::new("d")).dir, Path::new("d"));
    }

    #[test]
    fn two_downloads_never_share_a_name() {
        let dir = std::env::temp_dir();
        let (a, b) = (Claim::new(&dir, "hyper-dl-claim", "x"), Claim::new(&dir, "hyper-dl-claim", "x"));
        assert_ne!(a.0, b.0);
    }

    /// A googlevideo stand-in. `/v?size=S&served=N` is an S-byte stream that refuses ranges starting at N or later.
    async fn serve() -> (Client, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                    let target = req.split_whitespace().nth(1).unwrap_or("");
                    let param = |k: &str| target.split(['?', '&']).find_map(|p| p.strip_prefix(k));
                    let number = |k: &str| param(k).unwrap().parse::<u64>().unwrap();
                    let (size, served) = (number("size="), number("served="));
                    let header = req.lines().find_map(|l| l.strip_prefix("range: bytes="));
                    let (a, b) = param("range=").or(header).unwrap().split_once('-').unwrap();
                    let (a, b) = (a.parse::<u64>().unwrap(), b.trim().parse::<u64>().unwrap().min(size - 1));

                    let (status, extra, len) = if a >= served {
                        ("403 Forbidden", String::new(), 0)
                    } else if header.is_some() {
                        ("206 Partial Content", format!("Content-Range: bytes {a}-{b}/{size}\r\n"), b - a + 1)
                    } else {
                        ("200 OK", String::new(), b - a + 1)
                    };
                    let head =
                        format!("HTTP/1.1 {status}\r\n{extra}Content-Length: {len}\r\nConnection: close\r\n\r\n");
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&vec![0u8; len as usize]).await;
                });
            }
        });
        let client = Client::builder().no_proxy().resolve("r1.googlevideo.com", addr).build().unwrap();
        (client, addr.port())
    }

    fn stream(port: u16, kind: StreamKind, bitrate: u64, size: u64, served: u64) -> Stream {
        let url = format!("http://r1.googlevideo.com:{port}/v?size={size}&served={served}");
        let mut s = Stream::new(url, kind, "mp4");
        s.bitrate = bitrate;
        s.filesize = Some(size);
        s
    }

    async fn play(c: &Client, streams: Vec<Stream>, audio_only: bool, cap: Option<u32>) -> Result<Vec<u64>> {
        let mut m = MediaManifest::new("youtube", "id", "t");
        m.streams = streams;
        Ok(match first_playable(c, m, audio_only, cap).await? {
            Pick::Single(s) => vec![s.bitrate],
            Pick::Merge(v, a) => vec![v.bitrate, a.bitrate],
        })
    }

    async fn reason(c: &Client, streams: Vec<Stream>) -> String {
        play(c, streams, false, None).await.unwrap_err().to_string()
    }

    #[tokio::test]
    async fn accepts_complete_streams() {
        let (c, p) = serve().await;
        let streams = vec![
            stream(p, StreamKind::Video, 9, 10 * M, 10 * M),
            stream(p, StreamKind::Audio, 1, 5 * M, 5 * M),
        ];
        assert_eq!(play(&c, streams, false, None).await.unwrap(), [9, 1]);
    }

    #[tokio::test]
    async fn rejects_stream_cut_off_after_the_old_check() {
        let (c, p) = serve().await;
        let streams = vec![
            stream(p, StreamKind::Video, 9, 10 * M, 3 * M),
            stream(p, StreamKind::Audio, 1, 5 * M, 3 * M),
        ];
        assert!(reason(&c, streams).await.ends_with(LIMITED));
    }

    #[tokio::test]
    async fn falls_back_to_a_complete_stream() {
        let (c, p) = serve().await;
        let streams = vec![
            stream(p, StreamKind::Video, 9, 10 * M, 3 * M),
            stream(p, StreamKind::Video, 5, 8 * M, 8 * M),
            stream(p, StreamKind::Audio, 1, 5 * M, 5 * M),
        ];
        assert_eq!(play(&c, streams, false, None).await.unwrap(), [5, 1]);
    }

    #[tokio::test]
    async fn falls_back_to_muxed_when_audio_is_limited() {
        let (c, p) = serve().await;
        let streams = vec![
            stream(p, StreamKind::Video, 9, 10 * M, 10 * M),
            stream(p, StreamKind::Audio, 1, 5 * M, 3 * M),
            stream(p, StreamKind::Muxed, 4, 6 * M, 6 * M),
        ];
        assert_eq!(play(&c, streams, false, None).await.unwrap(), [4]);
    }

    #[tokio::test]
    async fn unknown_size_is_probed() {
        let (c, p) = serve().await;
        let mut s = stream(p, StreamKind::Muxed, 4, 6 * M, 3 * M);
        s.filesize = None;
        assert!(reason(&c, vec![s]).await.ends_with(LIMITED));
    }

    #[tokio::test]
    async fn complete_audio_is_used_even_if_the_video_is_limited() {
        let (c, p) = serve().await;
        let streams = vec![
            stream(p, StreamKind::Video, 9, 10 * M, 3 * M),
            stream(p, StreamKind::Audio, 1, 2 * M, 2 * M),
        ];
        assert_eq!(play(&c, streams.clone(), true, None).await.unwrap(), [1]);
        assert_eq!(
            reason(&c, streams).await,
            "[youtube] only the audio is available in full (use --audio-only to get it)"
        );
    }

    #[tokio::test]
    async fn a_video_is_never_saved_without_its_sound() {
        let (c, p) = serve().await;
        let streams = vec![
            stream(p, StreamKind::Video, 9, 10 * M, 10 * M),
            stream(p, StreamKind::Audio, 1, 5 * M, 0),
        ];
        assert!(reason(&c, streams).await.ends_with("the sound was refused"));
    }

    #[tokio::test]
    async fn height_cap_and_matching_audio() {
        let (c, p) = serve().await;
        let video = |bitrate, height| {
            let mut s = stream(p, StreamKind::Video, bitrate, 10 * M, 10 * M);
            s.height = Some(height);
            s
        };
        let mut opus = stream(p, StreamKind::Audio, 3, 5 * M, 5 * M);
        opus.ext = "webm".into();
        let mut aac = stream(p, StreamKind::Audio, 2, 5 * M, 5 * M);
        aac.ext = "m4a".into();
        let streams = vec![video(9, 2160), video(7, 720), video(6, 720), video(3, 360), opus, aac];
        for (cap, want) in [(None, 9), (Some(1080), 7), (Some(480), 3)] {
            assert_eq!(play(&c, streams.clone(), false, cap).await.unwrap(), [want, 2]);
        }
    }

    #[tokio::test]
    async fn refused_streams_are_not_called_limited() {
        let (c, p) = serve().await;
        let why = reason(&c, vec![stream(p, StreamKind::Muxed, 4, 6 * M, 0)]).await;
        assert!(why.ends_with("every stream was refused"), "{why}");
    }

    struct Quiet;
    impl Reporter for Quiet {
        fn stream_progress(&self, _: &str) -> Arc<dyn Progress> {
            Arc::new(crate::NoProgress)
        }
    }

    /// Needs the internet and yt-dlp: cargo test -p hyper-dl --lib backup_finds -- --ignored
    #[tokio::test]
    #[ignore]
    async fn backup_finds_the_resolution_we_have_no_link_for() {
        let url = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
        let engine = Engine::new(false).unwrap();
        let mut m = MediaManifest::new("youtube", "aqz-KE-bpKQ", "t");
        m.locked = vec![2160];
        let opts = FetchOptions {
            output_dir: PathBuf::new(),
            want: Want::Video,
            max_height: None,
            embed: true,
            sidecar: false,
            jobs: 1,
            subtitles: "en".into(),
            extras: Extras::default(),
            download: DownloadOptions::default(),
        };
        let p = choose(&engine, url, &m, &opts, &Quiet).await.unwrap();
        assert_eq!(p.tier(), 2160);
    }
}
