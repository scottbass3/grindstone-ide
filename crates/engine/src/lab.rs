//! A throwaway instance, to try things without touching the project's own instance or
//! its worlds.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};

use crate::{
    Progress,
    launcher::Launcher,
    log::Level,
    pack::Manifest,
    paths,
    prism::OWN_FOLDER,
    project::{Project, files},
    run::{self, Event, Follower, Instance, Outcome},
    store::Store,
    world,
};

const PURPOSE: &str = "Grindstone test";
const MARKER: &str = "throwaway";
pub const WORLD: &str = "grindstone-test";

/// Avoids the first questions of the game, and its sound.
const OPTIONS: &str = "onboardAccessibility:false\nskipMultiplayerWarning:true\n\
                       pauseOnLostFocus:false\nsoundCategory_master:0.0\n";

/// How far the game has to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    Menu,
    World,
    /// Until the user closes it.
    Closed,
}

#[derive(Clone, Debug)]
pub enum End {
    /// The goal was reached. The game was then stopped.
    Reached,
    Crashed(Outcome),
    /// NeoForge only shows an error screen, with these messages.
    Broken(Vec<String>),
    Closed(Outcome),
    TimedOut,
}

pub struct Lab {
    launcher: Launcher,
    instance: Instance,
    manifest: Manifest,
}

pub struct Options<'a> {
    pub goal: Goal,
    /// Passed to the launcher, for example to play offline.
    pub extra: &'a [String],
    /// Longest time without reaching the goal.
    pub limit: Duration,
    /// Time left to the game once the goal is reached.
    pub settle: Duration,
}

fn is_lab(folder: &Path, project: &Path) -> bool {
    fs::read_to_string(folder.join(OWN_FOLDER).join(MARKER))
        .is_ok_and(|owner| Path::new(owner.trim_end()) == project)
}

/// Deletes what an interrupted trial of this project left.
pub fn clean(project: &Project, launcher: &Launcher) -> Result<()> {
    let folder = launcher.instances_folder();
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let folder = entry.path();
        if !is_lab(&folder, &project.root) {
            continue;
        }
        if run::running(&folder).is_some() {
            bail!("A trial of this pack is still running: close its game first");
        }
        fs::remove_dir_all(folder)?;
    }
    Ok(())
}

impl Lab {
    /// Each application only has one trial of a project at a time.
    pub fn create(project: &Project, launcher: Launcher) -> Result<Self> {
        clean(project, &launcher)?;
        if let Some(own) = Instance::find(project, &launcher)
            && run::running(&own.folder).is_some()
        {
            bail!("Close the game first: a trial needs as much memory as the game itself");
        }
        let id = launcher.create(&project.manifest, &project.root, PURPOSE)?;
        let folder = launcher.instance(&id)?;
        let own = folder.join(OWN_FOLDER);
        fs::write(own.join(MARKER), project.root.to_string_lossy().as_bytes())?;
        // Never to be taken for the instance of the project.
        fs::remove_file(own.join("project"))?;
        Ok(Self {
            launcher,
            instance: Instance { id, folder },
            manifest: project.manifest.clone(),
        })
    }

    pub fn game(&self) -> PathBuf {
        self.instance.game()
    }

    pub fn folder(&self) -> &Path {
        &self.instance.folder
    }

    /// Starts again from an empty game folder, with only these mods of the project.
    pub fn fill(
        &self,
        project: &Project,
        store: &Store,
        mods: &BTreeSet<String>,
        content: bool,
        progress: Progress,
    ) -> Result<()> {
        let game = self.game();
        if game.exists() {
            fs::remove_dir_all(&game)?;
        }
        fs::create_dir_all(&game)?;
        paths::write(&game.join("options.txt"), OPTIONS)?;
        if content {
            for path in files(&project.content()) {
                let target = game.join(&path);
                fs::create_dir_all(target.parent().context("no parent folder")?)?;
                fs::copy(project.content().join(&path), target)?;
            }
        }
        let placed: Vec<_> = project
            .enabled()
            .filter(|(key, file)| {
                if file.is_mod() {
                    mods.contains(*key)
                } else {
                    content
                }
            })
            .collect();
        for (at, (_, file)) in placed.iter().enumerate() {
            progress(at, placed.len(), file.file_name());
            store.place(file, &game.join(paths::safe(&file.path)?))?;
        }
        Ok(())
    }

