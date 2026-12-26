mod extend;
mod release;

use std::{
    ffi::OsString,
    io::{IsTerminal as _, Write as _},
    path::{Path, PathBuf},
    sync::{Mutex, atomic::AtomicBool},
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand};
use grindstone_engine::{
    archive,
    bisect::{self, Next, Search, Symptom, Verdict},
    crash, curseforge,
    defaults::{self, Origin, Reference},
    git::{self, Repository, Staged, Status, Update},
    import, index,
    jar::Inspector,
    launcher::Launcher,
    log::Level,
    mods,
    pack::Loader,
    paths, plugin,
    problems::{self, Problem, Severity},
    project::Project,
    reload,
    run::{self, Event, Follower, Instance},
    scripts,
    store::Store,
    summary,
    sync::{Kind, Reload, Side, Sync},
    trial, variant,
    watch::Watcher,
    wrapper,
};

/// Development of Minecraft modpacks, from the command line
#[derive(Parser)]
#[command(name = "grindstone", version)]
struct Cli {
    /// Folder of the project
    #[arg(short = 'C', long, default_value = ".", global = true)]
    project: PathBuf,
    /// Work on the result of a variant instead of the pack itself
    #[arg(long, global = true)]
    variant: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the instances of the launchers on this computer
    Instances,
    /// Create a project from an instance or an archive, which is only read
    Import(Import),
    /// Clone the repository of a project, then download its mods
    Clone {
        address: String,
        folder: PathBuf,
    },
    /// Show what changed in the project and in the instance
    Status,
    /// List the problems of the pack
    Problems,
    /// Download the mods and packs that are missing on this computer
    Download,
    /// Take missing files from a file or a folder
    Provide {
        path: PathBuf,
    },
    /// Search for mods to add
    Search {
        query: String,
    },
    /// Add a mod from Modrinth, "curseforge:number" or the address of a release on GitHub,
    /// with those it requires
    Add {
        id: String,
    },
    /// Add a jar or a pack from this computer
    AddFile {
        path: PathBuf,
    },
    /// Remove a mod
    Remove {
        key: String,
    },
    Enable {
        key: String,
    },
    Disable {
        key: String,
    },
    /// List newer versions, or install them
    Update {
        keys: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    /// Commit what is staged, or every tracked file when nothing is
    Commit {
        message: String,
        /// Every change, staged or not. Unlike git's, it takes new files too
        #[arg(long)]
        all: bool,
    },
    /// Pull the commits of the remote, then download the missing files
    Pull,
    /// Push the commits of the branch
    Push {
        /// Address of the remote, the first time
        #[arg(long)]
        address: Option<String>,
    },
    /// Resolve a conflict by keeping one side
    Resolve {
        path: String,
        #[arg(long, conflicts_with = "theirs", required_unless_present = "theirs")]
        ours: bool,
        #[arg(long)]
        theirs: bool,
    },
    /// List the last commits
    Log,
    /// Exchange files with the instance, where the game runs
    Instance {
        #[command(subcommand)]
        action: Exchange,
    },
    /// Update the instance, start the game and follow it
    Launch(Launch),
    /// Follow the game, or show its last run
    Follow {
        #[arg(long, default_value = "warn")]
        level: String,
    },
    /// Ask the game to close
    Stop,
    /// Ask the running game to read scripts and data again
    Reload {
        /// The client scripts instead of the server's
        #[arg(long)]
        client: bool,
    },
    /// Update the instance each time the project changes
    Watch,
    /// Find files, mods, items, recipes and text in the pack
    Find {
        query: String,
    },
    /// Tell everything the pack does with an item
    Item {
        id: String,
    },
    /// Never exchange a file, or some of its keys, between the project and the instance
    Ignore {
        path: String,
        keys: Vec<String>,
    },
    /// Compare the configs with those that the mods write by themselves
    Defaults {
        /// Launch the game twice in a throwaway instance to get them
        #[arg(long)]
        generate: bool,
        /// Play without an account, under this name
        #[arg(long)]
        offline: Option<String>,
    },
    /// Find which mod causes a problem, by launching the game with fewer mods
    Bisect {
        #[command(subcommand)]
        action: Bisect,
    },
    /// Remember a decision about a mod or a file
    Note {
        /// Key of a mod, or path in the content folder
        target: String,
        /// Nothing to forget it
        #[arg(default_value = "")]
        text: String,
    },
    /// Tell what changed since the last commit, or between two commits
    Summary {
        #[arg(default_value = "HEAD")]
        before: String,
        after: Option<String>,
    },
    /// List the branches
    Branches,
    /// Start a branch
    Branch {
        name: String,
    },
    /// Work on another branch
    Switch {
        name: String,
    },
    /// Merge another branch into the current one
    Merge {
        name: String,
    },
    /// Try a branch in a folder of its own
    Worktree {
        #[command(subcommand)]
        action: Worktree,
    },
    /// Resolve conflicts in the list of mods: "key=ours" or "key=theirs"
    Settle {
        choices: Vec<String>,
    },
    /// Generate the types of KubeJS scripts
    Types,
    #[command(flatten)]
    Release(release::Command),
    #[command(flatten)]
    Extend(extend::Command),
    /// Save the CurseForge key read from the standard input in the system keychain
    CurseforgeKey,
}

#[derive(Subcommand)]
enum Exchange {
    /// Create or update the instance
    Push,
    /// Bring changes of the instance into the project
    Pull {
        paths: Vec<String>,
        /// Every change to a file that the project already has
        #[arg(long)]
        all: bool,
    },
    /// Give up changes of the instance
    Discard { paths: Vec<String> },
}

#[derive(Subcommand)]
enum Worktree {
    /// Open a branch in a new worktree
    Add { branch: String },
    /// Delete the worktree of this project, with its instance
    Remove,
}

#[derive(Subcommand)]
enum Bisect {
    Start {
        /// When the problem happens: startup, world, or seen if you have to look
        #[arg(value_parser = ["startup", "world", "seen"])]
        symptom: String,
        /// Without the scripts and configs of the pack
        #[arg(long)]
        without_content: bool,
    },
    /// Launch the game with the next mods to try, until an answer is needed
    Run {
        /// Play without an account, under this name
        #[arg(long)]
        offline: Option<String>,
    },
    /// The problem happened
    Yes,
    /// The problem did not happen
    No,
    /// Nothing could be told, as when the game crashed for another reason
    Unsure,
    /// Take back the last answer
    Undo,
    /// Forget this search
    Stop,
}

#[derive(Args)]
struct Import {
    instance: PathBuf,
    folder: PathBuf,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    minecraft: Option<String>,
    #[arg(long)]
    loader: Option<String>,
    #[arg(long)]
    loader_version: Option<String>,
    /// File or folder to include
    #[arg(long)]
    take: Vec<String>,
    /// File or folder to leave out
    #[arg(long)]
    skip: Vec<String>,
    /// Only show how files would be sorted
    #[arg(long)]
    dry_run: bool,
    /// Do not look for the mods on Modrinth
    #[arg(long)]
    offline: bool,
}

#[derive(Args)]
struct Launch {
    /// Play without an account, under this name
    #[arg(long)]
    offline: Option<String>,
    /// Open this world
    #[arg(long)]
    world: Option<String>,
    #[arg(long, default_value = "warn")]
    level: String,
}

fn progress(done: usize, total: usize, what: &str) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if !std::io::stderr().is_terminal() {
        return;
    }
    let mut last = LAST.lock().unwrap();
    if last.is_none_or(|last| last.elapsed() > Duration::from_millis(80)) {
        *last = Some(Instant::now());
        eprint!("\r\x1b[K{done}/{total} {what}");
        let _ = std::io::stderr().flush();
    }
}

