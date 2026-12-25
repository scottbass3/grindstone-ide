//! Commands to prepare a version of the pack and to publish it.

use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use clap::Subcommand;
use grindstone_engine::{
    changelog, ci,
    export::{self, Review},
    git::Repository,
    github,
    jar::Inspector,
    launcher::Launcher,
    mods,
    pack::{Permission, Side},
    paths::Settings,
    project::Project,
    publish::{self, Channel, Release},
    rights::{self, Target, Verdict},
    secrets::Secret,
    server, side,
    store::Store,
    summary, variant,
};

use crate::{confirm, explain, progress, show_problem, stages};

const TARGETS: [&str; 3] = ["modrinth", "curseforge", "server"];

#[derive(Subcommand)]
pub enum Command {
    /// Tell on which side each mod is needed, or decide it
    Sides {
        key: Option<String>,
        #[arg(value_parser = ["both", "client", "server", "detect"])]
        side: Option<String>,
        /// Only those whose detection is not certain
        #[arg(long)]
        unsure: bool,
    },
    /// Look for the files of the pack on Modrinth, by their hash
    Locate,
    /// Tell which files can be distributed with the pack
    Rights {
        #[arg(value_parser = TARGETS)]
        target: String,
        /// Every file, not only those that need attention
        #[arg(long)]
        all: bool,
    },
    /// Record what you checked about the right to distribute a file
    Permit {
        key: String,
        /// Its real license, when the file does not tell it
        #[arg(long)]
        license: Option<String>,
        /// Where its author agreed
        #[arg(long)]
        proof: Option<String>,
        /// It is on CurseForge's list of approved mods
        #[arg(long)]
        approved: bool,
        /// Forget what was recorded
        #[arg(long)]
        forget: bool,
    },
    /// Versions of the pack that only keep their differences with it
    Variant {
        #[command(subcommand)]
        action: Variant,
    },
    /// Check everything that a version to publish needs
    Check {
        /// Accept files that this computer cannot get, as on a build server
        #[arg(long)]
        ci: bool,
    },
    /// Build archives: modrinth, curseforge, server, or all of them
    Build {
        #[arg(value_parser = TARGETS)]
        targets: Vec<String>,
        #[arg(long)]
        to: Option<PathBuf>,
        /// Leave out the archives that this computer cannot build
        #[arg(long)]
        ci: bool,
        /// Build for yourself even if some files cannot be distributed
        #[arg(long)]
        anyway: bool,
    },
    /// Write what changed since the previous version, for you to review
    Changelog {
        /// Version to compare with
        #[arg(long)]
        since: Option<String>,
        /// Replace the text already written
        #[arg(long)]
        renew: bool,
    },
    /// Start a server made from the pack on this computer, then stop it
    TestServer {
        /// You read and accept https://aka.ms/MinecraftEULA
        #[arg(long)]
        accept_eula: bool,
        /// Do nothing when files are missing, as on a build server
        #[arg(long)]
        ci: bool,
    },
    /// Tell which project of a platform the pack is published to
    PublishTo {
        #[arg(value_parser = ["modrinth", "curseforge", "github"])]
        platform: String,
        id: String,
    },
    /// Send a version to a platform
    Publish {
        #[arg(value_parser = ["modrinth", "curseforge", "github"])]
        platform: String,
        #[arg(long, default_value = "release", value_parser = ["release", "beta", "alpha"])]
        channel: String,
        /// Make it visible at once, instead of leaving this to you on the platform
        #[arg(long)]
        visible: bool,
        /// Send the server pack too, on CurseForge and GitHub
        #[arg(long)]
        server: bool,
        /// Do not ask before sending
        #[arg(long)]
        yes: bool,
    },
    /// Save the token of a platform read from the standard input in the system keychain
    PublishToken {
        #[arg(value_parser = ["modrinth", "curseforge", "github"])]
        platform: String,
    },
    /// Add a workflow that checks and builds the pack on GitHub
    CiTemplate,
}

#[derive(Subcommand)]
pub enum Variant {
    List,
    Create {
        name: String,
    },
    /// Tell what a variant changes
    Show {
        name: String,
    },
    /// Update the folder that shows the result, where changes become differences
    Open {
        name: String,
    },
    /// Bring back what was changed in this folder
    Capture {
        name: String,
    },
    /// Leave mods of the pack out of the variant
    LeaveOut {
        name: String,
        #[arg(required = true)]
        mods: Vec<String>,
    },
    /// Take back mods that were left out
    TakeBack {
        name: String,
        #[arg(required = true)]
        mods: Vec<String>,
    },
    /// Delete a variant and its differences
    Delete {
        name: String,
    },
}

