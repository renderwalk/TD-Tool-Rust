#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod panels;
mod themes;
mod ui_helpers;

use gpui_kit::*;
use td_core::config::load_config;

use crate::app::TdToolApp;

actions!(td_tool, [Quit]);

fn main() {
    let config = load_config();
    let initial_theme = config.theme;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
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

            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| TdToolApp::new(config, window, cx))
            })
            .detach();
        });
}
