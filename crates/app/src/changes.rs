//! The Changes view: what is not saved yet, and what comes from the game.

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffState},
    h_flex,
    input::Input,
    list::ListItem,
    notification::Notification,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, IntoElement, ParentElement as _, SharedString, Styled as _,
    Window, div, uniform_list,
};
use grindstone_engine::{
    git::{Change, Repository, SavedVersion, Status, Update},
    launcher::Launcher,
    mods,
    project::{LOCK, MANIFEST, Project},
    run::Instance,
    summary,
    sync::{Difference, Kind, Side, Sync},
};

use crate::{
    ide::{Content, Ide, SideView},
    ui,
};

enum Row {
    Header(SharedString),
    Saved(Change),
    Game(Difference),
    GameMod(String),
    ShowUnknown(usize),
    Unknown(String),
    Version(SavedVersion),
}

impl Ide {
    pub fn save_version(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut message = self.message.read(cx).value().to_string();
        if message.trim().is_empty() {
            message = summary::message(&self.now.unsaved);
        }
        self.save_all(window, cx);
        let repository = Repository::new(&self.project.root);
        let work = move |_: grindstone_engine::Progress| repository.save(&message);
        ui::run(
            self,
            "Saving a version",
            window,
            cx,
            work,
            |this, (), window, cx| {
                this.message
                    .update(cx, |input, cx| input.set_value("", window, cx));
                this.refresh(false, window, cx);
            },
        );
    }

    /// Runs a git operation that can bring changes from the team.
    pub fn receive(
        &mut self,
        label: &'static str,
        done: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        operation: impl FnOnce(&Repository) -> anyhow::Result<Update> + Send + 'static,
    ) {
        self.save_all(window, cx);
        let (root, store) = (self.project.root.clone(), self.store.clone());
        ui::run(
            self,
            label,
            window,
            cx,
            move |progress| {
                let repository = Repository::new(&root);
                let before = repository.head()?;
                let update = operation(&repository)?;
                let project = Project::open(&root);
                let missing = match &project {
                    // Conflict markers can make it unreadable meanwhile.
                    Ok(project) if repository.head()? != before => {
                        mods::fetch(project, &store, progress)?
                    }
                    _ => Vec::new(),
                };
                Ok((update, missing, before))
            },
            move |this, (update, missing, before), window, cx| {
                match update {
                    Update::Nothing => ui::inform(done, window, cx),
                    Update::Received(count) => {
                        let title = format!("{} received", ui::count(count, "version"));
                        // The job of this operation only ends after this function.
                        cx.defer_in(window, move |this, window, cx| {
                            this.summarize(title, before, Some("HEAD".into()), window, cx);
                        });
                    }
                    Update::Conflicts(paths) => {
                        let message = format!(
                            "You and the team both changed the same lines in {}. Choose what to keep",
                            ui::count(paths.len(), "file")
                        );
                        window.push_notification(Notification::warning(message), cx);
                        this.side = SideView::Changes;
                        if let Some(path) = paths.first() {
                            if is_pack(path) {
                                this.show_pack_conflicts(window, cx);
                            } else {
                                // One side may have deleted it: its row then has the choices.
                                let _ = this.show_conflict(path, window, cx);
                            }
                        }
                    }
                }
                if !missing.is_empty() {
                    this.show("missing", Content::Missing(Rc::new(missing)), window, cx);
                }
                this.refresh(true, window, cx);
            },
        );
    }

