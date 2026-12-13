//! Swoop needs ffmpeg to join picture and sound, and yt-dlp for sites it does not know itself. Both come from
//! the system's own package manager, which checks what it downloads.

use hyper_dl::util::find_tool;

pub fn missing() -> Vec<&'static str> {
    let tools = [("ffmpeg", "HYPERDL_FFMPEG"), ("yt-dlp", "HYPERDL_YTDLP")];
    tools.into_iter().filter(|(name, env)| find_tool(name, env).is_none()).map(|(name, _)| name).collect()
}

/// What installs both. On Windows ffmpeg comes along with yt-dlp.
pub fn command() -> &'static str {
    if cfg!(windows) {
        "winget install --id yt-dlp.yt-dlp --exact --source winget"
    } else if cfg!(target_os = "macos") {
        "brew install ffmpeg yt-dlp"
    } else {
        "sudo apt install ffmpeg yt-dlp"
    }
}

/// Run it in a window of its own, where the user sees what happens and answers its questions.
#[cfg(windows)]
pub fn install() -> bool {
    use std::os::windows::process::CommandExt;
    const NEW_CONSOLE: u32 = 0x10;
    std::process::Command::new("cmd").raw_arg(format!("/d /c {} & pause", command())).creation_flags(NEW_CONSOLE).spawn().is_ok()
}
