//! Starts the game and follows it until its end.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Child,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

pub use crate::sync::Pushed;
use crate::{
    Progress, crash,
    jar::Jar,
    launcher::Launcher,
    log::{Parser, Record, Tail},
    project::Project,
    store::Store,
    sync::Sync,
    wrapper::{Run, now},
};

const HANDOVER: Duration = Duration::from_secs(60);

/// Messages of the game that mark a new stage.
const STAGES: &[(&str, &str)] = &[
    ("ModLauncher running", "Loading mods"),
    ("Loading Minecraft ", "Loading mods"),
    ("Sound engine started", "Main menu"),
    ("Starting integrated minecraft server", "Opening the world"),
    ("joined the game", "In a world"),
    ("Stopping server", "Closing the world"),
];

/// NeoForge then shows an error screen instead of closing the game.
const BROKEN_MODS: &str = "Error during pre-loading phase";
/// Repeated for every event once mods are broken.
const NOISE: &str = "Cowardly refusing to send event";

pub fn game_folder(instance: &Path) -> PathBuf {
    instance.join("minecraft")
}

/// The instance of a project, created or brought up to date.
pub struct Instance {
    pub id: String,
    pub folder: PathBuf,
}

impl Instance {
    /// Finds the instance of a project, without changing anything.
    pub fn find(project: &Project, launcher: &Launcher) -> Option<Self> {
        let id = launcher.known(&project.local)?.clone();
        let folder = launcher.owned(&id, &project.root)?;
        Some(Self { id, folder })
    }

    /// Creates the instance if needed, and pushes the project into it.
    pub fn prepare(
        project: &mut Project,
        launcher: &Launcher,
        store: &Store,
        progress: Progress,
    ) -> Result<(Self, Pushed)> {
        let instance = match Self::find(project, launcher) {
            Some(instance) => {
                if running(&instance.folder).is_none() {
                    launcher.update(&instance.id, &project.manifest)?;
                }
                instance
            }
            None => {
                let own = project
                    .local
                    .trial
                    .as_ref()
                    .or(project.local.variant.as_ref());
                let purpose = match own {
                    Some(name) => format!("Grindstone, {name}"),
                    None => "Grindstone".to_owned(),
                };
                let id = launcher.create(&project.manifest, &project.root, &purpose)?;
                launcher.remember(&mut project.local, id.clone());
                project.save_local()?;
                let folder = launcher.instance(&id)?;
                Sync::new(project, &game_folder(&folder)).reset()?;
                Self { id, folder }
            }
        };
        let game = game_folder(&instance.folder);
        let is_running = running(&instance.folder).is_some();
        if !is_running {
            launcher.install(&project.manifest, progress)?;
        }
        let pushed = Sync::new(project, &game).push(store, is_running, progress)?;
        Ok((instance, pushed))
    }

    pub fn game(&self) -> PathBuf {
        game_folder(&self.folder)
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    Stage(String),
    Record(Record),
    /// Text written outside of the game's log.
    Error(String),
    Ended(Outcome),
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub summary: String,
    pub crash: Option<crash::Report>,
}

/// Follows a run. It can start in the middle of one, or after its end.
pub struct Follower {
    instance: PathBuf,
    log: PathBuf,
    /// Name of the launcher.
    name: &'static str,
    /// The launcher, until the game starts.
    launcher: Option<Start>,
    /// The launcher after the game started, when this program started it.
    left: Option<Child>,
    output: Tail,
    errors: Tail,
    parser: Parser,
    started: Option<Value>,
    stage: &'static str,
    broken: bool,
    last_seen: Instant,
    ended: bool,
}

struct Start {
    process: Child,
    before: Option<Value>,
    handover: Option<Instant>,
    /// To ask once more: a Prism that was closing forgets what it is asked.
    again: Option<Box<dyn Fn() -> Result<Child> + Send>>,
}

impl Follower {
    pub fn launch(launcher: &Launcher, instance: &Instance, extra: &[String]) -> Result<Self> {
        if running(&instance.folder).is_some() {
            bail!("The game is already running");
        }
        let before = Run::of(&instance.folder).events().first().cloned();
        let process = launcher.launch(&instance.id, extra)?;
        let (again, id, options) = (launcher.clone(), instance.id.clone(), extra.to_vec());
        let mut follower = Self::attach(launcher, instance);
        follower.launcher = Some(Start {
            process,
            before,
            handover: None,
            again: Some(Box::new(move || again.launch(&id, &options))),
        });
        Ok(follower)
    }

