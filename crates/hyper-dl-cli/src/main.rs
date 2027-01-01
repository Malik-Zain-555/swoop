use anyhow::{bail, Context, Result};
use clap::Parser;
use futures::{stream, StreamExt};
use hyper_dl::{
    cookies::{self, find_file},
    extractors::youtube::list_id,
    fetch,
    util::{default_download_dir, host_matches, parse_clock},
    DownloadOptions, Engine, Extras, FetchOptions, Progress, Reporter, Want,
};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use std::{path::PathBuf, process::ExitCode, sync::Arc};

#[derive(Parser)]
#[command(name = "hyper-dl", version, about = "Fast native video downloader: YouTube, Instagram, X, TikTok, Reddit and many more")]
struct Cli {
    /// Links to download. With none, hyper-dl asks you to paste them.
    urls: Vec<String>,

    /// Files downloaded at the same time, from several links or from one playlist.
    #[arg(short = 'j', long, default_value_t = 8)]
    jobs: usize,

    /// HTTP range workers per stream.
    #[arg(short = 'c', long, default_value_t = 16)]
    connections: usize,

    /// Download only the audio track.
    #[arg(long)]
    audio_only: bool,

    /// Download only the sound, converted to MP3.
    #[arg(long, conflicts_with = "audio_only")]
    mp3: bool,

    /// Download only the cover picture.
    #[arg(long, conflicts_with_all = ["audio_only", "mp3"])]
    cover: bool,

    /// Download only the subtitles in these languages, like "en" or "en,ur".
    #[arg(long, value_name = "LANGUAGES", conflicts_with_all = ["audio_only", "mp3", "cover"])]
    subtitles: Option<String>,

    /// Put subtitles in these languages into the video, like "en,ur" or "all".
    #[arg(long, value_name = "LANGUAGES")]
    with_subtitles: Option<String>,

    /// Put the sound in these other languages into the video as well, like "hi,ur" or "all".
    #[arg(long, value_name = "LANGUAGES")]
    dubs: Option<String>,

    /// Keep only a part, like "1:20-2:05", "-0:30" or "5:00-".
    #[arg(long, value_name = "FROM-TO", value_parser = cut, allow_hyphen_values = true)]
    cut: Option<(f64, Option<f64>)>,

    /// Highest speed for all downloads together, in megabytes per second.
    #[arg(long, value_name = "MB")]
    limit: Option<f64>,

    /// For a video opened from a playlist, download the whole playlist.
    #[arg(long)]
    playlist: bool,

    /// Also save the cover and all details (description, date, likes, ...) as separate files.
    #[arg(long)]
    details: bool,

    /// Do not write title, artist and cover into the file.
    #[arg(long)]
    no_tags: bool,

    /// Netscape cookies.txt file. For Instagram links, a cookies.txt in the current folder or next to
    /// hyper-dl is used automatically.
    #[arg(long, value_name = "FILE")]
    cookies: Option<PathBuf>,

    /// Import cookies from a local browser profile: `firefox` or `firefox:<profile>`.
    #[arg(long, value_name = "BROWSER[:PROFILE]")]
    cookies_from_browser: Option<String>,

    /// Also read URLs from the system clipboard.
    #[arg(long)]
    clipboard: bool,

    /// Output directory (default: the OS Downloads folder).
    #[arg(short, long, value_name = "DIR")]
    output_dir: Option<PathBuf>,

    /// Cap the video resolution (e.g. 1080).
    #[arg(long, value_name = "PIXELS")]
    max_height: Option<u32>,

    /// Force HTTP/1.1 so every range worker gets its own TCP connection.
    #[arg(long)]
    http1: bool,

    /// Print the extracted manifest as JSON and exit (useful when an extractor breaks).
    #[arg(long)]
    dump_json: bool,
}

