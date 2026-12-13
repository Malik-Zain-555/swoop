#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // no console window

mod core;
mod draw;
mod fonts;
mod helpers;
mod history;
mod online;
mod settings;
mod ui;

#[cfg(windows)]
mod install;
#[cfg(windows)]
mod link;
#[cfg(windows)]
mod wheel;
#[cfg(windows)]
mod win;
#[cfg(not(windows))]
#[path = "other.rs"]
mod win;

use eframe::egui;
use std::sync::Arc;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    if has("--version") {
        println!("Swoop {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    #[cfg(windows)]
    {
        win::be_dpi_aware();
        if has("--uninstall") {
            install::uninstall(has("--quiet"));
            return Ok(());
        }
        if has("--install") {
            // The new one could not start next to the old one.
            if !settings::Settings::is_separate() && win::is_running() {
                win::ask_to_quit();
            }
            std::process::exit(install::install().is_err() as i32);
        }
        if let Some(i) = args.iter().position(|a| a == "--after") {
            install::wait_for(args.get(i + 1).map_or("", |s| s));
        }
        if win::is_running() && install::is_update() {
            win::ask_to_quit();
        }
        if !win::first_copy() {
            return Ok(());
        }
    }

    // Downloading is mostly waiting. More threads would only take memory.
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build().expect("a runtime");
    let settings = settings::Settings::load();
    #[cfg(windows)]
    if !settings::Settings::is_separate() {
        win::forget_browser_button();
        if settings.start_with_windows {
            win::start_with_windows(true); // this file may have moved
        }
    }
    let core = core::Core::new(rt.handle().clone(), settings).expect("an HTTP client");
    core.load_history();
    helpers::start(&core);
    // Swoop <link> opens with that link.
    *core.inbox.lock().unwrap() = args.iter().find(|a| a.starts_with("http")).cloned();
    rt.spawn(online::run(core.clone()));
    #[cfg(windows)]
    {
        wheel::spawn(core.clone());
        if has("--tray") {
            win::wait_until_wanted();
        }
        // Closing the window frees everything it used. The wheel, the tray icon and the downloads go on
        // without it, and a new one is made when it is wanted again. Quit is in the tray menu.
        loop {
            let closed = window(core.clone());
            win::set_main(0);
            core.attach_window(None);
            closed?;
            win::wait_until_wanted();
        }
    }
    #[cfg(not(windows))]
    {
        let closed = window(core.clone());
        core.cancel_all();
        closed
    }
}

fn window(core: Arc<core::Core>) -> eframe::Result {
    let icon = egui::IconData { rgba: draw::icon(64), width: 64, height: 64 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Swoop")
            .with_app_id("swoop")
            .with_inner_size([1040.0, 720.0])
            .with_min_inner_size([780.0, 480.0])
            .with_icon(icon),
        centered: true,
        ..Default::default()
    };
    eframe::run_native("Swoop", options, Box::new(move |cc| Ok(Box::new(ui::Window::new(cc, core)))))
}
