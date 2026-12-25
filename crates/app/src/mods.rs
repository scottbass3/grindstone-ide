//! The mods of the pack: list, details, search and missing files.

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    list::ListItem,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Styled as _,
    Window, div, uniform_list,
};
use grindstone_engine::{
    jar::Kind,
    mods::{self, Available, Found, Missing},
    project::Project,
};

use crate::{
    ide::{Content, Ide},
    ui,
    welcome::choose,
};

impl Ide {
    /// Changes the project in the background, then shows the result.
    pub fn change_mods<T: Send + 'static>(
        &mut self,
        label: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(
            &mut Project,
            &grindstone_engine::store::Store,
            grindstone_engine::Progress,
        ) -> anyhow::Result<T>
        + Send
        + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        // `pack.toml` may be open.
        self.save_all(window, cx);
        let (root, store) = (self.project.root.clone(), self.store.clone());
        ui::run(
            self,
            label,
            window,
            cx,
            move |progress| {
                let mut project = Project::open(&root)?;
                let result = work(&mut project, &store, progress)?;
                Ok((project, result))
            },
            |this, (project, result), window, cx| {
                this.project = project;
                done(this, result, window, cx);
                this.refresh(true, window, cx);
            },
        );
    }

    pub fn search_mods(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        let project = self.project.clone();
        let work = move |_: grindstone_engine::Progress| mods::search(&project, &query);
        ui::run(
            self,
            "Searching",
            window,
            cx,
            work,
            |this, found, window, cx| {
                if found.is_empty() {
                    ui::inform("Nothing found for this version of the game", window, cx);
                }
                this.found = Rc::new(found);
            },
        );
    }

    fn add_mod(&mut self, found: &Found, window: &mut Window, cx: &mut Context<Self>) {
        let source = found.source.clone();
        self.change_mods(
            format!("Adding {}", found.name),
            window,
            cx,
            move |project, store, progress| {
                let keys = mods::add(project, store, &source, progress)?;
                let names = keys
                    .iter()
                    .map(|key| project.manifest.mods[key].name.clone());
                Ok(names.collect::<Vec<_>>())
            },
            |_, names, window, cx| ui::inform(format!("Added: {}", names.join(", ")), window, cx),
        );
    }

    fn add_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        choose("Add", true, window, cx, |this, path, window, cx| {
            this.change_mods(
                "Adding the file",
                window,
                cx,
                move |project, store, _| mods::add_file(project, store, &path),
                |this, key, window, cx| this.show(&key, Content::Mod, window, cx),
            );
        });
    }

    pub fn set_disabled(
        &mut self,
        key: String,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_mods(
            "Updating the pack",
            window,
            cx,
            move |project, _, _| mods::set_disabled(project, &key, disabled),
            |_, (), _, _| {},
        );
    }

    fn remove_mod(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .project
            .manifest
            .mods
            .get(&key)
            .map_or(key.clone(), |entry| entry.name.clone());
        let needed = mods::dependents(&self.project, &self.now.jars, &key);
        let description = if needed.is_empty() {
            "No other mod needs it. Its config files stay in the project.".to_owned()
        } else {
            format!("These mods need it: {}.", needed.join(", "))
        };
        let this = cx.weak_entity();
        ui::confirm(
            format!("Remove {name}?"),
            description,
            "Remove",
            window,
            cx,
            move |window, cx| {
                let key = key.clone();
                let _ = this.update(cx, |this, cx| {
                    this.change_mods(
                        "Removing the mod",
                        window,
                        cx,
                        move |project, _, _| mods::remove(project, &key).map(|()| key),
                        |this, key, _, cx| {
                            let shown = |tab: &crate::ide::OpenTab| {
                                tab.path == key && matches!(tab.content, Content::Mod)
                            };
                            if let Some(ix) = this.tabs.iter().position(shown) {
                                this.close_now(ix, cx);
                            }
                        },
                    );
                });
            },
        );
    }

    fn check_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project.clone();
        let work = move |_: grindstone_engine::Progress| mods::updates(&project);
        ui::run(
            self,
            "Looking for updates",
            window,
            cx,
            work,
            |this, updates, window, cx| {
                ui::inform(
                    match updates.len() {
                        0 => "Every mod is up to date".to_owned(),
                        1 => "1 mod has a newer version".to_owned(),
                        count => format!("{count} mods have a newer version"),
                    },
                    window,
                    cx,
                );
                this.updates = updates
                    .into_iter()
                    .map(|update| (update.key.clone(), update))
                    .collect();
            },
        );
    }

    fn update_mod(&mut self, update: Available, window: &mut Window, cx: &mut Context<Self>) {
        let Some(note) = self.note_about(&update.key) else {
            return self.install_update(update, window, cx);
        };
        let this = cx.weak_entity();
        ui::confirm(
            format!("Update {}?", update.name),
            format!("There is a note about this mod: “{note}”"),
            "Update anyway",
            window,
            cx,
            move |window, cx| {
                let update = update.clone();
                let _ = this.update(cx, |this, cx| this.install_update(update, window, cx));
            },
        );
    }

    fn install_update(&mut self, update: Available, window: &mut Window, cx: &mut Context<Self>) {
        self.change_mods(
            format!("Updating {}", update.name),
            window,
            cx,
            move |project, store, _| mods::update(project, store, &update).map(|()| update.key),
            |this, key, _, _| {
                this.updates.remove(&key);
            },
        );
    }

    pub fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (project, store) = (self.project.clone(), self.store.clone());
        ui::run(
            self,
            "Downloading the files of the pack",
            window,
            cx,
            move |progress| mods::fetch(&project, &store, progress),
            |this, missing, window, cx| {
                this.show_missing(missing, window, cx);
                this.refresh(true, window, cx);
            },
        );
    }

    /// Shows the files left to find. Their tab closes on the next refresh when there are none.
    pub fn show_missing(
        &mut self,
        missing: Vec<Missing>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !missing.is_empty() {
            self.show("missing", Content::Missing(Rc::new(missing)), window, cx);
            return;
        }
        ui::inform("Every file of the pack is on this computer", window, cx);
    }

    fn provide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        choose("Look here", false, window, cx, |this, path, window, cx| {
            let (project, store) = (this.project.clone(), this.store.clone());
            ui::run(
                this,
                "Looking for the missing files",
                window,
                cx,
                move |_| {
                    let found = mods::provide(&project, &store, &path)?;
                    Ok((found, project.missing(&store)))
                },
                |this, (found, left), window, cx| {
                    if found.is_empty() {
                        ui::fail("None of the missing files is in this folder", window, cx);
                        return;
                    }
                    // Keeps the reasons already shown.
                    let reasons = this.tabs.iter().find_map(|tab| match &tab.content {
                        Content::Missing(missing) => Some(missing.clone()),
                        _ => None,
                    });
                    let missing = reasons
                        .iter()
                        .flat_map(|missing| missing.iter())
                        .filter(|missing| left.iter().any(|(key, _)| *key == missing.key))
                        .cloned()
                        .collect();
                    this.show_missing(missing, window, cx);
                    this.refresh(true, window, cx);
                },
            );
        });
    }

    pub fn render_mods(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let query = self.mod_filter.read(cx).value().trim().to_lowercase();
        let pack = &self.project.manifest;
        let mut rows: Vec<(String, String, bool, bool)> = pack
            .mods
            .iter()
            .filter(|(key, entry)| {
                entry.name.to_lowercase().contains(&query) || key.contains(&query)
            })
            .map(|(key, entry)| {
                let newer = self.updates.contains_key(key);
                (key.clone(), entry.name.clone(), entry.disabled, newer)
            })
            .collect();
        // Updates first, once they are known.
        rows.sort_by_key(|(_, name, _, newer)| (!*newer, name.to_lowercase()));
        let (rows, ide) = (Rc::new(rows), cx.entity());
        let count = rows.len();
        let list = uniform_list("mods", rows.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let (key, name, disabled, newer) = rows[ix].clone();
                    let ide = ide.clone();
                    ListItem::new(ix)
                        .accessibility_label(name.clone())
                        .w_full()
                        .h_7()
                        .py_0()
                        .px_2()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .text_sm()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .when(disabled, |this| {
                                            this.text_color(cx.theme().muted_foreground)
                                                .line_through()
                                        })
                                        .child(name),
                                )
                                .when(disabled, |this| this.child(ui::note("disabled", cx)))
                                .when(newer, |this| {
                                    this.child(ui::row_icon(IconName::ArrowUp, cx.theme().success))
                                }),
                        )
                        .on_click(move |_, window, cx| {
                            ide.update(cx, |ide, cx| ide.show(&key, Content::Mod, window, cx));
                        })
                })
                .collect::<Vec<_>>()
        })
        .size_full();
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .p_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("add-mods")
                                    .small()
                                    .primary()
                                    .icon(IconName::Plus)
                                    .label("Add…")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show("add", Content::AddMods, window, cx);
                                        this.search.update(cx, |input, cx| input.focus(window, cx));
                                    })),
                            )
                            .child(
                                Button::new("add-file")
                                    .small()
                                    .label("Add a file…")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.add_file(window, cx)
                                        }),
                                    ),
                            )
                            .child(Button::new("updates").small().label("Updates").on_click(
                                cx.listener(|this, _, window, cx| this.check_updates(window, cx)),
                            )),
                    )
                    .child(
                        h_flex().child(
                            Button::new("find-culprit")
                                .small()
                                .label("Find which mod causes a problem…")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_trials(window, cx);
                                })),
                        ),
                    )
                    .when(self.now.missing > 0, |this| {
                        this.child(
                            Button::new("fetch")
                                .small()
                                .warning()
                                .label(format!("Get {} missing files", self.now.missing))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.fetch(window, cx)),
                                ),
                        )
                    })
                    .child(
                        Input::new(&self.mod_filter)
                            .small()
                            .cleanable(true)
                            .aria_label("Find a mod"),
                    )
                    .child(ui::note(
                        ui::count_as(count, "mod or pack", "mods and packs"),
                        cx,
                    )),
            )
            .child(div().flex_1().min_h_0().child(list))
    }

    pub fn render_mod(&self, key: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let page = v_flex().size_full().p_6().gap_3();
        let Some(entry) = self.project.manifest.mods.get(key) else {
            return page
                .child("This mod is no longer in the pack.")
                .overflow_y_scrollbar();
        };
        let file = self.project.lock.files.get(key);
        let jar = file.and_then(|file| self.now.jars.get(&file.sha512));
        let loader = self.project.manifest.loader;
        let main = jar.and_then(|jar| jar.main(loader));
        let origin = match file {
            Some(file) if file.modrinth.is_some() => "Modrinth",
            Some(file) if file.curseforge.is_some() => "CurseForge",
            Some(file) if file.github.is_some() => "GitHub",
            _ => "Local file: your team has to get it from you",
        };
        let detail = |label: &'static str, value: String| {
            h_flex()
                .gap_3()
                .text_sm()
                .child(ui::note(label, cx).w_32().flex_none())
                .child(div().min_w_0().child(value))
        };
        let names = |kind: Kind| {
            let list = main.map(|main| {
                let wanted = main.dependencies.iter().filter(|found| found.kind == kind);
                let platform = ["minecraft", "neoforge", "java", "fabricloader"];
                wanted
                    .filter(|found| !platform.contains(&found.id.as_str()))
                    .map(|found| found.id.clone())
                    .collect::<Vec<_>>()
            });
            list.filter(|list| !list.is_empty())
                .map(|list| list.join(", "))
        };
        let needed = mods::dependents(&self.project, &self.now.jars, key);
        let configs = main
            .map(|main| mods::related_files(&self.project, &main.id))
            .unwrap_or_default();
        let (toggle, remove, noted) = (key.to_owned(), key.to_owned(), key.to_owned());
        let disabled = entry.disabled;
        let actions = h_flex()
            .gap_2()
            .when_some(self.updates.get(key).cloned(), |this, update| {
                this.child(
                    Button::new("update-mod")
                        .small()
                        .primary()
                        .label(format!("Update to {}", update.to))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.update_mod(update.clone(), window, cx);
                        })),
                )
            })
            .child(
                Button::new("toggle-mod")
                    .small()
                    .label(if disabled { "Enable" } else { "Disable" })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_disabled(toggle.clone(), !disabled, window, cx);
                    })),
            )
            .child(
                Button::new("note-mod")
                    .small()
                    .label(if entry.note.is_some() {
                        "Change the note…"
                    } else {
                        "Add a note…"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_note(noted.clone(), window, cx);
                    })),
            )
            .child(
                Button::new("remove-mod")
                    .small()
                    .danger()
                    .label("Remove…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.remove_mod(remove.clone(), window, cx)
                    })),
            )
            .child(ui::link(
                "mod-page",
                "Open its page",
                file.and_then(|file| file.page()),
            ));
        page.child(div().text_xl().font_semibold().child(entry.name.clone()))
            .child(actions)
            .children(main.map(|main| detail("Version", main.version.clone())))
            .children(main.map(|main| detail("Mod ID", main.id.clone())))
            .children(file.map(|file| detail("File", file.path.clone())))
            .child(detail("Origin", origin.to_owned()))
            .children(entry.note.clone().map(|note| detail("Note", note)))
            .children(names(Kind::Required).map(|names| detail("Requires", names)))
            .children(names(Kind::Optional).map(|names| detail("Works with", names)))
            .when(!needed.is_empty(), |this| {
                this.child(detail("Needed by", needed.join(", ")))
            })
            .when(!configs.is_empty(), |this| {
                this.child(ui::header("Its config files", cx))
                    .children(configs.into_iter().map(|path| {
                        let target = format!("content/{path}");
                        h_flex().child(
                            Button::new(SharedString::from(format!("config-{path}")))
                                .link()
                                .small()
                                .label(path)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open(&target, None, window, cx);
                                })),
                        )
                    }))
            })
            .children(self.files_naming(key, cx))
            .overflow_y_scrollbar()
    }

    pub fn render_search(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (found, ide) = (self.found.clone(), cx.entity());
        let list = uniform_list("found", found.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let (result, ide) = (found[ix].clone(), ide.clone());
                    h_flex()
                        .id(ix)
                        .w_full()
                        .h_16()
                        .px_4()
                        .gap_3()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_semibold().truncate().child(result.name.clone()))
                                .child(ui::note(result.description.clone(), cx).truncate()),
                        )
                        .child(ui::note(
                            match result.source {
                                mods::Source::Modrinth(_) => "Modrinth",
                                mods::Source::CurseForge(_) => "CurseForge",
                                mods::Source::GitHub { .. } => "GitHub",
                            },
                            cx,
                        ))
                        .child(
                            Button::new(("add-found", ix))
                                .small()
                                .primary()
                                .label("Add")
                                .accessibility_label(format!("Add {}", result.name))
                                .on_click(move |_, window, cx| {
                                    ide.update(cx, |ide, cx| ide.add_mod(&result, window, cx));
                                }),
                        )
                })
                .collect::<Vec<_>>()
        })
        .size_full();
        let pack = &self.project.manifest;
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .p_4()
                    .gap_2()
                    .child(Input::new(&self.search).aria_label("Search for mods"))
                    .child(
                        Button::new("search")
                            .primary()
                            .icon(IconName::Search)
                            .label("Search")
                            .on_click(cx.listener(|this, _, window, cx| this.search_mods(window, cx))),
                    ),
            )
            .child(
                ui::note(
                    format!(
                        "Only what exists for Minecraft {} and {}. The mods it requires are added too.",
                        pack.minecraft, pack.loader
                    ),
                    cx,
                )
                .px_4()
                .pb_2(),
            )
            .child(div().flex_1().min_h_0().child(list))
    }

    pub fn render_missing(
        &self,
        missing: &Rc<Vec<Missing>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let rows = missing.iter().enumerate().map(|(ix, missing)| {
            h_flex()
                .w_full()
                .py_2()
                .gap_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(missing.file.file_name().to_owned())
                        .child(ui::note(missing.reason.clone(), cx)),
                )
                .child(ui::link(
                    ("missing-page", ix),
                    "Open its page",
                    missing.file.page(),
                ))
        });
        v_flex()
            .size_full()
            .p_6()
            .gap_3()
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child(format!("{} files are missing", missing.len())),
            )
            .child(ui::note(
                "Download them from their page, then choose the folder where they are. Only the \
                 exact files of the pack are accepted.",
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("provide")
                            .primary()
                            .label("Look in a folder…")
                            .on_click(cx.listener(|this, _, window, cx| this.provide(window, cx))),
                    )
                    .child(
                        Button::new("retry")
                            .label("Try to download again")
                            .on_click(cx.listener(|this, _, window, cx| this.fetch(window, cx))),
                    ),
            )
            .children(rows)
            .overflow_y_scrollbar()
    }
}
