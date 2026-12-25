extern crate gpui_kit as gpui;

mod changes;
mod find;
mod game;
mod ide;
mod lsp;
mod mods;
mod plugins;
mod release;
mod settings;
mod shell;
mod team;
mod trials;
mod ui;
mod versions;
mod welcome;

use std::{ffi::OsString, path::PathBuf};

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::{Anchor, App, AppContext as _, TaskExt as _, WindowBounds, WindowOptions, px, size};
use grindstone_engine::wrapper;

/// Opens a project, or the welcome screen.
pub fn open_window(project: Option<PathBuf>, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(1400.), px(860.)), cx)),
        window_min_size: Some(size(px(960.), px(600.))),
        app_id: Some("grindstone-ide".into()),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| shell::Shell::new(project, window, cx))
    })
    .detach_and_log_err(cx);
}

fn main() -> anyhow::Result<()> {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Instances call this program when the command line tool is not next to it.
    if arguments.first().is_some_and(|command| command == "wrap") {
        std::process::exit(wrapper::run(&arguments[1..])?);
    }
    let project = arguments.first().map(PathBuf::from);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("en");
            ide::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            // The default, top right, covers the buttons of the active tab.
            Theme::global_mut(cx).notification.placement = Anchor::BottomRight;
            open_window(project, cx);
            cx.activate(true);
        });
    Ok(())
}
