#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod panels;
mod themes;
mod ui_helpers;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_kit::*;
use td_core::config::load_config;
use td_core::viewer::parse_open_url_or_path;

use crate::app::TdToolApp;

actions!(td_tool, [Quit]);

fn main() {
    let config = load_config();
    let initial_theme = config.theme;

    // Collect any media file/folder passed via CLI args (Windows/Linux "Open With" & terminal)
    let pending_opens: Arc<Mutex<VecDeque<PathBuf>>> = Arc::new(Mutex::new(VecDeque::new()));
    for arg in std::env::args().skip(1) {
        if let Some(path) = parse_open_url_or_path(&arg)
            && path.exists()
            && let Ok(mut q) = pending_opens.lock()
        {
            q.push_back(path);
            break;
        }
    }

    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);

    // Handle macOS Finder "Open With" and Dock file drops (both cold launch & already running)
    let opens_for_urls = pending_opens.clone();
    app.on_open_urls(move |urls| {
        if let Ok(mut q) = opens_for_urls.lock() {
            for url in urls {
                if let Some(path) = parse_open_url_or_path(&url)
                    && path.exists()
                {
                    q.push_back(path);
                    break;
                }
            }
        }
    });

    app.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        themes::apply_app_theme(initial_theme, cx);

        #[cfg(target_os = "macos")]
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        #[cfg(not(target_os = "macos"))]
        cx.bind_keys([KeyBinding::new("ctrl-q", Quit, None)]);

        cx.on_action(|_: &Quit, cx: &mut App| {
            cx.quit();
        });
        cx.set_menus([Menu::new("TD-Tool").items([MenuItem::action("Quit TD-Tool", Quit)])]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);

        let bounds = Bounds::centered(None, size(px(1220.), px(780.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(940.), px(620.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Technical Director's Tool".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let opens_for_app = pending_opens.clone();
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| TdToolApp::new(config, opens_for_app, window, cx))
        })
        .detach();
    });
}
