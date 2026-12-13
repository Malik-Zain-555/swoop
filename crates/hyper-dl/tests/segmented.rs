//! Spins up a tiny HTTP/1.1 range server and checks the segmented downloader byte-for-byte.

use hyper_dl::{download::download, DownloadOptions, Error, NoProgress, Progress, Result, Stream, StreamKind};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const TOTAL: u64 = 20_000_017;

fn byte_at(i: u64) -> u8 {
    (i.wrapping_mul(31) % 251) as u8
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Honours `Range` headers.
    Ranges,
    /// Always sends the whole file.
    NoRanges,
    /// Like googlevideo: a `range=a-b` query gets a bare `200` slice, a `Range` header gets a `206`.
    GoogleVideo,
    // The rest answer the size probe properly and misbehave on pieces.
    /// Sends the whole file for every piece.
    FullBody,
    /// Sends the whole file for the first piece that does not start at 0, then behaves.
    FullBodyOnce,
    /// Sends the right number of bytes, but always from the start of the file.
    WrongOffset,
    /// `FullBody` without a `Content-Length`.
    FullBodyNoLength,
    /// Refuses every piece, like an expired link.
    Forbidden,
}

struct Server {
    addr: SocketAddr,
    /// Every range requested, except the `0-0` size probe.
    pieces: Arc<Mutex<Vec<(u64, u64)>>>,
}

fn parse_range(s: &str) -> Option<(u64, u64)> {
    let (a, b) = s.split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().unwrap_or(TOTAL - 1)))
}

async fn serve(mode: Mode) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let pieces = Arc::new(Mutex::new(Vec::new()));
    let log = pieces.clone();
    let misbehaved = Arc::new(AtomicBool::new(false));
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (log, misbehaved) = (log.clone(), misbehaved.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                let header = req.lines().find_map(|l| l.strip_prefix("range: bytes=")).and_then(parse_range);
                let query = req
                    .split_whitespace()
                    .nth(1)
                    .and_then(|target| target.split(['?', '&']).find_map(|p| p.strip_prefix("range=")))
                    .and_then(parse_range);
                if let Some(r) = header.or(query).filter(|r| *r != (0, 0)) {
                    log.lock().unwrap().push(r);
                }

                let partial = |a: u64, b: u64| {
                    let b = b.min(TOTAL - 1);
                    ("206 Partial Content", a, b, format!("Content-Range: bytes {a}-{b}/{TOTAL}\r\n"))
                };
                if mode == Mode::Forbidden && header != Some((0, 0)) {
                    let _ = sock
                        .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let (status, start, end, extra) = match (mode, header, query) {
                    (_, Some((0, 0)), _) if mode != Mode::NoRanges => partial(0, 0),
                    (Mode::WrongOffset, Some((a, b)), _) => partial(0, b - a),
                    (Mode::FullBodyOnce, Some((a, b)), _)
                        if a == 0 || misbehaved.swap(true, Ordering::Relaxed) =>
                    {
                        partial(a, b)
                    }
                    (Mode::GoogleVideo, _, Some((a, b))) => ("200 OK", a, b.min(TOTAL - 1), String::new()),
                    (Mode::Ranges | Mode::GoogleVideo, Some((a, b)), _) => partial(a, b),
                    _ => ("200 OK", 0, TOTAL - 1, String::new()),
                };
                let length = if mode == Mode::FullBodyNoLength && status == "200 OK" {
                    String::new()
                } else {
                    format!("Content-Length: {}\r\n", end - start + 1)
                };
                let head = format!("HTTP/1.1 {status}\r\n{extra}{length}Connection: close\r\n\r\n");
                let _ = sock.write_all(head.as_bytes()).await;
                let mut i = start;
                while i <= end {
                    let chunk_end = (i + 65_535).min(end);
                    let chunk: Vec<u8> = (i..=chunk_end).map(byte_at).collect();
                    if sock.write_all(&chunk).await.is_err() {
                        return;
                    }
                    i = chunk_end + 1;
                }
            });
        }
    });
    Server { addr, pieces }
}

#[derive(Default)]
struct Recorder {
    total: Mutex<Option<u64>>,
    advanced: AtomicU64,
}

