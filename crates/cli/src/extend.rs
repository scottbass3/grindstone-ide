//! Commands for other versions of the game, the launcher, plugins and servers.

use std::{path::PathBuf, sync::atomic::AtomicBool};

use anyhow::{Context as _, Result, bail};
use clap::Subcommand;
use grindstone_engine::{
    account, compat,
    deploy::{self, Destination},
    jar::Inspector,
    mods,
    pack::Loader,
    paths::Settings,
    plugin::{self, Kind},
    project::Project,
    side,
    store::Store,
};

use crate::{confirm, progress, show_problem};

#[derive(Subcommand)]
pub enum Command {
    /// Tell which mods exist for other versions of the game and other loaders
    Versions {
        /// Versions of Minecraft, or the most recent ones
        games: Vec<String>,
    },
    /// Move the pack to another version of Minecraft or another loader
    ChangeVersion {
        minecraft: String,
        #[arg(value_parser = ["neoforge", "fabric", "forge", "quilt"])]
        loader: String,
        /// Version of the loader, or the most recent one
        #[arg(long)]
        loader_version: Option<String>,
        /// Disable the mods that do not exist there
        #[arg(long)]
        disable_absent: bool,
    },
    /// Choose what starts the game: Prism Launcher, or the IDE itself
    Launcher {
        #[arg(value_parser = ["prism", "own", "auto"])]
        choice: Option<String>,
    },
    /// Sign in with the Microsoft account that owns Minecraft
    SignIn,
    /// Forget this account
    SignOut,
    /// Send the pack to a server: a folder, or "user@host:folder"
    Deploy {
        /// Remembered for the next time
        destination: Option<String>,
        /// Only tell what would change
        #[arg(long)]
        dry_run: bool,
        /// Do not ask before sending
        #[arg(long)]
        yes: bool,
    },
    /// Manage plugins
    Plugin {
        #[command(subcommand)]
        action: Plugin,
    },
}

#[derive(Subcommand)]
pub enum Plugin {
    /// List the installed plugins and what they add
    List,
    /// Install or update a plugin from its folder
    Install { folder: PathBuf },
    /// Allow a plugin to run, with the permissions that it asks for
    Accept {
        id: String,
        /// Do not ask before
        #[arg(long)]
        yes: bool,
    },
    /// Stop allowing it
    Refuse { id: String },
    /// Delete a plugin and its secrets
    Uninstall { id: String },
    /// Save a secret of a plugin read from the standard input in the system keychain
    Secret { id: String, name: String },
    /// Run a command or a deployment of a plugin
    Run {
        id: String,
        name: String,
        /// Do not ask before a deployment
        #[arg(long)]
        yes: bool,
    },
}

/// `project` is only opened by the commands that need one.
pub fn run(command: Command, open: &dyn Fn() -> Result<Project>, store: &Store) -> Result<()> {
    match command {
        Command::Versions { games } => versions(&open()?, games),
        Command::ChangeVersion {
            minecraft,
            loader,
            loader_version,
            disable_absent,
        } => {
            let loader = Loader::parse(&loader).context("unknown loader")?;
            change_version(
                &mut open()?,
                store,
                (loader, &minecraft, loader_version),
                disable_absent,
            )
        }
        Command::Launcher { choice } => launcher(choice),
        Command::SignIn => sign_in(),
        Command::SignOut => account::sign_out(),
        Command::Deploy {
            destination,
            dry_run,
            yes,
        } => deploy(&mut open()?, store, destination, dry_run, yes),
        Command::Plugin { action } => plugins(action, open),
    }
}

fn versions(project: &Project, mut games: Vec<String>) -> Result<()> {
    if games.is_empty() {
        games = compat::games()?;
        games.truncate(6);
    }
    let mut cells = compat::matrix(project, &games, &progress)?;
    eprint!("\r\x1b[K");
    cells.sort_by_key(|cell| std::cmp::Reverse(cell.available()));
    for cell in &cells {
        let support = match compat::support(cell.loader, &cell.minecraft) {
            compat::Support::Tried => "",
            _ => "  (not tried with Grindstone IDE)",
        };
        println!(
            "{:10} {:9} {:4} of {} mods, {} absent, {} not known{support}",
            cell.minecraft,
            cell.loader.to_string(),
            cell.available(),
            cell.total(),
            cell.absent.len(),
            cell.unknown.len(),
        );
    }
    Ok(())
}