    /// NeoForge's loading window stops the game with a question when it is hidden,
    /// as when the user works on something else meanwhile.
    pub fn disable_early_window(&self) -> Result<()> {
        let path = self.game().join("config/fml.toml");
        let mut document: toml_edit::DocumentMut = fs::read_to_string(&path)
            .unwrap_or_default()
            .parse()
            .unwrap_or_default();
        document["earlyWindowControl"] = toml_edit::value(false);
        paths::write(&path, document.to_string().as_bytes())
    }

    /// Runs the game until the goal, its end, the limit or `cancel`.
    pub fn run(&self, options: &Options, cancel: &AtomicBool, progress: Progress) -> Result<End> {
        self.launcher.install(&self.manifest, progress)?;
        let mut extra = options.extra.to_vec();
        if options.goal == Goal::World {
            world::create(
                &self.game().join("saves").join(WORLD),
                self.launcher.root(),
                &self.manifest.minecraft,
            )?;
            extra.extend(["--world".to_owned(), WORLD.to_owned()]);
        }
        let mut follower = Follower::launch(&self.launcher, &self.instance, &extra)?;
        let end = self.follow(&mut follower, options, cancel, progress);
        if !matches!(end, Ok(End::Crashed(_) | End::Closed(_))) {
            self.stop();
        }
        follower.wait_for_launcher(Duration::from_secs(20));
        end
    }

    fn follow(
        &self,
        follower: &mut Follower,
        options: &Options,
        cancel: &AtomicBool,
        progress: Progress,
    ) -> Result<End> {
        let start = Instant::now();
        let mut reached: Option<Instant> = None;
        let mut errors = Vec::new();
        let mut is_broken = false;
        let mut stage = format!("Starting {}", self.launcher.name());
        let mut stage_since = Instant::now();
        loop {
            for event in follower.poll() {
                match event {
                    Event::Stage(name) => {
                        is_broken |= name.starts_with("Some mods could not load");
                        let wanted = match options.goal {
                            Goal::Menu => "Main menu",
                            Goal::World => "In a world",
                            Goal::Closed => "",
                        };
                        if name == wanted {
                            reached.get_or_insert_with(Instant::now);
                        }
                        stage = name;
                        stage_since = Instant::now();
                    }
                    Event::Record(record) => {
                        if record.level >= Level::Error && errors.len() < 50 {
                            errors.push(record.message);
                        }
                    }
                    Event::Error(_) => {}
                    Event::Ended(outcome) => {
                        return Ok(match outcome.crash {
                            Some(_) => End::Crashed(outcome),
                            None if follower.has_started() => End::Closed(outcome),
                            None => bail!("{}", outcome.summary),
                        });
                    }
                }
            }
            let seconds = start.elapsed().as_secs();
            let waits = options.goal == Goal::World
                && stage == "Main menu"
                && stage_since.elapsed() > Duration::from_secs(20);
            let hint = if waits {
                ". If the game asks a question, answer it"
            } else {
                ""
            };
            progress(0, 0, &format!("{stage}, {seconds} s{hint}"));
            if cancel.load(Ordering::Relaxed) {
                bail!("Cancelled");
            }
            if is_broken && options.goal != Goal::Closed {
                return Ok(End::Broken(errors));
            }
            if reached.is_some_and(|since| since.elapsed() > options.settle) {
                return Ok(End::Reached);
            }
            if options.goal != Goal::Closed && start.elapsed() > options.limit {
                return Ok(End::TimedOut);
            }
            sleep(Duration::from_millis(200));
        }
    }

    /// Nothing in there is worth waiting for.
    fn stop(&self) {
        if run::stop(&self.instance.folder).is_err() {
            run::kill(&self.instance.folder);
        }
    }

    pub fn remove(self) -> Result<()> {
        self.stop();
        fs::remove_dir_all(&self.instance.folder)?;
        Ok(())
    }
}
