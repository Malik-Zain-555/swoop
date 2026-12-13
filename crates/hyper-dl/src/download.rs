//! Segmented HTTP Range downloader.
//!
//! The target is pre-allocated with `set_len`, split into pieces, and `connections` workers pull
//! piece indexes from an atomic counter. Each worker writes at the piece's exact file offset
//! (`pwrite` on Unix, `seek_write` on Windows) through a shared `Arc<File>`, so there is no lock
//! and no seeking shared cursor. Failed pieces resume from the last byte written.

use crate::{manifest::Stream, util::{host_matches, part_path}, Error, Result};
use reqwest::{
    header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE},
    Client, RequestBuilder, Response, StatusCode,
};
use std::{
    fs::File,
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{io::AsyncWriteExt, sync::Notify, task::JoinSet};

pub trait Progress: Send + Sync {
    fn set_total(&self, total: Option<u64>);
    fn advance(&self, bytes: u64);
}

pub struct NoProgress;
impl Progress for NoProgress {
    fn set_total(&self, _: Option<u64>) {}
    fn advance(&self, _: u64) {}
}

/// Lets a running download be paused, and tells whether it can be.
#[derive(Debug, Default)]
pub struct Control {
    paused: AtomicBool,
    wake: Notify,
    /// Streams being downloaded by us.
    running: AtomicUsize,
}

impl Control {
    pub fn set_paused(&self, on: bool) {
        self.paused.store(on, Ordering::SeqCst);
        self.wake.notify_waiters();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// False while something else does the downloading.
    pub fn can_pause(&self) -> bool {
        self.running.load(Ordering::Relaxed) > 0
    }

    fn enter(self: &Arc<Self>) -> Running {
        self.running.fetch_add(1, Ordering::Relaxed);
        Running(self.clone())
    }

    async fn pass(&self) {
        loop {
            let wake = self.wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable(); // before looking, so that no change is missed
            if !self.is_paused() {
                return;
            }
            wake.await;
        }
    }
}

struct Running(Arc<Control>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A speed limit shared by all downloads that hold it. 0 is no limit.
#[derive(Debug, Default)]
pub struct Limiter {
    per_second: AtomicU64,
    free_at: Mutex<Option<Instant>>,
}

impl Limiter {
    pub fn set(&self, bytes_per_second: u64) {
        self.per_second.store(bytes_per_second, Ordering::Relaxed);
        *self.free_at.lock().unwrap() = None;
    }

    pub fn get(&self) -> u64 {
        self.per_second.load(Ordering::Relaxed)
    }

    /// Account for received bytes and wait until they fit the limit.
    async fn take(&self, bytes: u64) {
        let rate = self.get();
        if rate == 0 {
            return;
        }
        let until = {
            let mut free = self.free_at.lock().unwrap();
            let now = Instant::now();
            let from = free.filter(|t| *t > now).unwrap_or(now);
            *free.insert(from + Duration::from_secs_f64(bytes as f64 / rate as f64))
        };
        tokio::time::sleep_until(until.into()).await;
    }
}

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Concurrent range workers per stream.
    pub connections: usize,
    /// Upper bound for one range request (googlevideo throttles/403s large ranges on IOS streams).
    pub max_piece: u64,
    pub min_piece: u64,
    pub retries: u32,
    pub control: Arc<Control>,
    pub limit: Arc<Limiter>,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self { connections: 16, max_piece: 1 << 20, min_piece: 64 << 10, retries: 5, control: Arc::default(), limit: Arc::default() }
    }
}

const FLUSH_AT: usize = 1 << 20;

/// googlevideo takes ranges as a `&range=a-b` query and answers them with a bare `200`.
fn is_googlevideo(url: &str) -> bool {
    host_matches(url, &["googlevideo.com"])
}

pub(crate) fn request(client: &Client, stream: &Stream, range: Option<(u64, Option<u64>)>) -> RequestBuilder {
    let mut url = stream.url.clone();
    if let Some((s, Some(e))) = range {
        if is_googlevideo(&url) {
            let sep = if url.contains('?') { '&' } else { '?' };
            url = format!("{url}{sep}range={s}-{e}");
        }
    }
    let mut rb = client.get(&url).header(ACCEPT_ENCODING, "identity");
    for (k, v) in &stream.headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    if let Some((s, e)) = range {
        if !is_googlevideo(&stream.url) {
            let v = match e {
                Some(e) => format!("bytes={s}-{e}"),
                None => format!("bytes={s}-"),
            };
            rb = rb.header(RANGE, v);
        }
    }
    rb
}

pub(crate) struct Probe {
    pub(crate) total: Option<u64>,
    ranged: bool,
}

pub(crate) async fn probe(client: &Client, stream: &Stream) -> Result<Probe> {
    // Always a header, even for googlevideo: its reply to `&range=0-0` does not reveal the total.
    let resp = request(client, stream, None).header(RANGE, "bytes=0-0").send().await?;
    match resp.status() {
        StatusCode::PARTIAL_CONTENT => {
            let total = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next())
                .and_then(|t| t.parse::<u64>().ok())
                .or(stream.filesize);
            Ok(Probe { total, ranged: total.is_some() })
        }
        StatusCode::OK => Ok(Probe { total: resp.content_length().or(stream.filesize), ranged: false }),
        s => Err(Error::Status { status: s.as_u16(), url: stream.url.clone() }),
    }
}

