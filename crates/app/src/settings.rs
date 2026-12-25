//! Preferences of this computer.

use gpui_kit::component::{
    WindowExt as _,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{App, AppContext as _, ParentElement as _, Styled as _, Window};
use grindstone_engine::{curseforge, paths::Settings};

use crate::ui;

pub fn open(window: &mut Window, cx: &mut App) {
    let settings = Settings::load();
    let prism = settings.prism().map(|path| path.display().to_string());
    let key_hint = if curseforge::key().is_some() {
        "A key is saved. Type a new one to replace it"
    } else {
        "Your own key, from console.curseforge.com"
    };
    let key = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(key_hint)
            .masked(true)
    });
    let prism = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Folder that contains prismlauncher.cfg")
            .default_value(prism.unwrap_or_default())
    });
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let (new_key, new_prism) = (key.clone(), prism.clone());
        dialog
            .confirm()
            .title("Settings")
            .ok_text("Save")
            .child(
                v_flex()
                    .gap_2()
                    .child("CurseForge key")
                    .child(Input::new(&key).aria_label("CurseForge key"))
                    .child(ui::note(
                        "Only needed for mods that are not on Modrinth. It is stored in the \
                         keychain of your computer, never in a project.",
                        cx,
                    ))
                    .child("Prism Launcher folder")
                    .child(Input::new(&prism).aria_label("Prism Launcher folder")),
            )
            .on_ok(move |_, window, cx| {
                let key = new_key.read(cx).value();
                let folder = new_prism.read(cx).value().trim().to_owned();
                let mut settings = Settings::load();
                settings.prism = (!folder.is_empty()).then(|| folder.into());
                let saved = settings.save().and_then(|()| {
                    if key.trim().is_empty() {
                        Ok(())
                    } else {
                        curseforge::set_key(&key)
                    }
                });
                if let Err(error) = saved {
                    ui::fail(&format!("{error:#}"), window, cx);
                }
                true
            })
    });
}