fn megabytes(size: u64) -> String {
    format!("{:.1} MB", size as f64 / 1e6)
}

/// Asks before something that cannot be undone.
fn confirm(question: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("Use --yes to do it without being asked");
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        bail!("Nothing was done");
    }
    Ok(())
}

/// Folder with the game's libraries: that of the launcher that has them.
fn game_files() -> Option<PathBuf> {
    Some(Launcher::open().ok()?.root().to_owned())
}

fn instance(project: &Project) -> Result<(Launcher, Instance)> {
    let launcher = Launcher::open()?;
    let instance = Instance::find(project, &launcher).context(
        "This project has no instance on this computer yet: use \"instance push\" or \"launch\"",
    )?;
    Ok((launcher, instance))
}

fn main() -> Result<()> {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if arguments.first().is_some_and(|command| command == "wrap") {
        std::process::exit(wrapper::run(&arguments[1..])?);
    }
    let cli = Cli::parse();
    let store = Store::open();
    let open = || {
        let project = Project::open(&cli.project)?;
        match &cli.variant {
            Some(name) => variant::open(&project, name),
            None => Ok(project),
        }
    };
    match cli.command {
        Command::Instances => {
            for folder in paths::known_instances() {
                if let Ok(source) = import::detect(&folder) {
                    let pack = &source.manifest;
                    println!(
                        "{} ({}, Minecraft {}, {} {})\n  {}",
                        pack.name,
                        source.kind.label(),
                        pack.minecraft,
                        pack.loader,
                        pack.loader_version,
                        folder.display()
                    );
                }
            }
        }
        Command::Import(options) => import_instance(options, &store)?,
        Command::Clone { address, folder } => {
            git::clone(&address, &folder)?;
            download(&Project::open(&folder)?, &store)?;
        }
        Command::Status => status(&open()?)?,
        Command::Problems => {
            let project = open()?;
            let jars = mods::inspect(&project, &store, &Inspector::default());
            let mut found = problems::find(&project, &store, &jars);
            found.extend(variant::check(&project, &store, &Inspector::default()));
            let plugins: Vec<_> = plugin::active()
                .into_iter()
                .filter_map(|plugin| match plugin.extensions(&project) {
                    Ok(list) => Some((plugin, list)),
                    Err(error) => {
                        found.push(plugin::failure(&error));
                        None
                    }
                })
                .collect();
            found.extend(plugin::problems(&project, &plugins));
            for problem in &found {
                show_problem(problem);
            }
            println!("{} problems", found.len());
        }
        Command::Download => download(&open()?, &store)?,
        Command::Provide { path } => {
            let project = open()?;
            for key in mods::provide(&project, &store, &path)? {
                println!("{key}: found");
            }
            println!("{} files still missing", project.missing(&store).len());
        }
        Command::Search { query } => {
            for found in mods::search(&open()?, &query)? {
                let id = match &found.source {
                    mods::Source::Modrinth(id) => id.clone(),
                    mods::Source::CurseForge(id) => format!("curseforge:{id}"),
                    mods::Source::GitHub { .. } => query.clone(),
                };
                println!("{id:20} {} - {}", found.name, found.description);
            }
        }
        Command::Add { id } => {
            let mut project = open()?;
            let source = match id.strip_prefix("curseforge:") {
                Some(id) => mods::Source::CurseForge(id.parse()?),
                None if id.starts_with("https://") => github_file(&project, &id)?,
                None => mods::Source::Modrinth(id),
            };
            for key in mods::add(&mut project, &store, &source, &progress)? {
                println!("added {}", project.lock.files[&key].path);
            }
        }
        Command::AddFile { path } => {
            println!("added {}", mods::add_file(&mut open()?, &store, &path)?);
        }
        Command::Remove { key } => {
            let mut project = open()?;
            let jars = mods::inspect(&project, &store, &Inspector::default());
            let dependents = mods::dependents(&project, &jars, &key);
            mods::remove(&mut project, &key)?;
            println!("removed {key}");
            if !dependents.is_empty() {
                println!("still required by {}", dependents.join(", "));
            }
        }
        Command::Enable { key } => mods::set_disabled(&mut open()?, &key, false)?,
        Command::Disable { key } => mods::set_disabled(&mut open()?, &key, true)?,
        Command::Update { keys, all } => {
            let mut project = open()?;
            for update in mods::updates(&project)? {
                println!("{}: {} -> {}", update.key, update.from, update.to);
                if all || keys.contains(&update.key) {
                    mods::update(&mut project, &store, &update)?;
                    println!("  installed");
                }
            }
        }
        Command::Commit { message, all } => commit(&open()?, &message, all)?,
        Command::Pull => {
            let project = open()?;
            report(&Repository::new(&project.root).pull()?);
            download(&open()?, &store)?;
        }
        Command::Push { address } => {
            let repository = Repository::new(&open()?.root);
            if let Some(address) = address {
                repository.set_remote(&address)?;
            }
            repository.push()?;
            println!("Pushed");
        }
        Command::Resolve { path, ours, .. } => {
            let repository = Repository::new(&open()?.root);
            repository.choose(&path, ours)?;
            if repository.conflicts()?.is_empty() {
                repository.finish_merge()?;
                println!("Every conflict is resolved");
            }
        }
        Command::Log => {
            for commit in Repository::new(&open()?.root).history(20)? {
                println!("{} {} {}", commit.date, commit.author, commit.message);
            }
        }
        Command::Instance { action } => match action {
            Exchange::Push => {
                let (instance, _) = push(&mut open()?, &store)?;
                println!("{}", instance.folder.display());
            }
            Exchange::Pull { mut paths, all } => {
                let project = open()?;
                let (_, instance) = instance(&project)?;
                let game = instance.game();
                let sync = Sync::new(&project, &game);
                if all {
                    let changed = sync
                        .differences()?
                        .into_iter()
                        .filter(|d| d.side == Side::Instance);
                    paths.extend(changed.map(|difference| difference.path));
                }
                sync.pull(&paths)?;
                println!("{} files brought into the project", paths.len());
            }
            Exchange::Discard { paths } => {
                let project = open()?;
                let (_, instance) = instance(&project)?;
                Sync::new(&project, &instance.game()).discard(&paths)?;
            }
        },
        Command::Launch(options) => {
            let mut project = open()?;
            let level = Level::parse(&options.level).context("unknown level")?;
            let (instance, _) = push(&mut project, &store)?;
            let mut extra = play_offline(options.offline);
            if let Some(world) = options.world {
                extra.extend(["--world".to_owned(), world]);
            }
            follow(
                &project,
                &store,
                Follower::launch(&Launcher::open()?, &instance, &extra)?,
                level,
            );
        }
        Command::Follow { level } => {
            let project = open()?;
            let level = Level::parse(&level).context("unknown level")?;
            let (launcher, instance) = instance(&project)?;
            follow(
                &project,
                &store,
                Follower::attach(&launcher, &instance),
                level,
            );
        }
        Command::Reload { client } => {
            let (_, instance) = instance(&open()?)?;
            let what = if client {
                Reload::Client
            } else {
                Reload::Server
            };
            reload::request(&instance.folder, &instance.game(), what)?;
            println!("The game is reloading");
        }
        Command::Watch if cli.variant.is_some() => bail!("Only the pack itself can be watched"),
        Command::Watch => watch(&cli.project, &store)?,
        Command::Find { query } => {
            let project = open()?;
            let files = game_files();
            let catalog = index::catalog(&project, &store, files.as_deref())?;
            for hit in index::search(&project, Some(&catalog), &query) {
                match hit {
                    index::Hit::File(path) => println!("file    {path}"),
                    index::Hit::Mod(key) => println!("mod     {key}"),
                    index::Hit::Item(id) => {
                        println!("item    {id}  {}", catalog.items[&id].name);
                    }
                    index::Hit::Recipe(id) => println!("recipe  {id}"),
                    index::Hit::Text(place) => {
                        println!("text    {}:{}: {}", place.path, place.line + 1, place.text);
                    }
                }
            }
        }
        Command::Item { id } => item(&open()?, &store, &id)?,
        Command::Ignore { path, keys } => {
            let mut project = open()?;
            if keys.is_empty() {
                project.rules.ignored.push(path);
            } else {
                for key in keys {
                    project.rules.ignore_key(&path, &key);
                }
            }
            project.save_rules()?;
        }
        Command::Defaults { generate, offline } => {
            let project = open()?;
            if generate {
                let made = defaults::generate(
                    &project,
                    &store,
                    Launcher::open()?,
                    &play_offline(offline),
                    &AtomicBool::new(false),
                    &stages,
                )?;
                println!("{} files written by the mods", made.files);
                if !made.world {
                    println!("No world could be opened: some mods may have more configs");
                }
            }
            show_defaults(&project)?;
        }
        Command::Bisect { action } => bisect_with(&open()?, &store, action)?,
        Command::Note { target, text } => mods::set_note(&mut open()?, &target, &text)?,
        Command::Summary { before, after } => {
            let project = open()?;
            let lines = summary::compare(
                &project,
                &Repository::new(&project.root),
                &before,
                after.as_deref(),
                &store,
                &Inspector::default(),
            )?;
            let mut topic = None;
            for line in &lines {
                if topic.replace(line.topic) != Some(line.topic) {
                    println!("{}", line.topic.label());
                }
                println!("  {}", line.text);
            }
            println!("Suggested message: {}", summary::message(&lines));
        }
        Command::Branches => {
            for branch in Repository::new(&open()?.root).branches()? {
                println!(
                    "{} {:30} {} {}{}",
                    if branch.is_current { '*' } else { ' ' },
                    branch.name,
                    branch.date,
                    branch.author,
                    if branch.is_local {
                        ""
                    } else {
                        " (on origin only)"
                    }
                );
            }
        }
        Command::Branch { name } => {
            println!("{}", Repository::new(&open()?.root).create_branch(&name)?);
        }
        Command::Switch { name } => {
            Repository::new(&open()?.root).switch(&name)?;
            download(&open()?, &store)?;
        }
        Command::Merge { name } => {
            report(&Repository::new(&open()?.root).merge_branch(&name)?);
        }
        Command::Worktree {
            action: Worktree::Add { branch },
        } => {
            let folder = trial::open(&open()?, &branch)?;
            println!("{}", folder.display());
            download(&Project::open(&folder)?, &store)?;
        }
        Command::Worktree {
            action: Worktree::Remove,
        } => trial::close(&open()?, Launcher::open().ok().as_ref())?,
        Command::Settle { choices } => settle(&open()?, &choices)?,
        Command::Stop => run::stop(&instance(&open()?)?.1.folder)?,
        Command::Types => {
            let project = open()?;
            let (launcher, instance) = instance(&project)?;
            let report = scripts::generate_types(&project, launcher.root(), &instance.game())?;
            println!("{} classes, {} events", report.classes, report.events);
        }
        Command::Release(command) => release::run(command, &cli.project, open()?, &store)?,
        Command::Extend(command) => extend::run(command, &open, &store)?,
        Command::CurseforgeKey => {
            let mut key = String::new();
            std::io::stdin().read_line(&mut key)?;
            curseforge::set_key(&key)?;
        }
    }
    if let Some(name) = &cli.variant {
        variant::capture(&Project::open(&cli.project)?, name)?;
    }
    Ok(())
}