    pub fn attach(launcher: &Launcher, instance: &Instance) -> Self {
        let run = Run::of(&instance.folder);
        Self {
            log: launcher.log(),
            name: launcher.name(),
            launcher: None,
            left: None,
            output: Tail::new(run.folder.join("output.log")),
            errors: Tail::new(run.folder.join("errors.log")),
            parser: Parser::default(),
            started: run.start(),
            stage: "",
            broken: false,
            last_seen: Instant::now(),
            ended: false,
            instance: instance.folder.clone(),
        }
    }

    /// Whether Java was started, and not only the launcher.
    pub fn has_started(&self) -> bool {
        self.started.is_some() && self.launcher.is_none()
    }

    /// Waits for the launcher to close after the game, for it to accept another launch.
    pub fn wait_for_launcher(&mut self, limit: Duration) {
        let start = Instant::now();
        while let Some(left) = &mut self.left
            && matches!(left.try_wait(), Ok(None))
            && start.elapsed() < limit
        {
            sleep(Duration::from_millis(100));
        }
    }

    pub fn has_ended(&self) -> bool {
        self.ended
    }

    fn end(&mut self, summary: String, crash: Option<crash::Report>) -> Event {
        self.ended = true;
        Event::Ended(Outcome { summary, crash })
    }

    /// What happened since the last call.
    pub fn poll(&mut self) -> Vec<Event> {
        if self.ended {
            return Vec::new();
        }
        let mut events = Vec::new();
        if self.launcher.is_some() && !self.wait_for_game(&mut events) {
            return events;
        }
        let Some(started) = self.started.clone() else {
            events.push(self.end("This pack was not launched yet".into(), None));
            return events;
        };
        let run = Run::of(&self.instance);
        // Read before the files, so that nothing written before the end is missed.
        let end = run
            .events()
            .into_iter()
            .find(|event| event["event"] == "exited");
        let lines = self.output.lines();
        let quiet = lines.is_empty();
        let mut records: Vec<Record> = lines
            .iter()
            .filter_map(|line| self.parser.feed(line))
            .collect();
        if quiet || end.is_some() {
            records.extend(self.parser.flush());
        }
        for record in records {
            if record.message.starts_with(NOISE) {
                continue;
            }
            if !self.broken && record.message.starts_with(BROKEN_MODS) {
                self.broken = true;
                events.push(Event::Stage(
                    "Some mods could not load: the game only shows an error screen".into(),
                ));
            }
            if let Some((_, name)) = STAGES
                .iter()
                .find(|(text, _)| record.message.contains(text))
                && *name != self.stage
                && !self.broken
            {
                self.stage = name;
                events.push(Event::Stage((*name).to_owned()));
            }
            events.push(Event::Record(record));
        }
        events.extend(self.errors.lines().into_iter().map(Event::Error));
        if let Some(end) = end {
            let (summary, crash) = outcome(&self.instance, &run, &started, &end);
            events.push(self.end(summary, crash));
        } else if is_running(&self.instance, &started) {
            self.last_seen = Instant::now();
        } else if self.last_seen.elapsed() > Duration::from_secs(5) {
            // The wrapper reports the end a little after the process is gone.
            events.push(self.end(
                "The game disappeared without reporting its end".into(),
                None,
            ));
        }
        events
    }

