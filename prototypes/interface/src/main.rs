extern crate gpui_kit as gpui;

mod app;
mod git;
mod lsp;
mod pack;

use std::path::PathBuf;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::{Anchor, AppContext as _, TaskExt as _, WindowBounds, WindowOptions, px, size};

fn main() {
    let Some(path) = std::env::args_os().nth(1) else {
        eprintln!("Usage: interface-prototype <pack folder>");
        std::process::exit(2);
    };
    let pack = pack::Pack::open(&PathBuf::from(path)).unwrap_or_else(|error| {
        eprintln!("Cannot open the pack: {error}");
        std::process::exit(1);
    });

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("en");
            app::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            // The default, top right, covers the buttons of the active tab.
            Theme::global_mut(cx).notification.placement = Anchor::BottomRight;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1400.), px(860.)), cx)),
                window_min_size: Some(size(px(900.), px(560.))),
                app_id: Some("grindstone-ide-prototype".into()),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| app::Ide::new(pack, window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
