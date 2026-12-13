//! Joining, tagging and converting are done with an ffmpeg subprocess. Video is never re-encoded.

use crate::{manifest::MediaManifest, util::tool_path, Error, Result};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::Command;

/// Files to put together into one.
pub struct Job<'a> {
    /// A video with or without its sound, or a sound alone.
    pub main: &'a Path,
    /// Sound to add to `main`.
    pub audio: Option<&'a Path>,
    /// Language of the sound, when there are several.
    pub language: Option<&'a str>,
    /// More sound: file and language.
    pub dubs: &'a [(PathBuf, String)],
    /// SubRip files and their languages.
    pub subtitles: &'a [(PathBuf, String)],
    /// Keep only this part, in seconds.
    pub cut: Option<(f64, Option<f64>)>,
    /// JPEG or PNG.
    pub cover: Option<&'a Path>,
    pub info: Option<&'a MediaManifest>,
    pub out: &'a Path,
}

fn tags(m: &MediaManifest) -> Vec<(&'static str, String)> {
    let mut t = vec![("title", m.meta.track.clone().unwrap_or_else(|| m.title.clone()))];
    let mut add = |k, v: &Option<String>| t.extend(v.as_ref().filter(|v| !v.is_empty()).map(|v| (k, v.clone())));
    let artist = m.meta.artist.clone().or_else(|| m.uploader.clone());
    add("artist", &artist);
    add("album_artist", &artist);
    add("album", &m.meta.album);
    add("date", &m.meta.date);
    add("genre", &m.meta.category);
    add("comment", &m.meta.page);
    add("description", &m.meta.description.as_ref().map(|d| d.chars().take(4000).collect()));
    // NUL would make the whole command line invalid.
    t.iter_mut().for_each(|(_, v)| v.retain(|c| c != '\0'));
    t
}

fn args(j: &Job) -> Vec<OsString> {
    let ext = j.out.extension().and_then(|e| e.to_str()).unwrap_or("");
    let sound_only = matches!(ext, "m4a" | "mp3" | "opus");
    let mut a: Vec<OsString> = ["-y", "-hide_banner", "-loglevel", "error"].map(Into::into).into();
    let mut inputs = 0;
    let mut input = |a: &mut Vec<OsString>, p: &Path, whole: bool| {
        if let Some((from, _)) = j.cut.filter(|_| !whole) {
            a.extend(["-ss".into(), format!("{from:.3}").into()]);
        }
        a.extend(["-i".into(), p.into()]);
        inputs += 1;
        inputs - 1
    };
    input(&mut a, j.main, false);
    let mut maps: Vec<String> = Vec::new();
    if !sound_only {
        maps.push("0:v:0".into());
    }
    match j.audio {
        Some(p) => maps.push(format!("{}:a:0", input(&mut a, p, false))),
        // A file made by yt-dlp can have several already.
        None => maps.push(if sound_only { "0:a:0" } else { "0:a?" }.into()),
    }
    let (dubs, subtitles) = if sound_only { (&[][..], &[][..]) } else { (j.dubs, j.subtitles) };
    for (p, _) in dubs {
        maps.push(format!("{}:a:0", input(&mut a, p, false)));
    }
    for (p, _) in subtitles {
        maps.push(format!("{}:s:0", input(&mut a, p, false)));
    }
    let cover = j.cover.filter(|_| matches!(ext, "mp4" | "m4a" | "mp3"));
    if let Some(p) = cover {
        maps.push(format!("{}:v:0", input(&mut a, p, true)));
    }
    for m in maps {
        a.extend(["-map".into(), m.into()]);
    }
    let mut put = |s: &[&str]| a.extend(s.iter().map(Into::into));
    put(&["-c", "copy"]);
    if ext == "mp3" {
        put(&["-c:a", "libmp3lame", "-q:a", "0", "-id3v2_version", "3"]);
    }
    if !subtitles.is_empty() {
        // Off until the viewer wants them, where the container can say so.
        put(&["-c:s", if ext == "mp4" { "mov_text" } else { "srt" }, "-disposition:s", "0"]);
    }
    if let Some((from, Some(to))) = j.cut {
        put(&["-t", &format!("{:.3}", (to - from).max(0.1))]);
    }
    let mut label = |kind: char, n: usize, code: &str| {
        let name = crate::language::name(code);
        put(&[&format!("-metadata:s:{kind}:{n}"), &format!("language={}", crate::language::three_letters(code))]);
        // Players go by one or the other, depending on the container.
        put(&[&format!("-metadata:s:{kind}:{n}"), &format!("title={name}"), &format!("-metadata:s:{kind}:{n}"), &format!("handler_name={name}")]);
    };
    if let Some(l) = j.language.filter(|_| !sound_only) {
        label('a', 0, l);
    }
    dubs.iter().enumerate().for_each(|(i, (_, l))| label('a', i + 1, l));
    subtitles.iter().enumerate().for_each(|(i, (_, l))| label('s', i, l));
    if !dubs.is_empty() {
        put(&["-disposition:a", "0", "-disposition:a:0", "default"]);
    }
    if cover.is_some() {
        put(&[if sound_only { "-disposition:v:0" } else { "-disposition:v:1" }, "attached_pic"]);
    }
    if let Some(m) = j.info {
        for (k, v) in tags(m) {
            put(&["-metadata", &format!("{k}={v}")]);
        }
    }
    // No "+faststart": it rewrites the whole file a second time and only helps web servers.
    if let Some(p) = j.cover.filter(|_| ext == "mkv") {
        a.extend(["-attach".into(), p.into(), "-metadata:s:t".into(), "mimetype=image/jpeg".into()]);
    }
    a.push(j.out.into());
    a
}

