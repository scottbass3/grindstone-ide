//! What the pack would become with another version of the game or another loader.

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div,
    px,
};
use grindstone_engine::{
    compat::{self, Cell, Support},
    pack::Loader,
};

use crate::{
    ide::{Content, Ide},
    ui,
};

/// Recent versions of the game shown at first.
const RECENT: usize = 5;
/// Versions of a loader offered.
const LOADERS: usize = 6;

#[derive(Default)]
pub struct State {
    games: Rc<Vec<String>>,
    cells: Rc<Vec<Cell>>,
    chosen: Option<Rc<Chosen>>,
    loader_version: String,
    keep_absent: bool,
}

/// One version, asked on every platform.
struct Chosen {
    cell: Cell,
    /// Most recent first.
    loaders: Vec<String>,
}

impl Ide {
    pub fn show_versions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show("versions", Content::Versions, window, cx);
        if self.versions.cells.is_empty() {
            self.compare_versions(None, window, cx);
        }
    }

    fn compare_versions(
        &mut self,
        added: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        let known = self.versions.games.to_vec();
        ui::run(
            self,
            "Asking Modrinth about other versions",
            window,
            cx,
            move |progress| {
                let all = compat::games()?;
                let mut wanted = known;
                if wanted.is_empty() {
                    wanted = all.iter().take(RECENT).cloned().collect();
                    wanted.push(project.manifest.minecraft.clone());
                }
                if let Some(added) = added {
                    anyhow::ensure!(
                        all.contains(&added),
                        "Minecraft {added} does not exist, or is older than 1.12"
                    );
                    wanted.push(added);
                }
                let games: Vec<String> = all
                    .into_iter()
                    .filter(|game| wanted.contains(game))
                    .collect();
                let cells = compat::matrix(&project, &games, progress)?;
                Ok((games, cells))
            },
            |this, (games, cells), _, _| {
                this.versions.games = Rc::new(games);
                this.versions.cells = Rc::new(cells);
            },
        );
    }

    fn add_game(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "Another version of Minecraft",
            "Its mods are looked for on Modrinth, for each loader.",
            "1.20.1",
            String::new(),
            "Compare",
            window,
            cx,
            move |game, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.compare_versions(Some(game), window, cx);
                });
            },
        );
    }

    fn choose_version(
        &mut self,
        loader: Loader,
        minecraft: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        ui::run(
            self,
            format!("Looking at {loader} {minecraft}"),
            window,
            cx,
            move |_| {
                Ok(Chosen {
                    cell: compat::check(&project, loader, &minecraft, true)?,
                    loaders: compat::loaders(loader, &minecraft)?,
                })
            },
            |this, chosen, _, _| {
                this.versions.loader_version = chosen.loaders.first().cloned().unwrap_or_default();
                this.versions.chosen = Some(Rc::new(chosen));
            },
        );
    }

    fn move_pack(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = self.versions.chosen.clone() else {
            return;
        };
        let cell = &chosen.cell;
        let disables = !self.versions.keep_absent;
        let version = self.versions.loader_version.clone();
        let mut text = format!(
            "{} will be replaced.",
            ui::count(cell.found.len(), "file of a mod").replace("file of a mods", "files of mods")
        );
        if !cell.absent.is_empty() && disables {
            text += &format!(" {} will be disabled.", ui::count(cell.absent.len(), "mod"));
        }
        text += " Your configs and scripts stay as they are: some may no longer work. Start a \
                 branch first to keep the current pack aside.";
        let this = cx.weak_entity();
        ui::confirm(
            format!(
                "Move the pack to Minecraft {} with {}?",
                cell.minecraft, cell.loader
            ),
            text,
            "Move the pack",
            window,
            cx,
            move |window, cx| {
                let (chosen, version) = (chosen.clone(), version.clone());
                let _ = this.update(cx, |this, cx| {
                    let cell = chosen.cell.clone();
                    this.change_mods(
                        "Moving the pack",
                        window,
                        cx,
                        move |project, store, progress| {
                            compat::change(project, store, &cell, &version, disables, progress)
                        },
                        |this, (), window, cx| {
                            // What was found depended on the mods of before.
                            this.versions = State::default();
                            this.updates.clear();
                            ui::inform("The pack was moved", window, cx);
                        },
                    );
                });
            },
        );
    }

    pub fn render_versions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let manifest = &self.project.manifest;
        let state = &self.versions;
        let column = || div().w(px(150.)).flex_none();
        let head = h_flex()
            .gap_2()
            .text_sm()
            .child(column().child(ui::note("Minecraft", cx)))
            .children(Loader::ALL.map(|loader| column().child(loader.to_string())));
        let rows = state.games.iter().map(|game| {
            let cells = Loader::ALL.map(|loader| {
                let mut same = state.cells.iter();
                let found = same.find(|cell| cell.loader == loader && cell.minecraft == *game);
                let content = match found {
                    None => ui::note("—", cx).into_any_element(),
                    Some(cell) => {
                        let is_current = manifest.loader == loader && manifest.minecraft == *game;
                        let is_chosen = state.chosen.as_ref().is_some_and(|chosen| {
                            chosen.cell.loader == loader && chosen.cell.minecraft == *game
                        });
                        let label = format!("{} of {}", cell.available(), cell.total());
                        let game = game.clone();
                        Button::new(SharedString::from(format!("{game}-{}", loader.id())))
                            .small()
                            .label(if is_current {
                                format!("{label} (now)")
                            } else {
                                label.clone()
                            })
                            .accessibility_label(format!("{loader} {game}: {label}"))
                            .selected(is_chosen)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_version(loader, game.clone(), window, cx);
                            }))
                            .into_any_element()
                    }
                };
                column().child(content)
            });
            h_flex()
                .gap_2()
                .text_sm()
                .child(column().child(game.clone()))
                .children(cells)
                .into_any_element()
        });
        let rows: Vec<AnyElement> = rows.collect();
        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child("Versions and loaders"),
            )
            .child(ui::note(
                format!(
                    "The pack is for Minecraft {} with {} {}. Here is how many of its mods exist \
                     on Modrinth for others. Choose one to see the details, with CurseForge.",
                    manifest.minecraft, manifest.loader, manifest.loader_version
                ),
                cx,
            ))
            .when(!rows.is_empty(), |page| {
                page.child(v_flex().gap_1().child(head).children(rows))
            })
            .child(
                h_flex().child(
                    Button::new("add-game")
                        .small()
                        .label("Another version…")
                        .on_click(cx.listener(|this, _, window, cx| this.add_game(window, cx))),
                ),
            )
            .children(
                state
                    .chosen
                    .as_ref()
                    .map(|chosen| self.render_chosen(chosen, cx)),
            )
            .overflow_y_scrollbar()
    }

    fn render_chosen(&self, chosen: &Chosen, cx: &mut Context<Self>) -> AnyElement {
        let (state, cell) = (&self.versions, &chosen.cell);
        let names = |keys: &[String]| {
            let mods = &self.project.manifest.mods;
            let names = keys.iter().filter_map(|key| mods.get(key));
            names
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let list = |title: String, keys: &[String]| {
            (!keys.is_empty()).then(|| {
                v_flex()
                    .gap_1()
                    .child(ui::header(title, cx))
                    .child(div().text_sm().child(names(keys)))
            })
        };
        let lists = [
            list(
                format!("Not available ({})", cell.absent.len()),
                &cell.absent,
            ),
            list(
                format!("To check yourself ({})", cell.unknown.len()),
                &cell.unknown,
            ),
        ];
        let mut notes: Vec<String> = compat::limits(cell.loader, &cell.minecraft)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if compat::support(cell.loader, &cell.minecraft) != Support::Tried {
            notes.insert(
                0,
                "This version was not tried with Grindstone IDE yet.".into(),
            );
        }
        let versions = chosen.loaders.iter().take(LOADERS).map(|version| {
            let value = version.clone();
            Button::new(SharedString::from(format!("loader-{version}")))
                .small()
                .label(version.clone())
                .selected(*version == state.loader_version)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.versions.loader_version.clone_from(&value);
                    cx.notify();
                }))
        });
        let versions: Vec<_> = versions.collect();
        let can_move = !versions.is_empty();
        v_flex()
            .gap_3()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .font_semibold()
                    .child(format!("Minecraft {} with {}", cell.minecraft, cell.loader)),
            )
            .child(div().text_sm().child(format!(
                "{} work as they are, {} have another file",
                ui::count(cell.same.len(), "mod"),
                cell.found.len()
            )))
            .children(notes.into_iter().map(|text| ui::note(text, cx)))
            .children(lists.into_iter().flatten())
            .child(ui::header("Version of the loader", cx))
            .child(h_flex().flex_wrap().gap_1().children(versions))
            .when(!cell.absent.is_empty(), |page| {
                page.child(
                    Checkbox::new("disable-absent")
                        .label("Disable the mods that are not available")
                        .checked(!state.keep_absent)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.versions.keep_absent = !*checked;
                            cx.notify();
                        })),
                )
            })
            .when(can_move, |page| {
                page.child(
                    h_flex().child(
                        Button::new("move-pack")
                            .small()
                            .primary()
                            .label("Move the pack…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.move_pack(window, cx)),
                            ),
                    ),
                )
            })
            .into_any_element()
    }
}
