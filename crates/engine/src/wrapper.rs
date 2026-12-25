//! Runs in place of Java, between the launcher and the game.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::OpenOptionsExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::{paths, prism::OWN_FOLDER};

/// Names a file of arguments with a secret, deleted as soon as Java has read it.
pub const ARGUMENTS: &str = "GRINDSTONE_ARGUMENTS";

pub struct Run {
    pub folder: PathBuf,
}

impl Run {
    pub fn of(instance: &Path) -> Self {
        Self {
            folder: instance.join(OWN_FOLDER).join("run"),
        }
    }

    pub fn events(&self) -> Vec<Value> {
        fs::read_to_string(self.folder.join("events.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    pub fn start(&self) -> Option<Value> {
        self.events().into_iter().find(|e| e["event"] == "started")
    }

    pub fn record(&self, event: Value) {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.folder.join("events.jsonl"));
        if let Ok(mut file) = file {
            let _ = writeln!(file, "{event}");
        }
    }

    fn renew(&self) {
        let previous = self.folder.with_file_name("previous-run");
        let _ = fs::remove_dir_all(&previous);
        let _ = fs::rename(&self.folder, &previous);
        let _ = fs::create_dir_all(&self.folder);
    }

    fn output(&self, name: &str) -> Option<File> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(self.folder.join(name))
            .ok()
    }
}

/// Copy of the command line tool that instances call. It must survive updates
/// and moves of the application, because Prism refuses to launch without it.
pub fn installed() -> Result<PathBuf> {
    let own = std::env::current_exe()?;
    let tool = own.with_file_name(format!("grindstone{}", std::env::consts::EXE_SUFFIX));
    let source = if tool.exists() { tool } else { own };
    let data = source.metadata()?;
    let identity = format!("{} {} {:?}", source.display(), data.len(), data.modified()?);

    let target = paths::data().join("bin/grindstone-wrapper");
    let marker = target.with_extension("source");
    if !target.exists() || fs::read_to_string(&marker).ok().as_ref() != Some(&identity) {
        let staging = target.with_extension("new");
        fs::create_dir_all(target.with_file_name(""))?;
        fs::copy(&source, &staging)?;
        fs::rename(&staging, &target)?;
        fs::write(marker, identity)?;
    }
    Ok(target)
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

fn copy(
    mut from: impl Read + Send + 'static,
    mut file: Option<File>,
    mut to: impl Write + Send + 'static,
    private: Option<PathBuf>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        while let Ok(length @ 1..) = from.read(&mut buffer) {
            if let Some(private) = &private {
                let _ = fs::remove_file(private);
            }
            if let Some(file) = &mut file {
                let _ = file.write_all(&buffer[..length]);
            }
            let _ = to.write_all(&buffer[..length]);
            let _ = to.flush();
        }
    })
}

/// Failing to write logs never prevents the game from running.
pub fn run(command: &[OsString]) -> Result<i32> {
    let (program, arguments) = command.split_first().context("no command to run")?;
    let run = Run::of(Path::new(&std::env::var_os("INST_DIR").unwrap_or_default()));
    run.renew();

    let private = std::env::var_os(ARGUMENTS).map(PathBuf::from);
    let mut command = Command::new(program);
    command.env_remove(ARGUMENTS);
    command
        .args(arguments)
        // Prism sends the account's access token there: the game reads it directly.
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Prism stops the game by killing this process, which must not leave the game behind.
    #[cfg(target_os = "linux")]
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            run.record(json!({ "event": "failed", "time": now(), "reason": error.to_string() }));
            return Err(error.into());
        }
    };
    run.record(json!({ "event": "started", "time": now(), "pid": child.id() }));

    let copies = [
        copy(
            child.stdout.take().unwrap(),
            run.output("output.log"),
            std::io::stdout(),
            private.clone(),
        ),
        copy(
            child.stderr.take().unwrap(),
            run.output("errors.log"),
            std::io::stderr(),
            private.clone(),
        ),
    ];
    let status = child.wait()?;
    if let Some(private) = private {
        let _ = fs::remove_file(private);
    }
    for copy in copies {
        let _ = copy.join();
    }
    run.record(json!({
        "event": "exited", "time": now(), "code": status.code(), "signal": status.signal(),
    }));
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
}