fn github_file(project: &Project, address: &str) -> Result<mods::Source> {
    let found = mods::search(project, address)?;
    match found.as_slice() {
        [only] => Ok(only.source.clone()),
        [] => bail!("This release has no file for this pack"),
        several => {
            let names: Vec<&str> = several.iter().map(|found| found.name.as_str()).collect();
            bail!(
                "This release has several files: give the address of one of them ({})",
                names.join(", ")
            )
        }
    }
}

fn show_problem(problem: &Problem) {
    let severity = match problem.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
    };
    println!(
        "{severity:7} {}:{}: {}",
        problem.path,
        problem.line + 1,
        problem.message
    );
}

fn play_offline(name: Option<String>) -> Vec<String> {
    name.into_iter()
        .flat_map(|name| ["--offline".to_owned(), name])
        .collect()
}

/// One line for each step of a long operation, without its counters.
fn stages(done: usize, total: usize, text: &str) {
    static LAST: Mutex<String> = Mutex::new(String::new());
    if total > 0 {
        return progress(done, total, text);
    }
    let stage = text.split(',').next().unwrap_or(text);
    let mut last = LAST.lock().unwrap();
    if *last != stage {
        println!("{text}");
        stage.clone_into(&mut last);
    }
}

fn watch(folder: &Path, store: &Store) -> Result<()> {
    push(&mut Project::open(folder)?, store)?;
    let root = Project::open(folder)?.root;
    let watcher = Watcher::new(&root, None)?;
    println!("Watching {}", root.display());
    loop {
        if watcher.wait(Duration::from_secs(3600)).is_none() {
            continue;
        }
        // A file can be in the middle of being written: the next change tries again.
        let result = Project::open(folder).and_then(|mut project| push(&mut project, store));
        match result {
            Ok((instance, pushed)) => {
                for what in pushed.reload {
                    match reload::request(&instance.folder, &instance.game(), what) {
                        Ok(()) => println!("The game is reloading"),
                        Err(error) => println!("{error:#}"),
                    }
                }
            }
            Err(error) => eprintln!("{error:#}"),
        }
    }
}

