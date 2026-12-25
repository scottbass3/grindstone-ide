//! Choosing a project, or creating one from an instance.

use std::{collections::BTreeSet, path::PathBuf};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, StyledExt as _,
    TitleBar,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use grindstone_engine::{
    archive, git,
    import::{self, Group, Source, Survey},
    mods,
    pack::{Loader, slug},
    paths::{self, Settings},
    project::Project,
    store::Store,
};

use crate::{
    settings,
    shell::OpenProject,
    ui::{self, Job, Worker, field, note},
};

pub struct Welcome {
    recent: Vec<PathBuf>,
    /// Instances of the launchers. `None` while looking for them.
    found: Option<Vec<Source>>,
    review: Option<Review>,
    job: Option<Job>,
}

/// An instance about to become a project.
struct Review {
    survey: Survey,
    loader: Loader,
    name: Entity<InputState>,
    minecraft: Entity<InputState>,
    loader_version: Entity<InputState>,
    memory: Entity<InputState>,
    folder: Entity<InputState>,
    open: BTreeSet<String>,
    ask_modrinth: bool,
}

impl EventEmitter<OpenProject> for Welcome {}

impl Worker for Welcome {
    fn job(&mut self) -> &mut Option<Job> {
        &mut self.job
    }
}

fn readable(size: u64) -> String {
    match size {
        0..1_000 => format!("{size} B"),
        1_000..1_000_000 => format!("{} kB", size / 1_000),
        _ => format!("{:.1} MB", size as f64 / 1e6),
    }
}

/// Asks for a folder, then calls `chosen` with it.
pub fn choose<V: 'static>(
    prompt: &'static str,
    files: bool,
    window: &mut Window,
    cx: &mut Context<V>,
    chosen: impl FnOnce(&mut V, PathBuf, &mut Window, &mut Context<V>) + 'static,
) {
    let answer = cx.prompt_for_paths(PathPromptOptions {
        files,
        directories: !files,
        multiple: false,
        prompt: Some(prompt.into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let answer = answer.await;
        let _ = this.update_in(cx, |this, window, cx| match answer {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    chosen(this, path, window, cx);
                }
            }
            Ok(Err(error)) => ui::fail(&format!("{error:#}"), window, cx),
            _ => {}
        });
    })
    .detach();
}