pub async fn run(j: &Job<'_>) -> Result<()> {
    let mut cmd = Command::new(tool_path("ffmpeg", "HYPERDL_FFMPEG"));
    cmd.args(args(j)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    hide_window(&mut cmd);
    let child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Error::NoFfmpeg,
        _ => e.into(),
    })?;
    let output = child.wait_with_output().await?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::Mux(String::from_utf8_lossy(&output.stderr).trim().to_string()))
    }
}

/// No console window flashing up when started from the desktop app.
pub(crate) fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    #[cfg(not(windows))]
    let _ = cmd;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(ext: &str, audio: bool) -> String {
        let mut m = MediaManifest::new("youtube", "id", "Song");
        m.uploader = Some("Band".into());
        let out = format!("out.{ext}");
        let a = args(&Job {
            main: Path::new("v"),
            audio: audio.then(|| Path::new("a")),
            language: None,
            dubs: &[],
            subtitles: &[],
            cut: None,
            cover: Some(Path::new("c.jpg")),
            info: Some(&m),
            out: Path::new(&out),
        });
        a.iter().map(|s| s.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn cover_is_the_last_input_and_marked_as_a_picture() {
        let l = line("mp4", true);
        assert!(l.contains("-map 0:v:0 -map 1:a:0 -map 2:v:0 -c copy -disposition:v:1 attached_pic"), "{l}");
        let l = line("m4a", false);
        assert!(l.contains("-map 0:a:0 -map 1:v:0 -c copy -disposition:v:0 attached_pic"), "{l}");
    }

    #[test]
    fn languages_and_a_cut() {
        let dubs = [("u".into(), "ur".to_string())];
        let subtitles = [("s".into(), "en-GB".to_string())];
        let a = args(&Job {
            main: Path::new("v"),
            audio: Some(Path::new("a")),
            language: Some("en"),
            dubs: &dubs,
            subtitles: &subtitles,
            cut: Some((5.0, Some(8.5))),
            cover: Some(Path::new("c.jpg")),
            info: None,
            out: Path::new("o.mp4"),
        });
        let l = a.iter().map(|s| s.to_string_lossy()).collect::<Vec<_>>().join(" ");
        assert!(l.contains("-ss 5.000 -i v -ss 5.000 -i a -ss 5.000 -i u -ss 5.000 -i s -i c.jpg -map 0:v:0 -map 1:a:0 -map 2:a:0 -map 3:s:0 -map 4:v:0"), "{l}");
        assert!(l.contains("-c:s mov_text -disposition:s 0 -t 3.500") && l.contains("-metadata:s:a:1 language=urd") && l.contains("-metadata:s:s:0 language=eng"), "{l}");
    }

    #[test]
    fn containers_without_cover_support_do_not_get_one() {
        assert!(!line("webm", true).contains("c.jpg"));
        assert!(line("mkv", true).contains("-attach c.jpg"));
    }

    #[test]
    fn artist_falls_back_to_the_channel() {
        assert!(line("mp3", false).contains("-metadata title=Song -metadata artist=Band"));
    }
}