fn item(project: &Project, store: &Store, id: &str) -> Result<()> {
    let files = game_files();
    let catalog = index::catalog(project, store, files.as_deref())?;
    if let Some(item) = catalog.items.get(id) {
        println!("{} ({id})", item.name);
    }
    for recipe in catalog.recipes_making(id) {
        println!("made by   {} ({})", recipe.id, recipe.kind);
    }
    for recipe in catalog.recipes_using(id) {
        println!("used by   {} ({})", recipe.id, recipe.kind);
    }
    for tag in catalog.tags_of(id) {
        println!("tag       {tag}");
    }
    for place in index::mentions(project).of(id) {
        println!(
            "named in  {}:{}: {}",
            place.path,
            place.line + 1,
            place.text
        );
    }
    Ok(())
}

fn show_defaults(project: &Project) -> Result<()> {
    let reference = Reference::open(project)
        .context("The defaults of these mods are not known yet: use --generate")?;
    if reference.outdated {
        println!("Made before the last changes of the mods: some defaults may differ");
    }
    let (mut same, mut customized, mut unexpected) = (0, 0, 0);
    for (path, origin) in reference.origins(project) {
        match origin {
            Origin::Default => {
                same += 1;
                println!("default     {path}");
            }
            Origin::Customized(values) => {
                customized += 1;
                let values = values.map_or(String::new(), |count| format!(" ({count} values)"));
                println!("customized  {path}{values}");
            }
            Origin::Unexpected => {
                unexpected += 1;
                println!("unexpected  {path}");
            }
        }
    }
    println!(
        "{same} left as the mods write them, {customized} customized, {unexpected} that no mod wrote"
    );
    for (path, key) in reference.suggestions(project) {
        println!("changes on its own: {path} {key}");
    }
    Ok(())
}

