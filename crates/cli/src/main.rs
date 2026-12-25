use std::{
    ffi::OsString,
    io::{IsTerminal as _, Write as _},
    path::{Path, PathBuf},
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand};
use grindstone_engine::{
    crash, curseforge,
    git::{self, Repository, Status, Update},
    import,
    jar::Inspector,
    log::Level,
    mods,
    pack::Loader,
    paths::{self, Settings},
    prism::Prism,
    problems::{self, Severity},
    project::Project,
    run::{self, Event, Follower, Instance},
    scripts,
    store::Store,
    sync::{Kind, Side, Sync},
    wrapper,
};

/// Development of Minecraft modpacks, from the command line
#[derive(Parser)]
#[command(name = "grindstone", version)]
struct Cli {
    /// Folder of the project
    #[arg(short = 'C', long, default_value = ".", global = true)]
    project: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the instances of the launchers on this computer
    Instances,
    /// Create a project from an instance, which is only read
    Import(Import),
    /// Copy a shared project and get its files
    Clone {
        address: String,
        folder: PathBuf,
    },
    /// Show what changed in the project and in the instance
    Status,
    /// List the problems of the pack
    Problems,
    /// Download the files that are missing on this computer
    Fetch,
    /// Take missing files from a file or a folder
    Provide {
        path: PathBuf,
    },
    /// Search for mods
    Search {
        query: String,
    },
    /// Add a mod from Modrinth, with those it requires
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
    /// Save a version of the project
    Save {
        message: String,
    },
    /// Get the versions shared by the team
    Get,
    /// Share the saved versions
    Share {
        /// Address of the shared repository, the first time
        #[arg(long)]
        address: Option<String>,
    },
    /// Settle a conflict by keeping one side
    Resolve {
        path: String,
        #[arg(long, conflicts_with = "theirs", required_unless_present = "theirs")]
        mine: bool,
        #[arg(long)]
        theirs: bool,
    },
    /// List the saved versions
    History,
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
    Discard {
        paths: Vec<String>,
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
    /// Generate the types of KubeJS scripts
    Types,
    /// Save the CurseForge key read from the standard input in the system keychain
    CurseforgeKey,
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

fn prism() -> Result<Prism> {
    Prism::open(&Settings::load().prism()?)
}

fn instance(project: &Project) -> Result<(Prism, Instance)> {
    let prism = prism()?;
    let instance = Instance::find(project, &prism)
        .context("This project has no instance on this computer yet: use \"push\" or \"launch\"")?;
    Ok((prism, instance))
}

fn main() -> Result<()> {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if arguments.first().is_some_and(|command| command == "wrap") {
        std::process::exit(wrapper::run(&arguments[1..])?);
    }
    let cli = Cli::parse();
    let store = Store::open();
    let open = || Project::open(&cli.project);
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
            fetch(&Project::open(&folder)?, &store)?;
        }
        Command::Status => status(&open()?)?,
        Command::Problems => {
            let project = open()?;
            let jars = mods::inspect(&project, &store, &Inspector::default());
            let found = problems::find(&project, &store, &jars);
            for problem in &found {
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
            println!("{} problems", found.len());
        }
        Command::Fetch => fetch(&open()?, &store)?,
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
                };
                println!("{id:20} {} - {}", found.name, found.description);
            }
        }
        Command::Add { id } => {
            let source = match id.strip_prefix("curseforge:") {
                Some(id) => mods::Source::CurseForge(id.parse()?),
                None => mods::Source::Modrinth(id),
            };
            let mut project = open()?;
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
        Command::Save { message } => Repository::new(&open()?.root).save(&message)?,
        Command::Get => {
            let project = open()?;
            report(&Repository::new(&project.root).get()?);
            fetch(&open()?, &store)?;
        }
        Command::Share { address } => {
            let repository = Repository::new(&open()?.root);
            if let Some(address) = address {
                repository.set_remote(&address)?;
            }
            let update = repository.share()?;
            report(&update);
            if !matches!(update, Update::Conflicts(_)) {
                println!("Shared");
            }
        }
        Command::Resolve { path, mine, .. } => {
            let repository = Repository::new(&open()?.root);
            repository.choose(&path, mine)?;
            if repository.conflicts()?.is_empty() {
                repository.finish_merge()?;
                println!("Every conflict is settled");
            }
        }
        Command::History => {
            for version in Repository::new(&open()?.root).history(20)? {
                println!("{} {} {}", version.date, version.author, version.message);
            }
        }
        Command::Push => {
            let (instance, _) = push(&mut open()?, &store)?;
            println!("{}", instance.folder.display());
        }
        Command::Pull { mut paths, all } => {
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
        Command::Discard { paths } => {
            let project = open()?;
            let (_, instance) = instance(&project)?;
            Sync::new(&project, &instance.game()).discard(&paths)?;
        }
        Command::Launch(options) => {
            let mut project = open()?;
            let level = Level::parse(&options.level).context("unknown level")?;
            let (instance, _) = push(&mut project, &store)?;
            let mut extra = Vec::new();
            for (option, value) in [("--offline", options.offline), ("--world", options.world)] {
                extra.extend(
                    value
                        .into_iter()
                        .flat_map(|value| [option.to_owned(), value]),
                );
            }
            follow(
                &project,
                &store,
                Follower::launch(&prism()?, &instance, &extra)?,
                level,
            );
        }
        Command::Follow { level } => {
            let project = open()?;
            let level = Level::parse(&level).context("unknown level")?;
            let (prism, instance) = instance(&project)?;
            follow(&project, &store, Follower::attach(&prism, &instance), level);
        }
        Command::Stop => run::stop(&instance(&open()?)?.1.folder)?,
        Command::Types => {
            let project = open()?;
            let (prism, instance) = instance(&project)?;
            let report = scripts::generate_types(&project, &prism.root, &instance.game())?;
            println!("{} classes, {} events", report.classes, report.events);
        }
        Command::CurseforgeKey => {
            let mut key = String::new();
            std::io::stdin().read_line(&mut key)?;
            curseforge::set_key(&key)?;
        }
    }
    Ok(())
}

fn import_instance(options: Import, store: &Store) -> Result<()> {
    let mut source = import::detect(&options.instance)?;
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

fn fetch(project: &Project, store: &Store) -> Result<()> {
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

fn report(update: &Update) {
    match update {
        Update::Nothing => println!("Nothing new from the team"),
        Update::Received(count) => println!("{count} versions received"),
        Update::Conflicts(paths) => {
            println!("Changed on both sides, choose with \"resolve\":");
            for path in paths {
                println!("  {path}");
            }
        }
    }
}

fn status(project: &Project) -> Result<()> {
    let repository = Repository::new(&project.root);
    let (to_share, to_get) = repository.distance()?;
    println!("{to_share} versions to share, {to_get} to get");
    println!("Not saved yet:");
    for change in repository.changes()? {
        let status = match change.status {
            Status::Added => "added",
            Status::Modified => "modified",
            Status::Deleted => "deleted",
            Status::Conflict => "conflict",
        };
        println!("  {status:8} {}", change.path);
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
            "{} files are missing: use \"fetch\" for details",
            missing.len()
        );
    }
    let (instance, pushed) = Instance::prepare(project, &prism()?, store, &progress)?;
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
