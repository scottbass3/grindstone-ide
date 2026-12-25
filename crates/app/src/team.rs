//! Working with others: what changed in words, choices mod by mod, branches and notes.

use std::{collections::BTreeMap, rc::Rc, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, IntoElement, ParentElement as _, SharedString,
    Styled as _, Task, Window, div,
};
use grindstone_engine::{
    git::{self, PackConflict, Repository},
    launcher::Launcher,
    mods,
    summary::{self, Line},
    trial,
};

use crate::{
    ide::{Content, Ide},
    ui,
};

/// Time between two looks at the shared repository.
const CONTACT: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
pub struct Team {
    /// Why the shared repository could not be reached last time.
    pub unreachable: Option<SharedString>,
    /// Sides chosen in the list of mods: `true` for mine.
    choices: BTreeMap<String, bool>,
}

/// What changed between two versions.
pub struct Summary {
    pub title: String,
    pub before: String,
    /// The project's folder when there is none.
    pub after: Option<String>,
    pub lines: Vec<Line>,
}

impl Summary {
    /// Whether it tells what is not saved yet.
    pub fn is_unsaved(&self) -> bool {
        self.before == "HEAD" && self.after.is_none()
    }
}

impl Ide {
    /// Looks regularly at what the team shared, without changing the project.
    pub fn watch_team(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(root) = this.update(cx, |this, _| this.project.root.clone()) else {
                    return;
                };
                let result = cx
                    .background_spawn(async move {
                        let repository = Repository::new(&root);
                        repository.remote().map(|_| repository.look())
                    })
                    .await;
                let updated = this.update_in(cx, |this, window, cx| {
                    let Some(result) = result else { return };
                    this.team.unreachable = result.err().map(|error| format!("{error:#}").into());
                    if this.team.unreachable.is_none() {
                        this.refresh(false, window, cx);
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
                cx.background_executor().timer(CONTACT).await;
            }
        })
    }

    /// Reads in the background what changed, then shows it.
    pub fn summarize(
        &mut self,
        title: String,
        before: String,
        after: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (project, store) = (self.project.clone(), self.store.clone());
        let inspector = self.inspector.clone();
        ui::run(
            self,
            "Comparing versions",
            window,
            cx,
            move |_| {
                let repository = Repository::new(&project.root);
                let lines = summary::compare(
                    &project,
                    &repository,
                    &before,
                    after.as_deref(),
                    &store,
                    &inspector,
                )?;
                Ok(Summary {
                    title,
                    before,
                    after,
                    lines,
                })
            },
            |this, found, window, cx| {
                let path = found.title.clone();
                this.show(&path, Content::Summary(Rc::new(found)), window, cx);
            },
        );
    }

    pub fn show_version(
        &mut self,
        version: &git::SavedVersion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = Repository::new(&self.project.root).before(&version.id);
        let title = format!("{} · {}", version.message, version.author);
        self.summarize(title, before, Some(version.id.clone()), window, cx);
    }

    fn open_line(
        &mut self,
        summary: &Summary,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repository = Repository::new(&self.project.root);
        let patch = match self.now.changes.iter().find(|change| change.path == path) {
            Some(change) if summary.after.is_none() && !change.tracked => repository.patch(change),
            _ => repository.patch_between(&summary.before, summary.after.as_deref(), path),
        };
        match patch {
            Ok(patch) => self.show_patch(path, &patch, None, window, cx),
            Err(error) => ui::fail(&format!("{error:#}"), window, cx),
        }
    }