fn bisect_with(project: &Project, store: &Store, action: Bisect) -> Result<()> {
    let current = || Search::load(project).context("No search has started");
    let search = match action {
        Bisect::Start {
            symptom,
            without_content,
        } => {
            let symptom = match symptom.as_str() {
                "startup" => Symptom::Startup,
                "world" => Symptom::World,
                _ => Symptom::Seen,
            };
            let jars = mods::inspect(project, store, &Inspector::default());
            Search::new(project, &jars, symptom, !without_content)?
        }
        Bisect::Run { offline } => {
            let mut search = current()?;
            let (launcher, extra) = (Launcher::open()?, play_offline(offline));
            while let Next::Try(mods) = search.next() {
                println!(
                    "Launch {} with {} mods, {} left at most",
                    search.launches_done() + 1,
                    mods.len(),
                    search.launches_left()
                );
                let cancel = AtomicBool::new(false);
                match search.launch(project, store, launcher.clone(), &extra, &cancel, &stages)? {
                    Verdict::Told => {}
                    Verdict::Ask(question) => {
                        search.save(project)?;
                        println!("{question} Answer with \"yes\", \"no\" or \"unsure\"");
                        return Ok(());
                    }
                }
                search.save(project)?;
            }
            search
        }
        Bisect::Yes | Bisect::No | Bisect::Unsure => {
            let mut search = current()?;
            search.answer(match action {
                Bisect::Yes => Some(true),
                Bisect::No => Some(false),
                _ => None,
            });
            search
        }
        Bisect::Undo => {
            let mut search = current()?;
            search.undo();
            search
        }
        Bisect::Stop => return Search::forget(project),
    };
    search.save(project)?;
    match search.next() {
        Next::Try(mods) => println!(
            "{} mods to try, {} launches left at most: use \"run\"",
            mods.len(),
            search.launches_left()
        ),
        Next::Found(keys) => println!(
            "The problem comes from {}",
            bisect::names(project, &keys)?.join(" with ")
        ),
        Next::Among(keys) => println!(
            "The problem comes from one of these mods, which cannot be told apart: {}",
            bisect::names(project, &keys)?.join(", ")
        ),
        Next::NotAMod => println!("The problem happens even without any mod"),
        Next::NotReproduced => {
            println!(
                "The problem does not happen in a new instance: it may come from a world or from files of yours"
            );
        }
    }
    Ok(())
}

