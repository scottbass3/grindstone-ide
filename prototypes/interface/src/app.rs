use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffFile, DiffMode, DiffState},
    h_flex,
    highlighter::{Diagnostic, DiagnosticSeverity},
    input::{Editor, EditorState, InputEvent, Position},
    list::ListItem,
    notification::Notification,
    resizable::{h_resizable, resizable_panel, v_resizable},
    status_bar::StatusBar,
    tab::{Tab, TabBar},
    tree::{TreeItem, TreeState, tree},
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _, px, relative, uniform_list,
};

use crate::git::{Change, Repository, Status};
use crate::lsp::{self, Client, ScriptProvider};
use crate::pack::{Pack, Problem};

gpui_kit::actions!(ide, [Save, CloseTab]);

pub fn init(cx: &mut App) {
    let mac = cfg!(target_os = "macos");
    cx.bind_keys([
        KeyBinding::new(if mac { "cmd-s" } else { "ctrl-s" }, Save, Some("Ide")),
        KeyBinding::new(if mac { "cmd-w" } else { "ctrl-w" }, CloseTab, Some("Ide")),
    ]);
}

enum Content {
    Edit {
        editor: Entity<EditorState>,
        dirty: bool,
        _subscription: Subscription,
    },
    Diff(Entity<DiffState>),
    Conflict {
        diff: Entity<DiffState>,
        _subscription: Subscription,
    },
}

struct OpenTab {
    path: String,
    content: Content,
}

