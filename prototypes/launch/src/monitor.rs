//! Follows a run from the request to the end of the game.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Child,
    thread::sleep,
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::{
    log::{Level, Parser, Record, Tail},
    prism::Prism,
    wrapper::{Run, now},
};

const POLL: Duration = Duration::from_millis(100);
const HANDOVER: Duration = Duration::from_secs(60);

const SHOWN_DETAILS: usize = 6;

/// Messages of the game that mark a new stage.
const STAGES: &[(&str, &str)] = &[
    ("ModLauncher running", "loading mods"),
    ("Sound engine started", "main menu"),
    ("Starting integrated minecraft server", "opening the world"),
    ("joined the game", "in the world"),
    ("Stopping server", "closing the world"),
];

/// NeoForge then shows an error screen instead of closing the game.
const BROKEN_MODS: &str = "Error during pre-loading phase";
/// Repeated for every event once mods are broken.
const NOISE: &str = "Cowardly refusing to send event";

pub struct Monitor<'a> {
    pub instance: &'a Path,
    pub level: Level,
    pub start: Instant,
}

impl Monitor<'_> {
    fn stage(&self, text: &str) {
        println!("[{:6.1} s] == {text}", self.start.elapsed().as_secs_f32());
    }

    /// Waits for the wrapper to report a run that was not there before.
    pub fn wait_for_game(
        &self,
        prism: &Prism,
        child: &mut Child,
        before: Option<Value>,
    ) -> Result<()> {
        let run = Run::of(self.instance);
        let mut handover = None;
        self.stage("asked Prism Launcher to start the instance");
        loop {
            let events = run.events();
            if !events.is_empty() && events.first() != before.as_ref() {
                if events[0]["event"] == "failed" {
                    bail!("the game could not start: {}", events[0]["reason"]);
                }
                self.stage(&format!("Java started (process {})", events[0]["pid"]));
                return Ok(());
            }
            if handover.is_none()
                && let Some(status) = child.try_wait()?
            {
                if !status.success() {
                    bail!(
                        "Prism Launcher gave up before starting the game{}",
                        prism_warnings(&prism.log())
                    );
                }
                self.stage("Prism Launcher was already open and took over");
                handover = Some(Instant::now());
            }
            if handover.is_some_and(|since: Instant| since.elapsed() > HANDOVER) {
                bail!(
                    "the open Prism Launcher did not start the game{}",
                    prism_warnings(&prism.log())
                );
            }
            sleep(POLL);
        }
    }

    pub fn follow(&self) -> Result<()> {
        let run = Run::of(self.instance);
        let Some(started) = run.start() else {
            bail!("this instance has no run to follow");
        };
        let mut output = (Tail::new(run.folder.join("output.log")), Parser::default());
        let mut errors = Tail::new(run.folder.join("errors.log"));
        let mut counts = [0; 2];
        let mut stage = "";
        let mut broken = false;
        let mut last_seen = Instant::now();
        loop {
            // Read before the files, so that nothing written before the end is missed.
            let end = run.events().into_iter().find(|e| e["event"] == "exited");
            let lines = output.0.lines();
            let quiet = lines.is_empty();
            let mut records: Vec<Record> = lines
                .iter()
                .filter_map(|line| output.1.feed(line))
                .collect();
            if quiet || end.is_some() {
                records.extend(output.1.flush());
            }
            for record in records {
                if record.message.starts_with(NOISE) {
                    continue;
                }
                if !broken && record.message.starts_with(BROKEN_MODS) {
                    broken = true;
                    self.stage("mods could not load, the game only shows an error screen");
                }
                if let Some((_, name)) = STAGES
                    .iter()
                    .find(|(text, _)| record.message.contains(text))
                    && *name != stage
                    && !broken
                {
                    stage = name;
                    self.stage(name);
                }
                match record.level {
                    Level::Warn => counts[0] += 1,
                    Level::Error => counts[1] += 1,
                    _ => {}
                }
                self.print(&record);
            }
            for line in errors.lines() {
                println!("  stderr {line}");
            }
            if let Some(end) = end {
                self.stage(&format!("{} warnings, {} errors", counts[0], counts[1]));
                self.stage(&outcome(self.instance, &run, &started, &end));
                return Ok(());
            }
            // The wrapper reports the end a little after the process is gone.
            if is_running(self.instance, &started) {
                last_seen = Instant::now();
            } else if last_seen.elapsed() > Duration::from_secs(5) {
                bail!("the game disappeared without reporting its end");
            }
            sleep(POLL);
        }
    }

    fn print(&self, record: &Record) {
        if record.level < self.level {
            return;
        }
        let level = format!("{:?}", record.level).to_uppercase();
        println!("  {level:5} {}: {}", record.logger, record.message);
        let shown = match self.level {
            Level::Debug => usize::MAX,
            _ => SHOWN_DETAILS,
        };
        for line in record.details.iter().take(shown) {
            println!("        {line}");
        }
        if let Some(hidden @ 1..) = record.details.len().checked_sub(shown) {
            println!("        ... {hidden} more lines");
        }
    }
}

