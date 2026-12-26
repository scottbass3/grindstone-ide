//! The Changes view: what git and the game changed. Its layout follows the git panel of Zed.

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _, DropdownButton},
    checkbox::Checkbox,
    diff::{Diff, DiffState},
    h_flex,
    input::Textarea,
    list::ListItem,
    menu::PopupMenuItem,
    notification::Notification,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _, SharedString,
    Styled as _, Task, Window, div, uniform_list,
};
use grindstone_engine::{
    git::{Change, Commit, Repository, Staged, Status, Update},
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
    /// Files to stage together.
    Section(&'static str, Staged, Vec<String>),
    /// With whether it can be staged.
    Changed(Change, bool),
    Game(Difference),
    GameMod(String),
    ShowUnknown(usize),
    Unknown(String),
    Commit(Commit),
}

/// Contacts with the remote.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Contact {
    Fetch,
    Pull,
    Push,
    Publish,
}

fn all_staged(changes: &[&Change]) -> Staged {
    let is_all = |staged: Staged| changes.iter().all(|change| change.staged == staged);
    match () {
        () if is_all(Staged::No) => Staged::No,
        () if is_all(Staged::Yes) => Staged::Yes,
        () => Staged::Partly,
    }
}

impl Ide {
    fn can_commit(&self) -> bool {
        let changes = &self.now.changes;
        // What is being staged has to be in the commit.
        self.staging == 0
            && !changes.iter().any(|c| c.status == Status::Conflict)
            && changes.iter().any(|c| c.tracked || c.staged != Staged::No)
    }

    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.now.merging || !self.can_commit() {
            return;
        }
        let mut message = self.message.read(cx).value().to_string();
        if message.trim().is_empty() {
            message = summary::message(&self.now.next);
        }
        self.save_all(window, cx);
        let repository = Repository::new(&self.project.root);
        ui::run(
            self,
            "Committing",
            window,
            cx,
            move |_| repository.commit(&message),
            |this, (), window, cx| {
                this.message
                    .update(cx, |input, cx| input.set_value("", window, cx));
                this.refresh(false, window, cx);
            },
        );
    }

    fn uncommit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repository = Repository::new(&self.project.root);
        ui::run(
            self,
            "Undoing the commit",
            window,
            cx,
            move |_| repository.uncommit(),
            |this, message, window, cx| {
                this.message.update(cx, |input, cx| {
                    if input.value().trim().is_empty() {
                        input.set_value(message, window, cx);
                    }
                });
                this.refresh(false, window, cx);
            },
        );
    }

    fn stage(
        &mut self,
        paths: Vec<String>,
        stage: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Shown at once: reading a large pack again takes a moment.
        let is_pack_too = paths.iter().any(|path| is_pack(path));
        let mut changes = (*self.now.changes).clone();
        for change in &mut changes {
            if paths.contains(&change.path) || is_pack_too && is_pack(&change.path) {
                change.staged = if stage { Staged::Yes } else { Staged::No };
            }
        }
        self.now.changes = Rc::new(changes);
        self.staging += 1;
        cx.notify();
        let repository = Repository::new(&self.project.root);
        // Git refuses to change its index twice at the same time.
        let previous = std::mem::replace(&mut self.staged, Task::ready(()));
        self.staged = cx.spawn_in(window, async move |this, cx| {
            previous.await;
            let result = cx
                .background_spawn(async move {
                    match stage {
                        true => repository.stage(&paths),
                        false => repository.unstage(&paths),
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.staging -= 1;
                if let Err(error) = result {
                    ui::fail(&format!("{error:#}"), window, cx);
                }
                this.refresh(false, window, cx);
            });
        });
    }

    /// Runs a git operation that can bring commits.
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
                        let title = format!("{} received", ui::count(count, "commit"));
                        // The job of this operation only ends after this function.
                        cx.defer_in(window, move |this, window, cx| {
                            this.summarize(title, before, Some("HEAD".into()), window, cx);
                        });
                    }
                    Update::Conflicts(paths) => {
                        let message = format!(
                            "Merge conflicts in {}: choose what to keep",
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

    fn contact(&mut self, contact: Contact, window: &mut Window, cx: &mut Context<Self>) {
        let (label, done, operation): (_, _, fn(&Repository) -> anyhow::Result<()>) = match contact
        {
            Contact::Pull => {
                return self.receive(
                    "Pulling",
                    "Already up to date",
                    window,
                    cx,
                    Repository::pull,
                );
            }
            Contact::Publish if self.now.remote.is_none() => {
                return self.publish_branch(window, cx);
            }
            Contact::Fetch => ("Fetching", "Fetched", Repository::fetch),
            Contact::Push => ("Pushing", "Pushed", Repository::push),
            Contact::Publish => ("Publishing the branch", "Published", Repository::push),
        };
        let repository = Repository::new(&self.project.root);
        ui::run(
            self,
            label,
            window,
            cx,
            move |_| operation(&repository),
            move |this, (), window, cx| {
                this.team.unreachable = None;
                ui::inform(done, window, cx);
                this.refresh(false, window, cx);
            },
        );
    }

    fn publish_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "Add a remote",
            "Create an empty repository, for example on GitHub or GitLab, then paste its address. \
             Everyone who can see it will see the project.",
            "git@github.com:team/pack.git",
            String::new(),
            "Publish",
            window,
            cx,
            move |address, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let repository = Repository::new(&this.project.root);
                    ui::run(
                        this,
                        "Publishing the branch",
                        window,
                        cx,
                        move |_| {
                            repository.set_remote(&address)?;
                            repository.push()
                        },
                        |this, (), window, cx| {
                            ui::inform("Published", window, cx);
                            this.refresh(false, window, cx);
                        },
                    );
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
        let (title, description, action) = match change.status {
            Status::Added => (
                format!("Delete {}?", change.path),
                "This file is in no commit: it cannot be brought back.",
                "Delete",
            ),
            _ => (
                format!("Discard the changes to {}?", change.path),
                "The file goes back to the last commit. Your changes to it are lost.",
                "Discard",
            ),
        };
        ui::confirm(title, description, action, window, cx, move |window, cx| {
            let change = change.clone();
            let _ = this.update(cx, |this, cx| {
                this.change_repository(window, cx, move |repository| repository.restore(&change));
            });
        });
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
            if let Err(error) = self.show_conflict(&change.path, window, cx) {
                let message = format!(
                    "This file cannot be merged: {error:#}. Its row has buttons to keep one side"
                );
                ui::fail(&message, window, cx);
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
        let mut rows = Vec::new();
        if now.changes.is_empty() {
            rows.push(Row::Header("No changes to commit".into()));
        }
        let (conflicts, others): (Vec<_>, Vec<_>) = now
            .changes
            .iter()
            .partition(|change| change.status == Status::Conflict);
        if !conflicts.is_empty() {
            rows.push(Row::Header("Conflicts".into()));
            rows.extend(
                conflicts
                    .into_iter()
                    .map(|c| Row::Changed(c.clone(), false)),
            );
        }
        let (tracked, untracked): (Vec<&Change>, Vec<&Change>) =
            others.into_iter().partition(|change| !change.is_new());
        for (name, changes) in [("Tracked", tracked), ("Untracked", untracked)] {
            if !changes.is_empty() {
                let paths = changes.iter().map(|change| change.path.clone()).collect();
                rows.push(match now.merging {
                    true => Row::Header(name.into()),
                    false => Row::Section(name, all_staged(&changes), paths),
                });
                // Without some of its files, a merge would silently undo the work of others.
                let can_stage = !now.merging;
                rows.extend(
                    changes
                        .into_iter()
                        .map(|c| Row::Changed(c.clone(), can_stage)),
                );
            }
        }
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
            rows.push(Row::Header("History".into()));
            rows.extend(now.history.iter().cloned().map(Row::Commit));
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
            .children(self.render_top(cx))
            .child(div().flex_1().min_h_0().child(list))
            .children(self.render_commit(cx))
    }

    fn render_top(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = &self.now;
        if let Some(name) = &self.project.local.variant {
            let text = format!(
                "What you change here goes to variants/{name} in the pack: commit it from the \
                 window of the pack."
            );
            return Some(ui::note(text, cx).flex_none().p_2().into_any_element());
        }
        if now.changes.is_empty() {
            return None;
        }
        let to_stage = now.changes.iter().filter(|c| c.status != Status::Conflict);
        let is_all = to_stage.clone().all(|change| change.staged == Staged::Yes);
        let paths: Vec<String> = to_stage.map(|change| change.path.clone()).collect();
        let (label, command) = match is_all {
            true => ("Unstage all", "git reset"),
            false => ("Stage all", "git add --all"),
        };
        let bar = h_flex()
            .flex_none()
            .p_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .child(ui::count(now.changes.len(), "change")),
            )
            .child(
                Button::new("in-words")
                    .ghost()
                    .xsmall()
                    .label("Summary")
                    .tooltip("What changed in the pack since the last commit, in words")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save_all(window, cx);
                        let title = "Uncommitted changes".into();
                        this.summarize(title, "HEAD".into(), None, window, cx);
                    })),
            )
            .when(!paths.is_empty() && !now.merging, |bar| {
                bar.child(
                    Button::new("stage-all")
                        .xsmall()
                        .label(label)
                        .tooltip(command)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.stage(paths.clone(), !is_all, window, cx);
                        })),
                )
            });
        Some(bar.into_any_element())
    }

    fn render_merge(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let changes = self.now.changes.iter();
        let conflicts = changes.filter(|c| c.status == Status::Conflict).count();
        v_flex()
            .gap_2()
            .child(div().text_sm().child(match conflicts {
                0 => "All conflicts are resolved: commit to conclude the merge.".to_owned(),
                count => format!("Merging: {} to resolve.", ui::count(count, "conflict")),
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("commit-merge")
                            .small()
                            .primary()
                            .label("Commit merge")
                            .disabled(conflicts > 0)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.change_repository(window, cx, Repository::finish_merge);
                            })),
                    )
                    .child(
                        Button::new("abort-merge")
                            .small()
                            .label("Abort merge")
                            .tooltip("git merge --abort")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.change_repository(window, cx, Repository::abort_merge);
                            })),
                    ),
            )
    }

    /// The most useful contact comes first, and the others are in a menu.
    fn render_remote(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let now = &self.now;
        let (ahead, behind) = now.distance;
        let (contact, icon, label, tooltip) = match (now.published, ahead, behind) {
            (false, ..) => (
                Contact::Publish,
                IconName::ArrowUp,
                "Publish branch".to_owned(),
                "git push --set-upstream origin",
            ),
            (_, 0, 0) => (
                Contact::Fetch,
                IconName::Redo2,
                "Fetch".to_owned(),
                "git fetch",
            ),
            (_, _, 0) => (
                Contact::Push,
                IconName::ArrowUp,
                format!("Push ({ahead})"),
                "git push",
            ),
            (_, 0, _) => (
                Contact::Pull,
                IconName::ArrowDown,
                format!("Pull ({behind})"),
                "git pull",
            ),
            _ => (
                Contact::Pull,
                IconName::ArrowDown,
                format!("Pull ({behind}↓ {ahead}↑)"),
                "git pull",
            ),
        };
        let has_remote = now.remote.is_some();
        let ide = cx.entity().downgrade();
        DropdownButton::new("remote")
            .small()
            .button(
                Button::new("contact")
                    .icon(icon)
                    .label(label)
                    .tooltip(tooltip)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.contact(contact, window, cx);
                    })),
            )
            .menu_accessibility_label("Fetch, pull or push")
            .dropdown_menu(move |menu, _, _| {
                let contacts = [
                    ("Fetch", Contact::Fetch),
                    ("Pull", Contact::Pull),
                    ("Push", Contact::Push),
                ];
                contacts.into_iter().fold(menu, |menu, (label, contact)| {
                    let ide = ide.clone();
                    menu.item(PopupMenuItem::new(label).disabled(!has_remote).on_click(
                        move |_, window, cx| {
                            let _ = ide.update(cx, |ide, cx| ide.contact(contact, window, cx));
                        },
                    ))
                })
            })
    }

    fn render_commit(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = &self.now;
        if self.project.local.variant.is_some() {
            return None;
        }
        let footer = v_flex()
            .flex_none()
            .p_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border);
        if now.merging {
            return Some(footer.child(self.render_merge(cx)).into_any_element());
        }
        let suggestion = summary::message(&now.next);
        let is_empty = self.message.read(cx).value().trim().is_empty();
        let has_staged = now.changes.iter().any(|c| c.staged != Staged::No);
        let (label, command) = match has_staged {
            true => ("Commit", "git commit (Ctrl+Enter)"),
            false => ("Commit tracked", "git commit --all (Ctrl+Enter)"),
        };
        let branch = Button::new("branches")
            .ghost()
            .small()
            .icon(IconName::Network)
            .label(now.branch.clone())
            .accessibility_label("Branches")
            .tooltip("Branches")
            .on_click(cx.listener(|this, _, window, cx| {
                this.show("branches", Content::Branches, window, cx);
            }));
        let footer = footer
            .children(self.team.unreachable.clone().map(|reason| {
                ui::note(format!("The last fetch failed: {reason}"), cx)
                    .text_xs()
                    .line_clamp(3)
            }))
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().min_w_0().overflow_hidden().child(branch))
                    .child(self.render_remote(cx)),
            )
            .child(Textarea::new(&self.message).aria_label("Commit message"))
            .when(is_empty && !suggestion.is_empty(), |this| {
                this.child(
                    ui::note(format!("If left empty: “{suggestion}”"), cx)
                        .text_xs()
                        .line_clamp(2),
                )
            })
            .child(
                Button::new("commit")
                    .small()
                    .primary()
                    .label(label)
                    .tooltip(command)
                    .disabled(!self.can_commit())
                    .on_click(cx.listener(|this, _, window, cx| this.commit(window, cx))),
            )
            .when_some(now.history.first(), |footer, last| {
                footer.child(
                    h_flex()
                        .gap_2()
                        .child(
                            ui::note(last.message.clone(), cx)
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                        )
                        .when(now.can_uncommit, |row| {
                            row.child(
                                Button::new("uncommit")
                                    .ghost()
                                    .xsmall()
                                    .label("Uncommit")
                                    .tooltip("git reset --soft HEAD^")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.uncommit(window, cx);
                                    })),
                            )
                        }),
                )
            });
        Some(footer.into_any_element())
    }
}

