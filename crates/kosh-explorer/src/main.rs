// No console window behind the app on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![forbid(unsafe_code)]

use std::path::PathBuf;

use gpui::{AppContext, Bounds, QuitMode, Size, TitlebarOptions, WindowBounds, WindowOptions, px};
use kosh_core::settings::Settings;
use kosh_explorer::updates;
use kosh_explorer::window::{KoshWindow, bind_keys, settings_path};

fn initial_dir() -> PathBuf {
    if let Some(arg) = std::env::args_os().nth(1) {
        let p = PathBuf::from(arg);
        if p.is_dir() {
            return p;
        }
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn main() {
    updates::on_start();
    let start_dir = initial_dir();
    let cfg_path = settings_path();
    if let Some(dir) = cfg_path.as_ref().and_then(|p| p.parent())
        && !updates::is_dev_build(updates::VERSION)
    {
        updates::cleanup_old_downloads(&dir.join("updates"), updates::VERSION);
    }
    let finder = std::env::var_os("KOSH_INDEX_DIR")
        .map(PathBuf::from)
        .or_else(|| cfg_path.as_ref().and_then(|p| p.parent()).map(|d| d.join("index")))
        .and_then(|dir| kosh_platform::FileIndexFinder::open(&dir).ok())
        .map(std::sync::Arc::new);
    let settings = cfg_path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|raw| Settings::decode(&raw))
        .unwrap_or_default();

    let app = gpui_platform::application().with_quit_mode(QuitMode::LastWindowClosed);
    app.run(move |cx| {
        bind_keys(cx);
        let bounds = Bounds::centered(None, Size::new(px(1280.), px(800.)), cx);
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Kosh Explorer".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let cfg = cfg_path.clone();
        let dir = start_dir.clone();
        let s = settings.clone();
        let idx = finder.clone();
        cx.spawn(async move |cx| {
            let opened = cx.update(|cx| {
                cx.open_window(opts, move |window, cx| {
                    cx.new(|cx| KoshWindow::new_with_finder(dir, s, cfg, idx, window, cx))
                })
            });
            let _ = opened.await;
            let _ = updates::confirm_startup();
            cx.update(|cx| cx.activate(true));
        })
        .detach();
    });
}