fn target(text: &str) -> Target {
    Target::parse(text).expect("checked by the parser")
}

/// `project` is the result of the variant when there is one, `folder` the pack itself.
pub fn run(command: Command, folder: &Path, mut project: Project, store: &Store) -> Result<()> {
    let inspector = Inspector::default();
    match command {
        Command::Sides {
            key: Some(key),
            side: Some(wanted),
            ..
        } => mods::decide(&mut project, &key, |entry| {
            entry.side = Side::parse(&wanted)
        })?,
        Command::Sides { key, unsure, .. } => {
            let sides = sides(&project, store, &inspector);
            for (name, found) in &sides {
                let is_hidden = unsure && found.confidence != side::Confidence::Unsure;
                if is_hidden || key.as_ref().is_some_and(|key| key != name) {
                    continue;
                }
                println!(
                    "{:18} {:8} {name}: {}",
                    found.side.label(),
                    found.confidence.label(),
                    found.clues.join(". ")
                );
            }
            for side in Side::ALL {
                let count = sides.values().filter(|found| found.side == side).count();
                println!("{}: {count}", side.label());
            }
        }
        Command::Locate => {
            let found = mods::find_on_modrinth(&mut project)?;
            println!("{found} more files found on Modrinth");
        }
        Command::Rights { target: name, all } => {
            let review = review(&project, store, &inspector, target(&name));
            show_rights(&review, all);
        }
        Command::Permit {
            key,
            license,
            proof,
            approved,
            forget,
        } => mods::decide(&mut project, &key, |entry| {
            let known = &mut entry.permission;
            if forget {
                *known = Permission::default();
            }
            known.license = license.or(known.license.take());
            known.proof = proof.or(known.proof.take());
            known.approved |= approved;
        })?,
        Command::Variant { action } => variants(&Project::open(folder)?, action)?,
        Command::Check { ci } => check(&project, store, &inspector, ci)?,
        Command::Build {
            targets,
            to,
            ci,
            anyway,
        } => {
            let targets: Vec<Target> = match targets.as_slice() {
                [] => Target::ALL.into(),
                names => names.iter().map(|name| target(name)).collect(),
            };
            let to = to.unwrap_or_else(|| export::folder(&project));
            for target in targets {
                if ci && !export::missing(&project, store, target).is_empty() {
                    println!("{target}: left out, some of its files cannot be downloaded here");
                    continue;
                }
                build(&project, store, &inspector, target, &to, anyway)?;
            }
        }
        Command::Changelog { since, renew } => {
            // Its versions are those of the pack, even for a variant.
            let pack = Project::open(folder)?;
            write_changelog(&pack, store, &inspector, since, renew)?;
        }
        Command::TestServer { accept_eula, ci } => {
            if ci && !export::missing(&project, store, Target::Server).is_empty() {
                println!("Some files cannot be downloaded here: the server was not started");
                return Ok(());
            }
            test_server(&project, store, &inspector, accept_eula)?;
        }
        Command::PublishTo { platform, id } => {
            let publish = &mut project.manifest.publish;
            match Target::parse(&platform) {
                _ if platform == "github" => {
                    let known = github::repository(&id);
                    publish.github =
                        Some(known.context("Give the address of a repository on GitHub")?);
                }
                Some(Target::Modrinth) => publish.modrinth = Some(id),
                _ => {
                    let id = id.parse().context("CurseForge projects have a number")?;
                    publish.curseforge = Some(id);
                }
            }
            project.save()?;
        }
        Command::Publish {
            platform,
            channel,
            visible,
            server,
            yes,
        } => {
            let options = Options {
                target: Target::parse(&platform),
                channel: Channel::parse(&channel).unwrap_or_default(),
                visible,
                server,
                yes,
            };
            publish_version(
                &project,
                &Project::open(folder)?,
                store,
                &inspector,
                &options,
            )?;
        }
        Command::PublishToken { platform } => {
            let secret = match platform.as_str() {
                "modrinth" => Secret::ModrinthToken,
                "github" => Secret::GitHubToken,
                _ => Secret::CurseForgeToken,
            };
            let mut token = String::new();
            std::io::stdin().read_line(&mut token)?;
            secret.save(&token)?;
        }
        Command::CiTemplate => println!("{}", ci::create(&project)?.display()),
    }
    Ok(())
}

