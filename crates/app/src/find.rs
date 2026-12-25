//! Finding anything in the pack: files, mods, items, recipes and text.

use std::{collections::BTreeMap, rc::Rc, sync::Arc, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState, Position},
    list::ListItem,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    SharedString, Styled as _, Task, Window, div, uniform_list,
};
use grindstone_engine::{
    index::{self, Catalog, Hit, Place, Recipe},
    launcher::Launcher,
};

use crate::{
    ide::{Content, Ide, SideView},
    ui,
};

pub struct Finder {
    pub query: Entity<InputState>,
    hits: Rc<Vec<Hit>>,
    /// Text that `hits` answers.
    answered: String,
    pub catalog: Option<Arc<Catalog>>,
    /// Files the catalog was read from.
    read_from: Vec<String>,
    reading: Task<()>,
    searching: Task<()>,
}

impl Finder {
    pub fn new(query: Entity<InputState>) -> Self {
        Self {
            query,
            hits: Rc::default(),
            answered: String::new(),
            catalog: None,
            read_from: Vec::new(),
            reading: Task::ready(()),
            searching: Task::ready(()),
        }
    }
}

enum Row {
    Header(&'static str, usize),
    Hit(Hit),
}

fn kind(hit: &Hit) -> &'static str {
    match hit {
        Hit::Mod(_) => "Mods",
        Hit::File(_) => "Files",
        Hit::Item(_) => "Items and blocks",
        Hit::Recipe(_) => "Recipes",
        Hit::Text(_) => "Text",
    }
}

/// Longest list shown in a page.
const SHOWN: usize = 40;

impl Ide {
    /// Reads the jars again when the mods changed.
    pub fn update_catalog(&mut self, cx: &mut Context<Self>) {
        let from: Vec<String> = self
            .project
            .enabled()
            .filter(|(_, file)| file.is_mod() && self.store.has(file))
            .map(|(_, file)| file.sha512.clone())
            .collect();
        if from == self.finder.read_from {
            return;
        }
        self.finder.read_from = from;
        let (project, store) = (self.project.clone(), self.store.clone());
        self.finder.reading = cx.spawn(async move |this, cx| {
            let catalog = cx
                .background_spawn(async move {
                    let launcher = Launcher::open().ok();
                    let files = launcher.as_ref().map(Launcher::root);
                    index::catalog(&project, &store, files)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finder.catalog = catalog.ok().map(Arc::new);
                this.find(cx);
                this.check_identifiers();
                cx.notify();
            });
        });
    }