fn process(started: &Value) -> Option<PathBuf> {
    Some(PathBuf::from(format!("/proc/{}", started["pid"].as_u64()?)))
}

/// Process numbers are reused: the working folder tells whether it is still the game.
fn is_running(instance: &Path, started: &Value) -> bool {
    process(started)
        .and_then(|process| fs::read_link(process.join("cwd")).ok())
        .is_some_and(|folder| folder.starts_with(instance))
}

pub fn running(instance: &Path) -> Option<Value> {
    Run::of(instance)
        .start()
        .filter(|started| is_running(instance, started))
}

pub fn stop(instance: &Path) -> Result<()> {
    let Some(started) = running(instance) else {
        bail!("the game is not running");
    };
    Run::of(instance).record(json!({ "event": "stop-requested", "time": now() }));
    let pid = started["pid"].as_i64().unwrap_or_default() as libc::pid_t;
    // Lets the game save its world.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let start = Instant::now();
    while is_running(instance, &started) {
        if start.elapsed() > Duration::from_secs(30) {
            bail!("the game is still running after 30 s");
        }
        sleep(POLL);
    }
    println!("stopped in {:.1} s", start.elapsed().as_secs_f32());
    Ok(())
}

fn outcome(instance: &Path, run: &Run, started: &Value, end: &Value) -> String {
    let seconds =
        (end["time"].as_u64().unwrap_or(0) - started["time"].as_u64().unwrap_or(0)) / 1000;
    if run.events().iter().any(|e| e["event"] == "stop-requested") {
        return format!("stopped by the tool after {seconds} s");
    }
    if end["code"] == 0 {
        return format!("closed normally after {seconds} s");
    }
    if end["signal"] == libc::SIGKILL {
        return format!("killed after {seconds} s, by the user or for lack of memory");
    }
    let how = match end["signal"].as_i64() {
        Some(signal) => format!("killed by signal {signal}"),
        None => format!("code {}", end["code"]),
    };
    let cause = crash_report(instance, started)
        .or_else(|| last_cause(&run.folder.join("errors.log")))
        .unwrap_or("no cause found".into());
    format!("crashed after {seconds} s ({how})\n{cause}")
}

fn crash_report(instance: &Path, started: &Value) -> Option<String> {
    let since = UNIX_EPOCH + Duration::from_millis(started["time"].as_u64()?);
    let game = instance.join("minecraft");
    let recent = |folder: &Path, prefix: &str| {
        fs::read_dir(folder)
            .ok()?
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
            .filter(|entry| {
                entry
                    .metadata()
                    .and_then(|data| data.modified())
                    .is_ok_and(|time| time >= since)
            })
            // Broken mods often cause a second crash, the first one tells why.
            .min_by_key(|entry| entry.metadata().and_then(|data| data.modified()).ok())
            .map(|entry| entry.path())
    };
    if let Some(path) = recent(&game.join("crash-reports"), "crash-") {
        let text = fs::read_to_string(&path).ok()?;
        let mut lines = text
            .lines()
            .skip_while(|line| !line.starts_with("Description:"));
        let description = lines.next()?;
        let exception = lines.find(|line| !line.is_empty()).unwrap_or_default();
        let causes = text.lines().filter(|line| {
            let line = line.trim_start();
            line.starts_with("Caused by:") || line.starts_with("Failure message:")
        });
        let mut result = format!("  {description}\n  {exception}\n");
        for cause in causes {
            result.push_str(&format!("  {}\n", cause.trim_start()));
        }
        return Some(format!("{result}  report: {}", path.display()));
    }
    recent(&game, "hs_err_pid").map(|path| format!("  Java itself crashed: {}", path.display()))
}

fn last_cause(errors: &Path) -> Option<String> {
    let text = fs::read_to_string(errors).ok()?;
    text.lines()
        .rfind(|line| line.starts_with("Caused by:"))
        .map(|line| format!("  {line}"))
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
                .any(|l| line.contains(l))
        })
        .filter(|line| {
            let line = line.to_lowercase();
            !private.iter().any(|word| line.contains(word))
        })
        .collect();
    lines[lines.len().saturating_sub(5)..]
        .iter()
        .map(|line| format!("\n  {}", line.trim()))
        .collect()
}
