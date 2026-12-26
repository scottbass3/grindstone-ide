//! An open project: explorer, tabs, problems and everything they share.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use gpui_kit::component::{
    ActiveTheme as _, IconName, Selectable as _, Sizable as _, TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffFile, DiffMode, DiffState},
    h_flex, h_resizable,
    highlighter::{Diagnostic, DiagnosticSeverity},
    input::{Editor, EditorState, Input, InputEvent, InputState, Position, TextareaState},
    list::ListItem,
    menu::PopupMenuItem,
    notification::Notification,
    resizable_panel,
    status_bar::StatusBar,
    tab::{Tab, TabBar},
    tree::{TreeItem, TreeState, tree},
    v_flex, v_resizable,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Task, Window, actions, div, px, relative, uniform_list,
};
use grindstone_engine::{
    crash,
    defaults::{Origin, Reference},
    git::{Branch, Change, Commit, PackConflict, Repository, Status},
    index::{self, Mentions},
    jar::{Inspector, Jar},
    launcher::Launcher,
    mods::{Found, Missing},
    paths,
    plugin::{self, Extension, Plugin},
    problems::{self, Problem, Severity},
    project::Project,
    run::{self, Instance},
    scripts, silent,
    store::Store,
    summary::{self, Line},
    sync::{Difference, Reload, Side, Sync},
    typescript, variant,
    watch::{Changed, Watcher},
};

use crate::{
    find::Finder,
    game::Game,
    lsp::{self, Client, ScriptProvider},
    plugins::Form,
    release::State,
    settings,
    shell::CloseProject,
    team::{Summary, Team},
    trials::Trials,
    ui::{self, Job, Worker},
    versions,
};

actions!(
    ide,
    [Save, SaveAll, CloseTab, Refresh, Launch, Find, LookUp]
);

pub fn init(cx: &mut App) {
    let mac = cfg!(target_os = "macos");
    let key = |on_mac: &'static str, elsewhere: &'static str| if mac { on_mac } else { elsewhere };
    let context = Some("Ide");
    cx.bind_keys([
        KeyBinding::new(key("cmd-s", "ctrl-s"), Save, context),
        KeyBinding::new(key("cmd-shift-s", "ctrl-shift-s"), SaveAll, context),
        KeyBinding::new(key("cmd-w", "ctrl-w"), CloseTab, context),
        KeyBinding::new(key("cmd-r", "ctrl-r"), Refresh, context),
        KeyBinding::new(key("cmd-p", "ctrl-p"), Find, context),
        KeyBinding::new(key("cmd-shift-f", "ctrl-shift-f"), Find, context),
        KeyBinding::new("f12", LookUp, context),
        KeyBinding::new("f5", Launch, context),
    ]);
}

pub enum Content {
    Edit {
        editor: Entity<EditorState>,
        dirty: bool,
        /// Text of the file when it was last read or written, with the editor's line endings.
        saved: String,
        windows_lines: bool,
        _subscription: Subscription,
    },
    /// Changes since the last saved version.
    Diff(Entity<DiffState>),
    /// What the game changed, with the keys when the format can tell.
    InstanceDiff(Entity<DiffState>, Rc<Vec<String>>),
    Conflict {
        diff: Entity<DiffState>,
        _subscription: Subscription,
    },
    Mod,
    AddMods,
    Missing(Rc<Vec<Missing>>),
    Crash(Rc<Crash>),
    Item,
    Recipe,
    Summary(Rc<Summary>),
    PackConflicts(Rc<Vec<PackConflict>>),
    Branches,
    Defaults,
    Culprit,
    Publish,
    Versions,
    Plugins,
    Form(Box<Form>),
}

pub struct Crash {
    pub summary: String,
    pub report: crash::Report,
    /// Key in the pack, name and clues.
    pub suspects: Vec<(Option<String>, String, Vec<String>)>,
}

pub struct OpenTab {
    /// Inside the project, or the key of a mod.
    pub path: String,
    pub content: Content,
}

