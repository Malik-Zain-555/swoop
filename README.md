<img src="packaging/swoop.png" width="96" align="right" alt="">

# Swoop

Download videos by pointing at them. Hold a key over a video in your browser, swoop to a format, let go.

YouTube, Instagram, X, TikTok, Reddit, plain video files, and through [yt-dlp](https://github.com/yt-dlp/yt-dlp) many other sites.

## Install

Get the file for your system from the **Releases** page.

| System | File | Then |
|---|---|---|
| Windows 10, 11 | `Swoop.exe` | Open it and press Install. It is in the Start menu from then on |
| Debian, Ubuntu | `swoop.deb` | `sudo apt install ./swoop.deb` |
| Other Linux | `swoop-linux.tar.gz` | Unpack it and run `Swoop` |
| macOS (Apple silicon) | `Swoop-mac.zip` | Unpack it and move Swoop to Applications |

The files are not signed, so Windows and macOS ask before the first start. On Windows: More info, Run anyway. On macOS: System
Settings, Privacy & Security, Open Anyway.

Swoop uses `ffmpeg` and `yt-dlp`. If they are missing it says so, and on Windows installs them with one click through winget.

The wheel, the tray icon and starting with the system are there on Windows only. Linux and macOS have the window.

## Use

* **The wheel:** point at a video or a link to one in your browser, hold **Alt+Q**, move towards a format and let go. It opens only
  where there is a video. Scroll on a piece with dots for more choices. Let go in the middle, or press Esc, to cancel.
* **The window:** paste one or more links. For a single video you can choose the name, the folder, subtitles, dubs and the part to keep.
* Subtitles and dubs go into the video file, where the player lets you switch. Settings has the languages to take by default.
* Closing the window keeps the wheel working. Quit from the tray icon.

Instagram stories and profiles, Reddit and some other things need a login: export a `cookies.txt` from your browser and choose it in
Settings. Keep that file private.

## Privacy

Swoop has no accounts and no ads. It talks to the sites you download from, and to GitHub to see whether there is a new version. Builds
with user counting ask first, and then send once a day the version and the system, without any id. See [stats](stats/README.md).

## Command line

```
hyper-dl https://youtu.be/VIDEO_ID
hyper-dl                                       # asks you to paste a link
hyper-dl --max-height 1080 URL1 URL2
hyper-dl --with-subtitles all --dubs hi,ur URL # into the video
hyper-dl --cut 1:20-2:05 URL
hyper-dl --mp3 URL                             # or --audio-only, --cover, --subtitles en,ur
hyper-dl https://www.youtube.com/playlist?list=ID
hyper-dl --limit 2 URL                         # at most 2 MB/s
hyper-dl --help
```

Playlists, channels and profiles get a folder of their own. Files that are already in there are skipped, so running the same command
again continues where it stopped.

## Build

```
cargo build --release      # Swoop and hyper-dl in target/release
cargo test --workspace
```

```
crates/hyper-dl/       the engine: one extractor for each site, a segmented downloader, ffmpeg, the yt-dlp backup
crates/hyper-dl-cli/   the command line
crates/hyper-dl-gui/   Swoop: the window, and for Windows the wheel (wheel.rs), finding the video under the pointer
                       (link.rs) and the installer (install.rs)
packaging/  stats/     Linux and macOS files, and the service that counts users
```

Pushing a tag like `v0.4.0` makes GitHub build everything and publish a release.

## Known limits

* Sites change without notice. If YouTube stops working, compare `profiles()` in `youtube.rs` with `INNERTUBE_CLIENTS` in yt-dlp, and
  keep yt-dlp up to date.
* No live streams, and no copy-protected video such as Netflix.
* A cut starts at the key frame before the chosen time, because nothing is re-encoded.
* Subtitles and dubs of streams that yt-dlp has to download are included as far as it offers them.

Download only what you have the right to. You are responsible for how you use Swoop.

## License

MIT or Apache 2.0, as you like.
