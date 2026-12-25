//! Pages that launch the game in a throwaway instance: default configs, and the search
//! for the mod that causes a problem.

use std::{
    collections::BTreeMap,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui_kit::component::{
    Disableable as _, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    list::ListItem,
    radio::Radio,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, Styled as _, WeakEntity, Window, div,
    uniform_list,
};
use grindstone_engine::{
    bisect::{self, Next, Search, Symptom, Verdict},
    defaults::{self, Origin},
    launcher::Launcher,
    project::Project,
};

use crate::{
    game::play_offline,
    ide::{Content, Ide},
    ui::{self, Job, Worker},
};

/// Trials take long: they do not prevent working on the project meanwhile.
pub struct Trials {
    ide: WeakEntity<Ide>,
    pub job: Option<Job>,
    cancel: Arc<AtomicBool>,
    pub search: Option<Search>,
    question: Option<String>,
    symptom: Symptom,
    content: bool,
}

impl Worker for Trials {
    fn job(&mut self) -> &mut Option<Job> {
        &mut self.job
    }
}

impl Trials {
    pub fn new(ide: WeakEntity<Ide>, project: &Project) -> Self {
        Self {
            ide,
            job: None,
            cancel: Arc::default(),
            search: Search::load(project),
            question: None,
            symptom: Symptom::Startup,
            content: true,
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        cx.notify();
    }

    /// Saves the files being edited: the throwaway instance gets a copy of the project.
    fn project(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Project> {
        self.ide
            .update(cx, |ide, cx| {
                ide.save_all(window, cx);
                ide.project.clone()
            })
            .ok()
    }

    pub fn generate_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::confirm(
            "Launch the game twice?",
            "The mods write their configs in a throwaway instance, without yours. The window of \
             the game opens and closes by itself. This takes several minutes, and as much memory \
             as the game. If the game asks a question before opening the world, answer it.",
            "Launch",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| this.start_generation(window, cx));
            },
        );
    }

    fn start_generation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project(window, cx) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        ui::run(
            self,
            "Finding the default configs",
            window,
            cx,
            move |progress| {
                let store = grindstone_engine::store::Store::open();
                let launcher = Launcher::open()?;
                defaults::generate(
                    &project,
                    &store,
                    launcher,
                    &play_offline(),
                    &cancel,
                    progress,
                )
            },
            |this, made, window, cx| {
                let mut message = format!("{} written by the mods", ui::count(made.files, "file"));
                if !made.world {
                    message += ". The world did not open: some mods may have more configs";
                }
                ui::inform(message, window, cx);
                let _ = this
                    .ide
                    .update(cx, |ide, cx| ide.refresh(false, window, cx));
            },
        );
    }

    fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(jars) = self.ide.read_with(cx, |ide, _| ide.now.jars.clone()) else {
            return;
        };
        let Some(project) = self.project(window, cx) else {
            return;
        };
        let search = Search::new(&project, &jars, self.symptom, self.content);
        match search.and_then(|search| search.save(&project).map(|()| search)) {
            Ok(search) => self.search = Some(search),
            Err(error) => return ui::fail(&format!("{error:#}"), window, cx),
        }
        self.launch(window, cx);
    }

    /// Launches again and again until the end, or until the user has to answer.
    fn launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(mut search), Some(project)) = (self.search.clone(), self.project(window, cx))
        else {
            return;
        };
        self.question = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        ui::run(
            self,
            "Launching with fewer mods",
            window,
            cx,
            move |progress| {
                let store = grindstone_engine::store::Store::open();
                let launcher = Launcher::open()?;
                let verdict = search.launch(
                    &project,
                    &store,
                    launcher,
                    &play_offline(),
                    &cancel,
                    progress,
                )?;
                let question = match verdict {
                    Verdict::Told => None,
                    Verdict::Ask(question) => Some(question),
                };
                search.save(&project)?;
                Ok((search, question))
            },
            |this, (search, question), window, cx| {
                let goes_on = question.is_none() && matches!(search.next(), Next::Try(_));
                this.search = Some(search);
                this.question = question;
                if goes_on {
                    // The job of this launch only ends after this function.
                    cx.defer_in(window, |this, window, cx| this.launch(window, cx));
                } else {
                    ui::inform("The search for the culprit needs you", window, cx);
                }
            },
        );
    }

    fn change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Search),
    ) {
        self.question = None;
        if let (Some(search), Some(project)) = (&mut self.search, self.ide.upgrade()) {
            change(search);
            if let Err(error) = search.save(&project.read(cx).project) {
                ui::fail(&format!("{error:#}"), window, cx);
            }
        }
        cx.notify();
    }

    fn answer(&mut self, happens: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        self.change(window, cx, |search| search.answer(happens));
        let goes_on = matches!(self.search.as_ref().map(Search::next), Some(Next::Try(_)));
        if goes_on {
            self.launch(window, cx);
        }
    }

    fn forget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.question = None;
        self.search = None;
        if let Some(ide) = self.ide.upgrade()
            && let Err(error) = Search::forget(&ide.read(cx).project)
        {
            ui::fail(&format!("{error:#}"), window, cx);
        }
        cx.notify();
    }

    fn render_job(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let job = self.job.as_ref()?;
        let is_stopping = self.cancel.load(Ordering::Relaxed);
        Some(
            h_flex()
                .gap_3()
                .child(div().flex_1().min_w_0().text_sm().child(job.render()))
                .child(
                    Button::new("cancel-trial")
                        .small()
                        .label(if is_stopping { "Stopping…" } else { "Stop" })
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                )
                .into_any_element(),
        )
    }

    fn render_choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let symptoms = Symptom::ALL.into_iter().map(|symptom| {
            Radio::new(symptom.label())
                .label(symptom.label())
                .checked(self.symptom == symptom)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.symptom = symptom;
                    cx.notify();
                }))
        });
        let symptoms: Vec<_> = symptoms.collect();
        v_flex()
            .gap_3()
            .child("When does the problem happen?")
            .child(v_flex().items_start().gap_2().children(symptoms))
            .child(
                Checkbox::new("with-content")
                    .label("With the scripts and configs of the pack")
                    .checked(self.content)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.content = *checked;
                        cx.notify();
                    })),
            )
            .child(
                h_flex().child(
                    Button::new("begin")
                        .primary()
                        .label("Launch the game to search")
                        .on_click(cx.listener(|this, _, window, cx| this.begin(window, cx))),
                ),
            )
            .into_any_element()
    }

    fn render_search(&self, search: &Search, cx: &mut Context<Self>) -> AnyElement {
        let page = v_flex().gap_3().child(ui::note(
            format!(
                "{} · {} done",
                search.symptom.label(),
                ui::count_as(search.launches_done(), "launch", "launches")
            ),
            cx,
        ));
        let page = match (&self.question, search.next()) {
            _ if self.job.is_some() => page,
            (Some(question), _) => {
                page.child(question.clone()).child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("yes").primary().label("It happened").on_click(
                            cx.listener(|this, _, window, cx| this.answer(Some(true), window, cx)),
                        ))
                        .child(
                            Button::new("no")
                                .primary()
                                .label("It did not happen")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.answer(Some(false), window, cx)
                                })),
                        )
                        .child(Button::new("unsure").label("I cannot tell").on_click(
                            cx.listener(|this, _, window, cx| this.answer(None, window, cx)),
                        ))
                        .child(
                            Button::new("again").label("Launch again").on_click(
                                cx.listener(|this, _, window, cx| this.launch(window, cx)),
                            ),
                        ),
                )
            }
            (None, Next::Try(mods)) => page
                .child(format!(
                    "Next: launch with {}. At most {} left if a single mod is the cause.",
                    ui::count(mods.len(), "mod"),
                    ui::count_as(search.launches_left(), "launch", "launches"),
                ))
                .child(
                    h_flex().child(
                        Button::new("next-launch")
                            .primary()
                            .label("Launch")
                            .on_click(cx.listener(|this, _, window, cx| this.launch(window, cx))),
                    ),
                ),
            (None, Next::Found(keys)) => {
                let title = match keys.len() {
                    1 => "The problem comes from this mod:",
                    _ => "The problem needs these mods together:",
                };
                page.child(self.render_culprits(title, keys, cx))
            }
            (None, Next::Among(keys)) => {
                let title = "The problem comes from one of these mods. The launches could not \
                             tell them apart:";
                page.child(self.render_culprits(title, keys, cx))
            }
            (None, Next::NotAMod) => page.child(
                "The problem happens even without any mod. Look at the scripts, the configs, or \
                 the game itself: this search can start again without them.",
            ),
            (None, Next::NotReproduced) => page.child(
                "The problem does not happen in a new instance, with every mod. It may come from \
                 a world, or from personal settings of your own instance.",
            ),
        };
        page.when(self.job.is_none(), |page| {
            page.child(
                h_flex()
                    .gap_2()
                    .when(search.launches_done() > 0, |this| {
                        this.child(
                            Button::new("undo-answer")
                                .small()
                                .label("Take back the last answer")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.change(window, cx, Search::undo);
                                })),
                        )
                    })
                    .child(
                        Button::new("forget")
                            .small()
                            .label("Start over")
                            .on_click(cx.listener(|this, _, window, cx| this.forget(window, cx))),
                    ),
            )
        })
        .into_any_element()
    }

    fn render_culprits(
        &self,
        title: &'static str,
        keys: Vec<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let names = self
            .ide
            .read_with(cx, |ide, _| bisect::names(&ide.project, &keys))
            .ok()
            .and_then(Result::ok)
            .unwrap_or_else(|| keys.clone());
        let enabled = |key: &str| {
            let ide = self.ide.upgrade();
            ide.is_some_and(|ide| ide.read(cx).project.is_enabled(key))
        };
        let rows = keys
            .into_iter()
            .map(|key| (enabled(&key), key))
            .collect::<Vec<_>>()
            .into_iter()
            .zip(names)
            .enumerate()
            .map(|(ix, ((enabled, key), name))| {
                let disabled = key.clone();
                h_flex()
                    .gap_2()
                    .child(div().font_semibold().child(name))
                    .child(
                        Button::new(("culprit", ix))
                            .small()
                            .label("Details")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let _ = this.ide.update(cx, |ide, cx| {
                                    ide.show(&key, Content::Mod, window, cx);
                                });
                            })),
                    )
                    .child(
                        Button::new(("disable-culprit", ix))
                            .small()
                            .label(if enabled {
                                "Disable this mod"
                            } else {
                                "Disabled"
                            })
                            .disabled(!enabled)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let _ = this.ide.update(cx, |ide, cx| {
                                    ide.set_disabled(disabled.clone(), true, window, cx);
                                });
                            })),
                    )
            });
        let rows: Vec<_> = rows.collect();
        v_flex()
            .gap_2()
            .child(title)
            .children(rows)
            .into_any_element()
    }
}