fn cut(s: &str) -> Result<(f64, Option<f64>), String> {
    let (from, to) = s.split_once('-').ok_or("write it like 1:20-2:05")?;
    let read = |t: &str| if t.trim().is_empty() { Ok(None) } else { parse_clock(t).map(Some).ok_or(format!("{t:?} is not a time")) };
    let (from, to) = (read(from)?.unwrap_or(0.0), read(to)?);
    if to.is_some_and(|t| t <= from) { Err("the end has to be after the start".into()) } else { Ok((from, to)) }
}

struct Bar(ProgressBar);

impl Progress for Bar {
    fn set_total(&self, total: Option<u64>) {
        if let Some(t) = total {
            self.0.set_length(t);
        }
    }
    fn advance(&self, bytes: u64) {
        self.0.inc(bytes);
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        match self.0.length() {
            Some(len) if self.0.position() >= len => self.0.finish(),
            _ => self.0.abandon(), // failed or incomplete: leave the bar where it stopped
        }
    }
}

struct Ui {
    mp: MultiProgress,
    style: ProgressStyle,
}

impl Ui {
    fn new() -> Self {
        let style = ProgressStyle::with_template(
            "{msg:<44.44} [{bar:24.cyan/blue}] {bytes:>10}/{total_bytes:<10} {bytes_per_sec:>12} eta {eta:>4}",
        )
        .expect("valid template")
        .progress_chars("=> ");
        Ui { mp: MultiProgress::new(), style }
    }
}

impl Reporter for Ui {
    fn stream_progress(&self, label: &str) -> Arc<dyn Progress> {
        let pb = self.mp.add(ProgressBar::new(0));
        pb.set_style(self.style.clone());
        pb.set_message(label.to_string());
        Arc::new(Bar(pb))
    }

    fn info(&self, msg: &str) {
        let _ = self.mp.println(msg);
    }
}

#[cfg(feature = "clipboard")]
fn clipboard_urls() -> Result<Vec<String>> {
    let text = arboard::Clipboard::new()?.get_text()?;
    Ok(text
        .split_whitespace()
        .filter(|t| t.starts_with("http://") || t.starts_with("https://"))
        .map(str::to_owned)
        .collect())
}

#[cfg(not(feature = "clipboard"))]
fn clipboard_urls() -> Result<Vec<String>> {
    bail!("built without the `clipboard` feature")
}

/// Links in pasted text: surrounding quotes are dropped and a missing `https://` is added.
fn links(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| w.trim_matches(|c| "\"'<>".contains(c)))
        .filter(|w| !w.is_empty())
        .map(|w| if w.contains("://") { w.to_string() } else { format!("https://{w}") })
        .collect()
}

struct App {
    engine: Engine,
    opts: FetchOptions,
    jobs: usize,
    /// Cookies were given on the command line or already found.
    has_cookies: bool,
}

impl App {
    /// Pick up a cookies.txt the first time an Instagram link needs it.
    fn find_instagram_cookies(&mut self, urls: &[String]) -> Result<()> {
        if self.has_cookies || !urls.iter().any(|u| host_matches(u, &["instagram.com", "instagr.am"])) {
            return Ok(());
        }
        if let Some(p) = find_file() {
            let n = self.engine.use_cookies(p.clone())?;
            eprintln!("loaded {n} cookies from {}", p.display());
            self.has_cookies = true;
        }
        Ok(())
    }

    /// Download every link and report each result. True when all of them worked.
    async fn download(&mut self, mut urls: Vec<String>) -> Result<bool> {
        let mut seen = std::collections::HashSet::new();
        urls.retain(|u| seen.insert(u.clone()));
        self.find_instagram_cookies(&urls)?;

        let ui = Arc::new(Ui::new());
        let results: Vec<_> = stream::iter(urls)
            .map(|u| {
                let (engine, opts, ui) = (self.engine.clone(), self.opts.clone(), ui.clone());
                async move {
                    let r = fetch(&engine, &u, &opts, &*ui).await;
                    (u, r)
                }
            })
            .buffer_unordered(self.jobs)
            .collect()
            .await;

        let mut ok = true;
        for (u, r) in results.into_iter().flat_map(|(u, rs)| rs.into_iter().map(move |r| (u.clone(), r))) {
            match r {
                Ok(p) => eprintln!("ok    {}", p.display()),
                Err(e) => {
                    ok = false;
                    eprintln!("FAIL  {u}\n      {e}");
                }
            }
        }
        Ok(ok)
    }