impl OpenTab {
    fn title(&self) -> String {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        match &self.content {
            Content::Edit { dirty: true, .. } => format!("{name} ●"),
            Content::Edit { .. } => name.to_owned(),
            Content::Diff(_) => format!("{name} (changes)"),
            Content::InstanceDiff(..) => format!("{name} (in game)"),
            Content::Conflict { .. } => format!("{name} (conflict)"),
            Content::Mod => format!("{name} (mod)"),
            Content::AddMods => "Add mods".into(),
            Content::Missing(_) => "Missing files".into(),
            Content::Crash(_) => "Crash".into(),
            Content::Item => format!("{name} (item)"),
            Content::Recipe => format!("{name} (recipe)"),
            Content::Summary(_) => "What changed".into(),
            Content::PackConflicts(_) => "Mods to choose".into(),
            Content::Branches => "Branches".into(),
            Content::Defaults => "Configs".into(),
            Content::Culprit => "Find the culprit".into(),
            Content::Publish => "Publish".into(),
            Content::Versions => "Versions".into(),
            Content::Plugins => "Plugins".into(),
            Content::Form(_) => format!("{name} (form)"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SideView {
    Explorer,
    Search,
    Mods,
    Changes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Bottom {
    Problems,
    Console,
}

enum Server {
    Missing,
    Starting,
    Ready(Arc<Client>),
    Unavailable(SharedString),
}

/// Everything read from the disk, in the background.
#[derive(Default)]
pub struct Snapshot {
    files: Rc<Vec<String>>,
    pub branch: String,
    pub changes: Rc<Vec<Change>>,
    pub distance: (usize, usize),
    pub merging: bool,
    pub remote: Option<String>,
    /// Whether the branch is on the remote.
    pub published: bool,
    pub can_uncommit: bool,
    pub history: Rc<Vec<Commit>>,
    pub instance: Option<InstanceState>,
    pub jars: Arc<HashMap<String, Arc<Jar>>>,
    pub missing: usize,
    problems: Vec<Problem>,
    /// What the next commit changes, in words.
    pub next: Rc<Vec<Line>>,
    /// Files changed by the commits to pull, with their author.
    pub incoming: BTreeMap<String, String>,
    pub branches: Vec<Branch>,
    pub mentions: Arc<Mentions>,
    pub reference: Option<Reference>,
    pub origins: Rc<BTreeMap<String, Origin>>,
    /// Keys that change by themselves and are not ignored yet.
    pub unstable: Rc<Vec<(String, String)>>,
    /// Those that the user allowed, with what they add.
    pub plugins: Rc<Vec<(Plugin, Vec<Extension>)>>,
}

pub struct InstanceState {
    pub differences: Vec<Difference>,
    pub unknown: Vec<String>,
    pub mods: Vec<String>,
    pub running: bool,
}

/// The same thing, able to change thread.
struct Read {
    project: anyhow::Result<Project>,
    files: Vec<String>,
    branch: String,
    changes: Vec<Change>,
    distance: (usize, usize),
    merging: bool,
    remote: Option<String>,
    published: bool,
    can_uncommit: bool,
    history: Vec<Commit>,
    instance: Option<InstanceState>,
    jars: HashMap<String, Arc<Jar>>,
    missing: usize,
    problems: Vec<Problem>,
    conflicts: usize,
    reload: BTreeSet<Reload>,
    next: Vec<Line>,
    incoming: BTreeMap<String, String>,
    branches: Vec<Branch>,
    mentions: Mentions,
    reference: Option<Reference>,
    origins: BTreeMap<String, Origin>,
    unstable: Vec<(String, String)>,
    plugins: Vec<(Plugin, Vec<Extension>)>,
}

pub struct Ide {
    pub project: Project,
    pub store: Arc<Store>,
    pub inspector: Arc<Inspector>,
    pub now: Snapshot,
    pub game: Game,
    pub side: SideView,
    pub bottom: Bottom,
    /// Has the focus when nothing else does, for the shortcuts to work.
    focus: FocusHandle,
    tree: Entity<TreeState>,
    items: Vec<TreeItem>,
    file_filter: Entity<InputState>,
    pub mod_filter: Entity<InputState>,
    /// Message of the next commit.
    pub message: Entity<TextareaState>,
    /// Files being staged one after the other, and how many times.
    pub staged: Task<()>,
    pub staging: usize,
    pub search: Entity<InputState>,
    pub found: Rc<Vec<Found>>,
    pub updates: HashMap<String, grindstone_engine::mods::Available>,
    pub show_unknown: bool,
    pub tabs: Vec<OpenTab>,
    pub active: usize,
    server: Server,
    script_problems: Vec<Problem>,
    /// Errors of the scripts in the game, and when it told them.
    pub game_problems: Vec<(Problem, SystemTime)>,
    /// Identifiers that belong to no mod.
    unknown_ids: Vec<Problem>,
    pub finder: Finder,
    pub team: Team,
    pub trials: Entity<Trials>,
    pub release: State,
    pub versions: versions::State,
    watched: Option<Watched>,
    _team_watch: Task<()>,
    pub job: Option<Job>,
    refreshing: Task<()>,
    _analysis: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Files watched in the background, and what changed in them.
struct Watched {
    game: Option<std::path::PathBuf>,
    changed: Arc<Mutex<Changed>>,
    _poll: Task<()>,
}

impl EventEmitter<CloseProject> for Ide {}

impl Worker for Ide {
    fn job(&mut self) -> &mut Option<Job> {
        &mut self.job
    }
}

fn language(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "js" => "javascript",
        "ts" => "typescript",
        // gpui-kit has no JSON5 grammar.
        "json" | "json5" | "jsonc" | "mcmeta" => "json",
        "toml" | "lock" => "toml",
        "yml" | "yaml" => "yaml",
        "md" => "markdown",
        _ => "text",
    }
}

/// The text with simple line endings, and whether the file has Windows ones. A mix is left as is.
fn read_text(path: &Path) -> std::io::Result<(String, bool)> {
    let text = std::fs::read_to_string(path)?;
    let windows = text.matches("\r\n").count();
    if windows == 0 || windows != text.matches('\n').count() {
        return Ok((text, false));
    }
    Ok((text.replace("\r\n", "\n"), true))
}

fn is_script(path: &str) -> bool {
    path.starts_with("content/kubejs/") && language(path) == "javascript"
}

/// Files shown in the explorer.
fn list(project: &Project) -> Vec<String> {
    grindstone_engine::project::files(&project.root)
        .into_iter()
        .filter(|path| !path.starts_with(".ide/"))
        .collect()
}

fn read(project: &Project, store: &Store, inspector: &Inspector, push: bool) -> Read {
    let repository = Repository::new(&project.root);
    let project = Project::open(&project.root).map(|mut fresh| {
        // Jobs may have created the instance since.
        if !fresh.local.has_instance() {
            fresh.local = project.local.clone();
        }
        fresh
    });
    // Known even when the list of mods cannot be read, as during a conflict.
    let mut read = Read {
        files: Vec::new(),
        branch: repository.branch().unwrap_or_default(),
        changes: repository.changes().unwrap_or_default(),
        distance: repository.distance().unwrap_or_default(),
        merging: repository.is_merging(),
        remote: repository.remote(),
        published: repository.is_published(),
        can_uncommit: repository.can_uncommit(),
        history: repository.history(30).unwrap_or_default(),
        instance: None,
        jars: HashMap::new(),
        missing: 0,
        problems: Vec::new(),
        conflicts: 0,
        reload: BTreeSet::new(),
        next: Vec::new(),
        incoming: repository.incoming().unwrap_or_default(),
        branches: repository.branches().unwrap_or_default(),
        mentions: Mentions::default(),
        reference: None,
        origins: BTreeMap::new(),
        unstable: Vec::new(),
        plugins: Vec::new(),
        project,
    };
    let Ok(project) = &read.project else {
        return read;
    };
    read.files = list(project);
    read.jars = grindstone_engine::mods::inspect(project, store, inspector);
    read.missing = project.missing(store).len();
    read.problems = problems::find(project, store, &read.jars);
    read.problems
        .extend(variant::check(project, store, inspector));
    for plugin in plugin::active() {
        match plugin.extensions(project) {
            Ok(list) => read.plugins.push((plugin, list)),
            Err(error) => read.problems.push(plugin::failure(&error)),
        }
    }
    read.problems
        .extend(plugin::problems(project, &read.plugins));
    read.problems.sort_by_key(|problem| problem.severity);
    // What was changed in this window or by its game becomes differences.
    if let Some(name) = &project.local.variant
        && let Err(error) = variant::base(project).and_then(|base| variant::capture(&base, name))
    {
        read.problems.push(Problem {
            severity: Severity::Error,
            message: format!("The variant {name} cannot be updated: {error:#}"),
            path: "pack.toml".into(),
            line: 0,
            column: 0,
        });
    }
    if !read.merging && !read.changes.is_empty() {
        read.next = repository
            .next()
            .and_then(|next| {
                summary::compare(project, &repository, "HEAD", Some(&next), store, inspector)
            })
            .unwrap_or_default();
    }
    read.mentions = index::mentions(project);
    if let Some(reference) = Reference::open(project) {
        read.origins = reference.origins(project);
        read.unstable = reference.suggestions(project);
        read.reference = Some(reference);
    }
    if let Ok(launcher) = Launcher::open()
        && let Some(instance) = Instance::find(project, &launcher)
    {
        let game = instance.game();
        let running = run::running(&instance.folder).is_some();
        let sync = Sync::new(project, &game);
        // Conflict markers must not reach the game.
        if push
            && !read.merging
            && let Ok(pushed) = sync.push(store, running, &silent)
        {
            read.conflicts = pushed.conflicts.len();
            read.reload = pushed.reload;
        }
        let differences = sync.differences().unwrap_or_default();
        let mut unknown = sync.unknown();
        if let Some(reference) = &read.reference {
            unknown.retain(|path| {
                !std::fs::read(game.join(path))
                    .is_ok_and(|bytes| reference.is_default(path, &bytes))
            });
        }
        read.instance = Some(InstanceState {
            differences,
            unknown,
            mods: sync.unknown_mods(),
            running,
        });
    }
    read
}

impl Ide {
    pub fn new(project: Project, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = &project.manifest.name;
        let part = project
            .local
            .trial
            .as_ref()
            .or(project.local.variant.as_ref());
        window.set_window_title(&match part {
            Some(part) => format!("{name} ({part}) - Grindstone IDE"),
            None => format!("{name} - Grindstone IDE"),
        });
        let mut input =
            |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let file_filter = input("Find a file");
        let mod_filter = input("Find a mod");
        let search =
            input("Search on Modrinth and CurseForge, or paste the address of a GitHub release");
        let console_filter = input("Filter the console");
        let query = input("Search the pack");
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Commit message")
        });
        let mut subscriptions = vec![cx.observe_window_activation(window, |this, window, cx| {
            // Files may have changed in another program.
            if window.is_window_active() {
                this.refresh(false, window, cx);
            }
        })];
        for filter in [&file_filter, &mod_filter] {
            subscriptions.push(cx.subscribe(filter, |_, _, _: &InputEvent, cx| cx.notify()));
        }
        subscriptions.push(
            cx.subscribe_in(&search, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.search_mods(window, cx);
                }
            }),
        );
        subscriptions.push(
            cx.subscribe_in(&message, window, |this, _, event, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: true,
                        ..
                    }
                ) {
                    this.commit(window, cx);
                }
            }),
        );
        subscriptions.push(cx.subscribe(&console_filter, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_console(cx);
            }
        }));
        subscriptions.push(cx.subscribe(&query, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.find(cx);
            }
        }));
        let weak = cx.weak_entity();
        let trials = cx.new(|_| Trials::new(weak, &project));
        subscriptions.push(cx.observe(&trials, |_, _, cx| cx.notify()));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        subscriptions.push(cx.on_focus_lost(window, |this, window, cx| {
            this.focus.focus(window, cx);
        }));
        let mut ide = Self {
            focus,
            tree: cx.new(|cx| TreeState::new(cx)),
            items: Vec::new(),
            store: Arc::new(Store::open()),
            inspector: Arc::default(),
            now: Snapshot::default(),
            game: Game::new(console_filter),
            side: SideView::Explorer,
            bottom: Bottom::Problems,
            file_filter,
            mod_filter,
            message,
            staged: Task::ready(()),
            staging: 0,
            search,
            found: Rc::default(),
            updates: HashMap::new(),
            show_unknown: false,
            tabs: Vec::new(),
            active: 0,
            server: Server::Missing,
            script_problems: Vec::new(),
            game_problems: Vec::new(),
            unknown_ids: Vec::new(),
            finder: Finder::new(query),
            team: Team::default(),
            trials,
            versions: versions::State::default(),
            release: State::default(),
            watched: None,
            _team_watch: Self::watch_team(window, cx),
            job: None,
            refreshing: Task::ready(()),
            _analysis: Task::ready(()),
            _subscriptions: subscriptions,
            project,
        };
        ide.start_server(cx);
        ide.refresh(false, window, cx);
        ide
    }

    /// Follows the files on the disk, whoever changes them.
    fn watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let game = Launcher::open()
            .ok()
            .and_then(|launcher| Instance::find(&self.project, &launcher))
            .map(|instance| instance.game());
        if self
            .watched
            .as_ref()
            .is_some_and(|watched| watched.game == game)
        {
            return;
        }
        // Without it, the window still reads everything again when it is activated.
        let Ok(watcher) = Watcher::new(&self.project.root, game.as_deref()) else {
            return;
        };
        let changed = Arc::new(Mutex::new(Changed::default()));
        let shared = Arc::downgrade(&changed);
        std::thread::spawn(move || {
            while let Some(shared) = shared.upgrade() {
                if let Some(found) = watcher.wait(Duration::from_secs(1)) {
                    let mut changed = shared.lock().unwrap();
                    changed.project |= found.project;
                    changed.instance |= found.instance;
                }
            }
        });
        let poll = cx.spawn_in(window, async move |this, cx| {
            let mut last = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let updated = this.update_in(cx, |this, window, cx| {
                    let Some(watched) = &this.watched else { return };
                    // A running operation is in the middle of its own changes.
                    if this.job.is_some() {
                        return;
                    }
                    let mut changed = watched.changed.lock().unwrap();
                    // The game writes hundreds of files while it starts.
                    let is_soon = this.game.is_active() && last.elapsed() < Duration::from_secs(8);
                    if !changed.project && (!changed.instance || is_soon) {
                        return;
                    }
                    let push = changed.project;
                    *changed = Changed::default();
                    drop(changed);
                    last = Instant::now();
                    this.refresh(push, window, cx);
                });
                if updated.is_err() {
                    return;
                }
            }
        });
        self.watched = Some(Watched {
            game,
            changed,
            _poll: poll,
        });
    }

    /// Reads the project again, and sends it to the instance if asked.
    pub fn refresh(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (project, store) = (self.project.clone(), self.store.clone());
        let inspector = self.inspector.clone();
        // A push must not be lost because another refresh replaces it.
        let previous = std::mem::replace(&mut self.refreshing, Task::ready(()));
        self.refreshing = cx.spawn_in(window, async move |this, cx| {
            previous.await;
            let read = cx
                .background_spawn(async move { read(&project, &store, &inspector, push) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| this.apply(read, window, cx));
        });
    }

    /// A side can also be chosen from the list of changes, or in another program.
    fn close_resolved(&mut self, cx: &mut Context<Self>) {
        let is_conflict = |tab: &OpenTab| matches!(tab.content, Content::Conflict { .. });
        if !self.tabs.iter().any(is_conflict) {
            return;
        }
        // What was read in the background can be older than the conflict.
        let Ok(left) = Repository::new(&self.project.root).conflicts() else {
            return;
        };
        let is_resolved = |tab: &OpenTab| is_conflict(tab) && !left.contains(&tab.path);
        while let Some(ix) = self.tabs.iter().position(is_resolved) {
            self.close_now(ix, cx);
        }
    }

    fn apply(&mut self, read: Read, window: &mut Window, cx: &mut Context<Self>) {
        let mut problems = read.problems;
        match read.project {
            Ok(project) => self.project = project,
            Err(error) => {
                let is_pack = |change: &Change| {
                    change.status == Status::Conflict && crate::changes::is_pack(&change.path)
                };
                let message = if read.changes.iter().any(is_pack) {
                    "Merge conflict in the list of mods: resolve it in Changes".to_owned()
                } else {
                    format!("{error:#}")
                };
                self.now.branch = read.branch;
                self.now.changes = Rc::new(read.changes);
                self.now.distance = read.distance;
                self.now.merging = read.merging;
                self.now.history = Rc::new(read.history);
                self.now.next = Rc::default();
                problems.push(Problem {
                    severity: Severity::Error,
                    message,
                    path: "pack.toml".into(),
                    line: 0,
                    column: 0,
                });
                self.now.problems = problems;
                cx.notify();
                return;
            }
        }
        if read.conflicts > 0 {
            let message =
                "Some files changed both in the project and in the game: choose in Changes";
            window.push_notification(Notification::warning(message), cx);
        }
        if *self.now.files != read.files {
            self.show_files(&read.files, cx);
        }
        let was_running = self
            .now
            .instance
            .as_ref()
            .is_some_and(|instance| instance.running);
        self.now = Snapshot {
            files: Rc::new(read.files),
            branch: read.branch,
            changes: Rc::new(read.changes),
            distance: read.distance,
            merging: read.merging,
            remote: read.remote,
            published: read.published,
            can_uncommit: read.can_uncommit,
            history: Rc::new(read.history),
            instance: read.instance,
            jars: Arc::new(read.jars),
            missing: read.missing,
            problems,
            next: Rc::new(read.next),
            incoming: read.incoming,
            branches: read.branches,
            mentions: Arc::new(read.mentions),
            reference: read.reference,
            origins: Rc::new(read.origins),
            unstable: Rc::new(read.unstable),
            plugins: Rc::new(read.plugins),
        };
        let root = self.project.root.clone();
        self.game_problems.retain(|(problem, told)| {
            let modified = root
                .join(&problem.path)
                .metadata()
                .and_then(|m| m.modified());
            modified.is_ok_and(|modified| modified <= *told)
        });
        self.watch(window, cx);
        self.update_catalog(cx);
        self.check_identifiers();
        self.reload_game(read.reload, window, cx);
        let running = self
            .now
            .instance
            .as_ref()
            .is_some_and(|instance| instance.running);
        // The game can outlive the application.
        if running && !was_running && !self.game.is_active() {
            self.follow_running(window, cx);
        }
        self.reload_tabs(window, cx);
        self.close_resolved(cx);
        let is_outdated = |tab: &OpenTab| matches!(&tab.content, Content::Summary(summary) if summary.is_uncommitted());
        if self.now.changes.is_empty()
            && let Some(ix) = self.tabs.iter().position(is_outdated)
        {
            self.close_now(ix, cx);
        }
        let found = |tab: &OpenTab| matches!(tab.content, Content::Missing(_));
        if self.now.missing == 0
            && let Some(ix) = self.tabs.iter().position(found)
        {
            self.close_now(ix, cx);
        }
        cx.notify();
    }

    pub fn check_identifiers(&mut self) {
        self.unknown_ids = match &self.finder.catalog {
            Some(catalog) => {
                index::unknown_mods(&self.project, &self.now.jars, catalog, &self.now.mentions)
            }
            None => Vec::new(),
        };
    }

    pub fn id_under_cursor(&self, cx: &gpui_kit::App) -> Option<String> {
        let Content::Edit { editor, .. } = &self.tabs.get(self.active)?.content else {
            return None;
        };
        let editor = editor.read(cx);
        let position = editor.cursor_position();
        let text = editor.text().to_string();
        let line = text.lines().nth(position.line as usize)?;
        index::id_at(line, position.character as usize).map(str::to_owned)
    }

    fn show_files(&mut self, files: &[String], cx: &mut Context<Self>) {
        fn expanded(items: &[TreeItem], open: &mut BTreeSet<SharedString>) {
            for item in items.iter().filter(|item| item.is_expanded()) {
                open.insert(item.id.clone());
                expanded(&item.children, open);
            }
        }
        /// `files` all start with `prefix`, and are sorted.
        fn build(files: &[&str], prefix: &str, open: &BTreeSet<SharedString>) -> Vec<TreeItem> {
            let (mut folders, mut plain) = (Vec::new(), Vec::new());
            let mut at = 0;
            while at < files.len() {
                let rest = &files[at][prefix.len()..];
                let Some((name, _)) = rest.split_once('/') else {
                    plain.push(TreeItem::new(files[at].to_owned(), rest.to_owned()));
                    at += 1;
                    continue;
                };
                let id = format!("{prefix}{name}");
                let inner = format!("{id}/");
                let count = files[at..]
                    .iter()
                    .take_while(|file| file.starts_with(&inner))
                    .count();
                let is_open = open.contains(id.as_str());
                let children = build(&files[at..at + count], &inner, open);
                folders.push(
                    TreeItem::new(id, name.to_owned())
                        .folder(true)
                        .expanded(is_open)
                        .children(children),
                );
                at += count;
            }
            folders.sort_by_cached_key(|item| item.label.to_lowercase());
            plain.sort_by_cached_key(|item| item.label.to_lowercase());
            folders.extend(plain);
            folders
        }
        let mut open = BTreeSet::new();
        expanded(&self.items, &mut open);
        if self.items.is_empty() {
            open.insert("content".into());
        }
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        self.items = build(&files, "", &open);
        let items = self.items.clone();
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
    }

    /// Shows what other programs wrote, except over unsaved changes.
    fn reload_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut reloaded = false;
        for tab in &mut self.tabs {
            let Content::Edit {
                editor,
                dirty: false,
                saved,
                ..
            } = &mut tab.content
            else {
                continue;
            };
            if let Ok((text, _)) = read_text(&self.project.root.join(&tab.path))
                && text != *saved
            {
                saved.clone_from(&text);
                editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
                reloaded = true;
            }
        }
        if reloaded {
            self.analyze(cx);
        }
    }

    pub fn start_server(&mut self, cx: &mut Context<Self>) {
        let server =
            std::env::var_os("GRINDSTONE_TS_SERVER").map_or_else(typescript::server, Into::into);
        if !server.is_file() {
            self.server = Server::Missing;
            return;
        }
        self.server = Server::Starting;
        let root = self.project.root.clone();
        cx.spawn(async move |this, cx| {
            let client = cx
                .background_spawn(async move { Client::start(&server, &root) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.server = match client {
                    Ok(client) => Server::Ready(client),
                    Err(error) => Server::Unavailable(format!("{error:#}").into()),
                };
                // Scripts may have been opened before the server was ready.
                for ix in 0..this.tabs.len() {
                    this.connect_server(ix, cx);
                }
                this.analyze(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn install_typescript(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::confirm(
            "Install script assistance?",
            format!(
                "Errors and completion in KubeJS scripts come from TypeScript, by Microsoft. \
                 It will be downloaded once from registry.npmjs.org ({}).",
                typescript::SIZE
            ),
            "Install",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let work = |_: grindstone_engine::Progress| typescript::install();
                    ui::run(
                        this,
                        "Installing TypeScript",
                        window,
                        cx,
                        work,
                        |this, (), _, cx| {
                            this.start_server(cx);
                        },
                    );
                });
            },
        );
    }

    fn connect_server(&self, ix: usize, cx: &mut Context<Self>) {
        let tab = &self.tabs[ix];
        let (Server::Ready(client), Content::Edit { editor, .. }) = (&self.server, &tab.content)
        else {
            return;
        };
        if !is_script(&tab.path) {
            return;
        }
        let path = self.project.root.join(&tab.path);
        let provider = Rc::new(ScriptProvider::new(client.clone(), path));
        editor.update(cx, |editor, _| {
            let lsp = editor.lsp_mut();
            lsp.completion_provider = Some(provider.clone());
            lsp.hover_provider = Some(provider);
        });
    }

    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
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

    fn editing(&self, path: &str) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.path == path && matches!(tab.content, Content::Edit { .. }))
    }

    /// Replaces the tab that shows the same thing, if there is one.
    pub fn show(
        &mut self,
        path: &str,
        content: Content,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = std::mem::discriminant(&content);
        let same = |tab: &OpenTab| tab.path == path && std::mem::discriminant(&tab.content) == kind;
        let tab = OpenTab {
            path: path.to_owned(),
            content,
        };
        let ix = match self.tabs.iter().position(same) {
            Some(ix) => {
                self.tabs[ix] = tab;
                ix
            }
            None => {
                self.tabs.push(tab);
                self.tabs.len() - 1
            }
        };
        self.activate(ix, window, cx);
    }

    pub fn open(
        &mut self,
        path: &str,
        position: Option<Position>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing(path).is_none() {
            let (text, windows_lines) = match read_text(&self.project.root.join(path)) {
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                    let message = format!("{path} is not a text file");
                    window.push_notification(Notification::info(message), cx);
                    return;
                }
                Err(error) => {
                    ui::fail(&format!("{path}: {error}"), window, cx);
                    return;
                }
            };
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language(language(path))
                    .line_number(true)
                    .indent_guides(true)
                    .soft_wrap(false)
                    .default_value(text.clone())
            });
            let subscription = cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    // It would describe the text as it was.
                    editor.update(cx, |editor, cx| editor.clear_diagnostic_popover(cx));
                    this.update_dirty(&editor, cx);
                    this.analyze(cx);
                }
            });
            let content = Content::Edit {
                editor,
                dirty: false,
                saved: text,
                windows_lines,
                _subscription: subscription,
            };
            self.show(path, content, window, cx);
            self.connect_server(self.active, cx);
            self.analyze(cx);
        }
        let Some(ix) = self.editing(path) else { return };
        self.activate(ix, window, cx);
        if let (Some(position), Content::Edit { editor, .. }) = (position, &self.tabs[ix].content) {
            editor.update(cx, |editor, cx| {
                editor.set_cursor_position(position, window, cx)
            });
        }
    }

    pub fn show_patch(
        &mut self,
        path: &str,
        patch: &str,
        from_game: Option<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files = match DiffFile::parse(patch) {
            Ok(files) if files.iter().any(DiffFile::is_binary) => {
                let message = format!("{path} is not text: its changes cannot be shown");
                window.push_notification(Notification::info(message), cx);
                return;
            }
            Ok(files) => files,
            Err(error) => {
                ui::fail(&format!("{path}: {error}"), window, cx);
                return;
            }
        };
        let files = files
            .into_iter()
            .map(|file| file.with_language(language(path)));
        let diff = cx.new(|cx| DiffState::new(files, cx).with_mode(DiffMode::Split));
        let content = match from_game {
            Some(keys) => Content::InstanceDiff(diff, Rc::new(keys)),
            None => Content::Diff(diff),
        };
        self.show(path, content, window, cx);
    }

    /// Fails when the file has no conflict markers, for example when one side deleted it.
    pub fn show_conflict(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let text = std::fs::read_to_string(self.project.root.join(path))?;
        let file = DiffFile::parse_conflicts(path.to_owned(), &text)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        anyhow::ensure!(!file.conflicts().is_empty(), "no conflict markers");
        let file = file.with_language(language(path));
        let diff = cx.new(|cx| DiffState::new([file], cx).with_mode(DiffMode::Split));
        let subscription = cx.observe(&diff, |_, _, cx| cx.notify());
        let content = Content::Conflict {
            diff,
            _subscription: subscription,
        };
        self.show(path, content, window, cx);
        Ok(())
    }

    fn update_dirty(&mut self, target: &Entity<EditorState>, cx: &mut Context<Self>) {
        for tab in &mut self.tabs {
            if let Content::Edit {
                editor,
                dirty,
                saved,
                ..
            } = &mut tab.content
                && editor == target
            {
                let value = editor.read(cx).text() != saved.as_str();
                if *dirty != value {
                    *dirty = value;
                    cx.notify();
                }
            }
        }
    }

    /// Whether the file was written.
    fn save_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(OpenTab {
            path,
            content:
                Content::Edit {
                    editor,
                    dirty,
                    saved,
                    windows_lines,
                    ..
                },
        }) = self.tabs.get_mut(ix)
        else {
            return false;
        };
        if !*dirty {
            return false;
        }
        let target = self.project.root.join(&*path);
        let text = editor.read(cx).text().to_string();
        let on_disk = read_text(&target).unwrap_or_default().0;
        if on_disk != *saved && on_disk != text {
            // Saving again overwrites it knowingly.
            *saved = on_disk;
            let message =
                format!("{path} was changed by another program. Save again to replace it");
            window.push_notification(Notification::warning(message), cx);
            return false;
        }
        let written = if *windows_lines {
            paths::write(&target, text.replace('\n', "\r\n"))
        } else {
            paths::write(&target, &text)
        };
        if let Err(error) = written {
            ui::fail(&format!("{error:#}"), window, cx);
            return false;
        }
        *dirty = false;
        *saved = text;
        true
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_tab(self.active, window, cx) {
            self.refresh(true, window, cx);
        }
    }

    pub fn save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = (0..self.tabs.len())
            .filter(|ix| self.save_tab(*ix, window, cx))
            .count();
        if saved > 0 {
            self.refresh(true, window, cx);
        }
    }

    fn has_unsaved(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| matches!(tab.content, Content::Edit { dirty: true, .. }))
    }

    /// Called when the window is about to close.
    pub fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.has_unsaved() {
            return true;
        }
        ui::confirm(
            "Quit without saving?",
            "Some files have changes that are not saved.",
            "Quit without saving",
            window,
            cx,
            |window, _| window.remove_window(),
        );
        false
    }

    pub fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        if matches!(tab.content, Content::Edit { dirty: true, .. }) {
            let (this, path) = (cx.weak_entity(), tab.path.clone());
            ui::confirm(
                "Close without saving?",
                format!("{path} has changes that are not saved."),
                "Close without saving",
                window,
                cx,
                move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(ix) = this.editing(&path) {
                            this.close_now(ix, cx);
                        }
                    });
                },
            );
            return;
        }
        self.close_now(ix, cx);
    }

    pub fn close_now(&mut self, ix: usize, cx: &mut Context<Self>) {
        let tab = self.tabs.remove(ix);
        if let (Server::Ready(client), Content::Edit { .. }) = (&self.server, &tab.content) {
            client.close(&lsp::uri(&self.project.root.join(&tab.path)));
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
        if self.editing(&path).is_some_and(is_dirty) {
            let message = "This file has unsaved changes in another tab";
            window.push_notification(Notification::warning(message), cx);
            return;
        }
        if let Err(error) = Repository::new(&self.project.root).resolve(&path, &text) {
            ui::fail(&format!("{error:#}"), window, cx);
            return;
        }
        self.close_now(self.active, cx);
        self.refresh(false, window, cx);
        ui::inform(format!("{path}: conflict resolved"), window, cx);
    }

    fn analyze(&mut self, cx: &mut Context<Self>) {
        let Server::Ready(client) = &self.server else {
            return;
        };
        let client = client.clone();
        let open: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| is_script(&tab.path))
            .filter_map(|tab| match &tab.content {
                Content::Edit { editor, .. } => Some((tab.path.clone(), editor.clone())),
                _ => None,
            })
            .collect();
        let root = self.project.root.clone();
        // Replacing the task cancels the previous one: this debounces typing.
        self._analysis = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let mut found = Vec::new();
            for (path, editor) in open {
                let text = cx.read_entity(&editor, |editor, _| editor.text().clone());
                let uri = lsp::uri(&root.join(&path));
                let Ok(diagnostics) = client.diagnostics(&uri, &text).await else {
                    continue;
                };
                found.extend(diagnostics.iter().map(|diagnostic| Problem {
                    path: path.clone(),
                    line: diagnostic.range.start.line as usize,
                    column: diagnostic.range.start.character as usize,
                    message: diagnostic.message.clone(),
                    severity: match diagnostic.severity {
                        Some(lsp_types::DiagnosticSeverity::ERROR) => Severity::Error,
                        Some(lsp_types::DiagnosticSeverity::WARNING) => Severity::Warning,
                        _ => Severity::Info,
                    },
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
                this.script_problems = found;
                cx.notify();
            });
        });
    }

    /// Generates the types of the scripts from the jars of the instance.
    pub fn generate_types(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (mut project, store) = (self.project.clone(), self.store.clone());
        ui::run(
            self,
            "Generating script types from the mods",
            window,
            cx,
            move |progress| {
                let launcher = Launcher::open()?;
                let instance = match Instance::find(&project, &launcher) {
                    Some(instance) => instance,
                    None => Instance::prepare(&mut project, &launcher, &store, progress)?.0,
                };
                let report = scripts::generate_types(&project, launcher.root(), &instance.game())?;
                Ok((project, report))
            },
            |this, (project, report), window, cx| {
                this.project = project;
                ui::inform(
                    format!("Script types ready: {} events", report.events),
                    window,
                    cx,
                );
                this.start_server(cx);
                this.refresh(false, window, cx);
            },
        );
    }

    fn new_file(&mut self, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "New file",
            "Folders that do not exist yet are created.",
            "content/kubejs/server_scripts/recipes.js",
            format!("{folder}/"),
            "Create",
            window,
            cx,
            move |path, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let target = match paths::safe(&path) {
                        Ok(path) => this.project.root.join(path),
                        Err(error) => return ui::fail(&format!("{error:#}"), window, cx),
                    };
                    if target.exists() || path.ends_with('/') {
                        return ui::fail(&format!("{path} already exists"), window, cx);
                    }
                    if let Err(error) = paths::write(&target, "") {
                        return ui::fail(&format!("{error:#}"), window, cx);
                    }
                    this.open(&path, None, window, cx);
                    this.refresh(true, window, cx);
                });
            },
        );
    }

    fn rename(&mut self, from: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::ask(
            "Rename or move",
            "The path is relative to the project.",
            "",
            from.clone(),
            "Rename",
            window,
            cx,
            move |to, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let result = paths::safe(&to).and_then(|to| {
                        let (source, target) =
                            (this.project.root.join(&from), this.project.root.join(to));
                        anyhow::ensure!(!target.exists(), "{} already exists", to.display());
                        std::fs::create_dir_all(target.parent().unwrap_or(Path::new("")))?;
                        Ok(std::fs::rename(source, target)?)
                    });
                    if let Err(error) = result {
                        return ui::fail(&format!("{error:#}"), window, cx);
                    }
                    let inner = format!("{from}/");
                    for tab in &mut this.tabs {
                        if tab.path == from {
                            tab.path.clone_from(&to);
                        } else if let Some(rest) = tab.path.strip_prefix(&inner) {
                            tab.path = format!("{to}/{rest}");
                        }
                    }
                    this.refresh(true, window, cx);
                });
            },
        );
    }

    fn delete(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::confirm(
            format!("Delete {path}?"),
            "What was in the last commit can be restored from Changes.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let target = this.project.root.join(&path);
                    let result = if target.is_dir() {
                        std::fs::remove_dir_all(&target)
                    } else {
                        std::fs::remove_file(&target)
                    };
                    if let Err(error) = result {
                        return ui::fail(&format!("{path}: {error}"), window, cx);
                    }
                    let inner = format!("{path}/");
                    this.tabs
                        .retain(|tab| tab.path != path && !tab.path.starts_with(&inner));
                    this.active = this.active.min(this.tabs.len().saturating_sub(1));
                    this.refresh(true, window, cx);
                });
            },
        );
    }

    fn render_side(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let from_game = self.now.instance.as_ref().map_or(0, |instance| {
            let other = instance
                .differences
                .iter()
                .filter(|d| d.side != Side::Project);
            other.count() + instance.mods.len()
        });
        let views = [
            (SideView::Explorer, "Explorer".to_owned()),
            (SideView::Search, "Search".to_owned()),
            (SideView::Mods, "Mods".to_owned()),
            (
                SideView::Changes,
                match self.now.changes.len() + from_game {
                    0 => "Changes".to_owned(),
                    count => format!("Changes ({count})"),
                },
            ),
        ];
        let buttons = views.into_iter().map(|(view, label)| {
            Button::new(SharedString::from(format!("view-{}", view as usize)))
                .label(label)
                .small()
                .ghost()
                .selected(self.side == view)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.side = view;
                    this.refresh(false, window, cx);
                    if view == SideView::Search {
                        this.show_finder(window, cx);
                    }
                    cx.notify();
                }))
        });
        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .child(
                h_flex()
                    .p_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .children(buttons),
            )
            .child(div().flex_1().min_h_0().child(match self.side {
                SideView::Explorer => self.render_explorer(cx).into_any_element(),
                SideView::Search => self.render_finder(cx).into_any_element(),
                SideView::Mods => self.render_mods(cx).into_any_element(),
                SideView::Changes => self.render_changes(cx).into_any_element(),
            }))
    }

    fn render_explorer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let query = self.file_filter.read(cx).value().trim().to_lowercase();
        let list = if query.is_empty() {
            self.render_tree(cx).into_any_element()
        } else {
            self.render_matches(&query, cx).into_any_element()
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .p_1()
                    .gap_1()
                    .child(
                        Input::new(&self.file_filter)
                            .small()
                            .cleanable(true)
                            .aria_label("Find a file"),
                    )
                    .child(
                        ui::tool(
                            "defaults",
                            IconName::Settings2,
                            "Where the configs come from",
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show("configs", Content::Defaults, window, cx);
                        })),
                    )
                    .child(
                        ui::tool("new-file", IconName::Plus, "New file").on_click(cx.listener(
                            |this, _, window, cx| {
                                let selected = this.tree.read(cx).selected_item().cloned();
                                let folder = match selected {
                                    Some(item) if item.is_folder() => item.id.to_string(),
                                    Some(item) => item
                                        .id
                                        .rsplit_once('/')
                                        .map_or("content", |(folder, _)| folder)
                                        .to_owned(),
                                    None => "content".into(),
                                };
                                this.new_file(&folder, window, cx);
                            },
                        )),
                    ),
            )
            .child(div().flex_1().min_h_0().child(list))
    }

    fn render_matches(&self, query: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let matches: Rc<Vec<String>> = Rc::new(
            self.now
                .files
                .iter()
                .filter(|path| path.to_lowercase().contains(query))
                .cloned()
                .collect(),
        );
        let ide = cx.entity();
        uniform_list("matches", matches.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let path = matches[ix].clone();
                    let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
                    let (folder, name) = (folder.to_owned(), name.to_owned());
                    let ide = ide.clone();
                    ListItem::new(ix)
                        .accessibility_label(path.clone())
                        .w_full()
                        .py_0p5()
                        .px_2()
                        .child(
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .child(div().flex_none().child(name))
                                .child(ui::note(folder, cx).min_w_0().truncate()),
                        )
                        .on_click(move |_, window, cx| {
                            ide.update(cx, |ide, cx| ide.open(&path, None, window, cx));
                        })
                })
                .collect::<Vec<_>>()
        })
        .size_full()
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ide = cx.entity();
        let menu_ide = ide.downgrade();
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
                        .text_sm()
                        .child(ui::row_icon(icon, cx.theme().muted_foreground))
                        .child(item.label.clone()),
                )
                .on_click(move |_, window, cx| {
                    if !is_folder {
                        ide.update(cx, |ide, cx| ide.open(&item.id, None, window, cx));
                    }
                })
        })
        .context_menu(move |_, entry, menu, _, _| {
            let path = entry.item().id.to_string();
            // These hold the project together.
            if !path.contains('/') {
                return menu;
            }
            let folder = if entry.is_folder() {
                path.clone()
            } else {
                path.rsplit_once('/')
                    .map_or("", |(folder, _)| folder)
                    .to_owned()
            };
            type Action = fn(&mut Ide, String, &mut Window, &mut Context<Ide>);
            let new: Action = |ide, path, window, cx| ide.new_file(&path, window, cx);
            let note: Action = |ide, path, window, cx| {
                let target = path.trim_start_matches("content/").to_owned();
                ide.edit_note(target, window, cx);
            };
            let mut actions = vec![
                ("New file…", new, folder),
                ("Rename or move…", Ide::rename as Action, path.clone()),
                ("Delete…", Ide::delete, path.clone()),
            ];
            if !entry.is_folder() && path.starts_with("content/") {
                actions.push(("Note…", note, path));
            }
            actions
                .into_iter()
                .fold(menu, |menu, (label, action, path)| {
                    let ide = menu_ide.clone();
                    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = ide.update(cx, |ide, cx| action(ide, path.clone(), window, cx));
                    }))
                })
        })
        .text_sm()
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
                Tab::new()
                    .label(tab.title())
                    .suffix(ui::tool(("close", ix), IconName::Close, "Close").on_click(close))
            }))
            .on_click(cx.listener(|this, ix: &usize, window, cx| this.activate(*ix, window, cx)))
    }

    fn render_content(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.tabs.get(self.active) else {
            return self.render_overview(cx).into_any_element();
        };
        match &tab.content {
            Content::Edit { editor, .. } => {
                let editor = Editor::new(editor)
                    .bordered(false)
                    .p_0()
                    .h(relative(1.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size);
                v_flex()
                    .size_full()
                    .children(self.render_file_notes(&tab.path, cx))
                    .children(self.render_forms_for(&tab.path, cx))
                    .child(div().flex_1().min_h_0().child(editor))
                    .into_any_element()
            }
            Content::Diff(diff) => Diff::new(diff)
                .header_visible(false)
                .soft_wrap(true)
                .size_full()
                .into_any_element(),
            Content::InstanceDiff(diff, keys) => self
                .render_instance_diff(&tab.path, diff, keys, cx)
                .into_any_element(),
            Content::Conflict { diff, .. } => {
                self.render_conflict(&tab.path, diff, cx).into_any_element()
            }
            Content::Mod => self.render_mod(&tab.path, cx).into_any_element(),
            Content::AddMods => self.render_search(cx).into_any_element(),
            Content::Missing(missing) => self.render_missing(missing, cx).into_any_element(),
            Content::Crash(crash) => self.render_crash(crash, cx).into_any_element(),
            Content::Item => self.render_item(&tab.path, cx).into_any_element(),
            Content::Recipe => self.render_recipe(&tab.path, cx).into_any_element(),
            Content::Summary(summary) => self.render_summary(summary, cx).into_any_element(),
            Content::PackConflicts(conflicts) => {
                self.render_pack_conflicts(conflicts, cx).into_any_element()
            }
            Content::Branches => self.render_branches(cx).into_any_element(),
            Content::Defaults => self.render_defaults(cx).into_any_element(),
            Content::Culprit => self.trials.clone().into_any_element(),
            Content::Publish => self.render_release(cx).into_any_element(),
            Content::Versions => self.render_versions(cx).into_any_element(),
            Content::Plugins => self.render_plugins(cx).into_any_element(),
            Content::Form(form) => self.render_form(&tab.path, form, cx),
        }
    }

    fn render_overview(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pack = &self.project.manifest;
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(div().text_lg().child(pack.name.clone()))
            .child(ui::note(
                format!(
                    "Version {} · Minecraft {} · {} {} · {} mods and packs",
                    pack.version,
                    pack.minecraft,
                    pack.loader,
                    pack.loader_version,
                    pack.mods.len()
                ),
                cx,
            ))
            .child(ui::note(
                "Open a file from the explorer, search anything with Ctrl+P, or launch the pack \
                 with F5.",
                cx,
            ))
    }

    fn render_conflict(
        &self,
        path: &str,
        diff: &Entity<DiffState>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let state = diff.read(cx);
        let total = state
            .files()
            .first()
            .map_or(0, |file| file.conflicts().len());
        let resolved = (0..total)
            .filter(|ix| state.conflict_resolution(path, *ix).is_some())
            .count();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .p_2()
                    .gap_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().flex_1().text_sm().child(format!(
                        "“Current” is your branch, “Incoming” is the one being merged. Resolved: {resolved} of {total}"
                    )))
                    .child(
                        Button::new("save-merge")
                            .primary()
                            .small()
                            .label("Mark as resolved")
                            .when(resolved < total, |button| {
                                use gpui_kit::component::Disableable as _;
                                button.disabled(true)
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.save_merge(window, cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Diff::new(diff).soft_wrap(true).size_full()),
            )
    }

    fn render_bottom(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let problems: Rc<Vec<Problem>> = Rc::new(
            self.game_problems
                .iter()
                .map(|(problem, _)| problem)
                .chain(&self.script_problems)
                .chain(&self.now.problems)
                .chain(&self.unknown_ids)
                .cloned()
                .collect(),
        );
        let views = [
            (Bottom::Problems, format!("Problems ({})", problems.len())),
            (Bottom::Console, "Console".to_owned()),
        ];
        let buttons = views.into_iter().map(|(view, label)| {
            Button::new(SharedString::from(format!("bottom-{}", view as usize)))
                .label(label)
                .xsmall()
                .ghost()
                .selected(self.bottom == view)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.bottom = view;
                    cx.notify();
                }))
        });
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .children(buttons)
                    .when(self.bottom == Bottom::Console, |this| {
                        this.child(self.render_console_tools(cx))
                    }),
            )
            .child(div().flex_1().min_h_0().child(match self.bottom {
                Bottom::Problems => self.render_problems(problems, cx).into_any_element(),
                Bottom::Console => self.render_console(cx).into_any_element(),
            }))
    }

    fn render_problems(
        &self,
        problems: Rc<Vec<Problem>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let ide = cx.entity();
        uniform_list("problems", problems.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let problem = problems[ix].clone();
                    let (icon, color) = match problem.severity {
                        Severity::Error => (IconName::CircleX, cx.theme().danger),
                        Severity::Warning => (IconName::TriangleAlert, cx.theme().warning),
                        Severity::Info => (IconName::Info, cx.theme().muted_foreground),
                    };
                    let location = format!("{}:{}", problem.path, problem.line + 1);
                    let ide = ide.clone();
                    ListItem::new(ix)
                        .accessibility_label(format!("{} {location}", problem.message))
                        .w_full()
                        .py_0p5()
                        .px_3()
                        .child(
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .child(ui::row_icon(icon, color))
                                .child(div().min_w_0().truncate().child(problem.message.clone()))
                                .child(ui::note(location, cx).flex_none()),
                        )
                        .on_click(move |_, window, cx| {
                            let position =
                                Position::new(problem.line as u32, problem.column as u32);
                            ide.update(cx, |ide, cx| {
                                ide.open(&problem.path, Some(position), window, cx)
                            });
                        })
                })
                .collect::<Vec<_>>()
        })
        .size_full()
    }

    fn render_scripts_state(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !scripts::has_scripts(&self.project) {
            return None;
        }
        let button =
            |id: &'static str, label: SharedString| Button::new(id).ghost().xsmall().label(label);
        Some(match &self.server {
            Server::Missing => button("install-ts", "Install script assistance…".into())
                .on_click(cx.listener(|this, _, window, cx| this.install_typescript(window, cx)))
                .into_any_element(),
            Server::Starting => div().child("Scripts: starting…").into_any_element(),
            Server::Unavailable(reason) => div().child(reason.clone()).into_any_element(),
            Server::Ready(_) => {
                let label = if scripts::has_types(&self.project) {
                    "Update script types"
                } else {
                    "Generate script types"
                };
                button("types", label.into())
                    .on_click(cx.listener(|this, _, window, cx| this.generate_types(window, cx)))
                    .into_any_element()
            }
        })
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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
        let pack = &self.project.manifest;
        let left = match &self.job {
            Some(job) => job.render().into_any_element(),
            None => h_flex()
                .gap_3()
                .child(self.now.branch.clone())
                .child(
                    Button::new("versions")
                        .ghost()
                        .xsmall()
                        .label(format!("Minecraft {} · {}", pack.minecraft, pack.loader))
                        .tooltip("Other versions and loaders")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_versions(window, cx);
                        })),
                )
                .into_any_element(),
        };
        StatusBar::new()
            .left(left)
            .right(position)
            .children_right(self.render_scripts_state(cx))
    }

    fn render_title(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let game = h_flex().gap_2().map(|this| {
            if self.game.is_active() {
                this.child(ui::note(self.game.stage.clone().unwrap_or_default(), cx))
                    .child(
                        Button::new("stop")
                            .small()
                            .danger()
                            .icon(IconName::Square)
                            .label("Stop")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.stop_game(window, cx)),
                            ),
                    )
            } else {
                this.child(
                    Button::new("launch")
                        .small()
                        .primary()
                        .icon(IconName::Play)
                        .label("Launch")
                        .on_click(cx.listener(|this, _, window, cx| this.launch(window, cx))),
                )
            }
        });
        TitleBar::new().child(
            h_flex()
                .w_full()
                .gap_3()
                .pr_2()
                .child(
                    ui::tool("projects", IconName::ArrowLeft, "Projects").on_click(cx.listener(
                        |this, _, window, cx| {
                            if this.has_unsaved() {
                                let message =
                                    "Save your files before leaving the project (Ctrl+Shift+S)";
                                window.push_notification(Notification::warning(message), cx);
                            } else {
                                cx.emit(CloseProject);
                            }
                        },
                    )),
                )
                .child(div().text_sm().child(self.project.manifest.name.clone()))
                .when_some(self.project.local.trial.clone(), |this, branch| {
                    this.child(ui::note(format!("Worktree of {branch}"), cx))
                        .child(
                            Button::new("end-trial")
                                .xsmall()
                                .label("Remove this worktree…")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.end_trial(window, cx)),
                                ),
                        )
                })
                .when_some(self.project.local.variant.clone(), |this, name| {
                    let text = format!("Variant {name}: what you change here only changes it");
                    this.child(ui::note(text, cx))
                })
                .child(div().flex_1())
                .when(self.now.distance.1 > 0 && !self.now.merging, |this| {
                    let count = ui::count(self.now.distance.1, "commit");
                    this.child(
                        Button::new("incoming")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ArrowDown)
                            .label(format!("{count} to pull"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.side = SideView::Changes;
                                cx.notify();
                            })),
                    )
                })
                .child(game)
                .when(self.project.local.variant.is_none(), |this| {
                    this.child(
                        Button::new("publish")
                            .small()
                            .icon(IconName::ArrowUp)
                            .label("Publish")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.show_release(window, cx)),
                            ),
                    )
                })
                .child(
                    ui::tool("plugins", IconName::Asterisk, "Plugins")
                        .on_click(cx.listener(|this, _, window, cx| this.show_plugins(window, cx))),
                )
                .child(
                    ui::tool("settings", IconName::Settings, "Settings")
                        .on_click(|_, window, cx| settings::open(window, cx)),
                ),
        )
    }
}

