//! Preferences of this computer.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui_kit::component::{
    Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{App, AppContext as _, ParentElement as _, Styled as _, Window, div, px};
use grindstone_engine::{account, curseforge, paths::Settings, secrets::Secret};

use crate::ui;

const LAUNCHERS: [(Option<&str>, &str); 3] = [
    (None, "Automatic"),
    (Some("prism"), "Prism Launcher"),
    (Some("own"), "The IDE itself"),
];

pub fn open(window: &mut Window, cx: &mut App) {
    let settings = Settings::load();
    let prism = settings.prism().map(|path| path.display().to_string());
    let mut secret = |secret: Secret, label: &'static str, hint: &'static str| {
        let hint = match secret.read() {
            Some(_) => "One is saved. Type a new one to replace it",
            None => hint,
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint).masked(true));
        (secret, label, input)
    };
    let secrets = Rc::new([
        secret(
            Secret::CurseForgeKey,
            "CurseForge key",
            "Your own key, from console.curseforge.com",
        ),
        secret(
            Secret::ModrinthToken,
            "Modrinth token",
            "From modrinth.com/settings/pats, with the right to create versions",
        ),
        secret(
            Secret::CurseForgeToken,
            "CurseForge upload token",
            "From authors.curseforge.com, in the API tokens of your account",
        ),
        secret(
            Secret::GitHubToken,
            "GitHub token",
            "From github.com/settings/tokens, with the right to write the contents of a repository",
        ),
    ]);
    let prism = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Folder that contains prismlauncher.cfg")
            .default_value(prism.unwrap_or_default())
    });
    let launcher = Rc::new(RefCell::new(settings.launcher));
    let apply = Rc::new(Cell::new(settings.apply_non_conflicting));
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let (new_prism, new_launcher) = (prism.clone(), launcher.clone());
        let (applied, new_apply) = (apply.clone(), apply.clone());
        let saved = secrets.clone();
        let choices = LAUNCHERS.map(|(value, label)| {
            let launcher = launcher.clone();
            let is_chosen = launcher.borrow().as_deref() == value;
            Button::new(label)
                .small()
                .label(label)
                .selected(is_chosen)
                .on_click(move |_, window, _| {
                    *launcher.borrow_mut() = value.map(str::to_owned);
                    window.refresh();
                })
        });
        let secret = |at: usize| {
            let (_, label, input) = &secrets[at];
            v_flex()
                .gap_1()
                .child(*label)
                .child(Input::new(input).aria_label(*label))
        };
        let key_note = if curseforge::has_own_key() {
            "Not needed: Grindstone IDE has its own. Yours is used instead if you give one."
        } else {
            "Only needed for mods that are not on Modrinth. It is stored in the keychain of your \
             computer, never in a project."
        };
        let content = v_flex()
            .gap_3()
            .child(ui::header("Starting the game", cx))
            .child(h_flex().gap_1().children(choices))
            .child(ui::note(
                "The IDE can install and start the game itself, with the Microsoft account that \
                 owns it. Automatic uses Prism Launcher when it is installed.",
                cx,
            ))
            .child(account_row(cx))
            .child(
                v_flex()
                    .gap_1()
                    .child("Prism Launcher folder")
                    .child(Input::new(&prism).aria_label("Prism Launcher folder")),
            )
            .child(ui::header("Merging", cx))
            .child(
                Checkbox::new("apply-non-conflicting")
                    .label("Start merges with the changes that are not in conflict")
                    .checked(apply.get())
                    .on_change(move |checked, window, _| {
                        applied.set(*checked);
                        window.refresh();
                    }),
            )
            .child(ui::header("Mods", cx))
            .child(secret(0))
            .child(ui::note(key_note, cx))
            .child(ui::header("Publishing", cx))
            .child(secret(1))
            .child(secret(2))
            .child(secret(3))
            .child(ui::note(
                "Only needed to publish from here. They are kept in the keychain too.",
                cx,
            ));
        dialog
            .confirm()
            .title("Settings")
            .ok_text("Save")
            .width(px(620.))
            .child(
                div()
                    .h(px(480.))
                    .child(div().size_full().child(content).overflow_y_scrollbar()),
            )
            .on_ok(move |_, window, cx| {
                let folder = new_prism.read(cx).value().trim().to_owned();
                let mut settings = Settings::load();
                settings.prism = (!folder.is_empty()).then(|| folder.into());
                settings.launcher.clone_from(&new_launcher.borrow());
                settings.apply_non_conflicting = new_apply.get();
                let saved = settings.save().and_then(|()| {
                    for (secret, _, input) in saved.iter() {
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

fn account_row(cx: &App) -> gpui_kit::Div {
    let row = h_flex().gap_2();
    if let Some(profile) = account::current() {
        return row.child(format!("Signed in as {}", profile.name)).child(
            Button::new("sign-out")
                .small()
                .label("Sign out")
                .on_click(|_, window, cx| {
                    if let Err(error) = account::sign_out() {
                        ui::fail(&format!("{error:#}"), window, cx);
                    }
                    window.refresh();
                }),
        );
    }
    if account::client().is_none() {
        return row.child(ui::note(
            "Signing in is not available in this version yet: Microsoft and Mojang have to accept \
             Grindstone IDE first.",
            cx,
        ));
    }
    row.child(
        Button::new("sign-in")
            .small()
            .label("Sign in with Microsoft…")
            .on_click(|_, window, cx| sign_in(window, cx)),
    )
}

/// The password is typed on Microsoft's website, in the browser.
fn sign_in(window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let invitation = cx.background_spawn(async { account::invite() }).await;
            let invitation = match invitation {
                Ok(invitation) => invitation,
                Err(error) => {
                    let _ = cx.update(|window, cx| ui::fail(&format!("{error:#}"), window, cx));
                    return;
                }
            };
            let cancel = Arc::new(AtomicBool::new(false));
            let (stop, shown) = (cancel.clone(), invitation.clone());
            let _ = cx.update(|window, cx| {
                window.open_alert_dialog(cx, move |dialog, _, cx| {
                    let (page, stop) = (shown.verification_uri.clone(), stop.clone());
                    dialog
                        .title("Sign in with Microsoft")
                        .ok_text("Cancel")
                        .child(
                            v_flex()
                                .gap_3()
                                .child(ui::note(
                                    "Open the page and type this code. This window closes once it \
                                     is done.",
                                    cx,
                                ))
                                .child(div().text_xl().child(shown.user_code.clone()))
                                .child(
                                    h_flex().child(
                                        Button::new("open-sign-in")
                                            .primary()
                                            .small()
                                            .label("Open Microsoft's page")
                                            .on_click(move |_, _, cx| cx.open_url(&page)),
                                    ),
                                ),
                        )
                        .on_close(move |_, _, _| stop.store(true, Ordering::Relaxed))
                });
            });
            let waiting = cancel.clone();
            let result = cx
                .background_spawn(async move { account::wait(&invitation, &waiting) })
                .await;
            let was_closed = cancel.load(Ordering::Relaxed);
            let _ = cx.update(|window, cx| {
                if !was_closed {
                    window.close_dialog(cx);
                }
                match result {
                    Ok(profile) => {
                        ui::inform(format!("Signed in as {}", profile.name), window, cx);
                    }
                    Err(_) if was_closed => {}
                    Err(error) => ui::fail(&format!("{error:#}"), window, cx),
                }
                window.refresh();
            });
        })
        .detach();
}
