//! Preparing a version of the pack: variants, checks, archives, then the platforms.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui_kit::component::{
    ActiveTheme as _, IconName, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement as _, Styled as _, Window, div};
use grindstone_engine::{
    changelog,
    deploy::{self, Destination, Plan},
    export::{self, Archive, Review},
    git::Repository,
    github,
    launcher::Launcher,
    mods,
    pack::{Entry, Side},
    paths::Settings,
    problems::Severity,
    project::Project,
    publish::{self, Channel, Release},
    rights::{self, Target, Verdict},
    secrets::Secret,
    server,
    side::{self, Confidence, Found},
    summary, variant,
};

use crate::{
    ide::{Content, Crash, Ide},
    ui,
};

/// Rows shown before asking for the rest.
const ROWS: usize = 40;

#[derive(Default)]
pub struct State {
    /// The pack itself when there is none.
    variant: Option<String>,
    target: Option<Target>,
    /// The archive for Modrinth, on GitHub.
    to_github: bool,
    channel: Channel,
    visible: bool,
    with_server: bool,
    show_all: bool,
    report: Option<Rc<Report>>,
    archive: Option<Archive>,
    server: Option<String>,
    /// What sending it to a server would change.
    plan: Option<Rc<Plan>>,
    /// Address of the version on the platform.
    sent: Option<String>,
    cancel: Arc<AtomicBool>,
}

/// What was found about one target.
struct Report {
    /// The pack with the differences of the variant.
    project: Project,
    review: Review,
    sides: BTreeMap<String, Found>,
    differences: Vec<String>,
}

impl State {
    fn target(&self) -> Target {
        self.target.unwrap_or(Target::Modrinth)
    }

    /// What was built no longer matches. The last report stays for the page not to jump.
    fn forget(&mut self) {
        self.archive = None;
        self.server = None;
        self.plan = None;
        self.sent = None;
    }

    fn platform(&self) -> String {
        if self.to_github {
            "GitHub".into()
        } else {
            self.target().to_string()
        }
    }

    fn destination(&self, project: &Project) -> Option<String> {
        if self.to_github {
            project.manifest.publish.github.clone()
        } else {
            publish::destination(project, self.target())
        }
    }
}

fn effective(project: &Project, name: Option<&String>) -> anyhow::Result<Project> {
    match name {
        Some(name) => variant::open(project, name),
        None => Ok(project.clone()),
    }
}

