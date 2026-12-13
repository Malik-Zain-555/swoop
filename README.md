<img src="packaging/swoop.png" width="96" align="right" alt="">

# Swoop

Download videos by pointing at them. Hold a key over a video in your browser, swoop to a format, let go.

YouTube, Instagram, X, TikTok, Reddit, plain video files, and through [yt-dlp](https://github.com/yt-dlp/yt-dlp) many other sites.

[![Version](https://img.shields.io/github/v/release/Malik-Zain-555/swoop?label=version&color=ff8f55)](https://github.com/Malik-Zain-555/swoop/releases/latest)
[![Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FMalik-Zain-555%2Fswoop%2Fstats%2Fdownloads.json)](https://malik-zain-555.github.io/swoop/#numbers)
[![Users today](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FMalik-Zain-555%2Fswoop%2Fstats%2Ftoday.json)](https://malik-zain-555.github.io/swoop/#numbers)
[![Users this month](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FMalik-Zain-555%2Fswoop%2Fstats%2Fmonth.json)](https://malik-zain-555.github.io/swoop/#numbers)

![The Swoop window](site/window.png)

## Install

**[Open the download page](https://malik-zain-555.github.io/swoop/)**. It picks the file for your system. Or choose here:

| System | Get | Then |
|---|---|---|
| Windows 10, 11 | [Swoop.exe](https://github.com/Malik-Zain-555/swoop/releases/latest/download/Swoop.exe) | Open it and press Install. It is in the Start menu from then on |
| macOS 11 or later | [Swoop-mac.dmg](https://github.com/Malik-Zain-555/swoop/releases/latest/download/Swoop-mac.dmg) | Drag Swoop to Applications. For Apple and Intel chips |
| Debian, Ubuntu | [amd64](https://github.com/Malik-Zain-555/swoop/releases/latest/download/swoop-amd64.deb), [arm64](https://github.com/Malik-Zain-555/swoop/releases/latest/download/swoop-arm64.deb) | `sudo apt install ./swoop-amd64.deb` |
| Any other Linux from 2022 on | the command below | Open it from the app menu |

Or with one command, which also updates Swoop later:

```
# macOS and Linux
curl -fsSL https://github.com/Malik-Zain-555/swoop/releases/latest/download/install.sh | sh
# Windows, in PowerShell
irm https://github.com/Malik-Zain-555/swoop/releases/latest/download/install.ps1 | iex
```

The files are not signed, so Windows and macOS ask before the first start when you downloaded them with a browser. On Windows: More
info, Run anyway. On macOS: System Settings, Privacy & Security, Open Anyway. With the commands nothing asks.

There is nothing else to install. On its first start Swoop downloads the two programs it works with, `ffmpeg` and `yt-dlp`, checks them,
and later keeps its `yt-dlp` up to date. If you have them already, it uses yours.

The wheel, the popup, the tray icon and starting with the system are there on Windows only. Linux and macOS have the window.

To remove it: Installed apps on Windows, `curl -fsSL https://github.com/Malik-Zain-555/swoop/releases/latest/download/install.sh | sh -s -- --uninstall` on macOS and Linux.

## Use

* **The wheel:** point at a video or a link to one in your browser, hold **Alt+Q**, move towards a format and let go. It opens only
  where there is a video. Scroll on a piece with dots for more choices. Let go in the middle, or press Esc, to cancel.
* **The window:** paste a link and press Download. Choose Video or Audio and the quality if you like. **More options** has the name, the
  folder, subtitles, dubs and the part to keep, and stays open once you opened it. Several links at once are fine.
* **The popup:** shows downloads from the wheel in the corner of the screen, with buttons to pause, resume, stop, try again, open the file
  or its folder. Copy a video link and it offers to download that too.
* Subtitles and dubs go into the video file, where the player lets you switch. Settings has the languages to take by default.
* With [Swoop Player](https://github.com/Malik-Zain-555/swoop-player) installed, Open plays the download in it right away.
* Closing the window keeps the wheel working. Quit from the tray icon.

Instagram stories and profiles, Reddit and some other things need a login: export a `cookies.txt` from your browser and choose it in
Settings. Keep that file private.

## Privacy

Swoop has no accounts and no ads. It talks to the sites you download from, and to GitHub for `ffmpeg`, `yt-dlp` and new versions.

To show how many people use it, Swoop fetches a tiny file from GitHub once a day, which counts your system and has no id. It tells you
before the first time, and Settings can turn it off. See [stats](stats/README.md).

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
packaging/  site/      the installers, Linux and macOS files, and the download page
stats/                 how users are counted
```

Pushing a tag like `v0.5.0` makes GitHub build everything, try each installer and publish a release.

## Known limits

* Sites change without notice. If YouTube stops working, compare `profiles()` in `youtube.rs` with `INNERTUBE_CLIENTS` in yt-dlp, and
  keep yt-dlp up to date.
* No live streams, and no copy-protected video such as Netflix.
* A cut starts at the key frame before the chosen time, because nothing is re-encoded.
* Subtitles and dubs of streams that yt-dlp has to download are included as far as it offers them.

Download only what you have the right to. You are responsible for how you use Swoop.

## License

MIT or Apache 2.0, as you like.