/// Download `stream` to `dest` (written as `dest.part`, renamed on success). Returns bytes written.
pub async fn download(
    client: &Client,
    stream: &Stream,
    dest: &Path,
    opts: &DownloadOptions,
    progress: Arc<dyn Progress>,
) -> Result<u64> {
    let probe = match stream.filesize {
        Some(n) if stream.size_checked => Probe { total: Some(n), ranged: true },
        _ => probe(client, stream).await?,
    };
    progress.set_total(probe.total.or(stream.filesize));
    let part = part_path(dest);
    let _cleanup = RemoveOnDrop(part.clone()); // also when the download is cancelled

    let _running = opts.control.enter();
    let result = match (probe.ranged, probe.total) {
        (true, Some(total)) if total >= opts.min_piece * 2 => {
            segmented(client, stream, &part, total, opts, progress.clone()).await
        }
        _ => single(client, stream, &part, opts, progress.clone()).await,
    };

    let n = result?;
    tokio::fs::rename(&part, dest).await?;
    Ok(n)
}

/// Deletes a temporary file when it goes out of scope. Harmless if the file was moved away.
pub(crate) struct RemoveOnDrop(pub std::path::PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether the stream is served to its end, and how long it is. YouTube cuts some off partway, at a
/// point that varies, so only the last byte tells.
pub(crate) async fn playable(client: &Client, s: &Stream) -> Option<u64> {
    let size = match s.filesize {
        Some(n) => n,
        None => probe(client, s).await.ok()?.total?,
    };
    (size > 0 && serves_byte(client, s, size - 1).await).then_some(size)
}

pub(crate) async fn serves_byte(client: &Client, s: &Stream, offset: u64) -> bool {
    matches!(
        request(client, s, Some((offset, Some(offset)))).send().await.map(|r| r.status()),
        Ok(StatusCode::OK | StatusCode::PARTIAL_CONTENT)
    )
}

async fn single(client: &Client, stream: &Stream, part: &Path, opts: &DownloadOptions, progress: Arc<dyn Progress>) -> Result<u64> {
    let mut resp = request(client, stream, None).send().await?;
    if !resp.status().is_success() {
        return Err(Error::Status { status: resp.status().as_u16(), url: stream.url.clone() });
    }
    let file = tokio::fs::File::create(part).await?;
    let mut w = tokio::io::BufWriter::with_capacity(1 << 20, file);
    let mut n = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        opts.control.pass().await;
        opts.limit.take(chunk.len() as u64).await;
        w.write_all(&chunk).await?;
        n += chunk.len() as u64;
        progress.advance(chunk.len() as u64);
    }
    w.flush().await?;
    Ok(n)
}