fn sides(
    project: &Project,
    store: &Store,
    inspector: &Inspector,
) -> std::collections::BTreeMap<String, side::Found> {
    let jars = mods::inspect(project, store, inspector);
    side::detect(project, store, inspector, &jars)
}

fn review(project: &Project, store: &Store, inspector: &Inspector, target: Target) -> Review {
    let jars = mods::inspect(project, store, inspector);
    let sides = side::detect(project, store, inspector, &jars);
    Review::new(project, store, &jars, &sides, target)
}

fn show_rights(review: &Review, all: bool) {
    for right in &review.rights {
        if all || right.verdict != Verdict::Compliant {
            println!(
                "{:13} {}: {}",
                right.verdict.label(),
                right.key,
                right.reason
            );
        }
    }
    for (verdict, count) in rights::count(&review.rights) {
        println!("{count} {}", verdict.label());
    }
    println!("This helps to prepare a publication, it is not legal advice.");
    println!("CurseForge's list of approved mods: {}", rights::APPROVED);
}

fn check(project: &Project, store: &Store, inspector: &Inspector, ci: bool) -> Result<()> {
    let mut errors = 0;
    let missing = project.missing(store).len();
    if missing > 0 {
        println!("{missing} files are not on this computer");
        errors += usize::from(!ci);
    }
    let mut seen = std::collections::HashSet::new();
    for target in Target::ALL {
        let review = review(project, store, inspector, target);
        for problem in &review.problems {
            if seen.insert((problem.path.clone(), problem.line, problem.message.clone())) {
                show_problem(problem);
            }
        }
        errors += review.errors();
        let counts = rights::count(&review.rights);
        let of = |verdict| counts.get(&verdict).copied().unwrap_or(0);
        println!(
            "{target}: {} errors, {} files to check and {} that cannot be distributed",
            review.errors(),
            of(Verdict::Check),
            of(Verdict::Blocking)
        );
    }
    for problem in variant::check(project, store, inspector) {
        errors += usize::from(problem.severity == grindstone_engine::problems::Severity::Error);
        show_problem(&problem);
    }
    if let Some(warning) = publish::origin_warning(project) {
        println!("{warning}");
    }
    if errors > 0 {
        bail!("The pack has errors");
    }
    println!("No error found");
    Ok(())
}

fn build(
    project: &Project,
    store: &Store,
    inspector: &Inspector,
    target: Target,
    to: &Path,
    anyway: bool,
) -> Result<PathBuf> {
    let jars = mods::inspect(project, store, inspector);
    let sides = side::detect(project, store, inspector, &jars);
    let review = Review::new(project, store, &jars, &sides, target);
    if review.blocking() > 0 && !anyway {
        bail!(
            "{target}: {} files cannot be distributed, see \"rights {}\". Use --anyway for an \
             archive that you keep for yourself",
            review.blocking(),
            target.id()
        );
    }
    let built = export::build(project, store, &sides, target, to, &progress)?;
    eprint!("\r\x1b[K");
    println!(
        "{} ({}, {} files from the platform, {} included)",
        built.path.display(),
        crate::megabytes(built.size),
        built.linked,
        built.included
    );
    Ok(built.path)
}

fn write_changelog(
    project: &Project,
    store: &Store,
    inspector: &Inspector,
    since: Option<String>,
    renew: bool,
) -> Result<()> {
    let path = changelog::path(project)?;
    if changelog::read(project).is_some() && !renew {
        bail!("{path} is already written: use --renew to replace it");
    }
    let repository = Repository::new(&project.root);
    let since = since
        .or_else(|| changelog::since(project, &repository))
        .context(
            "No previous version was found: change the version of the pack, or tell which saved \
             version to compare with --since",
        )?;
    let lines = summary::compare(project, &repository, &since, None, store, inspector)?;
    changelog::save(project, &changelog::write(project, &lines))?;
    println!("{path}: compared with {since}. Read it and correct it before publishing");
    Ok(())
}