fn settle(project: &Project, choices: &[String]) -> Result<()> {
    let repository = Repository::new(&project.root);
    let choices = choices
        .iter()
        .map(|choice| match choice.rsplit_once('=') {
            Some((key, "ours")) => Ok((key.to_owned(), true)),
            Some((key, "theirs")) => Ok((key.to_owned(), false)),
            _ => bail!("{choice} should end with =ours or =theirs"),
        })
        .collect::<Result<_>>()?;
    let left = repository.pack_conflicts(&choices)?;
    if left.is_empty() {
        repository.settle_pack(&choices)?;
        if repository.conflicts()?.is_empty() {
            repository.finish_merge()?;
            println!("Every conflict is resolved");
        }
    }
    for conflict in left {
        println!("{} ({})", conflict.name, conflict.key);
        println!("  ours: you {}", conflict.mine);
        println!("  theirs: they {}", conflict.theirs);
    }
    Ok(())
}

fn import_instance(options: Import, store: &Store) -> Result<()> {
    let mut source = if options.instance.is_file() {
        archive::open(&options.instance, store, &progress)?
    } else {
        import::detect(&options.instance)?
    };
    for note in &source.notes {
        println!("{note}");
    }
    let manifest = &mut source.manifest;
    if let Some(loader) = options.loader {
        manifest.loader = Loader::parse(&loader).context("unknown loader")?;
    }
    for (field, value) in [
        (&mut manifest.name, options.name),
        (&mut manifest.minecraft, options.minecraft),
        (&mut manifest.loader_version, options.loader_version),
    ] {
        if let Some(value) = value {
            *field = value;
        }
    }
    println!(
        "{} {} ({}): Minecraft {}, {} {}, {} MB of memory",
        manifest.name,
        manifest.version,
        source.kind.label(),
        manifest.minecraft,
        manifest.loader,
        manifest.loader_version,
        manifest.memory
    );
    let mut survey = import::survey(source);
    for path in &options.take {
        survey.include(path, true);
    }
    for path in &options.skip {
        survey.include(path, false);
    }
    println!(
        "{} mods and packs",
        survey.packages.iter().filter(|file| file.included).count()
    );
    for group in survey.groups("") {
        println!(
            "  [{}] {:32} {:5} of {:5} files {:>10}  {}",
            match group.included {
                0 => ' ',
                included if included == group.files => 'x',
                _ => '~',
            },
            group.path,
            group.included,
            group.files,
            megabytes(group.size),
            group.reason.label()
        );
    }
    if options.dry_run {
        return Ok(());
    }
    let start = Instant::now();
    let imported = import::create(&survey, &options.folder, store, !options.offline, &progress)?;
    eprint!("\r\x1b[K");
    println!(
        "Project created in {:.1} s: {} files on Modrinth, {} only on CurseForge, {} local",
        start.elapsed().as_secs_f32(),
        imported.modrinth,
        imported.curseforge,
        imported.local
    );
    if let Some(reason) = imported.offline {
        println!("Modrinth was not asked: {reason}");
    }
    Ok(())
}

