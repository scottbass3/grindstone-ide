//! Launching the pack, its console and its crashes.

use std::{
    collections::BTreeSet,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::component::{
    ActiveTheme as _, IconName, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    notification::Notification,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ListHorizontalSizingBehavior, ParentElement as _, SharedString, Styled as _, Task,
    UniformListScrollHandle, Window, div, uniform_list,
};
use grindstone_engine::{
    launcher::Launcher,
    log::{Level, Record},
    mods, reload,
    run::{self, Event, Follower, Instance},
    scripts::{self, Said},
    sync::Reload,
};

use crate::{
    ide::{Bottom, Content, Crash, Ide},
    ui,
};

const MAX_LINES: usize = 50_000;

#[derive(Clone)]
struct Line {
    level: Level,
    text: SharedString,
}

pub struct Game {
    /// `None` when the game is not running.
    pub stage: Option<SharedString>,
    /// The game was asked to read the scripts again.
    is_reloading: bool,
    lines: Vec<Line>,
    /// Lines that match the filters.
    shown: Rc<Vec<Line>>,
    longest: usize,
    level: Level,
    filter: Entity<InputState>,
    scroll: UniformListScrollHandle,
    follow: Task<()>,
}

impl Game {
    pub fn new(filter: Entity<InputState>) -> Self {
        Self {
            stage: None,
            is_reloading: false,
            lines: Vec::new(),
            shown: Rc::default(),
            longest: 0,
            level: Level::Info,
            filter,
            scroll: UniformListScrollHandle::new(),
            follow: Task::ready(()),
        }
    }

    pub fn is_active(&self) -> bool {
        self.stage.is_some()
    }

    fn write(&mut self, level: Level, text: impl Into<SharedString>) {
        self.lines.push(Line {
            level,
            text: text.into(),
        });
    }

    fn write_record(&mut self, record: Record) {
        let text = match record.logger.as_str() {
            "" => record.message,
            logger => format!("[{logger}] {}", record.message),
        };
        self.write(record.level, text);
        for line in record.details {
            self.write(record.level, format!("    {}", line.trim_start()));
        }
    }
}

/// Lets the interface be tried without an account.
pub fn play_offline() -> Vec<String> {
    match std::env::var("GRINDSTONE_OFFLINE_NAME") {
        Ok(name) => vec!["--offline".to_owned(), name],
        Err(_) => Vec::new(),
    }
}

impl Ide {
    /// Tells the running game about the files it just received.
    pub fn reload_game(
        &mut self,
        what: BTreeSet<Reload>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Before that, the game will read them by itself.
        let is_ready = matches!(
            self.game.stage.as_deref(),
            Some("Main menu" | "Opening the world" | "In a world" | "Running")
        );
        if !is_ready || what.is_empty() {
            return;
        }
        if what.contains(&Reload::Server) || what.contains(&Reload::Client) {
            self.game_problems.clear();
            self.game.is_reloading = what.contains(&Reload::Server);
        }
        let project = self.project.clone();
        cx.spawn_in(window, async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    let launcher = Launcher::open()?;
                    let instance = Instance::find(&project, &launcher)
                        .ok_or_else(|| anyhow::anyhow!("The test instance no longer exists"))?;
                    let results = what.into_iter().map(|what| {
                        let result = reload::request(&instance.folder, &instance.game(), what);
                        (what, result)
                    });
                    anyhow::Ok(results.collect::<Vec<_>>())
                })
                .await;
            let _ = this.update_in(cx, |_, window, cx| match results {
                Ok(results) => {
                    for (what, result) in results {
                        match result {
                            // KubeJS answers before it reads anything.
                            Ok(()) => ui::inform("The game is reloading", window, cx),
                            // Nothing went wrong: the user has something to do.
                            Err(error) if matches!(what, Reload::Assets | Reload::Restart) => {
                                let note = Notification::info(format!("{error:#}"));
                                window.push_notification(note, cx);
                            }
                            Err(error) => ui::fail(&format!("{error:#}"), window, cx),
                        }
                    }
                }
                Err(error) => ui::fail(&format!("{error:#}"), window, cx),
            });
        })
        .detach();
    }

    pub fn filter_console(&mut self, cx: &mut Context<Self>) {
        let game = &mut self.game;
        let excess = game.lines.len().saturating_sub(MAX_LINES);
        game.lines.drain(..excess);
        let query = game.filter.read(cx).value().to_lowercase();
        let matching = game.lines.iter().filter(|line| {
            line.level >= game.level
                && (query.is_empty() || line.text.to_lowercase().contains(&query))
        });
        game.shown = Rc::new(matching.cloned().collect());
        let lengths = game.shown.iter().map(|line| line.text.len()).enumerate();
        game.longest = lengths
            .max_by_key(|(_, length)| *length)
            .map_or(0, |(ix, _)| ix);
        cx.notify();
    }

    pub fn launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.game.is_active() {
            return;
        }
        if self.trials.read(cx).job.is_some() {
            let message = "A trial is running: wait for its end, or stop it, before playing";
            window.push_notification(Notification::warning(message), cx);
            return;
        }
        self.save_all(window, cx);
        let (mut project, store) = (self.project.clone(), self.store.clone());
        ui::run(
            self,
            "Preparing the game",
            window,
            cx,
            move |progress| {
                let missing = mods::fetch(&project, &store, progress)?;
                if !missing.is_empty() {
                    return Ok((project, Err(missing)));
                }
                let launcher = Launcher::open()?;
                let (instance, pushed) =
                    Instance::prepare(&mut project, &launcher, &store, progress)?;
                let follower = Follower::launch(&launcher, &instance, &play_offline())?;
                Ok((project, Ok((follower, pushed.conflicts.len()))))
            },
            |this, (project, result), window, cx| {
                this.project = project;
                match result {
                    Ok((follower, conflicts)) => {
                        if conflicts > 0 {
                            ui::fail(
                                &format!(
                                    "{conflicts} files changed both in the project and in the game. \
                                     The game keeps its own until you choose in Changes"
                                ),
                                window,
                                cx,
                            );
                        }
                        this.follow(follower, "Starting", window, cx);
                    }
                    Err(missing) => this.show_missing(missing, window, cx),
                }
                this.refresh(false, window, cx);
            },
        );
    }

    /// Follows a game that was already running when the project was opened.
    pub fn follow_running(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(launcher) = Launcher::open() else {
            return;
        };
        if let Some(instance) = Instance::find(&self.project, &launcher) {
            self.follow(
                Follower::attach(&launcher, &instance),
                "Running",
                window,
                cx,
            );
        }
    }

    fn follow(
        &mut self,
        mut follower: Follower,
        stage: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.game.lines.clear();
        self.game_problems.clear();
        self.game.stage = Some(stage.into());
        self.bottom = Bottom::Console;
        self.filter_console(cx);
        self.game.follow = cx.spawn_in(window, async move |this, cx| {
            loop {
                let (events, back) = cx
                    .background_spawn(async move { (follower.poll(), follower) })
                    .await;
                follower = back;
                let ended = follower.has_ended();
                let updated = this.update_in(cx, |this, window, cx| {
                    if !events.is_empty() {
                        this.show_events(events, window, cx);
                    }
                });
                if ended || updated.is_err() {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
            }
        });
    }

    fn show_events(&mut self, events: Vec<Event>, window: &mut Window, cx: &mut Context<Self>) {
        // Someone reading older lines must not be interrupted.
        let at_end = {
            let scroll = self.game.scroll.0.borrow().base_handle.clone();
            scroll.offset().y - gpui_kit::px(40.) <= -scroll.max_offset().y
        };
        for event in events {
            match event {
                Event::Stage(stage) => {
                    self.game.write(Level::Info, format!("== {stage}"));
                    self.game.stage = Some(stage.into());
                    // By now, Prism has downloaded the libraries the types come from.
                    if self.job.is_none()
                        && scripts::has_scripts(&self.project)
                        && !scripts::has_types(&self.project)
                    {
                        self.generate_types(window, cx);
                    }
                }
                Event::Record(record) => {
                    match scripts::said(&record) {
                        Some(Said::Loaded(path)) => {
                            self.game_problems
                                .retain(|(problem, _)| problem.path != path);
                        }
                        Some(Said::Failed(problem)) => {
                            self.game_problems.retain(|(known, _)| *known != problem);
                            self.game_problems.push((problem, SystemTime::now()));
                        }
                        Some(Said::Finished) if std::mem::take(&mut self.game.is_reloading) => {
                            if self.game_problems.is_empty() {
                                ui::inform("Reloaded in the game", window, cx);
                            } else {
                                self.bottom = Bottom::Problems;
                                let message = "Reloaded, but the game found errors in the scripts";
                                window.push_notification(Notification::warning(message), cx);
                            }
                        }
                        _ => {}
                    }
                    self.game.write_record(record);
                }
                Event::Error(line) => self.game.write(Level::Warn, line),
                Event::Ended(outcome) => {
                    self.game
                        .write(Level::Info, format!("== {}", outcome.summary));
                    self.game.stage = None;
                    match outcome.crash {
                        Some(report) => {
                            let suspects = run::suspects(&self.project, &self.now.jars, &report);
                            let crash = Crash {
                                summary: outcome.summary,
                                report,
                                suspects,
                            };
                            self.show("crash", Content::Crash(Rc::new(crash)), window, cx);
                        }
                        None => ui::inform(outcome.summary, window, cx),
                    }
                    // Sends what was waiting for the game to close.
                    self.refresh(true, window, cx);
                }
            }
        }
        self.filter_console(cx);
        if at_end {
            self.game.scroll.scroll_to_bottom();
        }
    }

    pub fn stop_game(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project.clone();
        ui::run(
            self,
            "Asking the game to close",
            window,
            cx,
            move |_| {
                let instance = Instance::find(&project, &Launcher::open()?)
                    .ok_or_else(|| anyhow::anyhow!("The test instance no longer exists"))?;
                run::stop(&instance.folder)
            },
            |_, (), _, _| {},
        );
    }

    pub fn render_console_tools(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let levels = [
            (Level::Info, "All"),
            (Level::Warn, "Warnings"),
            (Level::Error, "Errors"),
        ];
        h_flex()
            .flex_1()
            .gap_1()
            .justify_end()
            .children(levels.into_iter().map(|(level, label)| {
                Button::new(label)
                    .xsmall()
                    .ghost()
                    .label(label)
                    .selected(self.game.level == level)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.game.level = level;
                        this.filter_console(cx);
                        this.game.scroll.scroll_to_bottom();
                    }))
            }))
            .child(
                ui::tool("copy-console", IconName::Copy, "Copy these messages").on_click(
                    cx.listener(|this, _, window, cx| {
                        let lines: Vec<&str> =
                            this.game.shown.iter().map(|line| &*line.text).collect();
                        cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
                        ui::inform("Messages copied", window, cx);
                    }),
                ),
            )
            .child(
                div().w_64().child(
                    Input::new(&self.game.filter)
                        .xsmall()
                        .cleanable(true)
                        .aria_label("Filter the console"),
                ),
            )
    }

    pub fn render_console(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lines = self.game.shown.clone();
        let list = uniform_list("console", lines.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let line = &lines[ix];
                    let color = match line.level {
                        Level::Error => cx.theme().danger,
                        Level::Warn => cx.theme().warning,
                        _ => cx.theme().foreground,
                    };
                    div()
                        .id(ix)
                        .px_3()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(color)
                        .whitespace_nowrap()
                        .child(line.text.clone())
                })
                .collect::<Vec<_>>()
        })
        .with_width_from_item(Some(self.game.longest))
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(&self.game.scroll)
        .size_full();
        div()
            .size_full()
            .when(self.game.lines.is_empty(), |this| {
                this.p_3().child(ui::note(
                    "The messages of the game appear here once it is launched.",
                    cx,
                ))
            })
            .child(list)
            .vertical_scrollbar(&self.game.scroll)
    }

    pub fn render_crash(
        &self,
        crash: &Rc<Crash>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let suspects = crash
            .suspects
            .iter()
            .enumerate()
            .map(|(ix, (key, name, clues))| {
                let enabled = key.clone().filter(|key| self.project.is_enabled(key));
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(cx.theme().radius)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().font_semibold().child(name.clone()))
                            .when_some(key.clone(), |this, key| {
                                this.child(
                                    Button::new(("suspect", ix))
                                        .small()
                                        .label("Details")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.show(&key, Content::Mod, window, cx);
                                        })),
                                )
                            })
                            .when_some(enabled, |this, key| {
                                this.child(
                                    Button::new(("disable", ix))
                                        .small()
                                        .label("Disable this mod")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.set_disabled(key.clone(), true, window, cx);
                                        })),
                                )
                            }),
                    )
                    .children(clues.iter().map(|clue| ui::note(clue.clone(), cx)))
            });
        let report = crash.report.file.clone();
        v_flex()
            .size_full()
            .p_6()
            .gap_3()
            .child(div().text_xl().font_semibold().child(crash.summary.clone()))
            .child(crash.report.description.clone())
            .when(!crash.report.causes.is_empty(), |this| {
                this.child(ui::header("What went wrong", cx)).children(
                    crash.report.causes.iter().map(|cause| {
                        div()
                            .text_sm()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(cause.clone())
                    }),
                )
            })
            .child(ui::header(
                if crash.suspects.is_empty() {
                    "No mod is named by the report"
                } else {
                    "Mods involved, the most likely first"
                },
                cx,
            ))
            .children(suspects)
            .child(
                h_flex().child(
                    Button::new("search-culprit")
                        .small()
                        .label("Not sure? Find the culprit by launching with fewer mods…")
                        .on_click(cx.listener(|this, _, window, cx| this.open_trials(window, cx))),
                ),
            )
            .when_some(report, |this, path| {
                this.child(
                    h_flex().child(
                        Button::new("report")
                            .small()
                            .icon(IconName::FileText)
                            .label("Open the full report")
                            .on_click(move |_, _, cx| cx.open_with_system(&path)),
                    ),
                )
            })
            .overflow_y_scrollbar()
    }
}