impl Ide {
    pub fn show_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show("publish", Content::Publish, window, cx);
        self.review(window, cx);
    }

    /// Checks again what was chosen.
    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all(window, cx);
        self.release.forget();
        let (root, store) = (self.project.root.clone(), self.store.clone());
        let (inspector, target) = (self.inspector.clone(), self.release.target());
        let name = self.release.variant.clone();
        ui::run(
            self,
            "Checking the pack",
            window,
            cx,
            move |_| {
                let pack = Project::open(&root)?;
                let project = effective(&pack, name.as_ref())?;
                let jars = mods::inspect(&project, &store, &inspector);
                let sides = side::detect(&project, &store, &inspector, &jars);
                Ok(Report {
                    review: Review::new(&project, &store, &jars, &sides, target),
                    differences: match &name {
                        Some(name) => variant::describe(&pack, name)?,
                        None => Vec::new(),
                    },
                    project,
                    sides,
                })
            },
            |this, report, _, _| this.release.report = Some(Rc::new(report)),
        );
    }

    fn decide(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Entry) + Send + 'static,
    ) {
        self.change_mods(
            "Keeping your choice",
            window,
            cx,
            move |project, _, _| mods::decide(project, &key, change),
            |this, (), window, cx| this.review(window, cx),
        );
    }

    fn change_variant(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Project) -> anyhow::Result<Option<String>> + Send + 'static,
    ) {
        self.change_mods(
            "Changing the variant",
            window,
            cx,
            move |project, _, _| work(project),
            |this, chosen, window, cx| {
                this.release.variant = chosen;
                this.review(window, cx);
            },
        );
    }

    fn new_variant(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "New variant",
            "It follows the pack, except for what you change in it: mods left out or added, \
             other files, other values in a config.",
            "modrinth",
            String::new(),
            "Create",
            window,
            cx,
            move |name, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.change_variant(window, cx, move |project| {
                        variant::create(project, &name).map(Some)
                    });
                });
            },
        );
    }

    fn open_variant(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all(window, cx);
        let project = self.project.clone();
        ui::run(
            self,
            "Opening the variant",
            window,
            cx,
            move |_| variant::open(&project, &name),
            |_, result, _, cx| crate::open_window(Some(result.root), cx),
        );
    }

    fn delete_variant(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::confirm(
            format!("Delete the variant {name}?"),
            "Its differences are deleted, with its instance and the worlds in it. The pack itself \
             does not change.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let name = name.clone();
                let _ = this.update(cx, |this, cx| {
                    this.change_variant(window, cx, move |project| {
                        variant::delete(project, &name, Launcher::open().ok().as_ref())?;
                        Ok(None)
                    });
                });
            },
        );
    }

    fn change_version(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "Version of the pack",
            "Players see it on the platforms.",
            "1.2.0",
            self.project.manifest.version.clone(),
            "Change",
            window,
            cx,
            move |version, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.change_mods(
                        "Changing the version",
                        window,
                        cx,
                        move |project, _, _| {
                            project.manifest.version = version;
                            project.save()
                        },
                        |this, (), window, cx| this.review(window, cx),
                    );
                });
            },
        );
    }

    fn write_changelog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = match changelog::path(&self.project) {
            Ok(path) => path,
            Err(error) => return ui::fail(&format!("{error:#}"), window, cx),
        };
        if changelog::read(&self.project).is_some() {
            return self.open(&path, None, window, cx);
        }
        let (project, store) = (self.project.clone(), self.store.clone());
        let inspector = self.inspector.clone();
        ui::run(
            self,
            "Comparing with the previous version",
            window,
            cx,
            move |_| {
                let repository = Repository::new(&project.root);
                let text = match changelog::since(&project, &repository) {
                    Some(since) => {
                        let lines = summary::compare(
                            &project,
                            &repository,
                            &since,
                            None,
                            &store,
                            &inspector,
                        )?;
                        changelog::write(&project, &lines)
                    }
                    None => format!(
                        "# {} {}\n\nFirst version.\n",
                        project.manifest.name, project.manifest.version
                    ),
                };
                changelog::save(&project, &text)
            },
            move |this, _, window, cx| {
                this.open(&path, None, window, cx);
                this.refresh(false, window, cx);
            },
        );
    }

    fn build_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(report) = &self.release.report else {
            return;
        };
        let blocking = report.review.blocking();
        if blocking == 0 {
            return self.build_now(window, cx);
        }
        let this = cx.weak_entity();
        ui::confirm(
            "Build it for yourself?",
            format!(
                "{} of this archive cannot be distributed. Keep it for yourself: do not send it \
                 to a platform or to other people.",
                ui::count(blocking, "file")
            ),
            "Build it for myself",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| this.build_now(window, cx));
            },
        );
    }

    fn build_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(report) = &self.release.report else {
            return;
        };
        let (project, sides) = (report.project.clone(), report.sides.clone());
        let (store, target) = (self.store.clone(), self.release.target());
        ui::run(
            self,
            "Building the archive",
            window,
            cx,
            move |progress| {
                let folder = export::folder(&project);
                export::build(&project, &store, &sides, target, &folder, progress)
            },
            |this, archive, _, _| this.release.archive = Some(archive),
        );
    }

    fn start_server_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let installed = server::is_installed(&self.project.manifest);
        let first = if installed {
            ""
        } else {
            " The first time, the mod loader and the Minecraft server are downloaded, about \
             200 MB."
        };
        let this = cx.weak_entity();
        ui::confirm(
            "Do you accept Minecraft's license?",
            format!(
                "A server only starts once its license is accepted. Read it on {}.{first}",
                server::EULA
            ),
            "I accept it, start",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| this.test_server(window, cx));
            },
        );
    }

    fn test_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(report) = &self.release.report else {
            return;
        };
        let (project, sides) = (report.project.clone(), report.sides.clone());
        let store = self.store.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.release.cancel = cancel.clone();
        self.release.server = None;
        ui::run(
            self,
            "Trying the server",
            window,
            cx,
            move |progress| {
                let prism = Settings::load().prism().ok();
                let options = server::Trial {
                    prism: prism.as_deref(),
                    accepts_eula: true,
                    limit: Duration::from_secs(20 * 60),
                };
                server::test(&project, &store, &sides, &options, &cancel, progress)
            },
            |this, outcome, window, cx| match outcome {
                server::Outcome::Started(time) => {
                    let text = format!("The server is ready after {} s", time.as_secs());
                    this.release.server = Some(text.clone());
                    ui::inform(text, window, cx);
                }
                server::Outcome::TimedOut => {
                    this.release.server = Some("It was not ready after 20 minutes".into());
                }
                server::Outcome::Failed(report) => {
                    this.release.server = Some("It could not start".into());
                    let suspects =
                        grindstone_engine::run::suspects(&this.project, &this.now.jars, &report);
                    let crash = Crash {
                        summary: "The server could not start".into(),
                        report,
                        suspects,
                    };
                    this.show("crash", Content::Crash(Rc::new(crash)), window, cx);
                }
            },
        );
    }

    fn choose_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.release.target();
        let known = self.release.destination(&self.project).unwrap_or_default();
        let to_github = self.release.to_github;
        let hint = match target {
            _ if to_github => "https://github.com/my-team/my-modpack",
            Target::Modrinth => "my-modpack",
            _ => "123456",
        };
        let this = cx.weak_entity();
        ui::ask(
            "Project to publish to",
            "Its short name in its address on Modrinth, its number on CurseForge, or the address \
             of the repository on GitHub. Create it there first.",
            hint,
            known,
            "Keep",
            window,
            cx,
            move |id, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.change_mods(
                        "Keeping the project",
                        window,
                        cx,
                        move |project, _, _| {
                            let publish = &mut project.manifest.publish;
                            if to_github {
                                let known = github::repository(&id);
                                publish.github = Some(known.ok_or_else(|| {
                                    anyhow::anyhow!("This is not the address of a repository")
                                })?);
                            } else if target == Target::Modrinth {
                                publish.modrinth = Some(id);
                            } else {
                                publish.curseforge = Some(id.parse().map_err(|_| {
                                    anyhow::anyhow!("CurseForge projects have a number")
                                })?);
                            }
                            project.save()
                        },
                        |this, (), window, cx| this.review(window, cx),
                    );
                });
            },
        );
    }

    fn publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(report) = self.release.report.clone() else {
            return;
        };
        let target = self.release.target();
        let refuse = |text: &str, window: &mut Window, cx: &mut Context<Self>| {
            ui::fail(text, window, cx);
        };
        let platform = self.release.platform();
        let Some(destination) = self.release.destination(&report.project) else {
            return self.choose_destination(window, cx);
        };
        let Some(changelog) = changelog::read(&self.project) else {
            return self.write_changelog(window, cx);
        };
        if report.review.blocking() > 0 {
            return refuse(
                "Some files cannot be distributed on this platform",
                window,
                cx,
            );
        }
        if report.review.errors() > 0 {
            return refuse("Solve the errors of the pack first", window, cx);
        }
        if !self.now.changes.is_empty() {
            let text = "Save a version of the project first, to find this state again later";
            return refuse(text, window, cx);
        }
        let secret = if self.release.to_github {
            Some(Secret::GitHubToken)
        } else {
            publish::secret(target)
        };
        if secret.is_some_and(|secret| secret.read().is_none()) {
            let text = format!("Add the token of your {platform} account in the settings first");
            return refuse(&text, window, cx);
        }

        let manifest = &report.project.manifest;
        let to_check = report
            .review
            .rights
            .iter()
            .filter(|right| right.verdict == Verdict::Check)
            .count();
        let mut text = format!(
            "{} {} goes to {destination} on {platform}, as a {}. {}",
            manifest.name,
            manifest.version,
            self.release.channel.id(),
            if self.release.visible {
                "Everyone will be able to download it."
            } else {
                "It stays hidden until you make it visible there."
            }
        );
        if to_check > 0 {
            text += &format!(" {} still to be checked.", ui::count(to_check, "file"));
        }
        if let Some(warning) = publish::origin_warning(&report.project) {
            text += &format!(" {warning}.");
        }
        let this = cx.weak_entity();
        ui::confirm(
            "Send this version?",
            text,
            "Send",
            window,
            cx,
            move |window, cx| {
                let (report, changelog) = (report.clone(), changelog.clone());
                let _ = this.update(cx, |this, cx| this.send(&report, changelog, window, cx));
            },
        );
    }

    fn send(
        &mut self,
        report: &Report,
        changelog: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (project, sides) = (report.project.clone(), report.sides.clone());
        let (store, target) = (self.store.clone(), self.release.target());
        let (channel, visible) = (self.release.channel, self.release.visible);
        let to_github = self.release.to_github;
        let with_server = self.release.with_server && (to_github || target == Target::CurseForge);
        let pack = self.project.root.clone();
        ui::run(
            self,
            format!("Publishing on {}", self.release.platform()),
            window,
            cx,
            move |progress| {
                let folder = export::folder(&project);
                let build =
                    |target| export::build(&project, &store, &sides, target, &folder, progress);
                let archive = build(target)?;
                let server = with_server.then(|| build(Target::Server)).transpose()?;
                let release = Release {
                    archive: &archive.path,
                    server: server.as_ref().map(|server| server.path.as_path()),
                    changelog: &changelog,
                    channel,
                    visible,
                };
                let address = if to_github {
                    let archives: Vec<&Path> = std::iter::once(release.archive)
                        .chain(release.server)
                        .collect();
                    github::publish(&project, &archives, &release, progress)?
                } else {
                    publish::send(&project, target, &release, progress)?
                };
                // It is published whatever happens to the mark.
                let _ = Repository::new(&pack).mark(&format!("v{}", project.manifest.version));
                Ok(address)
            },
            |this, address, window, cx| {
                ui::inform("The version was sent", window, cx);
                this.release.sent = Some(address);
            },
        );
    }

    fn choice<T: Copy + PartialEq + 'static>(
        id: &'static str,
        choices: Vec<(T, String)>,
        chosen: T,
        cx: &mut Context<Self>,
        set: fn(&mut Self, T, &mut Window, &mut Context<Self>),
    ) -> impl IntoElement + use<T> {
        let buttons = choices.into_iter().enumerate().map(|(ix, (value, label))| {
            Button::new((id, ix))
                .small()
                .label(label)
                .selected(value == chosen)
                .on_click(cx.listener(move |this, _, window, cx| set(this, value, window, cx)))
        });
        h_flex()
            .flex_wrap()
            .gap_1()
            .children(buttons.collect::<Vec<_>>())
    }

    pub fn render_release(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let state = &self.release;
        let manifest = &self.project.manifest;
        let mut targets: Vec<_> = Target::ALL
            .map(|target| ((target, false), target.to_string()))
            .into();
        targets.insert(2, ((Target::Modrinth, true), "GitHub".into()));
        let page = v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_xl()
                            .font_semibold()
                            .child(format!("{} {}", manifest.name, manifest.version)),
                    )
                    .child(
                        Button::new("version")
                            .small()
                            .label("Change the version…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.change_version(window, cx)),
                            ),
                    ),
            )
            .child(self.render_variants(cx))
            .child(section(
                "Where it goes",
                Self::choice(
                    "target",
                    targets,
                    (state.target(), state.to_github),
                    cx,
                    |this, (target, to_github), window, cx| {
                        this.release.target = Some(target);
                        this.release.to_github = to_github;
                        this.release.report = None;
                        this.review(window, cx);
                    },
                ),
                cx,
            ));
        let Some(report) = state.report.clone() else {
            return page
                .child(ui::note("The checks appear here once they are done.", cx))
                .overflow_y_scrollbar();
        };
        page.child(self.render_checks(&report, cx))
            .when(!report.differences.is_empty(), |page| {
                let shown = report.differences.iter().take(ROWS);
                let more = report.differences.len().saturating_sub(ROWS);
                page.child(section(
                    "What this variant changes",
                    v_flex()
                        .gap_1()
                        .text_sm()
                        .children(shown.cloned())
                        .when(more > 0, |this| {
                            this.child(ui::note(format!("And {more} more"), cx))
                        }),
                    cx,
                ))
            })
            .child(self.render_files(&report, cx))
            .child(self.render_actions(&report, cx))
            .overflow_y_scrollbar()
    }

    fn render_variants(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let chosen = self.release.variant.clone();
        let names = variant::list(&self.project);
        let choices = std::iter::once(None).chain(names.into_iter().map(Some));
        let buttons = choices.enumerate().map(|(ix, name)| {
            let label = name.clone().unwrap_or("The pack".into());
            Button::new(("variant", ix))
                .small()
                .label(label)
                .selected(name == chosen)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.release.variant.clone_from(&name);
                    this.release.report = None;
                    this.review(window, cx);
                }))
        });
        let buttons: Vec<_> = buttons.collect();
        let row = h_flex().flex_wrap().gap_1().children(buttons).child(
            Button::new("new-variant")
                .small()
                .ghost()
                .icon(IconName::Plus)
                .label("New variant…")
                .on_click(cx.listener(|this, _, window, cx| this.new_variant(window, cx))),
        );
        let row = row.when_some(chosen, |row, name| {
            let deleted = name.clone();
            row.child(div().w_4())
                .child(
                    Button::new("open-variant")
                        .small()
                        .label("Work on this variant")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_variant(name.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new("delete-variant")
                        .small()
                        .ghost()
                        .label("Delete it…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.delete_variant(deleted.clone(), window, cx);
                        })),
                )
        });
        section("Variant", row, cx)
    }

    fn render_checks(&self, report: &Report, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let review = &report.review;
        let target = self.release.target();
        let mut lines: Vec<(IconName, gpui_kit::Hsla, String)> = Vec::new();
        let theme = cx.theme();
        let (good, bad, unsure) = (theme.success, theme.danger, theme.warning);
        let mut line = |is_good: bool, wrong, text: String| {
            lines.push(if is_good {
                (IconName::Check, good, text)
            } else {
                (IconName::TriangleAlert, wrong, text)
            });
        };
        let missing = review.missing.len();
        line(
            missing == 0,
            bad,
            match missing {
                0 => "Every file it needs is on this computer".into(),
                _ => format!(
                    "{} not on this computer: get them from the Mods view",
                    ui::count_as(missing, "file is", "files are")
                ),
            },
        );
        let errors = review.errors();
        line(
            errors == 0,
            bad,
            match errors {
                0 => "The mods have what they require".into(),
                _ => format!("{} to solve", ui::count(errors, "error")),
            },
        );
        let counts = rights::count(&review.rights);
        let of = |verdict| counts.get(&verdict).copied().unwrap_or(0);
        let (blocking, check) = (of(Verdict::Blocking), of(Verdict::Check));
        let included = review.rights.iter().filter(|right| right.included).count();
        line(
            blocking == 0,
            bad,
            match blocking {
                0 => format!("No file is known to be forbidden ({included} are in the archive)"),
                _ => format!(
                    "{} cannot be distributed there",
                    ui::count(blocking, "file")
                ),
            },
        );
        if check > 0 {
            line(
                false,
                unsure,
                format!("{} to check yourself", ui::count(check, "file")),
            );
        }
        if let Some(warning) = publish::origin_warning(&report.project)
            && target != Target::Server
        {
            line(false, unsure, warning);
        }
        let problems = review
            .problems
            .iter()
            .filter(|problem| problem.severity == Severity::Error)
            .take(10)
            .map(|problem| {
                let text = ui::note(problem.message.clone(), cx);
                text.pl_6().into_any_element()
            });
        let mut rows: Vec<AnyElement> = lines
            .into_iter()
            .map(|(icon, color, text)| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(ui::row_icon(icon, color).flex_none().mt_1())
                    .child(div().flex_1().min_w_0().text_sm().child(text))
                    .into_any_element()
            })
            .collect();
        // Below the line that counts them.
        rows.splice(2..2, problems);
        section(
            "Checks",
            v_flex().gap_1().children(rows).child(ui::note(
                "This helps to prepare a publication, it is not legal advice.",
                cx,
            )),
            cx,
        )
    }

    /// Files that need a decision: their right to be distributed, or their side.
    fn render_files(&self, report: &Report, cx: &mut Context<Self>) -> AnyElement {
        let target = self.release.target();
        let (title, rows) = match target {
            Target::Server => ("Mods on the server", self.side_rows(report, cx)),
            _ => ("Files to look at", self.right_rows(report, cx)),
        };
        let more = rows.len().saturating_sub(ROWS);
        let limit = if self.release.show_all {
            usize::MAX
        } else {
            ROWS
        };
        let can_look_up = report
            .project
            .lock
            .files
            .values()
            .any(|file| file.modrinth.is_none());
        let intro = match target {
            Target::Server => {
                "Mods for the client are left out of the server, where some of them prevent it \
                 from starting. Tell where a mod is needed when the detection is wrong or unsure."
            }
            Target::Modrinth => {
                "Files that are on Modrinth are downloaded from it. The others have to be in the \
                 archive, which their license or their author must allow."
            }
            Target::CurseForge => {
                "Files that are on CurseForge are downloaded from it. The others have to be on its \
                 list of approved mods: the permission of their author is not enough."
            }
        };
        let tools = h_flex()
            .gap_2()
            .when(can_look_up, |this| {
                this.child(
                    Button::new("locate")
                        .small()
                        .label("Look for the files on Modrinth")
                        .tooltip("Only sends their hashes")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.change_mods(
                                "Looking for the files on Modrinth",
                                window,
                                cx,
                                |project, _, _| mods::find_on_modrinth(project),
                                |this, found, window, cx| {
                                    let text = ui::count(found, "more file");
                                    ui::inform(format!("{text} found on Modrinth"), window, cx);
                                    this.review(window, cx);
                                },
                            );
                        })),
                )
            })
            .when(target == Target::CurseForge, |this| {
                let page = Some(rights::APPROVED.to_owned());
                this.child(ui::link("approved", "List of approved mods", page))
            });
        section(
            title,
            v_flex()
                .gap_2()
                .child(ui::note(intro, cx))
                .child(tools)
                .children(rows.into_iter().take(limit))
                .when(more > 0 && !self.release.show_all, |this| {
                    this.child(
                        h_flex().child(
                            Button::new("show-all")
                                .small()
                                .label(format!("Show {more} more"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.release.show_all = true;
                                    cx.notify();
                                })),
                        ),
                    )
                }),
            cx,
        )
        .into_any_element()
    }

    fn right_rows(&self, report: &Report, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let target = self.release.target();
        let is_shown = |right: &&rights::Right| right.verdict != Verdict::Compliant;
        let rights = report.review.rights.iter().filter(is_shown);
        rights
            .enumerate()
            .map(|(ix, right)| {
                let is_known = self.project.manifest.mods.contains_key(&right.key);
                let color = match right.verdict {
                    Verdict::Blocking => cx.theme().danger,
                    _ => cx.theme().warning,
                };
                let (name, key) = (right.name.clone(), right.key.clone());
                let button = |id: &'static str, label: &'static str| {
                    Button::new((id, ix))
                        .xsmall()
                        .label(label)
                        .accessibility_label(format!("{label} {name}"))
                };
                let variant = self.release.variant.clone();
                let (agreed, licensed, approved, left_out) =
                    (key.clone(), key.clone(), key.clone(), key.clone());
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_start()
                    .child(
                        ui::row_icon(IconName::TriangleAlert, color)
                            .flex_none()
                            .mt_1(),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_semibold().child(name.clone()))
                            .child(ui::note(right.reason.clone(), cx)),
                    )
                    .when(is_known && target == Target::Modrinth, |row| {
                        row.child(button("agreed", "Its author agreed…").on_click(cx.listener(
                            move |this, _, window, cx| this.ask_proof(agreed.clone(), window, cx),
                        )))
                        .child(button("license", "License…").on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.ask_license(licensed.clone(), window, cx);
                            },
                        )))
                    })
                    .when(is_known && target == Target::CurseForge, |row| {
                        row.child(
                            button("approved", "It is on the list").on_click(cx.listener(
                                move |this, _, window, cx| {
                                    let key = approved.clone();
                                    this.decide(key, window, cx, |entry| {
                                        entry.permission.approved = true;
                                    });
                                },
                            )),
                        )
                    })
                    .when_some(variant.filter(|_| is_known), |row, variant| {
                        row.child(button("leave-out", "Leave out").on_click(cx.listener(
                            move |this, _, window, cx| {
                                let (name, key) = (variant.clone(), left_out.clone());
                                this.change_variant(window, cx, move |project| {
                                    variant::leave_out(project, &name, &[key], true)?;
                                    Ok(Some(name))
                                });
                            },
                        )))
                    })
                    .into_any_element()
            })
            .collect()
    }

    fn ask_proof(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "Permission of the author",
            "Where they gave it: the address of a message or of a page. Modrinth's moderators ask \
             to see it.",
            "https://github.com/author/mod/issues/12",
            String::new(),
            "Keep",
            window,
            cx,
            move |proof, window, cx| {
                let key = key.clone();
                let _ = this.update(cx, |this, cx| {
                    this.decide(key, window, cx, |entry| {
                        entry.permission.proof = Some(proof);
                    });
                });
            },
        );
    }

    fn ask_license(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "License of the file",
            "As written on its page or in its source code, when the file does not tell it.",
            "MIT",
            String::new(),
            "Keep",
            window,
            cx,
            move |license, window, cx| {
                let key = key.clone();
                let _ = this.update(cx, |this, cx| {
                    this.decide(key, window, cx, |entry| {
                        entry.permission.license = Some(license);
                    });
                });
            },
        );
    }

    fn side_rows(&self, report: &Report, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut found: Vec<(&String, &Found)> = report
            .sides
            .iter()
            .filter(|(key, _)| report.project.lock.files[*key].is_mod())
            .filter(|(_, found)| {
                found.side == Side::Client
                    || found.confidence == Confidence::Unsure
                    || found.confidence == Confidence::Certain
            })
            .collect();
        // Clues to look at come first, then what is left out.
        found.sort_by_key(|(key, found)| {
            let hint = found.confidence == Confidence::Unsure && found.clues.len() > 1;
            (!hint, found.side != Side::Client, (*key).clone())
        });
        found
            .into_iter()
            .enumerate()
            .map(|(ix, (key, found))| {
                let name = report.project.manifest.mods[key].name.clone();
                let buttons = Side::ALL.map(|side| {
                    let key = key.clone();
                    Button::new((side.label(), ix))
                        .xsmall()
                        .label(side.label())
                        .accessibility_label(format!("{}: {name}", side.label()))
                        .selected(found.side == side)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.decide(key.clone(), window, cx, move |entry| {
                                entry.side = Some(side);
                            });
                        }))
                });
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_semibold().child(name.clone()))
                            .child(ui::note(
                                format!(
                                    "{} ({})",
                                    found.clues.join(". "),
                                    found.confidence.label()
                                ),
                                cx,
                            )),
                    )
                    .children(buttons)
                    .into_any_element()
            })
            .collect()
    }

    fn render_actions(&self, report: &Report, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let state = &self.release;
        let target = state.target();
        let has_changelog = changelog::read(&self.project).is_some();
        let archive = state.archive.as_ref().map(|archive| {
            let path: PathBuf = archive.path.clone();
            let text = format!(
                "{} ({:.1} MB, {} from the platform and {} included)",
                Path::new(path.file_name().unwrap_or_default()).display(),
                archive.size as f64 / 1e6,
                ui::count(archive.linked, "file"),
                archive.included
            );
            h_flex().gap_2().child(div().text_sm().child(text)).child(
                Button::new("reveal")
                    .xsmall()
                    .label("Show in its folder")
                    .on_click(move |_, _, cx| cx.reveal_path(&path)),
            )
        });
        let build = h_flex()
            .gap_2()
            .child(
                Button::new("build")
                    .small()
                    .label("Build the archive")
                    .on_click(cx.listener(|this, _, window, cx| this.build_archive(window, cx))),
            )
            .when(target == Target::Server, |row| {
                let is_running = self
                    .job
                    .as_ref()
                    .is_some_and(|job| job.is("Trying the server"));
                row.child(if is_running {
                    let cancel = state.cancel.clone();
                    Button::new("stop-server")
                        .small()
                        .danger()
                        .label("Stop the server")
                        .on_click(move |_, _, _| cancel.store(true, Ordering::Relaxed))
                } else {
                    Button::new("test-server")
                        .small()
                        .label("Start it on this computer…")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.start_server_test(window, cx)),
                        )
                })
            });
        let page = v_flex().gap_4().child(section(
            "Archive",
            v_flex()
                .gap_2()
                .child(build)
                .children(archive)
                .children(state.server.clone().map(|text| ui::note(text, cx))),
            cx,
        ));
        let page = page.when_some(self.render_deployments(cx), |page, buttons| {
            page.child(section("With your plugins", buttons, cx))
        });
        if target == Target::Server {
            return page.child(self.render_deployment(cx));
        }
        let changelog = Button::new("changelog")
            .small()
            .label(if has_changelog {
                "Read what changed"
            } else {
                "Write what changed"
            })
            .on_click(cx.listener(|this, _, window, cx| this.write_changelog(window, cx)));
        let channels = Channel::ALL.map(|channel| (channel, channel.id().to_owned()));
        let destination = match state.destination(&report.project) {
            Some(id) => format!("Project: {id}"),
            None => "Choose the project…".to_owned(),
        };
        let switches = h_flex()
            .flex_wrap()
            .gap_4()
            .child(Self::choice(
                "channel",
                channels.into(),
                state.channel,
                cx,
                |this, channel, _, cx| {
                    this.release.channel = channel;
                    cx.notify();
                },
            ))
            .child(Self::choice(
                "visible",
                vec![
                    (false, "Hidden at first".into()),
                    (true, "Visible at once".into()),
                ],
                state.visible,
                cx,
                |this, visible, _, cx| {
                    this.release.visible = visible;
                    cx.notify();
                },
            ))
            .when(state.to_github || target == Target::CurseForge, |row| {
                row.child(Self::choice(
                    "with-server",
                    vec![
                        (false, "Without a server pack".into()),
                        (true, "With a server pack".into()),
                    ],
                    state.with_server,
                    cx,
                    |this, with_server, _, cx| {
                        this.release.with_server = with_server;
                        cx.notify();
                    },
                ))
            });
        page.child(section(
            "Publish",
            v_flex()
                .gap_2()
                .child(
                    h_flex().gap_2().child(changelog).child(
                        Button::new("destination")
                            .small()
                            .label(destination)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_destination(window, cx);
                            })),
                    ),
                )
                .child(switches)
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("send")
                                .small()
                                .primary()
                                .icon(IconName::ArrowUp)
                                .label(format!("Publish on {}…", state.platform()))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.publish(window, cx)),
                                ),
                        )
                        .when_some(state.sent.clone(), |row, address| {
                            row.child(ui::link("sent", "See it on the platform", Some(address)))
                        }),
                ),
            cx,
        ))
    }
}