async fn segmented(
    client: &Client,
    stream: &Stream,
    part: &Path,
    total: u64,
    opts: &DownloadOptions,
    progress: Arc<dyn Progress>,
) -> Result<u64> {
    let file = {
        let f = File::create(part)?;
        f.set_len(total)?; // pre-allocate so workers can write anywhere
        Arc::new(f)
    };

    let conns = opts.connections.max(1) as u64;
    let piece = total.div_ceil(conns).clamp(opts.min_piece, opts.max_piece);
    let pieces = total.div_ceil(piece);
    let next = Arc::new(AtomicU64::new(0));

    let mut set: JoinSet<Result<()>> = JoinSet::new();
    for _ in 0..conns.min(pieces) {
        let (client, stream, file, next, progress) =
            (client.clone(), stream.clone(), file.clone(), next.clone(), progress.clone());
        let opts = opts.clone();
        set.spawn(async move {
            loop {
                opts.control.pass().await;
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= pieces {
                    return Ok(());
                }
                let start = idx * piece;
                let end = ((idx + 1) * piece).min(total) - 1;
                fetch_piece(&client, &stream, &file, start, end, &opts, &*progress).await?;
            }
        });
    }

    while let Some(res) = set.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                set.abort_all();
                return Err(e);
            }
            Err(e) => {
                set.abort_all();
                return Err(e.into());
            }
        }
    }
    Ok(total)
}

async fn fetch_piece(
    client: &Client,
    stream: &Stream,
    file: &Arc<File>,
    start: u64,
    end: u64,
    opts: &DownloadOptions,
    progress: &dyn Progress,
) -> Result<()> {
    let mut pos = start;
    let mut attempt = 0u32;
    while pos <= end {
        match try_range(client, stream, file, &mut pos, end, &opts.limit, progress).await {
            Ok(()) => break,
            Err(e) if attempt < opts.retries && retryable(&e) => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(250u64 << attempt.min(5))).await;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn retryable(e: &Error) -> bool {
    match e {
        Error::Http(e) => !e.is_builder(),
        Error::Status { status, .. } => *status == 429 || *status >= 500,
        Error::Truncated | Error::WrongRange { .. } => true,
        _ => false,
    }
}

/// Whether a successful reply carries the bytes that were asked for, rather than the whole file
/// or some other part of it.
fn serves_range(resp: &Response, stream: &Stream, start: u64, end: u64) -> bool {
    let wanted = end - start + 1;
    if is_googlevideo(&stream.url) {
        // No Content-Range here, so the length is the only thing to go by.
        return resp.content_length().is_some_and(|n| n <= wanted);
    }
    // A range covering the whole file may be answered with a plain 200.
    if resp.status() == StatusCode::OK && start == 0 && resp.content_length() == Some(wanted) {
        return true;
    }
    resp.status() == StatusCode::PARTIAL_CONTENT
        && resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .map_or(true, |v| v.starts_with(&format!("bytes {start}-")))
}

async fn try_range(
    client: &Client,
    stream: &Stream,
    file: &Arc<File>,
    pos: &mut u64,
    end: u64,
    limit: &Limiter,
    progress: &dyn Progress,
) -> Result<()> {
    let mut resp = request(client, stream, Some((*pos, Some(end)))).send().await?;
    if !resp.status().is_success() {
        return Err(Error::Status { status: resp.status().as_u16(), url: stream.url.clone() });
    }
    if !serves_range(&resp, stream, *pos, end) {
        return Err(Error::WrongRange { start: *pos, end, url: stream.url.clone() });
    }
    let mut buf: Vec<u8> = Vec::with_capacity(FLUSH_AT + (64 << 10));
    while let Some(chunk) = resp.chunk().await? {
        limit.take(chunk.len() as u64).await;
        buf.extend_from_slice(&chunk);
        if buf.len() >= FLUSH_AT {
            flush(file, &mut buf, pos, end, progress).await?;
        }
    }
    if !buf.is_empty() {
        flush(file, &mut buf, pos, end, progress).await?;
    }
    if *pos <= end {
        return Err(Error::Truncated);
    }
    Ok(())
}

async fn flush(file: &Arc<File>, buf: &mut Vec<u8>, pos: &mut u64, end: u64, progress: &dyn Progress) -> Result<()> {
    let mut data = std::mem::take(buf);
    let room = (end + 1 - *pos) as usize;
    data.truncate(room); // never write past this piece even if the server over-sends
    let len = data.len() as u64;
    let off = *pos;
    let f = file.clone();
    tokio::task::spawn_blocking(move || write_all_at(&f, &data, off)).await??;
    *pos += len;
    progress.advance(len);
    Ok(())
}

#[cfg(unix)]
fn write_all_at(f: &File, buf: &[u8], off: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, off)
}

#[cfg(windows)]
fn write_all_at(f: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}