    fn share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.now.remote.is_some() {
            self.receive("Sharing", "Shared", window, cx, Repository::share);
            return;
        }
        let this = cx.weak_entity();
        ui::ask(
            "Share this project",
            "Create an empty repository, for example on GitHub or GitLab, then paste its address. \
             Everyone who can see it will see the project.",
            "git@github.com:team/pack.git",
            String::new(),
            "Share",
            window,
            cx,
            move |address, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.receive("Sharing", "Shared", window, cx, move |repository| {
                        repository.set_remote(&address)?;
                        repository.share()
                    });
                });
            },
        );
    }

    /// Runs a quick operation on the repository, then shows its effect.
    pub fn change_repository(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        operation: impl FnOnce(&Repository) -> anyhow::Result<()> + Send + 'static,
    ) {
        let repository = Repository::new(&self.project.root);
        let work = move |_: grindstone_engine::Progress| operation(&repository);
        ui::run(
            self,
            "Updating the project",
            window,
            cx,
            work,
            |this, (), window, cx| {
                this.refresh(true, window, cx);
            },
        );
    }

    fn restore(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let description = match change.status {
            Status::Added => "This file is not in any saved version: it will be deleted.",
            _ => "The file goes back to the last saved version. Your changes to it are lost.",
        };
        ui::confirm(
            format!("Undo the changes to {}?", change.path),
            description,
            "Undo",
            window,
            cx,
            move |window, cx| {
                let change = change.clone();
                let _ = this.update(cx, |this, cx| {
                    this.change_repository(window, cx, move |repository| {
                        repository.restore(&change)
                    });
                });
            },
        );
    }

    /// Runs something on the files shared by the project and the instance.
    fn synchronize(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        operation: impl FnOnce(&Sync) -> anyhow::Result<()> + Send + 'static,
    ) {
        let project = self.project.clone();
        ui::run(
            self,
            "Updating files",
            window,
            cx,
            move |_| {
                let instance = Instance::find(&project, &Launcher::open()?)
                    .ok_or_else(|| anyhow::anyhow!("The test instance no longer exists"))?;
                operation(&Sync::new(&project, &instance.game()))
            },
            |this, (), window, cx| this.refresh(true, window, cx),
        );
    }

    fn take(&mut self, paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all(window, cx);
        self.synchronize(window, cx, move |sync| sync.pull(&paths));
    }

    fn discard(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::confirm(
            format!("Keep the project's {path}?"),
            "The version of the game will be replaced and cannot be brought back.",
            "Replace",
            window,
            cx,
            move |window, cx| {
                let paths = vec![path.clone()];
                let _ = this.update(cx, |this, cx| {
                    this.synchronize(window, cx, move |sync| sync.discard(&paths));
                });
            },
        );
    }

    fn take_mod(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let (mut project, store) = (self.project.clone(), self.store.clone());
        ui::run(
            self,
            "Adding the mod to the project",
            window,
            cx,
            move |_| {
                let instance = Instance::find(&project, &Launcher::open()?)
                    .ok_or_else(|| anyhow::anyhow!("The test instance no longer exists"))?;
                let file = Sync::new(&project, &instance.game()).take_mod(&store, &path)?;
                mods::add_known(&mut project, &store, file)?;
                Ok(project)
            },
            |this, project, window, cx| {
                this.project = project;
                this.refresh(true, window, cx);
            },
        );
    }

    fn open_change(&mut self, change: &Change, window: &mut Window, cx: &mut Context<Self>) {
        if change.status == Status::Conflict && is_pack(&change.path) {
            return self.show_pack_conflicts(window, cx);
        }
        if change.status == Status::Conflict {
            if self.show_conflict(&change.path, window, cx).is_err() {
                let message =
                    "This file cannot be merged: keep one side with the buttons of its row";
                ui::fail(message, window, cx);
            }
            return;
        }
        match Repository::new(&self.project.root).patch(change) {
            Ok(patch) => self.show_patch(&change.path, &patch, None, window, cx),
            Err(error) => ui::fail(&format!("{error:#}"), window, cx),
        }
    }

    /// The changes made by the game, with the keys when the format can tell.
    fn difference(&self, path: &str) -> anyhow::Result<(String, Vec<String>)> {
        let instance = Instance::find(&self.project, &Launcher::open()?)
            .ok_or_else(|| anyhow::anyhow!("The test instance no longer exists"))?;
        let game = instance.game();
        let sync = Sync::new(&self.project, &game);
        Ok((sync.patch(path)?, sync.changed_keys(path)?))
    }

    /// Shows what is left to choose in a file, if anything.
    pub fn reopen_difference(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok((patch, keys)) = self.difference(path)
            && !keys.is_empty()
        {
            self.show_patch(path, &patch, Some(keys), window, cx);
        }
    }

    fn open_difference(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.difference(path) {
            Ok((patch, keys)) => self.show_patch(path, &patch, Some(keys), window, cx),
            Err(error) => ui::fail(&format!("{error:#}"), window, cx),
        }
    }

    pub fn render_instance_diff(
        &self,
        path: &str,
        diff: &Entity<DiffState>,
        keys: &Rc<Vec<String>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (take, discard) = (path.to_owned(), path.to_owned());
        let ignore = |id: gpui_kit::ElementId, label: String, keys: Vec<String>| {
            let path = path.to_owned();
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(IconName::EyeOff)
                .label(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_now(this.active, cx);
                    this.ignore(path.clone(), keys.clone(), window, cx);
                }))
        };
        // The others can still be written in rules.toml.
        let ignored = keys
            .iter()
            .take(IGNORED_SHOWN)
            .enumerate()
            .map(|(ix, key)| ignore(("ignore-key", ix).into(), key.clone(), vec![key.clone()]));
        let ignored: Vec<_> = ignored
            .chain([ignore(
                "ignore-file".into(),
                "The whole file".into(),
                Vec::new(),
            )])
            .collect();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .p_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .child("The project is on the left, the game on the right"),
                    )
                    .child(
                        Button::new("discard-diff")
                            .small()
                            .label("Keep the project's")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.discard(discard.clone(), window, cx);
                            })),
                    )
                    .child(
                        Button::new("take-diff")
                            .small()
                            .primary()
                            .label("Take the game's")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.take(vec![take.clone()], window, cx);
                                this.close_now(this.active, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(ui::note(
                        "The game changes it on its own? Never compare:",
                        cx,
                    ))
                    .children(ignored),
            )
            .child(
                div().flex_1().min_h_0().child(
                    Diff::new(diff)
                        .header_visible(false)
                        .soft_wrap(true)
                        .size_full(),
                ),
            )
    }

    fn rows(&self) -> Vec<Row> {
        let now = &self.now;
        let mut rows = vec![Row::Header(match now.changes.len() {
            0 => "Everything is saved".into(),
            1 => "1 file changed since the last version".into(),
            count => format!("{count} files changed since the last version").into(),
        })];
        rows.extend(now.changes.iter().cloned().map(Row::Saved));
        if let Some(instance) = &now.instance {
            let from_game: Vec<_> = instance
                .differences
                .iter()
                .filter(|difference| difference.side != Side::Project)
                .cloned()
                .collect();
            rows.push(Row::Header(
                if from_game.is_empty() && instance.mods.is_empty() {
                    "Nothing changed in the game"
                } else {
                    "Changed in the game"
                }
                .into(),
            ));
            rows.extend(from_game.into_iter().map(Row::Game));
            rows.extend(instance.mods.iter().cloned().map(Row::GameMod));
            if !instance.unknown.is_empty() {
                rows.push(Row::ShowUnknown(instance.unknown.len()));
                if self.show_unknown {
                    rows.extend(instance.unknown.iter().cloned().map(Row::Unknown));
                }
            }
        }
        if !now.history.is_empty() {
            rows.push(Row::Header("Saved versions".into()));
            rows.extend(now.history.iter().cloned().map(Row::Version));
        }
        rows
    }

    pub fn render_changes(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = Rc::new(self.rows());
        let ide = cx.entity();
        let list = uniform_list("changes", rows.len(), move |range, _, cx| {
            range
                .map(|ix| render_row(ix, &rows[ix], &ide, cx))
                .collect::<Vec<_>>()
        })
        .size_full();
        v_flex()
            .size_full()
            .child(self.render_tools(cx))
            .child(div().flex_1().min_h_0().child(list))
    }

    fn render_tools(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let now = &self.now;
        let (to_share, to_get) = now.distance;
        let tools = v_flex()
            .flex_none()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border);
        if let Some(name) = &self.project.local.variant {
            return tools.child(ui::note(
                format!(
                    "What you change here goes to variants/{name} in the pack: save and share it \
                     from the window of the pack."
                ),
                cx,
            ));
        }
        if now.merging {
            let conflicts = now
                .changes
                .iter()
                .filter(|change| change.status == Status::Conflict);
            let conflicts = conflicts.count();
            return tools
                .child(div().text_sm().child(match conflicts {
                    0 => "Every conflict is settled.".to_owned(),
                    1 => "1 file needs a choice between you and the team.".to_owned(),
                    count => format!("{count} files need a choice between you and the team."),
                }))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("finish-merge")
                                .small()
                                .primary()
                                .label("Finish")
                                .disabled(conflicts > 0)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.change_repository(window, cx, Repository::finish_merge);
                                })),
                        )
                        .child(
                            Button::new("cancel-merge")
                                .small()
                                .label("Cancel and go back")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.change_repository(window, cx, Repository::cancel_merge);
                                })),
                        ),
                );
        }
        let suggestion = summary::message(&now.unsaved);
        let is_empty = self.message.read(cx).value().trim().is_empty();
        let branch = Button::new("branches")
            .ghost()
            .xsmall()
            .icon(IconName::Network)
            .label(now.branch.clone())
            .accessibility_label("Branches")
            .tooltip("Branches")
            .on_click(cx.listener(|this, _, window, cx| {
                this.show("branches", Content::Branches, window, cx);
            }));
        tools
            .child(
                h_flex()
                    .gap_2()
                    .child(branch)
                    .when(!now.unsaved.is_empty(), |this| {
                        this.child(
                            Button::new("in-words")
                                .ghost()
                                .xsmall()
                                .label("What changed, in words")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_all(window, cx);
                                    this.summarize(
                                        "Not saved yet".into(),
                                        "HEAD".into(),
                                        None,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    }),
            )
            .child(
                Input::new(&self.message)
                    .small()
                    .aria_label("What did you change?"),
            )
            .when(is_empty && !suggestion.is_empty(), |this| {
                this.child(
                    ui::note(format!("If left empty: “{suggestion}”"), cx)
                        .text_xs()
                        .line_clamp(2),
                )
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("save-version")
                            .small()
                            .primary()
                            .label("Save a version")
                            .disabled(now.changes.is_empty())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_version(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("get")
                            .small()
                            .icon(IconName::ArrowDown)
                            .label(match to_get {
                                0 => "Get".to_owned(),
                                count => format!("Get ({count})"),
                            })
                            .tooltip("Receive what the team shared")
                            .disabled(now.remote.is_none())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.receive(
                                    "Getting",
                                    "Nothing new from the team",
                                    window,
                                    cx,
                                    Repository::get,
                                );
                            })),
                    )
                    .child(
                        Button::new("share")
                            .small()
                            .icon(IconName::ArrowUp)
                            .label(match to_share {
                                0 => "Share".to_owned(),
                                count => format!("Share ({count})"),
                            })
                            .tooltip("Send your saved versions to the team")
                            .on_click(cx.listener(|this, _, window, cx| this.share(window, cx))),
                    ),
            )
            .children(self.team.unreachable.clone().map(|reason| {
                ui::note(
                    format!("The team's changes cannot be seen for now: {reason}"),
                    cx,
                )
                .text_xs()
                .line_clamp(3)
            }))
    }
}

