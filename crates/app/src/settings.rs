//! Preferences of this computer.

use gpui_kit::component::{
    WindowExt as _,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{App, AppContext as _, ParentElement as _, Styled as _, Window};
use grindstone_engine::{paths::Settings, secrets::Secret};

use crate::ui;

pub fn open(window: &mut Window, cx: &mut App) {
    let settings = Settings::load();
    let prism = settings.prism().map(|path| path.display().to_string());
    let mut secret = |secret: Secret, hint: &'static str| {
        let hint = match secret.read() {
            Some(_) => "One is saved. Type a new one to replace it",
            None => hint,
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint).masked(true));
        (secret, input)
    };
    let key = secret(
        Secret::CurseForgeKey,
        "Your own key, from console.curseforge.com",
    );
    let modrinth = secret(
        Secret::ModrinthToken,
        "From modrinth.com/settings/pats, with the right to create versions",
    );
    let curseforge = secret(
        Secret::CurseForgeToken,
        "From authors.curseforge.com, in the API tokens of your account",
    );
    let prism = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Folder that contains prismlauncher.cfg")
            .default_value(prism.unwrap_or_default())
    });
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let new_prism = prism.clone();
        let secrets = [key.clone(), modrinth.clone(), curseforge.clone()];
        dialog
            .confirm()
            .title("Settings")
            .ok_text("Save")
            .child(
                v_flex()
                    .gap_2()
                    .child("CurseForge key")
                    .child(Input::new(&key.1).aria_label("CurseForge key"))
                    .child(ui::note(
                        "Only needed for mods that are not on Modrinth. It is stored in the \
                         keychain of your computer, never in a project.",
                        cx,
                    ))
                    .child("Modrinth token")
                    .child(Input::new(&modrinth.1).aria_label("Modrinth token"))
                    .child("CurseForge upload token")
                    .child(Input::new(&curseforge.1).aria_label("CurseForge upload token"))
                    .child(ui::note(
                        "Only needed to publish from here. They are kept in the keychain too.",
                        cx,
                    ))
                    .child("Prism Launcher folder")
                    .child(Input::new(&prism).aria_label("Prism Launcher folder")),
            )
            .on_ok(move |_, window, cx| {
                let folder = new_prism.read(cx).value().trim().to_owned();
                let mut settings = Settings::load();
                settings.prism = (!folder.is_empty()).then(|| folder.into());
                let saved = settings.save().and_then(|()| {
                    for (secret, input) in &secrets {
                        let text = input.read(cx).value();
                        if !text.trim().is_empty() {
                            secret.save(&text)?;
                        }
                    }
                    Ok(())
                });
                if let Err(error) = saved {
                    ui::fail(&format!("{error:#}"), window, cx);
                }
                true
            })
    });
}