    pub fn render_summary(
        &self,
        summary: &Rc<Summary>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut topic = None;
        for (ix, line) in summary.lines.iter().enumerate() {
            if topic.replace(line.topic) != Some(line.topic) {
                rows.push(ui::header(line.topic.label(), cx).into_any_element());
            }
            let text = div().flex_1().min_w_0().text_sm().child(line.text.clone());
            let row = h_flex().w_full().gap_2().child(text);
            rows.push(
                row.when_some(line.path.clone(), |row, path| {
                    let summary = summary.clone();
                    row.child(
                        Button::new(("line", ix))
                            .ghost()
                            .xsmall()
                            .label("Details")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_line(&summary, &path, window, cx);
                            })),
                    )
                })
                .into_any_element(),
            );
        }
        let before = summary.before.clone();
        v_flex()
            .size_full()
            .p_6()
            .gap_2()
            .child(div().text_xl().font_semibold().child(summary.title.clone()))
            .when(summary.lines.is_empty(), |this| {
                this.child("Nothing changed in the pack.")
            })
            .children(rows)
            .when(summary.after.is_some(), |this| {
                this.child(
                    h_flex().pt_2().child(
                        Button::new("since")
                            .small()
                            .label("Everything that changed since")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.summarize(
                                    "Changes until now".into(),
                                    before.clone(),
                                    None,
                                    window,
                                    cx,
                                );
                            })),
                    ),
                )
            })
            .overflow_y_scrollbar()
    }

    /// Opens the page to choose, mod by mod, between mine and the team's.
    pub fn show_pack_conflicts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.team.choices.clear();
        match Repository::new(&self.project.root).pack_conflicts(&BTreeMap::new()) {
            Ok(conflicts) if conflicts.is_empty() => self.settle_pack(window, cx),
            Ok(conflicts) => {
                let content = Content::PackConflicts(Rc::new(conflicts));
                self.show("pack", content, window, cx);
            }
            Err(error) => ui::fail(&format!("{error:#}"), window, cx),
        }
    }

    fn settle_pack(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choices = std::mem::take(&mut self.team.choices);
        self.change_repository(window, cx, move |repository| {
            repository.settle_pack(&choices)
        });
        let shown = |tab: &crate::ide::OpenTab| matches!(tab.content, Content::PackConflicts(_));
        if let Some(ix) = self.tabs.iter().position(shown) {
            self.close_now(ix, cx);
        }
    }

    pub fn render_pack_conflicts(
        &self,
        conflicts: &Rc<Vec<PackConflict>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let rows = conflicts.iter().enumerate().map(|(ix, conflict)| {
            let chosen = self.team.choices.get(&conflict.key).copied();
            let side =
                |id: &'static str, label: &'static str, mine: bool, cx: &mut Context<Self>| {
                    let key = conflict.key.clone();
                    Button::new((id, ix))
                        .small()
                        .label(label)
                        .accessibility_label(format!("{label}: {}", conflict.name))
                        .selected(chosen == Some(mine))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.team.choices.insert(key.clone(), mine);
                            cx.notify();
                        }))
                };
            let (mine, theirs) = (
                side("keep-mine", "Keep mine", true, cx),
                side("take-theirs", "Take the team's", false, cx),
            );
            v_flex()
                .w_full()
                .p_3()
                .gap_1()
                .border_1()
                .border_color(cx.theme().border)
                .rounded(cx.theme().radius)
                .child(div().font_semibold().child(conflict.name.clone()))
                .child(ui::note(format!("You {}.", conflict.mine), cx))
                .child(ui::note(format!("The team {}.", conflict.theirs), cx))
                .child(h_flex().gap_2().pt_1().child(mine).child(theirs))
        });
        let rows: Vec<_> = rows.collect();
        let settled = conflicts
            .iter()
            .filter(|conflict| self.team.choices.contains_key(&conflict.key))
            .count();
        let total = conflicts.len();
        v_flex()
            .size_full()
            .p_6()
            .gap_3()
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child("You and the team changed the same mods"),
            )
            .child(ui::note(
                "Every other change to the list of mods, yours and theirs, is already combined.",
                cx,
            ))
            .children(rows)
            .child(
                h_flex().child(
                    Button::new("settle")
                        .primary()
                        .label(format!("Use these choices ({settled} of {total})"))
                        .disabled(settled < total)
                        .on_click(cx.listener(|this, _, window, cx| this.settle_pack(window, cx))),
                ),
            )
            .overflow_y_scrollbar()
    }

    fn new_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "New branch",
            "A branch keeps your work apart from the team's until you bring it in. What you have \
             now follows you there.",
            "new quests",
            String::new(),
            "Create",
            window,
            cx,
            move |name, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.change_repository(window, cx, move |repository| {
                        repository.create_branch(&name).map(|_| ())
                    });
                });
            },
        );
    }

    fn switch_branch(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all(window, cx);
        self.receive(
            "Changing branch",
            "Branch changed",
            window,
            cx,
            move |repository| {
                repository.switch(&branch)?;
                Ok(git::Update::Nothing)
            },
        );
    }

    fn try_branch(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project.clone();
        ui::run(
            self,
            format!("Opening {branch} in its own folder"),
            window,
            cx,
            move |_| trial::open(&project, &branch),
            |_, folder, _, cx| crate::open_window(Some(folder), cx),
        );
    }

    pub fn end_trial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::confirm(
            "Delete this copy?",
            "The copy of the project made to try this branch is deleted, with its instance and \
             the worlds in it. The branch and your own project stay as they are.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let project = this.project.clone();
                    ui::run(
                        this,
                        "Deleting the copy",
                        window,
                        cx,
                        move |_| trial::close(&project, Launcher::open().ok().as_ref()),
                        |_, (), window, _| window.remove_window(),
                    );
                });
            },
        );
    }

    fn combine_branch(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        self.receive(
            "Combining branches",
            "This branch has nothing new",
            window,
            cx,
            move |repository| repository.combine(&branch),
        );
    }

    fn compare_branch(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        let repository = Repository::new(&self.project.root);
        let versions = repository
            .tip(&branch)
            .and_then(|tip| Ok((repository.common(&tip)?, tip)));
        match versions {
            Ok((before, tip)) => {
                let title = format!("What {branch} changes");
                self.summarize(title, before, Some(tip), window, cx);
            }
            Err(error) => ui::fail(&format!("{error:#}"), window, cx),
        }
    }

    pub fn render_branches(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        type Action = fn(&mut Ide, String, &mut Window, &mut Context<Ide>);
        let actions: [(&'static str, Action); 4] = [
            ("What it changes", Ide::compare_branch),
            ("Try it apart", Ide::try_branch),
            ("Bring it in", Ide::combine_branch),
            ("Work on it", Ide::switch_branch),
        ];
        let rows = self.now.branches.iter().enumerate().map(|(ix, branch)| {
            let buttons = actions.into_iter().map(|(label, action)| {
                let name = branch.name.clone();
                Button::new((label, ix))
                    .small()
                    .label(label)
                    .accessibility_label(format!("{label}: {name}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        action(this, name.clone(), window, cx);
                    }))
            });
            let buttons: Vec<_> = buttons.collect();
            let place = if branch.is_local {
                ""
            } else {
                " · from the team"
            };
            h_flex()
                .w_full()
                .py_2()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_semibold().child(branch.name.clone()))
                        .child(ui::note(
                            format!("Last changed {} by {}{place}", branch.date, branch.author),
                            cx,
                        )),
                )
                .map(|row| {
                    if branch.is_current {
                        row.child(ui::note("You are here", cx))
                    } else {
                        row.children(buttons)
                    }
                })
        });
        let rows: Vec<_> = rows.collect();
        v_flex()
            .size_full()
            .p_6()
            .gap_3()
            .child(div().text_xl().font_semibold().child("Branches"))
            .child(ui::note(
                "Each branch is a version of the pack that evolves on its own. “Try it apart” opens \
                 a branch in another window, with its own instance: your work and your worlds are \
                 not touched.",
                cx,
            ))
            .child(
                h_flex().child(
                    Button::new("new-branch")
                        .small()
                        .primary()
                        .icon(IconName::Plus)
                        .label("New branch…")
                        .on_click(cx.listener(|this, _, window, cx| this.new_branch(window, cx))),
                ),
            )
            .children(rows)
            .overflow_y_scrollbar()
    }

    /// `target` is the key of a mod, or a path inside `content`.
    pub fn edit_note(&mut self, target: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let known = self.note_about(&target).unwrap_or_default();
        ui::ask_or_empty(
            "Note",
            "Why it is this way, for you and the team. Leave it empty to remove the note.",
            "Stay on this version until the bug of the next one is fixed",
            known,
            "Keep",
            window,
            cx,
            move |text, window, cx| {
                let target = target.clone();
                let _ = this.update(cx, |this, cx| {
                    this.change_mods(
                        "Keeping the note",
                        window,
                        cx,
                        move |project, _, _| mods::set_note(project, &target, &text),
                        |_, (), _, _| {},
                    );
                });
            },
        );
    }

    pub fn note_about(&self, target: &str) -> Option<String> {
        let manifest = &self.project.manifest;
        match manifest.mods.get(target) {
            Some(entry) => entry.note.clone(),
            None => manifest.notes.get(target).cloned(),
        }
    }

    /// What to know about an open file, above its text.
    pub fn render_file_notes(&self, path: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let inside = path.strip_prefix("content/");
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(author) = self.now.incoming.get(path) {
            rows.push(
                h_flex()
                    .gap_2()
                    .child(ui::row_icon(IconName::TriangleAlert, cx.theme().warning))
                    .child(format!(
                        "{author} shared changes to this file: get them before changing it."
                    ))
                    .into_any_element(),
            );
        }
        if let Some(note) = inside.and_then(|inside| self.note_about(inside)) {
            let target = inside.unwrap_or_default().to_owned();
            rows.push(
                h_flex()
                    .gap_2()
                    .child(ui::row_icon(IconName::Info, cx.theme().info))
                    .child(div().flex_1().min_w_0().child(note))
                    .child(
                        ui::tool("edit-note", IconName::Settings2, "Change this note").on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.edit_note(target.clone(), window, cx);
                            }),
                        ),
                    )
                    .into_any_element(),
            );
        }
        (!rows.is_empty()).then(|| {
            v_flex()
                .flex_none()
                .px_3()
                .py_1()
                .gap_1()
                .text_sm()
                .border_b_1()
                .border_color(cx.theme().border)
                .children(rows)
                .into_any_element()
        })
    }
}