fn download(project: &Project, store: &Store) -> Result<()> {
    let wanted = project.missing(store).len();
    let missing = mods::fetch(project, store, &progress)?;
    if wanted > 0 {
        println!("\r\x1b[K{} files downloaded", wanted - missing.len());
    }
    for missing in &missing {
        println!("{}: {}", missing.file.file_name(), missing.reason);
        if let Some(page) = missing.file.page() {
            println!("  {page}");
        }
    }
    if !missing.is_empty() {
        println!("Give the files you downloaded with \"provide\"");
    }
    Ok(())
}

fn commit(project: &Project, message: &str, all: bool) -> Result<()> {
    const SHOWN: usize = 10;

    let repository = Repository::new(&project.root);
    if all {
        return repository.commit_all(message);
    }
    let result = repository.commit(message);
    let mut new = repository.changes()?;
    new.retain(|change| !change.tracked);
    if !new.is_empty() {
        println!("New files left out, use \"git add\" or \"commit --all\" to take them:");
        for change in new.iter().take(SHOWN) {
            println!("  {}", change.path);
        }
        if new.len() > SHOWN {
            println!("  and {} more", new.len() - SHOWN);
        }
    }
    result
}

fn report(update: &Update) {
    match update {
        Update::Nothing => println!("Already up to date"),
        Update::Received(count) => println!("{count} new commits"),
        Update::Conflicts(paths) => {
            println!(
                "Merge conflicts, choose with \"resolve\", or \"settle\" for the list of mods:"
            );
            for path in paths {
                println!("  {path}");
            }
        }
    }
}