/// Keys that can be ignored in one click.
const IGNORED_SHOWN: usize = 6;
const DELETED: &str = "D";

/// Conflicts in the list of mods are resolved mod by mod, in both files at once.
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
    let line = |mark: &'static str, color, text: &str| {
        h_flex()
            .w_full()
            .gap_2()
            .text_sm()
            .child(div().w_4().flex_none().text_color(color).child(mark))
            .child(div().flex_1().min_w_0().truncate().child(text.to_owned()))
    };
    let muted = cx.theme().muted_foreground;
    // The name matters more than its folder when there is little room.
    let file = |mark: &'static str, color, path: &str| {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let is_deleted = mark == DELETED;
        h_flex()
            .w_full()
            .gap_2()
            .text_sm()
            .child(div().w_4().flex_none().text_color(color).child(mark))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .truncate()
                            .when(is_deleted, |name| name.line_through())
                            .child(name.to_owned()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(folder.to_owned()),
                    ),
            )
    };
    /// The box that stages files.
    fn stage(
        id: (&'static str, usize),
        label: String,
        staged: Staged,
        paths: Vec<String>,
        ide: &Entity<Ide>,
    ) -> Checkbox {
        let ide = ide.clone();
        Checkbox::new(id)
            .accessibility_label(label)
            .checked(staged == Staged::Yes)
            .indeterminate(staged == Staged::Partly)
            .on_change(move |_, window, cx| {
                cx.stop_propagation();
                ide.update(cx, |ide, cx| {
                    ide.stage(paths.clone(), staged != Staged::Yes, window, cx);
                });
            })
    }
    let item = |path: &str| {
        ListItem::new(ix)
            .accessibility_label(path.to_owned())
            .w_full()
            .h_7()
            .py_0()
            .px_2()
    };
    let (danger, success, warning) = (cx.theme().danger, cx.theme().success, cx.theme().warning);
    match row {
        Row::Header(text) => ui::header(text.clone(), cx).px_2().into_any_element(),
        Row::Section(name, staged, paths) => h_flex()
            .h_7()
            .px_2()
            .gap_2()
            .child(stage(
                ("stage-section", ix),
                format!("Stage {}", name.to_lowercase()),
                *staged,
                paths.clone(),
                ide,
            ))
            .child(ui::header(*name, cx))
            .into_any_element(),
        Row::Commit(commit) => {
            let text = format!("{} · {} · {}", commit.date, commit.message, commit.author);
            let (ide, commit) = (ide.clone(), commit.clone());
            item(&text)
                .child(line("·", muted, &text))
                .on_click(move |_, window, cx| {
                    ide.update(cx, |ide, cx| ide.show_commit(&commit, window, cx));
                })
                .into_any_element()
        }
        Row::Changed(change, can_stage) => {
            let (mark, color) = match change.status {
                Status::Conflict => ("!", danger),
                Status::Added if change.tracked => ("A", success),
                Status::Added => ("?", success),
                Status::Modified => ("M", warning),
                Status::Deleted => (DELETED, danger),
            };
            let path = change.path.strip_prefix("content/").unwrap_or(&change.path);
            let row = file(mark, color, path).map(|row| {
                if is_pack(&change.path) && change.status == Status::Conflict {
                    return row.child(ui::note("choose mod by mod", cx));
                }
                if change.status != Status::Conflict {
                    let discard = match change.status {
                        Status::Added => "Delete this file",
                        _ => "Discard changes",
                    };
                    return row.child(button(
                        ("discard", ix),
                        IconName::Undo2,
                        discard,
                        ide,
                        change,
                        Ide::restore,
                    ));
                }
                let ours = button(
                    ("ours", ix),
                    IconName::User,
                    "Use ours",
                    ide,
                    &change.path,
                    |ide, path, window, cx| {
                        ide.change_repository(window, cx, move |repository| {
                            repository.choose(&path, true)
                        });
                    },
                );
                let theirs = button(
                    ("theirs", ix),
                    IconName::Globe,
                    "Use theirs",
                    ide,
                    &change.path,
                    |ide, path, window, cx| {
                        ide.change_repository(window, cx, move |repository| {
                            repository.choose(&path, false)
                        });
                    },
                );
                row.child(ours).child(theirs)
            });
            let row = h_flex()
                .w_full()
                .gap_2()
                .when(*can_stage, |row| {
                    row.child(stage(
                        ("stage", ix),
                        format!("Stage {path}"),
                        change.staged,
                        vec![change.path.clone()],
                        ide,
                    ))
                })
                .child(div().flex_1().min_w_0().child(row));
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
                (_, Kind::Added) => ("A", success),
                (_, Kind::Modified) => ("M", warning),
                (_, Kind::Deleted) => (DELETED, danger),
            };
            let row = file(mark, color, &difference.path)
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
            .child(file("A", success, path).child(button(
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
                file("?", muted, path)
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