/// [`StatusBar`] only takes elements that exist.
trait StatusBarExt {
    fn children_right(self, child: Option<AnyElement>) -> Self;
}

impl StatusBarExt for StatusBar {
    fn children_right(self, child: Option<AnyElement>) -> Self {
        match child {
            Some(child) => self.right(child),
            None => self,
        }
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
                    .size(px(200.))
                    .child(self.render_bottom(cx)),
            );
        let body = h_resizable("columns")
            .child(
                resizable_panel()
                    .size(px(340.))
                    .size_range(px(260.)..px(700.))
                    .child(self.render_side(cx)),
            )
            .child(resizable_panel().child(main));
        v_flex()
            .id("ide")
            .key_context("Ide")
            .track_focus(&self.focus)
            .size_full()
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.show_finder(window, cx)))
            .on_action(cx.listener(|this, _: &LookUp, window, cx| this.look_up(window, cx)))
            .on_action(cx.listener(|this, _: &SaveAll, window, cx| this.save_all(window, cx)))
            .on_action(cx.listener(|this, _: &Launch, window, cx| this.launch(window, cx)))
            .on_action(cx.listener(|this, _: &Refresh, window, cx| this.refresh(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| this.close(this.active, window, cx)),
            )
            .child(self.render_title(cx))
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_status(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::read_text;

    #[test]
    fn windows_line_endings_are_recognized() {
        let path = std::env::temp_dir().join(format!("grindstone-lines-{}", std::process::id()));
        let read = |text: &str| {
            std::fs::write(&path, text).unwrap();
            read_text(&path).unwrap()
        };
        assert_eq!(read("a\r\nb\r\r\n"), ("a\nb\r\n".to_owned(), true));
        assert_eq!(read("a\r\nb\n"), ("a\r\nb\n".to_owned(), false));
        assert_eq!(read("a\nb"), ("a\nb".to_owned(), false));
        std::fs::remove_file(&path).unwrap();
    }
}