    /// Whether the game started.
    fn wait_for_game(&mut self, events: &mut Vec<Event>) -> bool {
        let launcher = self.launcher.as_mut().unwrap();
        let reported = Run::of(&self.instance).events();
        let failure = if !reported.is_empty() && reported.first() != launcher.before.as_ref() {
            if reported[0]["event"] == "started" {
                self.started = reported.into_iter().next();
                self.left = self.launcher.take().map(|launcher| launcher.process);
                self.last_seen = Instant::now();
                events.push(Event::Stage("Java started".into()));
                return true;
            }
            format!("The game could not start: {}", reported[0]["reason"])
        } else if let Some(since) = launcher.handover {
            if since.elapsed() < HANDOVER {
                return false;
            }
            if let Some(Ok(process)) = launcher.again.take().map(|launch| launch()) {
                launcher.process = process;
                launcher.handover = None;
                return false;
            }
            format!(
                "{} did not start the game{}",
                self.name,
                prism_warnings(&self.log)
            )
        } else {
            match launcher.process.try_wait() {
                Ok(Some(status)) if status.success() => {
                    launcher.handover = Some(Instant::now());
                    return false;
                }
                Ok(None) => return false,
                _ => format!(
                    "{} gave up before starting the game{}",
                    self.name,
                    prism_warnings(&self.log)
                ),
            }
        };
        events.push(self.end(failure, None));
        false
    }
}

/// Process numbers are reused: the working folder tells whether it is still the game.
#[cfg(target_os = "linux")]
fn is_running(instance: &Path, started: &Value) -> bool {
    started["pid"]
        .as_u64()
        .and_then(|pid| fs::read_link(format!("/proc/{pid}/cwd")).ok())
        .is_some_and(|folder| folder.starts_with(instance))
}

#[cfg(not(target_os = "linux"))]
fn is_running(instance: &Path, started: &Value) -> bool {
    let ended = Run::of(instance)
        .events()
        .iter()
        .any(|event| event["event"] == "exited");
    !ended && started["pid"].is_u64()
}

pub fn running(instance: &Path) -> Option<Value> {
    let instance = instance.canonicalize().ok()?;
    Run::of(&instance)
        .start()
        .filter(|started| is_running(&instance, started))
}

/// Asks the game to close, and waits until it has.
#[cfg(unix)]
pub fn stop(instance: &Path) -> Result<()> {
    let started = running(instance).context("The game is not running")?;
    Run::of(instance).record(json!({ "event": "stop-requested", "time": now() }));
    let pid = started["pid"].as_i64().unwrap_or_default() as libc::pid_t;
    if pid <= 1 {
        bail!("the game's process is unknown");
    }
    let wrapper = parent(pid);
    // Lets the game save its world.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let start = Instant::now();
    while running(instance).is_some() {
        if start.elapsed() > Duration::from_secs(30) {
            bail!("The game is still running after 30 s");
        }
        sleep(Duration::from_millis(100));
    }
    // Mods that watch for crashes from another program would report this stop as one.
    for helper in programs_of(&instance.canonicalize()?) {
        // The wrapper still has to record how the game ended.
        if Some(helper) != wrapper {
            unsafe { libc::kill(helper, libc::SIGTERM) };
        }
    }
    Ok(())
}

/// Ends the game at once. Its world is not saved.
#[cfg(unix)]
pub fn kill(instance: &Path) {
    let Ok(instance) = instance.canonicalize() else {
        return;
    };
    for program in programs_of(&instance) {
        unsafe { libc::kill(program, libc::SIGKILL) };
    }
}

#[cfg(not(unix))]
pub fn kill(_: &Path) {}

#[cfg(unix)]
fn parent(pid: libc::pid_t) -> Option<libc::pid_t> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find_map(|line| line.strip_prefix("PPid:"))?;
    line.trim().parse().ok()
}

