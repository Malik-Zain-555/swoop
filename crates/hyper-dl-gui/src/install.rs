//! Swoop is one file that installs itself: into the user's own programs folder, with a Start menu entry
//! and an entry in the list of installed apps. No administrator is needed.

use crate::{settings::Settings, win};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use windows::{
    core::{w, Interface, HSTRING, PCWSTR},
    Win32::System::{
        Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED},
        Registry::*,
    },
    Win32::UI::Shell::{IShellLinkW, ShellLink},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const APPS: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Swoop");
/// Makes "swoop" work in the Run dialog.
const RUN_NAME: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\Swoop.exe");

fn folder() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("Programs").join("Swoop"))
}

fn shortcut() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("Microsoft/Windows/Start Menu/Programs/Swoop.lnk"))
}

fn here() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

pub fn is_installed_copy() -> bool {
    matches!((here(), folder()), (Some(h), Some(f)) if h.parent() == Some(&f))
}

fn installed_version() -> Option<String> {
    let mut buf = [0u16; 64];
    let mut n = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, APPS, w!("DisplayVersion"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut n)) };
    r.is_ok().then(|| String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]))
}

/// "0.10.0" is newer than "0.9.2".
pub fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u32> { v.trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(a) > parts(b)
}

/// Whether this file is an update for the installed app.
pub fn is_update() -> bool {
    !is_installed_copy() && installed_version().is_some_and(|v| newer(VERSION, &v))
}

pub fn is_installed() -> bool {
    installed_version().is_some() && folder().is_some_and(|f| f.join("Swoop.exe").is_file())
}

fn set(key: PCWSTR, name: PCWSTR, value: &str) -> io::Result<()> {
    let v = HSTRING::from(value);
    let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_SZ.0, Some(v.as_ptr() as _), (v.len() as u32 + 1) * 2) };
    r.ok().map_err(io::Error::other)
}

fn make_shortcut(exe: &Path, at: &Path) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetDescription(w!("Download videos from your browser"))?;
        link.SetIconLocation(&HSTRING::from(exe), 0)?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
    }
}

/// Copy this file to the programs folder and tell Windows about it. Returns the installed file.
pub fn install() -> io::Result<PathBuf> {
    let (from, to) = (here().ok_or(io::ErrorKind::NotFound)?, folder().ok_or(io::ErrorKind::NotFound)?);
    std::fs::create_dir_all(&to)?;
    let exe = to.join("Swoop.exe");
    if from != exe {
        // A running program can be renamed, but not replaced.
        let old = to.join("Swoop.old.exe");
        let _ = std::fs::remove_file(&old);
        if exe.exists() {
            std::fs::rename(&exe, &old)?;
        }
        std::fs::copy(&from, &exe)?;
        let _ = std::fs::remove_file(&old);
    }
    make_shortcut(&exe, &shortcut().ok_or(io::ErrorKind::NotFound)?).map_err(io::Error::other)?;
    let path = exe.display().to_string();
    let size = exe.metadata().map_or(0, |m| m.len() / 1024) as u32;
    for (name, value) in [
        (w!("DisplayName"), "Swoop".to_string()),
        (w!("DisplayVersion"), VERSION.into()),
        (w!("Publisher"), "Swoop".into()),
        (w!("DisplayIcon"), path.clone()),
        (w!("InstallLocation"), to.display().to_string()),
        (w!("UninstallString"), format!("\"{path}\" --uninstall")),
        (w!("QuietUninstallString"), format!("\"{path}\" --uninstall --quiet")),
    ] {
        set(APPS, name, &value)?;
    }
    for (name, value) in [(w!("EstimatedSize"), size), (w!("NoModify"), 1), (w!("NoRepair"), 1)] {
        let _ = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, APPS, name, REG_DWORD.0, Some(&value as *const u32 as _), 4) };
    }
    set(RUN_NAME, PCWSTR::null(), &path)?;
    Ok(exe)
}

/// Start the installed copy. It waits until this one is gone.
pub fn hand_over(exe: &Path) -> io::Result<()> {
    std::process::Command::new(exe).args(["--after", &std::process::id().to_string()]).spawn().map(drop)
}

/// Remove everything `install` made, and the settings. Downloads stay.
pub fn uninstall(quiet: bool) {
    let sure = quiet
        || rfd::MessageDialog::new()
            .set_title("Uninstall Swoop")
            .set_description("Remove Swoop from this computer? The files you downloaded stay.")
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
            == rfd::MessageDialogResult::Yes;
    if !sure {
        return;
    }
    if !Settings::is_separate() {
        win::ask_to_quit();
    }
    win::start_with_windows(false);
    let _ = shortcut().map(std::fs::remove_file);
    for key in [APPS, RUN_NAME] {
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key) };
    }
    for name in ["settings.json", "history.json"] {
        let _ = Settings::path().map(|p| std::fs::remove_file(p.with_file_name(name)));
    }
    if let Some(tools) = hyper_dl::tools::folder() {
        for name in ["ffmpeg.exe", "yt-dlp.exe"] {
            let _ = std::fs::remove_file(tools.join(name));
        }
        let _ = std::fs::remove_dir(&tools);
        let _ = tools.parent().map(std::fs::remove_dir); // only if nothing else is in it
    }
    let _ = Settings::path().and_then(|p| Some(std::fs::remove_dir(p.parent()?))); // only if nothing else is in it
    // A program cannot delete itself, so a command does it a moment later. Only the two files that are ours
    // go, and then the folder if it is empty.
    if let Some(f) = folder().filter(|_| is_installed_copy()) {
        use std::os::windows::process::CommandExt;
        let f = f.display();
        let line = format!("/d /c ping -n 3 127.0.0.1 >nul & del \"{f}\\Swoop.exe\" \"{f}\\Swoop.old.exe\" & rmdir \"{f}\"");
        let _ = std::process::Command::new("cmd").raw_arg(line).current_dir(std::env::temp_dir()).creation_flags(0x0800_0000).spawn();
    }
}

/// Wait for the copy that started this one to end.
pub fn wait_for(pid: &str) {
    if let Ok(pid) = pid.parse() {
        win::wait_for_process(pid, Duration::from_secs(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(newer("0.10.0", "0.9.2") && newer("v1.0.0", "0.9.9"));
        assert!(!newer("0.3.0", "0.3.0") && !newer("0.2.9", "0.3.0"));
    }
}