fn change_version(
    project: &mut Project,
    store: &Store,
    (loader, minecraft, version): (Loader, &str, Option<String>),
    disable_absent: bool,
) -> Result<()> {
    let version = match version {
        Some(version) => version,
        None => compat::loaders(loader, minecraft)?
            .into_iter()
            .next()
            .with_context(|| format!("{loader} does not exist for Minecraft {minecraft}"))?,
    };
    let cell = compat::check(project, loader, minecraft, true)?;
    compat::change(project, store, &cell, &version, disable_absent, &progress)?;
    eprint!("\r\x1b[K");
    println!("The pack is now for Minecraft {minecraft} with {loader} {version}");
    println!("{} mods were replaced", cell.found.len());
    let names = |keys: &[String]| -> String {
        let names = keys.iter().filter_map(|key| project.manifest.mods.get(key));
        names
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !cell.absent.is_empty() {
        let what = if disable_absent { "Disabled" } else { "Absent" };
        println!("{what}: {}", names(&cell.absent));
    }
    if !cell.unknown.is_empty() {
        println!("To check yourself: {}", names(&cell.unknown));
    }
    for limit in compat::limits(loader, minecraft) {
        println!("{limit}");
    }
    Ok(())
}

fn launcher(choice: Option<String>) -> Result<()> {
    let mut settings = Settings::load();
    if let Some(choice) = choice {
        settings.launcher = (choice != "auto").then_some(choice);
        settings.save()?;
    }
    if settings.uses_own_launcher() {
        println!("The IDE starts the game itself");
    } else {
        println!("Prism Launcher starts the game");
    }
    match account::current() {
        Some(profile) => println!("Signed in as {}", profile.name),
        None => println!("Not signed in"),
    }
    Ok(())
}

fn sign_in() -> Result<()> {
    let invitation = account::invite()?;
    println!(
        "Open {} and type this code: {}",
        invitation.verification_uri, invitation.user_code
    );
    let profile = account::wait(&invitation, &AtomicBool::new(false))?;
    println!("Signed in as {}", profile.name);
    Ok(())
}

fn deploy(
    project: &mut Project,
    store: &Store,
    destination: Option<String>,
    dry_run: bool,
    yes: bool,
) -> Result<()> {
    let text = destination
        .or_else(|| project.local.deploy.clone())
        .context("Tell where the server is: a folder, or \"user@host:folder\"")?;
    let destination = Destination::parse(&text)?;
    let inspector = Inspector::default();
    let jars = mods::inspect(project, store, &inspector);
    let sides = side::detect(project, store, &inspector, &jars);
    let plan = deploy::plan(project, store, &sides, destination)?;
    for path in &plan.sent {
        println!("send    {path}");
    }
    for path in &plan.removed {
        println!("remove  {path}");
    }
    for path in &plan.foreign {
        println!("left    {path}: not from this pack");
    }
    println!(
        "{} files to send, {} to remove, {} already there",
        plan.sent.len(),
        plan.removed.len(),
        plan.unchanged
    );
    if dry_run || plan.sent.is_empty() && plan.removed.is_empty() {
        return Ok(());
    }
    confirm(&format!("Change the server in {text}?"), yes)?;
    deploy::run(&plan, &progress)?;
    if project.local.deploy.as_ref() != Some(&text) {
        project.local.deploy = Some(text);
        project.save_local()?;
    }
    println!("\r\x1b[KDone. Restart the server for it to use the new files");
    Ok(())
}

fn plugins(action: Plugin, open: &dyn Fn() -> Result<Project>) -> Result<()> {
    match action {
        Plugin::List => {
            for (id, plugin) in plugin::installed() {
                match plugin {
                    Ok(plugin) => describe(&plugin, open().ok().as_ref()),
                    Err(error) => println!("{id}: {error:#}"),
                }
            }
        }
        Plugin::Install { folder } => {
            let plugin = plugin::install(&folder)?;
            describe(&plugin, None);
            if !plugin.is_accepted() {
                println!("It does nothing until you allow it with \"plugin accept\"");
            }
        }
        Plugin::Accept { id, yes } => {
            let plugin = plugin::find(&id)?;
            describe(&plugin, None);
            confirm("Allow this plugin?", yes)?;
            plugin.accept()?;
        }
        Plugin::Refuse { id } => plugin::find(&id)?.refuse()?,
        Plugin::Uninstall { id } => plugin::find(&id)?.uninstall()?,
        Plugin::Secret { id, name } => {
            let mut text = String::new();
            std::io::stdin().read_line(&mut text)?;
            plugin::find(&id)?.set_secret(&name, &text)?;
        }
        Plugin::Run { id, name, yes } => {
            let (plugin, project) = (plugin::find(&id)?, open()?);
            if !plugin.is_accepted() {
                bail!("Allow this plugin first, with \"plugin accept\"");
            }
            let extension = plugin
                .extensions(&project)?
                .into_iter()
                .find(|known| {
                    known.id == name && matches!(known.kind, Kind::Command | Kind::Deployment)
                })
                .with_context(|| format!("{} has no command {name}", plugin.name))?;
            if extension.kind == Kind::Deployment {
                confirm(&format!("{} ({})?", extension.title, plugin.name), yes)?;
            }
            let outcome = plugin.run(&project, extension.kind, &extension.id)?;
            for line in &outcome.log {
                println!("{line}");
            }
            for path in &outcome.changed {
                println!("changed  {path}");
            }
        }
    }
    Ok(())
}

fn describe(plugin: &plugin::Plugin, project: Option<&Project>) {
    let state = match (plugin.is_accepted(), plugin.has_changed()) {
        (true, _) => "allowed",
        (false, true) => "changed since it was allowed",
        _ => "not allowed",
    };
    println!(
        "{} {} ({}), {}: {state}",
        plugin.name, plugin.version, plugin.id, plugin.license
    );
    println!("  {}", plugin.description);
    for permission in &plugin.permissions {
        println!("  asks for: {}", permission.describe());
    }
    for (name, label) in &plugin.secrets {
        let state = if plugin.secret(name).is_some() {
            "known"
        } else {
            "missing"
        };
        println!("  secret {name} ({label}): {state}");
    }
    let Some(project) = project else { return };
    match plugin.extensions(project) {
        Ok(list) => {
            for extension in list {
                println!(
                    "  {:?} {}: {}",
                    extension.kind, extension.id, extension.title
                );
            }
        }
        Err(error) => show_problem(&plugin::failure(&error)),
    }
}