impl Ide {
    fn choose_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let known = self.project.local.deploy.clone().unwrap_or_default();
        let this = cx.weak_entity();
        ui::ask(
            "Where the server is",
            "A folder of this computer, or a computer that you reach with SSH and its folder. \
             Your SSH keys are used: no password is asked here.",
            "me@example.com:/srv/minecraft",
            known,
            "Keep",
            window,
            cx,
            move |text, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Err(error) = Destination::parse(&text) {
                        return ui::fail(&format!("{error:#}"), window, cx);
                    }
                    this.release.plan = None;
                    this.change_mods(
                        "Keeping the server",
                        window,
                        cx,
                        move |project, _, _| {
                            project.local.deploy = Some(text);
                            project.save_local()
                        },
                        |this, (), window, cx| this.compare_server(window, cx),
                    );
                });
            },
        );
    }

    fn compare_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(report) = &self.release.report else {
            return;
        };
        let Some(text) = self.project.local.deploy.clone() else {
            return self.choose_server(window, cx);
        };
        let (project, sides) = (report.project.clone(), report.sides.clone());
        let store = self.store.clone();
        ui::run(
            self,
            "Comparing with the server",
            window,
            cx,
            move |_| deploy::plan(&project, &store, &sides, Destination::parse(&text)?),
            |this, plan, _, _| this.release.plan = Some(Rc::new(plan)),
        );
    }

    fn deploy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.release.plan.clone() else {
            return;
        };
        let this = cx.weak_entity();
        ui::confirm(
            "Change the server?",
            format!(
                "{} sent and {} removed. The previous version of configs and scripts is kept in \
                 the folder .grindstone-backup of the server. Stop the server first if it runs, \
                 then start it again.",
                ui::count_as(plan.sent.len(), "file is", "files are"),
                ui::count_as(plan.removed.len(), "file is", "files are"),
            ),
            "Send",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let Some(plan) = this.release.plan.take() else {
                        return;
                    };
                    let plan = Plan::clone(&plan);
                    ui::run(
                        this,
                        "Sending the pack to the server",
                        window,
                        cx,
                        move |progress| deploy::run(&plan, progress),
                        |this, (), window, cx| {
                            ui::inform("The server has the new files", window, cx);
                            this.release.server = Some("The server has these files".into());
                        },
                    );
                });
            },
        );
    }

    fn render_deployment(&self, cx: &mut Context<Self>) -> AnyElement {
        let known = self.project.local.deploy.clone();
        let place = known
            .clone()
            .map_or("Choose the server…".to_owned(), |text| {
                format!("Server: {text}")
            });
        let plan = self.release.plan.as_ref().map(|plan| {
            let lines = (plan.sent.iter().map(|path| format!("Send {path}")))
                .chain(plan.removed.iter().map(|path| format!("Remove {path}")))
                .chain(
                    plan.foreign
                        .iter()
                        .map(|path| format!("Leave {path}, which is not from this pack")),
                );
            let lines: Vec<String> = lines.collect();
            let more = lines.len().saturating_sub(ROWS);
            let has_changes = !plan.sent.is_empty() || !plan.removed.is_empty();
            v_flex()
                .gap_1()
                .text_sm()
                .child(format!(
                    "{} to send, {} to remove, {} already there",
                    ui::count(plan.sent.len(), "file"),
                    plan.removed.len(),
                    plan.unchanged
                ))
                .children(lines.into_iter().take(ROWS).map(|line| ui::note(line, cx)))
                .when(more > 0, |list| {
                    list.child(ui::note(format!("And {more} more"), cx))
                })
                .when(has_changes, |list| {
                    list.child(
                        h_flex().pt_1().child(
                            Button::new("deploy")
                                .small()
                                .primary()
                                .label("Send to the server…")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.deploy(window, cx)),
                                ),
                        ),
                    )
                })
        });
        section(
            "Send it to a server",
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("server-place").small().label(place).on_click(
                            cx.listener(|this, _, window, cx| this.choose_server(window, cx)),
                        ))
                        .when(known.is_some(), |row| {
                            row.child(
                                Button::new("compare-server")
                                    .small()
                                    .label("See what would change")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.compare_server(window, cx);
                                    })),
                            )
                        }),
                )
                .children(plan),
            cx,
        )
    }
}

fn section(title: &'static str, content: impl IntoElement, cx: &Context<Ide>) -> AnyElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(ui::header(title, cx))
        .child(content)
        .into_any_element()
}