/// Page of the search for a culprit.
impl gpui_kit::Render for Trials {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .child(div().text_xl().font_semibold().child("Find the culprit"))
            .child(ui::note(
                "The game is launched several times in a throwaway instance, each time with half \
                 of the mods left to check. Your own instance and your worlds are not used. The \
                 window of the game opens each time.",
                cx,
            ))
            .child(match &self.search {
                Some(search) => self.render_search(search, cx),
                None if self.job.is_some() => div().into_any_element(),
                None => self.render_choice(cx),
            })
            .children(self.render_job(cx))
            .overflow_y_scrollbar()
    }
}

enum Row {
    Header(String),
    File(String, Origin),
    Unstable(String, String),
}

impl Ide {
    pub fn open_trials(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show("culprit", Content::Culprit, window, cx);
    }

    fn compare_with_default(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reference) = &self.now.reference else {
            return;
        };
        match reference.patch(&self.project, path) {
            Ok(patch) => self.show_patch(&format!("content/{path}"), &patch, None, window, cx),
            Err(error) => ui::fail(&format!("{error:#}"), window, cx),
        }
    }

    fn remove_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths: Vec<String> = self
            .now
            .origins
            .iter()
            .filter(|(_, origin)| **origin == Origin::Default)
            .map(|(path, _)| path.clone())
            .collect();
        let this = cx.weak_entity();
        ui::confirm(
            format!(
                "Remove {} from the project?",
                ui::count(paths.len(), "file")
            ),
            "They are exactly what the mods write by themselves: the game will create them again. \
             The project then only contains what you decided. Until you save a version, they can \
             be brought back from Changes.",
            "Remove",
            window,
            cx,
            move |window, cx| {
                let paths = paths.clone();
                let _ = this.update(cx, |this, cx| {
                    this.change_mods(
                        "Removing the default configs",
                        window,
                        cx,
                        move |project, _, _| {
                            for path in &paths {
                                std::fs::remove_file(project.content().join(path))?;
                            }
                            Ok(())
                        },
                        |_, (), _, _| {},
                    );
                });
            },
        );
    }

    pub fn ignore(
        &mut self,
        path: String,
        keys: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_rules(
            vec![(path.clone(), keys)],
            window,
            cx,
            move |this, window, cx| {
                this.reopen_difference(&path, window, cx);
            },
        );
    }

    /// Without keys, the whole file is ignored.
    fn change_rules(
        &mut self,
        rules: Vec<(String, Vec<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.change_mods(
            "Updating what is ignored",
            window,
            cx,
            move |project, _, _| {
                for (path, keys) in rules {
                    if keys.is_empty() && !project.rules.ignored.contains(&path) {
                        project.rules.ignored.push(path);
                        continue;
                    }
                    for key in keys {
                        project.rules.ignore_key(&path, &key);
                    }
                }
                project.save_rules()
            },
            |this, (), window, cx| done(this, window, cx),
        );
    }

    pub fn render_defaults(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let trials = self.trials.read(cx);
        let job =
            trials.job.as_ref().map(|job| {
                h_flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().text_sm().child(job.render()))
                    .child(Button::new("stop-defaults").small().label("Stop").on_click(
                        cx.listener(|this, _, _, cx| {
                            this.trials.update(cx, |trials, cx| trials.stop(cx));
                        }),
                    ))
            });
        let is_busy = job.is_some();
        let generate = |label: &'static str| {
            Button::new("generate")
                .small()
                .label(label)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.trials
                        .update(cx, |trials, cx| trials.generate_defaults(window, cx));
                }))
        };
        let head = v_flex().flex_none().p_6().pb_3().gap_3().child(
            div()
                .text_xl()
                .font_semibold()
                .child("Where the configs come from"),
        );
        let Some(reference) = &self.now.reference else {
            return v_flex()
                .size_full()
                .child(
                    head.child(ui::note(
                        "Every mod writes its configs by itself. Knowing these defaults tells what \
                         you really customized, what is only there because a mod wrote it, and \
                         what was left by a mod that is gone.",
                        cx,
                    ))
                    .when(!is_busy, |this| {
                        this.child(
                            h_flex().child(generate("Find the defaults of my mods…").primary()),
                        )
                    })
                    .children(job),
                )
                .into_any_element();
        };
        let mut groups: [BTreeMap<String, Origin>; 3] = Default::default();
        for (path, origin) in self.now.origins.iter() {
            let group = match origin {
                Origin::Customized(_) => 0,
                Origin::Unexpected => 1,
                Origin::Default => 2,
            };
            groups[group].insert(path.clone(), *origin);
        }
        let unstable = self.now.unstable.clone();
        let identical = groups[2].len();
        let titles = [
            "Customized",
            "Written by no mod of the pack: made by you, or left by a mod that is gone",
            "Exactly as the mods write them",
        ];
        let mut rows = Vec::new();
        if !unstable.is_empty() {
            rows.push(Row::Header(format!(
                "Values that changed between two launches ({})",
                unstable.len()
            )));
            rows.extend(
                unstable
                    .iter()
                    .map(|(path, key)| Row::Unstable(path.clone(), key.clone())),
            );
        }
        for (title, group) in titles.into_iter().zip(groups) {
            if !group.is_empty() {
                rows.push(Row::Header(format!("{title} ({})", group.len())));
                rows.extend(
                    group
                        .into_iter()
                        .map(|(path, origin)| Row::File(path, origin)),
                );
            }
        }
        let (rows, ide) = (Rc::new(rows), cx.entity());
        let list = uniform_list("origins", rows.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let (path, detail, is_customized) = match &rows[ix] {
                        Row::Header(text) => {
                            return ui::header(text.clone(), cx).px_6().into_any_element();
                        }
                        Row::Unstable(path, key) => (path.clone(), key.clone(), false),
                        Row::File(path, origin) => {
                            let detail = match origin {
                                Origin::Customized(Some(count)) => ui::count(*count, "value"),
                                _ => String::new(),
                            };
                            let is_customized = matches!(origin, Origin::Customized(_));
                            (path.clone(), detail, is_customized)
                        }
                    };
                    let ide = ide.clone();
                    ListItem::new(ix)
                        .accessibility_label(format!("{path} {detail}"))
                        .w_full()
                        .h_7()
                        .py_0()
                        .px_6()
                        .child(
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .child(div().min_w_0().truncate().child(path.clone()))
                                .child(ui::note(detail, cx)),
                        )
                        .on_click(move |_, window, cx| {
                            ide.update(cx, |ide, cx| {
                                if is_customized {
                                    ide.compare_with_default(&path, window, cx);
                                } else {
                                    ide.open(&format!("content/{path}"), None, window, cx);
                                }
                            });
                        })
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .size_full();
        let mut remarks = Vec::new();
        if reference.outdated {
            remarks.push("The mods changed since: some defaults may differ.");
        }
        if !unstable.is_empty() {
            remarks.push(
                "An ignored value no longer goes from the project to the game, nor back: keep \
                 those that you decide yourself.",
            );
        }
        if !reference.has_world() {
            remarks.push("No world was opened: some configs may be missing from the comparison.");
        }
        let rules: BTreeMap<String, Vec<String>> =
            unstable
                .iter()
                .fold(BTreeMap::new(), |mut rules, (path, key)| {
                    rules
                        .entry(path.clone())
                        .or_insert_with(Vec::new)
                        .push(key.clone());
                    rules
                });
        let head = head
            .children(remarks.into_iter().map(|remark| ui::note(remark, cx)))
            .when(!is_busy, |this| {
                this.child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .when(!rules.is_empty(), |this| {
                            this.child(
                                Button::new("ignore-unstable")
                                    .small()
                                    .icon(IconName::EyeOff)
                                    .label("Ignore the values that change by themselves")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let rules = rules.clone().into_iter().collect();
                                        this.change_rules(rules, window, cx, |_, _, _| {});
                                    })),
                            )
                        })
                        .when(identical > 0, |this| {
                            this.child(
                                Button::new("remove-defaults")
                                    .small()
                                    .label("Remove those that are as the mods write them…")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.remove_defaults(window, cx);
                                    })),
                            )
                        })
                        .child(generate("Find them again…")),
                )
            })
            .children(job);
        v_flex()
            .size_full()
            .child(head)
            .child(div().flex_1().min_h_0().child(list))
            .into_any_element()
    }
}