    pub fn show_finder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.side = SideView::Search;
        self.finder
            .query
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub fn find(&mut self, cx: &mut Context<Self>) {
        let query = self.finder.query.read(cx).value().trim().to_owned();
        let (project, catalog) = (self.project.clone(), self.finder.catalog.clone());
        // Replacing the task cancels the previous one: this debounces typing.
        self.finder.searching = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let asked = query.clone();
            let hits = cx
                .background_spawn(
                    async move { index::search(&project, catalog.as_deref(), &query) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finder.hits = Rc::new(hits);
                this.finder.answered = asked;
                cx.notify();
            });
        });
    }

    fn open_place(&mut self, place: &Place, window: &mut Window, cx: &mut Context<Self>) {
        let position = Position::new(place.line as u32, place.column as u32);
        let path = format!("content/{}", place.path);
        self.open(&path, Some(position), window, cx);
    }

    fn open_hit(&mut self, hit: &Hit, window: &mut Window, cx: &mut Context<Self>) {
        match hit {
            Hit::File(path) => self.open(&format!("content/{path}"), None, window, cx),
            Hit::Mod(key) => self.show(key, Content::Mod, window, cx),
            Hit::Item(id) => self.show(id, Content::Item, window, cx),
            Hit::Recipe(id) => self.show(id, Content::Recipe, window, cx),
            Hit::Text(place) => self.open_place(place, window, cx),
        }
    }

    /// Shows the item or the recipe named under the cursor of the editor.
    pub fn look_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.id_under_cursor(cx) else {
            return ui::inform(
                "Place the cursor on an identifier, such as minecraft:stone",
                window,
                cx,
            );
        };
        let is_item = id.starts_with('#')
            || self.finder.catalog.as_ref().is_none_or(|catalog| {
                catalog.items.contains_key(&id) || catalog.recipe(&id).is_none()
            });
        let content = if is_item {
            Content::Item
        } else {
            Content::Recipe
        };
        self.show(&id, content, window, cx);
    }

    pub fn render_finder(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut rows = Vec::new();
        for hit in self.finder.hits.iter() {
            let name = kind(hit);
            match rows.iter_mut().rev().find_map(|row| match row {
                Row::Header(name, count) => Some((name, count)),
                Row::Hit(_) => None,
            }) {
                Some((last, count)) if *last == name => *count += 1,
                _ => rows.push(Row::Header(name, 1)),
            }
            rows.push(Row::Hit(hit.clone()));
        }
        let hint = if self.finder.query.read(cx).value().trim().is_empty() {
            Some("Search files, mods, items, recipes, and the text of the project's files.")
        } else if rows.is_empty() && !self.finder.answered.is_empty() {
            Some("Nothing found.")
        } else {
            None
        };
        let is_reading = self.finder.catalog.is_none();
        let (rows, ide, catalog) = (Rc::new(rows), cx.entity(), self.finder.catalog.clone());
        let mods = self.project.manifest.mods.clone();
        let list = uniform_list("found-list", rows.len(), move |range, _, cx| {
            range
                .map(|ix| render_row(ix, &rows[ix], &ide, catalog.as_deref(), &mods, cx))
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
                        Input::new(&self.finder.query)
                            .small()
                            .cleanable(true)
                            .aria_label("Search the pack"),
                    )
                    .when(is_reading, |this| {
                        this.child(ui::note("Reading the items and recipes of the mods…", cx))
                    })
                    .children(hint.map(|hint| ui::note(hint, cx))),
            )
            .child(div().flex_1().min_h_0().child(list))
    }

    /// Name of the mod that adds something, with its key.
    fn owner(&self, namespace: &str) -> Option<(String, String)> {
        let key = index::mod_of(&self.project, &self.now.jars, namespace)?;
        Some((
            key.clone(),
            self.project.manifest.mods.get(key)?.name.clone(),
        ))
    }

    fn mod_link(&self, id: &'static str, namespace: &str, cx: &mut Context<Self>) -> AnyElement {
        match self.owner(namespace) {
            Some((key, name)) => h_flex()
                .child(
                    Button::new(id)
                        .link()
                        .small()
                        .label(name)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show(&key, Content::Mod, window, cx)
                        })),
                )
                .into_any_element(),
            None if namespace == "minecraft" => {
                div().text_sm().child("Minecraft").into_any_element()
            }
            None => {
                ui::note(format!("No mod of the pack is named {namespace}"), cx).into_any_element()
            }
        }
    }

    fn recipe_links<'a>(
        &self,
        title: &'static str,
        recipes: impl Iterator<Item = &'a Recipe>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let recipes: Vec<&Recipe> = recipes.collect();
        let rows = recipes.iter().take(SHOWN).map(|recipe| {
            let (id, kind) = (recipe.id.clone(), recipe.kind.clone());
            h_flex()
                .gap_2()
                .child(
                    Button::new(SharedString::from(format!("{title}-{id}")))
                        .link()
                        .small()
                        .label(id.clone())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show(&id, Content::Recipe, window, cx);
                        })),
                )
                .child(ui::note(kind, cx))
                .into_any_element()
        });
        let rows: Vec<AnyElement> = rows.collect();
        section(title, recipes.len(), rows, cx)
    }

    fn item_links(
        &self,
        title: &'static str,
        ids: &[String],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let catalog = self.finder.catalog.clone();
        let rows = ids.iter().take(SHOWN).map(|id| {
            let name = catalog
                .as_ref()
                .and_then(|catalog| catalog.items.get(id))
                .map_or(String::new(), |item| item.name.clone());
            let id = id.clone();
            h_flex()
                .gap_2()
                .child(
                    Button::new(SharedString::from(format!("{title}-{id}")))
                        .link()
                        .small()
                        .label(id.clone())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show(&id, Content::Item, window, cx);
                        })),
                )
                .child(ui::note(name, cx))
                .into_any_element()
        });
        let rows: Vec<AnyElement> = rows.collect();
        section(title, ids.len(), rows, cx)
    }

    fn places(&self, id: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let places = self.now.mentions.of(id);
        let rows = places.iter().take(SHOWN).enumerate().map(|(ix, place)| {
            let target = place.clone();
            h_flex()
                .gap_2()
                .min_w_0()
                .child(
                    Button::new(("place", ix))
                        .link()
                        .small()
                        .label(format!("{}:{}", place.path, place.line + 1))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_place(&target, window, cx);
                        })),
                )
                .child(ui::note(place.text.clone(), cx).min_w_0().truncate())
                .into_any_element()
        });
        let rows: Vec<AnyElement> = rows.collect();
        section("Named in your files", places.len(), rows, cx)
    }

    pub fn render_item(&self, id: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let page = v_flex().size_full().p_6().gap_2();
        let plain = id.trim_start_matches('#');
        let namespace = plain.split(':').next().unwrap_or_default();
        let Some(catalog) = self.finder.catalog.clone() else {
            return page
                .child("The items of the mods are still being read.")
                .overflow_y_scrollbar();
        };
        let item = catalog.items.get(id);
        let title = match item {
            Some(item) if !item.name.is_empty() => item.name.clone(),
            _ => id.to_owned(),
        };
        let what = match item {
            _ if id.starts_with('#') => "Tag",
            Some(item) if item.is_block => "Block",
            Some(_) => "Item",
            None => "Not an item or a block known by the mods. It may be created by a script",
        };
        let tags: Vec<String> = catalog.tags_of(id).into_iter().map(str::to_owned).collect();
        page.child(div().text_xl().font_semibold().child(title))
            .child(ui::note(format!("{what} · {id}"), cx))
            .child(self.mod_link("item-mod", namespace, cx))
            .children(self.places(id, cx))
            .children(self.item_links("Contains", catalog.in_tag(id), cx))
            .children(self.recipe_links("Made by", catalog.recipes_making(id), cx))
            .children(self.recipe_links("Used by", catalog.recipes_using(id).into_iter(), cx))
            .children(self.item_links("In the tags", &tags, cx))
            .child(ui::note(
                "Recipes are those of the mods, before your scripts change them.",
                cx,
            ))
            .overflow_y_scrollbar()
    }

    pub fn render_recipe(&self, id: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let page = v_flex().size_full().p_6().gap_2();
        let catalog = self.finder.catalog.clone();
        let Some(recipe) = catalog.as_ref().and_then(|catalog| catalog.recipe(id)) else {
            return page
                .child("This recipe is not in the mods of the pack.")
                .children(self.places(id, cx))
                .overflow_y_scrollbar();
        };
        let owner = index::owner(&self.project, recipe).cloned();
        page.child(div().text_xl().font_semibold().child(id.to_owned()))
            .child(ui::note(format!("Recipe · {}", recipe.kind), cx))
            .children(owner.map(|key| {
                let name = self
                    .project
                    .manifest
                    .mods
                    .get(&key)
                    .map_or_else(|| key.clone(), |entry| entry.name.clone());
                h_flex().child(
                    Button::new("recipe-mod")
                        .link()
                        .small()
                        .label(name)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show(&key, Content::Mod, window, cx);
                        })),
                )
            }))
            .children(self.item_links("Makes", &recipe.makes, cx))
            .children(self.item_links("Uses", &recipe.uses, cx))
            .children(self.places(id, cx))
            .overflow_y_scrollbar()
    }

    /// Files of the project that name something of a mod.
    pub fn files_naming(&self, key: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let namespaces = index::namespaces(&self.project, &self.now.jars, key);
        let files: BTreeMap<String, usize> = self.now.mentions.of_namespaces(&namespaces);
        let count = files.len();
        let rows = files.into_iter().take(SHOWN).map(|(path, times)| {
            let target = format!("content/{path}");
            h_flex()
                .gap_2()
                .child(
                    Button::new(SharedString::from(format!("names-{path}")))
                        .link()
                        .small()
                        .label(path)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open(&target, None, window, cx);
                        })),
                )
                .child(ui::note(ui::count(times, "time"), cx))
                .into_any_element()
        });
        let rows: Vec<AnyElement> = rows.collect();
        section("Files that name its items", count, rows, cx)
    }
}