/// What the game started and left behind, recognized by the variable Prism gives to it.
#[cfg(target_os = "linux")]
fn programs_of(instance: &Path) -> Vec<libc::pid_t> {
    use std::os::unix::ffi::OsStrExt as _;
    let expected = [b"INST_DIR=", instance.as_os_str().as_bytes()].concat();
    let Ok(processes) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    processes
        .flatten()
        .filter_map(|process| {
            let pid: libc::pid_t = process.file_name().to_str()?.parse().ok()?;
            let variables = fs::read(process.path().join("environ")).ok()?;
            let is_child = variables
                .split(|byte| *byte == 0)
                .any(|found| found == expected);
            (is_child && pid != std::process::id() as libc::pid_t).then_some(pid)
        })
        .collect()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn programs_of(_: &Path) -> Vec<libc::pid_t> {
    Vec::new()
}

#[cfg(not(unix))]
pub fn stop(_: &Path) -> Result<()> {
    bail!("Close the game from its own window")
}

fn outcome(
    instance: &Path,
    run: &Run,
    started: &Value,
    end: &Value,
) -> (String, Option<crash::Report>) {
    const SIGKILL: i64 = 9;
    let time = |event: &Value| event["time"].as_u64().unwrap_or(0);
    let seconds = time(end).saturating_sub(time(started)) / 1000;
    let after = format!("after {} min {:02} s", seconds / 60, seconds % 60);
    if run
        .events()
        .iter()
        .any(|event| event["event"] == "stop-requested")
    {
        return (format!("Game stopped {after}"), None);
    }
    if end["code"] == 0 {
        return (format!("Game closed normally {after}"), None);
    }
    if end["signal"] == SIGKILL {
        let text =
            format!("Game killed {after}: by you, or because the computer ran out of memory");
        return (text, None);
    }
    let since = UNIX_EPOCH + Duration::from_millis(time(started));
    let report = crash::find(
        &game_folder(instance),
        &run.folder.join("errors.log"),
        since,
    );
    (format!("Game crashed {after}"), Some(report))
}

/// Names of the pack for the mod IDs found in a crash report.
pub fn suspects(
    project: &Project,
    jars: &HashMap<String, Arc<Jar>>,
    report: &crash::Report,
) -> Vec<(Option<String>, String, Vec<String>)> {
    let owner = |id: &str| {
        project.enabled().find_map(|(key, file)| {
            let jar = jars.get(&file.sha512)?;
            jar.mods
                .iter()
                .chain(&jar.nested)
                .any(|found| found.id == id)
                .then(|| (key.clone(), project.manifest.mods[key].name.clone()))
        })
    };
    report
        .suspects
        .iter()
        .map(|suspect| match owner(&suspect.id) {
            Some((key, name)) => (Some(key), name, suspect.clues.clone()),
            None => (None, suspect.id.clone(), suspect.clues.clone()),
        })
        .collect()
}

fn prism_warnings(log: &Path) -> String {
    let text = fs::read_to_string(log).unwrap_or_default();
    // Prism's log also names accounts, which must not be repeated.
    let private = ["account", "profile", "token", "login"];
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| {
            [" Warning: ", " Critical: ", " Fatal: "]
                .iter()
                .any(|level| line.contains(level))
        })
        .filter(|line| {
            let line = line.to_lowercase();
            !private.iter().any(|word| line.contains(word))
        })
        .collect();
    lines[lines.len().saturating_sub(5)..]
        .iter()
        .map(|line| format!("\n{}", line.trim()))
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn finds_the_programs_of_an_instance() {
        let folder = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .env("INST_DIR", folder.path())
            .spawn()
            .unwrap();
        let found = programs_of(folder.path());
        let of_another = programs_of(&folder.path().join("other"));
        let its_parent = parent(child.id() as libc::pid_t);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(found, [child.id() as libc::pid_t]);
        assert!(of_another.is_empty());
        assert_eq!(its_parent, Some(std::process::id() as libc::pid_t));
    }
}