    /// Ask for links until an empty line or the end of the input.
    async fn paste_loop(&mut self) -> Result<bool> {
        let mut all_ok = true;
        loop {
            eprint!("\nPaste a link and press Enter (just Enter to quit): ");
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line)? == 0 || line.trim().is_empty() {
                return Ok(all_ok);
            }
            all_ok &= self.download(links(&line)).await?;
        }
    }
}

async fn run() -> Result<ExitCode> {
    let cli = Cli::parse();

    let mut urls = links(&cli.urls.join(" "));
    if cli.clipboard {
        urls.extend(clipboard_urls().context("reading the clipboard")?);
    }
    if cli.playlist {
        for u in &mut urls {
            if let Some(id) = list_id(u) {
                *u = format!("https://www.youtube.com/playlist?list={id}");
            }
        }
    }
    if urls.is_empty() && (cli.clipboard || cli.dump_json) {
        bail!("no links given");
    }

    let engine = Engine::new(cli.http1)?;
    if let Some(p) = &cli.cookies {
        let n = engine.use_cookies(p.clone())?;
        eprintln!("loaded {n} cookies from {}", p.display());
    }
    if let Some(b) = &cli.cookies_from_browser {
        let n = cookies::load_browser(&engine.http.jar, b)?;
        eprintln!("loaded {n} cookies from {b}");
    }

    let mut app = App {
        engine,
        opts: FetchOptions {
            output_dir: cli.output_dir.clone().unwrap_or_else(default_download_dir),
            want: match cli {
                Cli { audio_only: true, .. } => Want::Audio,
                Cli { mp3: true, .. } => Want::Mp3,
                Cli { cover: true, .. } => Want::Cover,
                Cli { subtitles: Some(_), .. } => Want::Subtitles,
                _ => Want::Video,
            },
            embed: !cli.no_tags,
            sidecar: cli.details,
            subtitles: cli.subtitles.clone().unwrap_or_default(),
            extras: Extras {
                subtitles: cli.with_subtitles.clone().unwrap_or_default(),
                dubs: cli.dubs.clone().unwrap_or_default(),
                cut: cli.cut,
                ..Default::default()
            },
            jobs: cli.jobs.max(1),
            max_height: cli.max_height,
            download: DownloadOptions { connections: cli.connections.max(1), ..Default::default() },
        },
        jobs: cli.jobs.max(1),
        has_cookies: cli.cookies.is_some() || cli.cookies_from_browser.is_some(),
    };

    if cli.dump_json {
        app.find_instagram_cookies(&urls)?;
        for u in &urls {
            println!("{}", serde_json::to_string_pretty(&*app.engine.resolve(u).await?)?);
        }
        return Ok(ExitCode::SUCCESS);
    }

    app.opts.download.limit.set((cli.limit.unwrap_or(0.0).max(0.0) * 1e6) as u64);
    eprintln!("saving to {}", app.opts.output_dir.display());
    let ok = if urls.is_empty() { app.paste_loop().await? } else { app.download(urls).await? };
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{cut, links};

    #[test]
    fn parts_to_keep() {
        assert_eq!(cut("1:20-2:05"), Ok((80.0, Some(125.0))));
        assert_eq!((cut("-30"), cut("5:00-")), (Ok((0.0, Some(30.0))), Ok((300.0, None))));
        assert!(cut("2:00-1:00").is_err() && cut("x-1").is_err() && cut("5").is_err());
    }

    #[test]
    fn pasted_links_are_cleaned_up() {
        assert_eq!(
            links(" \"https://youtu.be/a?si=x\"  youtube.com/shorts/b\r\n"),
            ["https://youtu.be/a?si=x", "https://youtube.com/shorts/b"]
        );
        assert!(links(" \n").is_empty());
    }
}

// Timing test for Quick CI: a one-line change.
// Second timing change.
// Third timing change.
// Fourth timing change.