/// A title with its rows, or nothing.
fn section(title: &str, count: usize, rows: Vec<AnyElement>, cx: &App) -> Vec<AnyElement> {
    if rows.is_empty() {
        return rows;
    }
    let hidden = count - rows.len();
    let title = ui::header(format!("{title} ({count})"), cx).into_any_element();
    let more =
        (hidden > 0).then(|| ui::note(format!("… and {hidden} more"), cx).into_any_element());
    std::iter::once(title).chain(rows).chain(more).collect()
}

fn render_row(
    ix: usize,
    row: &Row,
    ide: &Entity<Ide>,
    catalog: Option<&Catalog>,
    mods: &BTreeMap<String, grindstone_engine::pack::Entry>,
    cx: &App,
) -> AnyElement {
    let hit = match row {
        Row::Header(name, count) => {
            let more = if *count >= index::LIMIT { "+" } else { "" };
            return ui::header(format!("{name} ({count}{more})"), cx)
                .px_2()
                .into_any_element();
        }
        Row::Hit(hit) => hit.clone(),
    };
    let split = |path: &str| {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        (name.to_owned(), folder.to_owned())
    };
    let (icon, (main, detail)) = match &hit {
        Hit::File(path) => (IconName::File, split(path)),
        Hit::Mod(key) => {
            let name = mods.get(key).map_or(key, |entry| &entry.name);
            (IconName::Cpu, (name.clone(), String::new()))
        }
        Hit::Item(id) => {
            let name = catalog
                .and_then(|catalog| catalog.items.get(id))
                .map_or("", |item| &item.name);
            let names = if name.is_empty() {
                (id.clone(), String::new())
            } else {
                (name.to_owned(), id.clone())
            };
            (IconName::Star, names)
        }
        Hit::Recipe(id) => (IconName::BookOpen, (id.clone(), String::new())),
        Hit::Text(place) => {
            let (name, _) = split(&place.path);
            let at = format!("{name}:{}", place.line + 1);
            (IconName::CaseSensitive, (place.text.clone(), at))
        }
    };
    let ide = ide.clone();
    ListItem::new(ix)
        .accessibility_label(format!("{main} {detail}"))
        .w_full()
        .h_7()
        .py_0()
        .px_2()
        .child(
            h_flex()
                .w_full()
                .gap_2()
                .text_sm()
                .child(ui::row_icon(icon, cx.theme().muted_foreground).flex_none())
                .child(div().min_w_0().truncate().child(main))
                .child(ui::note(detail, cx).min_w_0().truncate()),
        )
        .on_click(move |_, window, cx| {
            ide.update(cx, |ide, cx| ide.open_hit(&hit, window, cx));
        })
        .into_any_element()
}