impl Welcome {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async {
                    paths::known_instances()
                        .iter()
                        .filter_map(|folder| import::detect(folder).ok())
                        .collect()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.found = Some(found);
                cx.notify();
            });
        })
        .detach();
        let mut recent = Settings::load().recent;
        recent.retain(|path| path.join("pack.toml").exists());
        Self {
            recent,
            found: None,
            review: None,
            job: None,
        }
    }

    fn import_folder(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match import::detect(&folder) {
            Ok(source) => self.survey(source, window, cx),
            Err(error) => ui::fail(&format!("{error:#}"), window, cx),
        }
    }

    fn import_archive(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let work = move |progress: grindstone_engine::Progress| {
            archive::open(&path, &Store::open(), progress)
        };
        let label = "Reading the archive";
        ui::run(self, label, window, cx, work, |this, source, window, cx| {
            this.survey(source, window, cx);
        });
    }

    fn survey(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        let label = format!("Reading {}", source.manifest.name);
        let work = move |_: grindstone_engine::Progress| Ok(import::survey(source));
        ui::run(self, label, window, cx, work, |this, survey, window, cx| {
            let pack = &survey.source.manifest;
            let mut input = |value: &str, hint: &'static str| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(hint)
                        .default_value(value.to_owned())
                })
            };
            let folder = paths::projects().join(match slug(&pack.name) {
                name if name.is_empty() => "my-pack".to_owned(),
                name => name,
            });
            this.review = Some(Review {
                name: input(&pack.name, "Name of the pack"),
                minecraft: input(&pack.minecraft, "For example 1.21.1"),
                loader_version: input(&pack.loader_version, "For example 21.1.228"),
                memory: input(&pack.memory.to_string(), "4096"),
                folder: input(&folder.to_string_lossy(), "Folder of the project"),
                loader: pack.loader,
                open: BTreeSet::new(),
                ask_modrinth: true,
                survey,
            });
        });
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = &self.review else { return };
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let mut survey = review.survey.clone();
        let pack = &mut survey.source.manifest;
        pack.name = text(&review.name);
        pack.minecraft = text(&review.minecraft);
        pack.loader = review.loader;
        pack.loader_version = text(&review.loader_version);
        let Ok(memory) = text(&review.memory).parse() else {
            ui::fail("The memory must be a number of MB", window, cx);
            return;
        };
        pack.memory = memory;
        let folder = PathBuf::from(text(&review.folder));
        if !folder.is_absolute() {
            ui::fail("The folder of the project must be a full path", window, cx);
            return;
        }
        let ask_modrinth = review.ask_modrinth;
        ui::run(
            self,
            "Creating the project",
            window,
            cx,
            move |progress| {
                let created =
                    import::create(&survey, &folder, &Store::open(), ask_modrinth, progress)?;
                Ok((created.project.root, created.offline))
            },
            |_, (root, offline), window, cx| {
                if let Some(reason) = offline {
                    ui::fail(
                        &format!("Modrinth was not asked about the mods: {reason}"),
                        window,
                        cx,
                    );
                }
                cx.emit(OpenProject(root));
            },
        );
    }

    fn clone_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "Get a shared project",
            "Your team shares it through a git repository, for example on GitHub or GitLab.",
            "Address of the repository",
            String::new(),
            "Get",
            window,
            cx,
            move |address, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let name = address
                        .trim_end_matches(['/', '\\'])
                        .trim_end_matches(".git");
                    let name = slug(name.rsplit(['/', '\\', ':']).next().unwrap_or(name));
                    let folder = paths::projects().join(name);
                    ui::run(
                        this,
                        "Getting the project",
                        window,
                        cx,
                        move |progress| {
                            git::clone(&address, &folder)?;
                            let project = Project::open(&folder)?;
                            // What is still missing is shown once the project is open.
                            let _ = mods::fetch(&project, &Store::open(), progress);
                            Ok(folder)
                        },
                        |_, folder, _, cx| cx.emit(OpenProject(folder)),
                    );
                });
            },
        );
    }

    fn render_home(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let busy = self.job.is_some();
        let actions = h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("open")
                    .label("Open a project…")
                    .icon(IconName::FolderOpen)
                    .on_click(cx.listener(|_, _, window, cx| {
                        choose("Open", false, window, cx, |_, path, _, cx| {
                            cx.emit(OpenProject(path));
                        });
                    })),
            )
            .child(
                Button::new("clone")
                    .label("Get a shared project…")
                    .icon(IconName::Globe)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.clone_project(window, cx))),
            )
            .child(
                Button::new("import")
                    .label("Import another folder…")
                    .icon(IconName::Plus)
                    .disabled(busy)
                    .on_click(cx.listener(|_, _, window, cx| {
                        choose("Import", false, window, cx, Self::import_folder);
                    })),
            )
            .child(
                Button::new("import-archive")
                    .label("Import an archive…")
                    .tooltip("A .mrpack, a CurseForge pack or an exported instance")
                    .icon(IconName::File)
                    .disabled(busy)
                    .on_click(cx.listener(|_, _, window, cx| {
                        choose("Import", true, window, cx, Self::import_archive);
                    })),
            )
            .child(
                Button::new("settings")
                    .label("Settings")
                    .icon(IconName::Settings)
                    .on_click(|_, window, cx| settings::open(window, cx)),
            );
        let card =
            |id: SharedString, title: SharedString, detail: SharedString, cx: &Context<Self>| {
                v_flex()
                    .id(id)
                    .w_full()
                    .p_3()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(cx.theme().radius)
                    .child(title)
                    .child(note(detail, cx))
            };
        let recent = self.recent.iter().enumerate().map(|(ix, path)| {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let target = path.clone();
            card(
                format!("recent-{ix}").into(),
                name.clone().into(),
                path.display().to_string().into(),
                cx,
            )
            .role(gpui_kit::Role::Button)
            .aria_label(format!("Open {name}"))
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().list_hover))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenProject(target.clone()))))
        });
        let found = self.found.iter().flatten().enumerate().map(|(ix, source)| {
            let pack = &source.manifest;
            let detail = format!(
                "{} · Minecraft {} · {} {}",
                source.kind.label(),
                pack.minecraft,
                pack.loader,
                pack.loader_version
            );
            let chosen = source.clone();
            card(
                format!("found-{ix}").into(),
                pack.name.clone().into(),
                detail.into(),
                cx,
            )
            .child(
                h_flex().pt_2().child(
                    Button::new(("import-found", ix))
                        .small()
                        .primary()
                        .label("Import")
                        .accessibility_label(format!("Import {}", pack.name))
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.survey(chosen.clone(), window, cx);
                        })),
                ),
            )
        });
        let empty = match &self.found {
            None => Some("Looking for the instances of your launchers…"),
            Some(found) if found.is_empty() => {
                Some("No instance found. Import the folder of your pack instead.")
            }
            _ => None,
        };
        v_flex()
            .w(px(720.))
            .py_8()
            .gap_4()
            .child(div().text_xl().font_semibold().child("Grindstone IDE"))
            .child(actions)
            .when(!self.recent.is_empty(), |this| {
                this.child(ui::header("Recent projects", cx))
                    .children(recent)
            })
            .child(ui::header("Create a project from an instance", cx))
            .child(note(
                "The instance is only read. The project is a copy, with its own test instance.",
                cx,
            ))
            .children(empty.map(|text| note(text, cx)))
            .children(found)
    }

    fn render_group(
        &self,
        review: &Review,
        group: Group,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Vec<gpui_kit::AnyElement> {
        let name: SharedString = group
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&group.path)
            .to_owned()
            .into();
        let open = review.open.contains(&group.path);
        let (path, toggled) = (group.path.clone(), group.path.clone());
        let row = h_flex()
            .w_full()
            .h_8()
            .gap_2()
            .pl(px(20. * depth as f32))
            .child(div().w_5().when(group.is_folder && depth == 0, |this| {
                let icon = if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                this.child(
                    ui::tool(
                        SharedString::from(format!("open-{path}")),
                        icon,
                        "Show what is inside",
                    )
                    .accessibility_label(format!("Show {path}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(review) = &mut this.review
                            && !review.open.remove(&toggled)
                        {
                            review.open.insert(toggled.clone());
                        }
                        cx.notify();
                    })),
                )
            }))
            .child(
                Checkbox::new(SharedString::from(format!("take-{path}")))
                    .accessibility_label(format!("Include {path}"))
                    .checked(group.included > 0)
                    .indeterminate(group.included > 0 && group.included < group.files)
                    .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                        if let Some(review) = &mut this.review {
                            review.survey.include(&path, *checked);
                        }
                        cx.notify();
                    })),
            )
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(note(group.reason.label(), cx).w_40())
            .child(
                note(
                    match (group.is_folder, group.included == group.files) {
                        (false, _) => String::new(),
                        (true, true) => ui::count(group.files, "file"),
                        (true, false) => format!("{} of {} files", group.included, group.files),
                    },
                    cx,
                )
                .w_40(),
            )
            .child(note(readable(group.size), cx).w_20())
            .into_any_element();
        let mut rows = vec![row];
        if open {
            for inner in review.survey.groups(&group.path) {
                rows.extend(self.render_group(review, inner, depth + 1, cx));
            }
        }
        rows
    }

    fn render_review_actions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let busy = self.job.is_some();
        h_flex()
            .gap_2()
            .child(
                Button::new("create")
                    .primary()
                    .label("Create the project")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
            )
            .child(
                Button::new("back")
                    .label("Back")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.review = None;
                        cx.notify();
                    })),
            )
    }

    fn render_review(&self, review: &Review, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let survey = &review.survey;
        let loaders = Loader::ALL.into_iter().map(|loader| {
            Button::new(loader.id())
                .small()
                .outline()
                .label(loader.to_string())
                .selected(review.loader == loader)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(review) = &mut this.review {
                        review.loader = loader;
                    }
                    cx.notify();
                }))
                .into_any_element()
        });
        let loaders: Vec<_> = loaders.collect();
        let groups = survey.groups("");
        let rows: Vec<_> = groups
            .into_iter()
            .flat_map(|group| self.render_group(review, group, 0, cx))
            .collect();
        let packages = survey.packages.iter().filter(|file| file.included).count();
        let (count, size) = survey.included();
        v_flex()
            .w(px(820.))
            .py_6()
            .gap_3()
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child(format!("Import from {}", survey.source.kind.label())),
            )
            .children(survey.source.notes.iter().map(|text| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        ui::row_icon(IconName::Info, cx.theme().info)
                            .flex_none()
                            .mt_1(),
                    )
                    .child(div().flex_1().min_w_0().text_sm().child(text.clone()))
            }))
            .child(field("Name", &review.name))
            .child(field("Minecraft version", &review.minecraft))
            .child(
                h_flex()
                    .gap_3()
                    .child(div().w_40().flex_none().text_sm().child("Mod loader"))
                    .children(loaders),
            )
            .child(field("Loader version", &review.loader_version))
            .child(field("Memory (MB)", &review.memory))
            .child(
                h_flex()
                    .gap_3()
                    .child(div().w_40().flex_none().text_sm().child("Project folder"))
                    .child(Input::new(&review.folder).aria_label("Project folder")),
            )
            .child(ui::header("What goes into the project", cx))
            .child(note(
                format!(
                    "{packages} mods and packs, plus {count} files ({}). Leave out what the game \
                     writes on its own: your team would receive it too.",
                    readable(size)
                ),
                cx,
            ))
            .child(v_flex().w_full().children(rows))
            .child(
                Checkbox::new("ask-modrinth")
                    .label("Look for the mods on Modrinth, so that your team can download them")
                    .checked(review.ask_modrinth)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        if let Some(review) = &mut this.review {
                            review.ask_modrinth = *checked;
                        }
                        cx.notify();
                    })),
            )
    }
}

impl Render for Welcome {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match &self.review {
            Some(review) => self.render_review(review, cx).into_any_element(),
            None => self.render_home(cx).into_any_element(),
        };
        v_flex()
            .size_full()
            .child(TitleBar::new().child(div().text_sm().child("Grindstone IDE")))
            .child(
                div().flex_1().min_h_0().child(
                    v_flex()
                        .size_full()
                        .items_center()
                        .child(page)
                        .overflow_y_scrollbar(),
                ),
            )
            .when(self.review.is_some() || self.job.is_some(), |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .w_full()
                        .px_4()
                        .py_2()
                        .gap_4()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .when(self.review.is_some(), |this| {
                            this.child(self.render_review_actions(cx))
                        })
                        .children(
                            self.job
                                .as_ref()
                                .map(|job| div().text_sm().child(job.render())),
                        ),
                )
            })
    }
}