fn test_server(
    project: &Project,
    store: &Store,
    inspector: &Inspector,
    accepts_eula: bool,
) -> Result<()> {
    let prism = Settings::load().prism().ok();
    let options = server::Trial {
        prism: prism.as_deref(),
        accepts_eula,
        limit: Duration::from_secs(20 * 60),
    };
    let sides = sides(project, store, inspector);
    let cancel = AtomicBool::new(false);
    match server::test(project, store, &sides, &options, &cancel, &stages)? {
        server::Outcome::Started(time) => {
            println!("The server is ready after {:.0} s", time.as_secs_f32());
            Ok(())
        }
        server::Outcome::TimedOut => bail!("The server was not ready after 20 minutes"),
        server::Outcome::Failed(report) => {
            explain(project, store, &report);
            bail!("The server could not start");
        }
    }
}

struct Options {
    /// `None` for GitHub, which gets the Modrinth and server packs.
    target: Option<Target>,
    channel: Channel,
    visible: bool,
    server: bool,
    yes: bool,
}

fn publish_version(
    project: &Project,
    pack: &Project,
    store: &Store,
    inspector: &Inspector,
    options: &Options,
) -> Result<()> {
    let name = match options.target {
        Some(Target::Modrinth) => "Modrinth",
        Some(_) => "CurseForge",
        None => "GitHub",
    };
    let destination = match options.target {
        Some(target) => publish::destination(project, target),
        None => project.manifest.publish.github.clone(),
    };
    let destination =
        destination.with_context(|| format!("Use \"publish-to {}\" first", name.to_lowercase()))?;
    let target = options.target.unwrap_or(Target::Modrinth);
    let changelog = changelog::read(pack).context("Use \"changelog\" first, then review it")?;
    let repository = Repository::new(&pack.root);
    if !repository.changes()?.is_empty() {
        bail!("Save the project first, for this version to be found again later");
    }
    let review = review(project, store, inspector, target);
    if review.errors() > 0 {
        bail!("The pack has errors: see \"check\"");
    }
    let to = export::folder(project);
    let archive = build(project, store, inspector, target, &to, false)?;
    let server = if options.server {
        if options.target == Some(Target::Modrinth) {
            bail!("Modrinth does not take a server pack: its packs already serve both");
        }
        Some(build(
            project,
            store,
            inspector,
            Target::Server,
            &to,
            false,
        )?)
    } else {
        None
    };

    show_rights(&review, false);
    if let Some(warning) = publish::origin_warning(project) {
        println!("{warning}");
    }
    let manifest = &project.manifest;
    println!(
        "{} {} ({}) goes to {destination} on {name}, {}",
        manifest.name,
        manifest.version,
        options.channel.id(),
        if options.visible {
            "visible by everyone"
        } else {
            "hidden until you make it visible there"
        }
    );
    confirm("Send it?", options.yes)?;
    let release = Release {
        archive: &archive,
        server: server.as_deref(),
        changelog: &changelog,
        channel: options.channel,
        visible: options.visible,
    };
    let address = match options.target {
        Some(target) => publish::send(project, target, &release, &progress)?,
        None => {
            let archives: Vec<&Path> = [Some(archive.as_path()), server.as_deref()]
                .into_iter()
                .flatten()
                .collect();
            github::publish(project, &archives, &release, &progress)?
        }
    };
    println!("\r\x1b[KSent: {address}");
    if repository.mark(&format!("v{}", manifest.version))? {
        println!("This state of the project is marked v{}", manifest.version);
    }
    Ok(())
}

fn variants(project: &Project, action: Variant) -> Result<()> {
    match action {
        Variant::List => {
            for name in variant::list(project) {
                let count = variant::describe(project, &name)?.len();
                println!("{name}: {count} differences");
            }
        }
        Variant::Create { name } => println!("{}", variant::create(project, &name)?),
        Variant::Show { name } => {
            for line in variant::describe(project, &name)? {
                println!("{line}");
            }
        }
        Variant::Open { name } => println!("{}", variant::open(project, &name)?.root.display()),
        Variant::Capture { name } => {
            if variant::capture(project, &name)? {
                println!("The changes are now part of the variant");
            } else {
                println!("Nothing changed");
            }
        }
        Variant::LeaveOut { name, mods } => variant::leave_out(project, &name, &mods, true)?,
        Variant::TakeBack { name, mods } => variant::leave_out(project, &name, &mods, false)?,
        Variant::Delete { name } => {
            variant::delete(project, &name, Launcher::open().ok().as_ref())?;
        }
    }
    Ok(())
}