impl Progress for Recorder {
    fn set_total(&self, total: Option<u64>) {
        *self.total.lock().unwrap() = total;
    }
    fn advance(&self, bytes: u64) {
        self.advanced.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// `out.bin` in a fresh directory of its own.
fn temp_dest(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hyperdl-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("out.bin")
}

fn assert_exact(dest: &Path) {
    let data = std::fs::read(dest).unwrap();
    assert_eq!(data.len() as u64, TOTAL);
    assert!(data.iter().enumerate().all(|(i, b)| *b == byte_at(i as u64)), "content mismatch");
    assert!(!dest.with_file_name("out.bin.part").exists());
}

async fn run(name: &str, mode: Mode) {
    let server = serve(mode).await;
    let dest = temp_dest(name);
    let client = reqwest::Client::new();
    let stream = Stream::new(format!("http://{}/file.bin", server.addr), StreamKind::Muxed, "bin");
    let opts = DownloadOptions { connections: 16, max_piece: 1 << 20, ..Default::default() };
    let n = download(&client, &stream, &dest, &opts, Arc::new(NoProgress)).await.unwrap();

    assert_eq!(n, TOTAL);
    assert_exact(&dest);
    std::fs::remove_dir_all(dest.parent().unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn segmented_16_workers_is_byte_exact() {
    run("ranges", Mode::Ranges).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn falls_back_to_single_stream_without_range_support() {
    run("no-ranges", Mode::NoRanges).await;
}

/// A client and stream that look like googlevideo but reach the local server.
fn googlevideo(server: &Server) -> (reqwest::Client, Stream) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .resolve("r1.googlevideo.com", server.addr)
        .build()
        .unwrap();
    // The port has to be in the URL: reqwest ignores the one given to `resolve`.
    let url = format!("http://r1.googlevideo.com:{}/videoplayback?itag=140", server.addr.port());
    (client, Stream::new(url, StreamKind::Audio, "bin"))
}

async fn googlevideo_case(name: &str, filesize: Option<u64>) {
    let server = serve(Mode::GoogleVideo).await;
    let (client, mut stream) = googlevideo(&server);
    stream.filesize = filesize;
    let opts = DownloadOptions { connections: 16, ..Default::default() };
    let (dest, rec) = (temp_dest(name), Arc::new(Recorder::default()));

    let n = download(&client, &stream, &dest, &opts, rec.clone()).await.unwrap();

    assert_eq!(n, TOTAL);
    assert_exact(&dest);
    assert_eq!(*rec.total.lock().unwrap(), Some(TOTAL));
    assert_eq!(rec.advanced.load(Ordering::Relaxed), TOTAL);
    let pieces = server.pieces.lock().unwrap();
    assert_eq!(pieces.len() as u64, TOTAL.div_ceil(1 << 20));
    assert!(pieces.iter().all(|(a, b)| b - a < 1 << 20));
    std::fs::remove_dir_all(dest.parent().unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn googlevideo_is_segmented() {
    googlevideo_case("gv", Some(TOTAL)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn googlevideo_without_known_size_is_segmented() {
    googlevideo_case("gv-unknown", None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_total_wins_over_extractor_filesize() {
    googlevideo_case("gv-stale", Some(TOTAL - 5_000_000)).await;
}

async fn try_mode(
    name: &str,
    mode: Mode,
    connections: usize,
    retries: u32,
) -> (Result<u64>, PathBuf, Arc<Recorder>, Server) {
    let server = serve(mode).await;
    let client = reqwest::Client::new();
    let stream = Stream::new(format!("http://{}/file.bin", server.addr), StreamKind::Muxed, "bin");
    let opts = DownloadOptions { connections, retries, ..Default::default() };
    let (dest, rec) = (temp_dest(name), Arc::new(Recorder::default()));
    let r = download(&client, &stream, &dest, &opts, rec.clone()).await;
    (r, dest, rec, server)
}

fn assert_nothing_left(dest: &Path) {
    assert!(!dest.exists());
    assert!(!dest.with_file_name("out.bin.part").exists());
    std::fs::remove_dir_all(dest.parent().unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_body_reply_is_an_error_not_a_corrupt_file() {
    let (r, dest, _, _) = try_mode("full-body", Mode::FullBody, 4, 0).await;
    assert!(matches!(r, Err(Error::WrongRange { .. })), "{r:?}");
    assert_nothing_left(&dest);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_offset_reply_is_an_error() {
    let (r, dest, _, _) = try_mode("wrong-offset", Mode::WrongOffset, 1, 0).await;
    // Piece 0 really does start at 0, so the second piece is the first bad one.
    assert!(matches!(r, Err(Error::WrongRange { start: 1_048_576, .. })), "{r:?}");
    assert_nothing_left(&dest);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_bad_reply_is_retried() {
    let (r, dest, rec, _) = try_mode("full-body-once", Mode::FullBodyOnce, 4, 1).await;
    assert_eq!(r.unwrap(), TOTAL);
    assert_exact(&dest);
    assert_eq!(rec.advanced.load(Ordering::Relaxed), TOTAL);
    std::fs::remove_dir_all(dest.parent().unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_link_fails_without_retrying() {
    let (r, dest, _, server) = try_mode("forbidden", Mode::Forbidden, 1, 5).await;
    assert!(matches!(r, Err(Error::Status { status: 403, .. })), "{r:?}");
    assert_eq!(server.pieces.lock().unwrap().len(), 1);
    assert_nothing_left(&dest);
}

async fn googlevideo_rejects(name: &str, mode: Mode) {
    let server = serve(mode).await;
    let (client, stream) = googlevideo(&server);
    let opts = DownloadOptions { connections: 4, retries: 0, ..Default::default() };
    let dest = temp_dest(name);
    let r = download(&client, &stream, &dest, &opts, Arc::new(NoProgress)).await;
    assert!(matches!(r, Err(Error::WrongRange { .. })), "{r:?}");
    assert_nothing_left(&dest);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn googlevideo_full_body_reply_is_an_error() {
    googlevideo_rejects("gv-full", Mode::FullBody).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn googlevideo_full_body_without_length_is_an_error() {
    googlevideo_rejects("gv-full-no-length", Mode::FullBodyNoLength).await;
}

/// HTTP lets a server answer a range covering the whole file with a plain `200`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_body_is_fine_when_the_piece_is_the_whole_file() {
    let server = serve(Mode::FullBody).await;
    let client = reqwest::Client::new();
    let stream = Stream::new(format!("http://{}/file.bin", server.addr), StreamKind::Muxed, "bin");
    let opts = DownloadOptions { connections: 1, max_piece: TOTAL, retries: 0, ..Default::default() };
    let dest = temp_dest("one-piece");
    let n = download(&client, &stream, &dest, &opts, Arc::new(NoProgress)).await.unwrap();
    assert_eq!(n, TOTAL);
    assert_exact(&dest);
    assert_eq!(*server.pieces.lock().unwrap(), [(0, TOTAL - 1)]);
    std::fs::remove_dir_all(dest.parent().unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_download_leaves_nothing() {
    /// Says when the first bytes have been written.
    struct Started(tokio::sync::Notify);
    impl Progress for Started {
        fn set_total(&self, _: Option<u64>) {}
        fn advance(&self, _: u64) {
            self.0.notify_one();
        }
    }
    let server = serve(Mode::Ranges).await;
    let dest = temp_dest("cancelled");
    let stream = Stream::new(format!("http://{}/file.bin", server.addr), StreamKind::Muxed, "bin");
    let started = Arc::new(Started(tokio::sync::Notify::new()));
    let (to, seen) = (dest.clone(), started.clone());
    let task = tokio::spawn(async move {
        let opts = DownloadOptions { connections: 1, ..Default::default() };
        download(&reqwest::Client::new(), &stream, &to, &opts, seen).await
    });
    started.0.notified().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_nothing_left(&dest);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_stops_and_resuming_finishes() {
    let server = serve(Mode::Ranges).await;
    let dest = temp_dest("paused");
    let stream = Stream::new(format!("http://{}/file.bin", server.addr), StreamKind::Muxed, "bin");
    let opts = DownloadOptions { connections: 2, ..Default::default() };
    let (control, rec) = (opts.control.clone(), Arc::new(Recorder::default()));
    control.set_paused(true);
    let (to, seen) = (dest.clone(), rec.clone());
    let task = tokio::spawn(async move { download(&reqwest::Client::new(), &stream, &to, &opts, seen).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(rec.advanced.load(Ordering::Relaxed), 0);
    assert!(control.can_pause());
    control.set_paused(false);
    assert_eq!(task.await.unwrap().unwrap(), TOTAL);
    assert!(!control.can_pause());
    assert_exact(&dest);
    std::fs::remove_dir_all(dest.parent().unwrap()).unwrap();
}

/// The sound is done long before the picture, and that must not take the pause button away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_stream_leaves_the_other_one_pausable() {
    let server = serve(Mode::Ranges).await;
    let (a, b) = (temp_dest("pair-a"), temp_dest("pair-b"));
    let stream = Stream::new(format!("http://{}/file.bin", server.addr), StreamKind::Muxed, "bin");
    let opts = DownloadOptions::default();
    let mut slow = opts.clone();
    slow.limit = Default::default();
    slow.limit.set(TOTAL / 2);
    let (s, d) = (stream.clone(), b.clone());
    let other = tokio::spawn(async move { download(&reqwest::Client::new(), &s, &d, &slow, Arc::new(NoProgress)).await });
    download(&reqwest::Client::new(), &stream, &a, &opts, Arc::new(NoProgress)).await.unwrap();
    assert!(opts.control.can_pause());
    other.abort();
    let _ = other.await;
    assert!(!opts.control.can_pause());
    for d in [a, b] {
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_speed_limit_is_kept() {
    let server = serve(Mode::Ranges).await;
    let dest = temp_dest("limited");
    let stream = Stream::new(format!("http://{}/file.bin", server.addr), StreamKind::Muxed, "bin");
    let opts = DownloadOptions::default();
    opts.limit.set(TOTAL); // one second's worth
    let t = std::time::Instant::now();
    download(&reqwest::Client::new(), &stream, &dest, &opts, Arc::new(NoProgress)).await.unwrap();
    assert!((0.85..2.5).contains(&t.elapsed().as_secs_f64()), "{:?}", t.elapsed());
    assert_exact(&dest);
    std::fs::remove_dir_all(dest.parent().unwrap()).unwrap();
}