fn status(project: &Project) -> Result<()> {
    let repository = Repository::new(&project.root);
    let (to_share, to_get) = repository.distance()?;
    println!("{to_share} commits to push, {to_get} to pull");
    println!("Uncommitted changes:");
    for change in repository.changes()? {
        let status = match change.status {
            Status::Added => "added",
            Status::Modified => "modified",
            Status::Deleted => "deleted",
            Status::Conflict => "conflict",
        };
        let staged = match change.staged {
            Staged::No => "",
            Staged::Partly => " (partly staged)",
            Staged::Yes => " (staged)",
        };
        println!("  {status:8} {}{staged}", change.path);
    }
    let Ok((_, instance)) = instance(project) else {
        println!("No instance on this computer yet");
        return Ok(());
    };
    let game = instance.game();
    let sync = Sync::new(project, &game);
    println!("Between the project and the instance:");
    for difference in sync.differences()? {
        let side = match difference.side {
            Side::Project => "project",
            Side::Instance => "instance",
            Side::Both => "conflict",
        };
        let kind = match difference.kind {
            Kind::Added => "added",
            Kind::Modified => "modified",
            Kind::Deleted => "deleted",
        };
        println!("  {side:8} {kind:8} {}", difference.path);
    }
    for path in sync.unknown_mods() {
        println!("  instance added    {path}");
    }
    println!("{} files that only the instance has", sync.unknown().len());
    Ok(())
}

fn push(project: &mut Project, store: &Store) -> Result<(Instance, run::Pushed)> {
    let missing = mods::fetch(project, store, &progress)?;
    if !missing.is_empty() {
        bail!(
            "{} files are missing: use \"download\" for details",
            missing.len()
        );
    }
    let (instance, pushed) = Instance::prepare(project, &Launcher::open()?, store, &progress)?;
    eprint!("\r\x1b[K");
    println!(
        "Instance updated: {} files written, {} removed",
        pushed.written, pushed.removed
    );
    if pushed.waiting > 0 {
        println!("{} files wait for the game to close", pushed.waiting);
    }
    for path in &pushed.conflicts {
        println!("changed on both sides, left alone: {path}");
    }
    Ok((instance, pushed))
}

fn follow(project: &Project, store: &Store, mut follower: Follower, level: Level) {
    let start = Instant::now();
    while !follower.has_ended() {
        for event in follower.poll() {
            match event {
                Event::Stage(stage) => {
                    println!("[{:6.1} s] == {stage}", start.elapsed().as_secs_f32());
                }
                Event::Record(record) if record.level >= level => {
                    println!("  {:?} {}: {}", record.level, record.logger, record.message);
                    for line in record.details.iter().take(6) {
                        println!("      {line}");
                    }
                }
                Event::Record(_) => {}
                Event::Error(line) => println!("  stderr {line}"),
                Event::Ended(outcome) => {
                    println!(
                        "[{:6.1} s] == {}",
                        start.elapsed().as_secs_f32(),
                        outcome.summary
                    );
                    if let Some(report) = outcome.crash {
                        explain(project, store, &report);
                    }
                }
            }
        }
        sleep(Duration::from_millis(100));
    }
}

fn explain(project: &Project, store: &Store, report: &crash::Report) {
    println!("{}", report.description);
    for cause in &report.causes {
        println!("  {cause}");
    }
    let jars = mods::inspect(project, store, &Inspector::default());
    for (_, name, clues) in run::suspects(project, &jars, report) {
        println!("Suspect: {name}");
        for clue in clues {
            println!("  {clue}");
        }
    }
    if let Some(file) = &report.file {
        println!("Report: {}", Path::display(file));
    }
}