/// Keys that can be ignored in one click.
const IGNORED_SHOWN: usize = 6;

/// The list of mods is settled mod by mod, in both files at once.
pub fn is_pack(path: &str) -> bool {
    path == MANIFEST || path == LOCK
}

fn render_row(ix: usize, row: &Row, ide: &Entity<Ide>, cx: &gpui_kit::App) -> AnyElement {
    /// Calls the view from the button of a row.
    fn button<T: Clone + 'static>(
        id: (&'static str, usize),
        icon: IconName,
        label: &'static str,
        ide: &Entity<Ide>,
        value: &T,
        action: fn(&mut Ide, T, &mut Window, &mut Context<Ide>),
    ) -> Button {
        let (ide, value) = (ide.clone(), value.clone());
        ui::tool(id, icon, label).on_click(move |_, window, cx| {
            cx.stop_propagation();
            ide.update(cx, |ide, cx| action(ide, value.clone(), window, cx));
        })
    }
    let line = |mark: &'static str, color, path: &str| {
        h_flex()
            .w_full()
            .gap_2()
            .text_sm()
            .child(div().w_4().flex_none().text_color(color).child(mark))
            .child(div().flex_1().min_w_0().truncate().child(path.to_owned()))
    };
    let item = |path: &str| {
        ListItem::new(ix)
            .accessibility_label(path.to_owned())
            .w_full()
            .h_7()
            .py_0()
            .px_2()
    };
    let (danger, success, warning) = (cx.theme().danger, cx.theme().success, cx.theme().warning);
    let muted = cx.theme().muted_foreground;
    match row {
        Row::Header(text) => ui::header(text.clone(), cx).px_2().into_any_element(),
        Row::Version(version) => {
            let text = format!(
                "{} · {} · {}",
                version.date, version.message, version.author
            );
            let (ide, version) = (ide.clone(), version.clone());
            item(&text)
                .child(line("·", muted, &text))
                .on_click(move |_, window, cx| {
                    ide.update(cx, |ide, cx| ide.show_version(&version, window, cx));
                })
                .into_any_element()
        }
        Row::Saved(change) => {
            let (mark, color) = match change.status {
                Status::Conflict => ("!", danger),
                Status::Added => ("+", success),
                Status::Modified => ("~", warning),
                Status::Deleted => ("−", danger),
            };
            let path = change.path.strip_prefix("content/").unwrap_or(&change.path);
            let row = line(mark, color, path).map(|row| {
                if is_pack(&change.path) && change.status == Status::Conflict {
                    return row.child(ui::note("choose mod by mod", cx));
                }
                if change.status != Status::Conflict {
                    return row.child(button(
                        ("undo", ix),
                        IconName::Undo2,
                        "Undo",
                        ide,
                        change,
                        Ide::restore,
                    ));
                }
                let keep_mine = button(
                    ("mine", ix),
                    IconName::User,
                    "Keep mine",
                    ide,
                    &change.path,
                    |ide, path, window, cx| {
                        ide.change_repository(window, cx, move |repository| {
                            repository.choose(&path, true)
                        });
                    },
                );
                let keep_theirs = button(
                    ("theirs", ix),
                    IconName::Globe,
                    "Take the team's",
                    ide,
                    &change.path,
                    |ide, path, window, cx| {
                        ide.change_repository(window, cx, move |repository| {
                            repository.choose(&path, false)
                        });
                    },
                );
                row.child(keep_mine).child(keep_theirs)
            });
            let (ide, change) = (ide.clone(), change.clone());
            item(&change.path)
                .child(row)
                .on_click(move |_, window, cx| {
                    ide.update(cx, |ide, cx| ide.open_change(&change, window, cx));
                })
                .into_any_element()
        }
        Row::Game(difference) => {
            let (mark, color) = match (difference.side, difference.kind) {
                (Side::Both, _) => ("!", danger),
                (_, Kind::Added) => ("+", success),
                (_, Kind::Modified) => ("~", warning),
                (_, Kind::Deleted) => ("−", danger),
            };
            let row = line(mark, color, &difference.path)
                .child(button(
                    ("drop", ix),
                    IconName::Undo2,
                    "Keep the project's",
                    ide,
                    &difference.path,
                    Ide::discard,
                ))
                .child(button(
                    ("take", ix),
                    IconName::Check,
                    "Take the game's",
                    ide,
                    &vec![difference.path.clone()],
                    Ide::take,
                ));
            let (ide, path) = (ide.clone(), difference.path.clone());
            item(&difference.path)
                .child(row)
                .on_click(move |_, window, cx| {
                    ide.update(cx, |ide, cx| ide.open_difference(&path, window, cx));
                })
                .into_any_element()
        }
        Row::GameMod(path) => item(path)
            .child(line("+", success, path).child(button(
                ("take-mod", ix),
                IconName::Check,
                "Add this mod to the project",
                ide,
                path,
                Ide::take_mod,
            )))
            .into_any_element(),
        Row::ShowUnknown(count) => {
            let ide = ide.clone();
            let text = format!(
                "{} made by mods or the game",
                ui::count(*count, "other file")
            );
            item(&text)
                .child(line("…", muted, &text))
                .on_click(move |_, _, cx| {
                    ide.update(cx, |ide, cx| {
                        ide.show_unknown = !ide.show_unknown;
                        cx.notify();
                    });
                })
                .into_any_element()
        }
        Row::Unknown(path) => item(path)
            .child(
                line("?", muted, path)
                    .child(button(
                        ("never", ix),
                        IconName::EyeOff,
                        "Never show this file",
                        ide,
                        path,
                        |ide, path, window, cx| ide.ignore(path, Vec::new(), window, cx),
                    ))
                    .child(button(
                        ("take-unknown", ix),
                        IconName::Check,
                        "Add this file to the project",
                        ide,
                        &vec![path.clone()],
                        Ide::take,
                    )),
            )
            .into_any_element(),
    }
}