impl OpenTab {
    fn title(&self) -> String {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        match &self.content {
            Content::Edit { dirty: true, .. } => format!("{name} ●"),
            Content::Edit { .. } => name.to_owned(),
            Content::Diff(_) => format!("{name} (diff)"),
            Content::Conflict { .. } => format!("{name} (conflict)"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SideView {
    Explorer,
    Changes,
}

enum Server {
    Starting,
    Ready(Arc<Client>),
    Unavailable(SharedString),
}

pub struct Ide {
    pack: Pack,
    repository: Repository,
    branch: SharedString,
    side_view: SideView,
    tree: Entity<TreeState>,
    changes: Rc<Vec<Change>>,
    tabs: Vec<OpenTab>,
    active: usize,
    server: Server,
    pack_problems: Vec<Problem>,
    script_problems: Vec<Problem>,
    _analysis: Task<()>,
}

fn server_path() -> PathBuf {
    std::env::var_os("GRINDSTONE_TS_SERVER").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/typescript/lib/tsc"),
        PathBuf::from,
    )
}

fn language(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "js" => "javascript",
        "ts" => "typescript",
        // gpui-kit has no JSON5 grammar.
        "json" | "json5" | "mcmeta" => "json",
        "toml" => "toml",
        "yml" | "yaml" => "yaml",
        "md" => "markdown",
        _ => "text",
    }
}

impl Ide {
    pub fn new(pack: Pack, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_window_title(&format!("{} - Grindstone IDE", pack.name));
        let tree = cx.new(|cx| TreeState::new(cx));
        let repository = Repository::new(&pack.root);

        cx.spawn({
            let pack = pack.clone();
            async move |this, cx| {
                let (nodes, problems) = cx
                    .background_spawn(async move { (pack.tree(), pack.invalid_json()) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let items: Vec<TreeItem> = nodes.into_iter().map(Into::into).collect();
                    this.tree.update(cx, |tree, cx| tree.set_items(items, cx));
                    this.pack_problems = problems;
                    cx.notify();
                });
            }
        })
        .detach();

        cx.spawn({
            let root = pack.root.clone();
            async move |this, cx| {
                let client = cx
                    .background_spawn(async move { Client::start(&server_path(), &root) })
                    .await;
                let _ = this.update(cx, |this, cx| this.server_started(client, cx));
            }
        })
        .detach();

        let mut ide = Self {
            pack,
            repository,
            branch: "".into(),
            side_view: SideView::Explorer,
            tree,
            changes: Rc::default(),
            tabs: Vec::new(),
            active: 0,
            server: Server::Starting,
            pack_problems: Vec::new(),
            script_problems: Vec::new(),
            _analysis: Task::ready(()),
        };
        ide.refresh_git(cx);
        ide
    }

    fn server_started(&mut self, client: anyhow::Result<Arc<Client>>, cx: &mut Context<Self>) {
        self.server = match client {
            Ok(client) => Server::Ready(client),
            Err(error) => Server::Unavailable(format!("{error:#}").into()),
        };
        // Scripts may have been opened before the server was ready.
        for ix in 0..self.tabs.len() {
            self.connect_server(ix, cx);
        }
        self.analyze(cx);
        cx.notify();
    }

    fn connect_server(&self, ix: usize, cx: &mut Context<Self>) {
        let tab = &self.tabs[ix];
        let (Server::Ready(client), Content::Edit { editor, .. }) = (&self.server, &tab.content)
        else {
            return;
        };
        if language(&tab.path) != "javascript" {
            return;
        }
        let provider = Rc::new(ScriptProvider::new(
            client.clone(),
            self.pack.root.join(&tab.path),
        ));
        editor.update(cx, |editor, _| {
            let lsp = editor.lsp_mut();
            lsp.completion_provider = Some(provider.clone());
            lsp.hover_provider = Some(provider);
        });
    }

    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        let repository = self.repository.clone();
        cx.spawn(async move |this, cx| {
            let (branch, changes) = cx
                .background_spawn(async move { (repository.branch(), repository.changes()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.branch = branch.unwrap_or_else(|_| "no git".into()).into();
                this.changes = Rc::new(changes.unwrap_or_default());
                cx.notify();
            });
        })
        .detach();
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = ix;
        if let Some(OpenTab {
            content: Content::Edit { editor, .. },
            ..
        }) = self.tabs.get(ix)
        {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.notify();
    }

    fn find_tab(&self, path: &str, editing: bool) -> Option<usize> {
        self.tabs.iter().position(|tab| {
            tab.path == path && matches!(tab.content, Content::Edit { .. }) == editing
        })
    }

    fn add_tab(&mut self, tab: OpenTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.push(tab);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn open(
        &mut self,
        path: &str,
        position: Option<Position>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.find_tab(path, true).is_none() {
            let text = match std::fs::read_to_string(self.pack.root.join(path)) {
                Ok(text) => text,
                Err(error) => {
                    window.push_notification(Notification::error(format!("{path}: {error}")), cx);
                    return;
                }
            };
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language(language(path))
                    .line_number(true)
                    .indent_guides(true)
                    .soft_wrap(false)
                    .default_value(text)
            });
            let subscription = cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.set_dirty(&editor, true, cx);
                    this.analyze(cx);
                }
            });
            let content = Content::Edit {
                editor,
                dirty: false,
                _subscription: subscription,
            };
            self.add_tab(
                OpenTab {
                    path: path.to_owned(),
                    content,
                },
                window,
                cx,
            );
            self.connect_server(self.active, cx);
            self.analyze(cx);
        }
        let Some(ix) = self.find_tab(path, true) else {
            return;
        };
        self.activate(ix, window, cx);
        if let (Some(position), Content::Edit { editor, .. }) = (position, &self.tabs[ix].content) {
            editor.update(cx, |editor, cx| {
                editor.set_cursor_position(position, window, cx)
            });
        }
    }

    fn open_change(&mut self, change: &Change, window: &mut Window, cx: &mut Context<Self>) {
        // The file may have changed since: rebuild the tab instead of reusing it.
        if let Some(ix) = self.find_tab(&change.path, false) {
            self.tabs.remove(ix);
        }
        let files = if change.status == Status::Conflict {
            std::fs::read_to_string(self.pack.root.join(&change.path))
                .map_err(anyhow::Error::from)
                .and_then(|text| {
                    DiffFile::parse_conflicts(change.path.clone(), &text)
                        .map(|file| vec![file.with_language(language(&change.path))])
                        .map_err(|error| anyhow::anyhow!("{error}"))
                })
        } else {
            self.repository.diff(change)
        };
        let files = match files {
            Ok(files) => files,
            Err(error) => {
                let message = format!("{}: {error}", change.path);
                window.push_notification(Notification::error(message), cx);
                return;
            }
        };
        let diff = cx.new(|cx| DiffState::new(files, cx).with_mode(DiffMode::Split));
        let content = if change.status == Status::Conflict {
            let subscription = cx.observe(&diff, |_, _, cx| cx.notify());
            Content::Conflict {
                diff,
                _subscription: subscription,
            }
        } else {
            Content::Diff(diff)
        };
        self.add_tab(
            OpenTab {
                path: change.path.clone(),
                content,
            },
            window,
            cx,
        );
    }

    fn set_dirty(&mut self, target: &Entity<EditorState>, value: bool, cx: &mut Context<Self>) {
        for tab in &mut self.tabs {
            if let Content::Edit { editor, dirty, .. } = &mut tab.content
                && editor == target
                && *dirty != value
            {
                *dirty = value;
                cx.notify();
            }
        }
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        let Some(OpenTab {
            path,
            content: Content::Edit { editor, .. },
        }) = self.tabs.get(self.active)
        else {
            return;
        };
        let (editor, text) = (editor.clone(), editor.read(cx).text().to_string());
        match std::fs::write(self.pack.root.join(path), text) {
            Ok(()) => {
                self.set_dirty(&editor, false, cx);
                self.refresh_git(cx);
            }
            Err(error) => {
                window.push_notification(Notification::error(format!("{path}: {error}")), cx)
            }
        }
    }

    fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        if matches!(tab.content, Content::Edit { dirty: true, .. }) {
            let message = "Save the file before closing it (Ctrl+S).";
            window.push_notification(Notification::warning(message), cx);
            return;
        }
        let tab = self.tabs.remove(ix);
        if let (Server::Ready(client), Content::Edit { .. }) = (&self.server, &tab.content) {
            client.close(&lsp::uri(&self.pack.root.join(&tab.path)));
        }
        if self.active >= ix && self.active > 0 {
            self.active -= 1;
        }
        self.analyze(cx);
        cx.notify();
    }

    fn save_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(OpenTab {
            path,
            content: Content::Conflict { diff, .. },
        }) = self.tabs.get(self.active)
        else {
            return;
        };
        let (path, Some(text)) = (path.clone(), diff.read(cx).resolved_text(path)) else {
            return;
        };
        let is_dirty =
            |ix: usize| matches!(self.tabs[ix].content, Content::Edit { dirty: true, .. });
        if self.find_tab(&path, true).is_some_and(is_dirty) {
            let message = "This file has unsaved changes in another tab.";
            window.push_notification(Notification::warning(message), cx);
            return;
        }
        if let Err(error) = self.repository.resolve(&path, &text) {
            window.push_notification(Notification::error(format!("{path}: {error}")), cx);
            return;
        }
        self.tabs.remove(self.active);
        // An editor left open would still show the conflict markers.
        if let Some(ix) = self.find_tab(&path, true) {
            self.tabs.remove(ix);
        }
        self.active = self.tabs.len().saturating_sub(1);
        self.refresh_git(cx);
        self.open(&path, None, window, cx);
        window.push_notification(Notification::success(format!("{path}: merge saved.")), cx);
    }

    fn analyze(&mut self, cx: &mut Context<Self>) {
        let Server::Ready(client) = &self.server else {
            return;
        };
        let client = client.clone();
        let scripts: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| language(&tab.path) == "javascript")
            .filter_map(|tab| match &tab.content {
                Content::Edit { editor, .. } => Some((tab.path.clone(), editor.clone())),
                _ => None,
            })
            .collect();
        let root = self.pack.root.clone();
        // Replacing the task cancels the previous one: this debounces typing.
        self._analysis = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let mut problems = Vec::new();
            for (path, editor) in scripts {
                let text = cx.read_entity(&editor, |editor, _| editor.text().clone());
                let uri = lsp::uri(&root.join(&path));
                let Ok(diagnostics) = client.diagnostics(&uri, &text).await else {
                    continue;
                };
                problems.extend(diagnostics.iter().map(|diagnostic| Problem {
                    path: path.clone(),
                    line: diagnostic.range.start.line,
                    column: diagnostic.range.start.character,
                    message: diagnostic.message.clone(),
                    is_error: diagnostic.severity == Some(lsp_types::DiagnosticSeverity::ERROR),
                }));
                let markers: Vec<_> = diagnostics
                    .into_iter()
                    .map(|diagnostic| {
                        let severity = match diagnostic.severity {
                            Some(lsp_types::DiagnosticSeverity::ERROR) => DiagnosticSeverity::Error,
                            Some(lsp_types::DiagnosticSeverity::WARNING) => {
                                DiagnosticSeverity::Warning
                            }
                            _ => DiagnosticSeverity::Hint,
                        };
                        let range = diagnostic.range.start..diagnostic.range.end;
                        Diagnostic::new(range, diagnostic.message).with_severity(severity)
                    })
                    .collect();
                editor.update(cx, |editor, cx| {
                    if let Some(set) = editor.diagnostics_mut() {
                        set.reset(&text);
                        set.extend(markers);
                    }
                    cx.notify();
                });
            }
            let _ = this.update(cx, |this, cx| {
                this.script_problems = problems;
                cx.notify();
            });
        });
    }

    fn render_side(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.changes.len();
        let button = |id: &'static str, label: String, view: SideView, cx: &mut Context<Self>| {
            Button::new(id)
                .label(label)
                .small()
                .map(|button| {
                    if self.side_view == view {
                        button.secondary()
                    } else {
                        button.ghost()
                    }
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.side_view = view;
                    if view == SideView::Changes {
                        this.refresh_git(cx);
                    }
                    cx.notify();
                }))
        };
        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .child(
                h_flex()
                    .p_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(button(
                        "view-explorer",
                        "Explorer".into(),
                        SideView::Explorer,
                        cx,
                    ))
                    .child(button(
                        "view-changes",
                        format!("Changes ({count})"),
                        SideView::Changes,
                        cx,
                    )),
            )
            .child(div().flex_1().min_h_0().child(match self.side_view {
                SideView::Explorer => self.render_tree(cx).into_any_element(),
                SideView::Changes => self.render_changes(cx).into_any_element(),
            }))
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ide = cx.entity();
        tree(&self.tree, move |ix, entry, _, _, cx| {
            let icon = match (entry.is_folder(), entry.is_expanded()) {
                (false, _) => IconName::File,
                (true, true) => IconName::FolderOpen,
                (true, false) => IconName::Folder,
            };
            let item = entry.item().clone();
            let (is_folder, indent) = (entry.is_folder(), px(14.) * entry.depth() + px(8.));
            let ide = ide.clone();
            ListItem::new(ix)
                .accessibility_label(item.label.clone())
                .w_full()
                .py_0p5()
                .pl(indent)
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Icon::new(icon)
                                .small()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(item.label.clone()),
                )
                .on_click(move |_, window, cx| {
                    if !is_folder {
                        ide.update(cx, |ide, cx| ide.open(&item.id, None, window, cx));
                    }
                })
        })
        .text_sm()
        .size_full()
    }

    fn render_changes(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (ide, changes) = (cx.entity(), self.changes.clone());
        uniform_list("changes", changes.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let change = changes[ix].clone();
                    let color = match change.status {
                        Status::Conflict | Status::Deleted => cx.theme().danger,
                        Status::Added => cx.theme().success,
                        Status::Modified => cx.theme().warning,
                    };
                    let ide = ide.clone();
                    ListItem::new(ix)
                        .accessibility_label(change.path.clone())
                        .w_full()
                        .py_0p5()
                        .px_2()
                        .child(
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .child(div().w_4().text_color(color).child(change.status.letter()))
                                .child(div().min_w_0().truncate().child(change.path.clone())),
                        )
                        .on_click(move |_, window, cx| {
                            ide.update(cx, |ide, cx| ide.open_change(&change, window, cx));
                        })
                })
                .collect::<Vec<_>>()
        })
        .size_full()
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        TabBar::new("tabs")
            .selected_index(self.active)
            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                let close = cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close(ix, window, cx);
                });
                Tab::new().label(tab.title()).suffix(
                    Button::new(("close", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .on_click(close),
                )
            }))
            .on_click(cx.listener(|this, ix: &usize, window, cx| this.activate(*ix, window, cx)))
    }

    fn render_content(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.tabs.get(self.active) else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(cx.theme().muted_foreground)
                .child(div().text_lg().child(self.pack.name.clone()))
                .child("Open a file from the explorer.")
                .into_any_element();
        };
        match &tab.content {
            Content::Edit { editor, .. } => Editor::new(editor)
                .bordered(false)
                .p_0()
                .h(relative(1.))
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(cx.theme().mono_font_size)
                .into_any_element(),
            Content::Diff(diff) => Diff::new(diff)
                .soft_wrap(true)
                .size_full()
                .into_any_element(),
            Content::Conflict { diff, .. } => {
                let state = diff.read(cx);
                let total = state
                    .files()
                    .first()
                    .map_or(0, |file| file.conflicts().len());
                let resolved = (0..total)
                    .filter(|ix| state.conflict_resolution(&tab.path, *ix).is_some())
                    .count();
                let progress = format!("Conflicts resolved: {resolved} of {total}");
                v_flex()
                    .size_full()
                    .child(
                        h_flex()
                            .flex_none()
                            .p_2()
                            .gap_3()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(div().flex_1().text_sm().child(progress))
                            .child(
                                Button::new("save-merge")
                                    .primary()
                                    .small()
                                    .label("Save merge")
                                    .disabled(resolved < total)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_merge(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(Diff::new(diff).soft_wrap(true).size_full()),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_problems(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let problems: Rc<Vec<_>> = Rc::new(
            self.script_problems
                .iter()
                .chain(&self.pack_problems)
                .cloned()
                .collect(),
        );
        let ide = cx.entity();
        v_flex()
            .size_full()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(format!("Problems ({})", problems.len())),
            )
            .child(
                uniform_list("problems", problems.len(), move |range, _, cx| {
                    range
                        .map(|ix| {
                            let problem = problems[ix].clone();
                            let (icon, color) = if problem.is_error {
                                (IconName::CircleX, cx.theme().danger)
                            } else {
                                (IconName::TriangleAlert, cx.theme().warning)
                            };
                            let location = format!("{}:{}", problem.path, problem.line + 1);
                            let ide = ide.clone();
                            ListItem::new(ix)
                                .accessibility_label(location.clone())
                                .w_full()
                                .py_0p5()
                                .px_3()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .text_sm()
                                        .child(Icon::new(icon).small().text_color(color))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .child(problem.message.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(location),
                                        ),
                                )
                                .on_click(move |_, window, cx| {
                                    let position = Position::new(problem.line, problem.column);
                                    ide.update(cx, |ide, cx| {
                                        ide.open(&problem.path, Some(position), window, cx)
                                    });
                                })
                        })
                        .collect::<Vec<_>>()
                })
                .flex_1(),
            )
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let server: SharedString = match &self.server {
            Server::Starting => "TypeScript: starting…".into(),
            Server::Ready(_) => "TypeScript: ready".into(),
            Server::Unavailable(reason) => reason.clone(),
        };
        let position = match self.tabs.get(self.active).map(|tab| &tab.content) {
            Some(Content::Edit { editor, .. }) => {
                let position = editor.read(cx).cursor_position();
                format!(
                    "Line {}, column {}",
                    position.line + 1,
                    position.character + 1
                )
            }
            _ => String::new(),
        };
        let Pack {
            minecraft,
            loader,
            mods,
            ..
        } = &self.pack;
        StatusBar::new()
            .left(format!("⎇ {}", self.branch))
            .left(format!("Minecraft {minecraft} · {loader} · {mods} mods"))
            .right(position)
            .right(server)
    }
}

impl Render for Ide {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let center = v_flex()
            .size_full()
            .when(!self.tabs.is_empty(), |center| {
                center.child(self.render_tabs(cx))
            })
            .child(div().flex_1().min_h_0().child(self.render_content(cx)));
        let main = v_resizable("rows")
            .child(resizable_panel().child(center))
            .child(
                resizable_panel()
                    .size(px(180.))
                    .child(self.render_problems(cx)),
            );
        let body = h_resizable("columns")
            .child(resizable_panel().size(px(300.)).child(self.render_side(cx)))
            .child(resizable_panel().child(main));
        v_flex()
            .id("ide")
            .key_context("Ide")
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(Self::save))
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| this.close(this.active, window, cx)),
            )
            .child(TitleBar::new().child(div().text_sm().child(self.pack.name.clone())))
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_status(cx))
    }
}
