//! A dedicated server made from the pack: its start scripts, and a trial on this computer.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead as _, BufReader, Write as _},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result, bail};

use crate::{
    Progress, crash, export, http, java,
    pack::{Loader, Manifest},
    paths,
    project::Project,
    side::Found,
    store::Store,
    version::java_major,
};

const FABRIC_INSTALLER: &str = "2.0.1";

/// Minecraft's license, which whoever runs a server has to accept.
pub const EULA: &str = "https://aka.ms/MinecraftEULA";

const QUILT_INSTALLER: &str = "0.15.1";

/// Forge names its versions after the ones of the game.
pub(crate) fn forge_version(manifest: &Manifest) -> String {
    format!("{}-{}", manifest.minecraft, manifest.loader_version)
}

pub(crate) fn installer_url(manifest: &Manifest) -> String {
    match manifest.loader {
        Loader::Forge => {
            let version = forge_version(manifest);
            format!(
                "https://maven.minecraftforge.net/net/minecraftforge/forge/{version}/\
                 forge-{version}-installer.jar"
            )
        }
        Loader::Quilt => format!(
            "https://maven.quiltmc.org/repository/release/org/quiltmc/quilt-installer/\
             {QUILT_INSTALLER}/quilt-installer-{QUILT_INSTALLER}.jar"
        ),
        Loader::NeoForge => {
            let version = &manifest.loader_version;
            format!(
                "https://maven.neoforged.net/releases/net/neoforged/neoforge/{version}/\
                 neoforge-{version}-installer.jar"
            )
        }
        Loader::Fabric => format!(
            "https://maven.fabricmc.net/net/fabricmc/fabric-installer/{FABRIC_INSTALLER}/\
             fabric-installer-{FABRIC_INSTALLER}.jar"
        ),
    }
}

fn installer_arguments(manifest: &Manifest) -> Vec<String> {
    match manifest.loader {
        Loader::NeoForge | Loader::Forge => vec!["--installServer".into()],
        Loader::Quilt => vec![
            "install".into(),
            "server".into(),
            manifest.minecraft.clone(),
            manifest.loader_version.clone(),
            "--install-dir=.".into(),
            "--download-server".into(),
        ],
        Loader::Fabric => vec![
            "server".into(),
            "-mcversion".into(),
            manifest.minecraft.clone(),
            "-loader".into(),
            manifest.loader_version.clone(),
            "-downloadMinecraft".into(),
        ],
    }
}

/// Exists once the loader is installed.
fn launcher(manifest: &Manifest, windows: bool) -> String {
    let system = if windows { "win" } else { "unix" };
    let version = forge_version(manifest);
    match manifest.loader {
        Loader::NeoForge => format!(
            "libraries/net/neoforged/neoforge/{}/{system}_args.txt",
            manifest.loader_version,
        ),
        Loader::Forge if java_major(&manifest.minecraft) > 8 => {
            format!("libraries/net/minecraftforge/forge/{version}/{system}_args.txt")
        }
        Loader::Forge => format!("forge-{version}.jar"),
        Loader::Quilt => "quilt-server-launch.jar".into(),
        Loader::Fabric => "fabric-server-launch.jar".into(),
    }
}

fn start_arguments(manifest: &Manifest, windows: bool) -> String {
    let launcher = launcher(manifest, windows);
    // Java 8 has no files of arguments.
    if java_major(&manifest.minecraft) <= 8 {
        return format!("-Xmx{}M -jar {launcher}", manifest.memory);
    }
    match manifest.loader {
        Loader::NeoForge | Loader::Forge => format!("@user_jvm_args.txt @{launcher}"),
        Loader::Fabric | Loader::Quilt => format!("@user_jvm_args.txt -jar {launcher}"),
    }
}

/// These texts end up in scripts, where they must not become commands.
fn check(manifest: &Manifest) -> Result<()> {
    for text in [&manifest.minecraft, &manifest.loader_version] {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || ".-+_".contains(c);
        if text.is_empty() || !text.chars().all(is_plain) {
            bail!("{text:?} is not a version number");
        }
    }
    Ok(())
}

/// Files to start the server, by name.
pub fn scripts(manifest: &Manifest) -> Vec<(&'static str, String)> {
    if check(manifest).is_err() {
        return Vec::new();
    }
    let url = installer_url(manifest);
    let arguments = installer_arguments(manifest).join(" ");
    let memory = manifest.memory;
    let (unix, windows) = (launcher(manifest, false), launcher(manifest, true));
    let (start_unix, start_windows) = (
        start_arguments(manifest, false),
        start_arguments(manifest, true),
    );
    let shell = format!(
        r#"#!/bin/sh
set -e
cd "$(dirname "$0")"
JAVA="${{JAVA:-java}}"

if [ ! -f "{unix}" ]; then
    echo "Installing {loader} {version}..."
    if command -v curl > /dev/null; then
        curl --fail --location --output installer.jar "{url}"
    else
        wget -O installer.jar "{url}"
    fi
    "$JAVA" -jar installer.jar {arguments}
    rm -f installer.jar installer.jar.log
fi

exec "$JAVA" {start_unix} "$@"
"#,
        loader = manifest.loader,
        version = manifest.loader_version,
    );
    let is_old = java_major(&manifest.minecraft) <= 8;
    let memory_file = if is_old {
        "start.sh and start.bat"
    } else {
        "user_jvm_args.txt"
    };
    let windows_path = windows.replace('/', "\\");
    let batch = format!(
        r#"@echo off
cd /d "%~dp0"
if "%JAVA%"=="" set JAVA=java

if not exist "{windows_path}" (
    echo Installing {loader} {version}...
    curl --fail --location --output installer.jar "{url}" || goto failed
    "%JAVA%" -jar installer.jar {arguments} || goto failed
    del installer.jar installer.jar.log 2> nul
)

"%JAVA%" {start_windows} %*
pause
exit /b

:failed
echo The server could not be installed.
pause
exit /b 1
"#,
        loader = manifest.loader,
        version = manifest.loader_version,
    )
    .replace('\n', "\r\n");
    let readme = format!(
        "{name} {version} - server\n\n\
         1. Install Java {java}.\n\
         2. Run start.sh on Linux or macOS, or start.bat on Windows. The first time, it \
         downloads {loader} and the Minecraft server, then stops.\n\
         3. Read Minecraft's license ({EULA}). If you accept it, write eula=true in \
         eula.txt.\n\
         4. Run the script again. Add \"nogui\" to do without the window.\n\n\
         The memory of the server is set in {memory_file}.\n",
        java = java_major(&manifest.minecraft),
        name = manifest.name,
        version = manifest.version,
        loader = manifest.loader,
    );
    let mut files = vec![
        ("start.sh", shell),
        ("start.bat", batch),
        ("README.txt", readme),
    ];
    if !is_old {
        files.push(("user_jvm_args.txt", format!("-Xmx{memory}M\n")));
    }
    files
}

/// The installer kept by Prism, or a fresh one.
pub(crate) fn installer(manifest: &Manifest, prism: Option<&Path>, target: &Path) -> Result<()> {
    if let Some(prism) = prism {
        let version = &manifest.loader_version;
        let known = prism.join(match manifest.loader {
            Loader::NeoForge => format!(
                "libraries/net/neoforged/neoforge/{version}/neoforge-{version}-installer.jar"
            ),
            _ => {
                let version = forge_version(manifest);
                format!(
                    "libraries/net/minecraftforge/forge/{version}/forge-{version}-installer.jar"
                )
            }
        });
        if matches!(manifest.loader, Loader::NeoForge | Loader::Forge) && known.is_file() {
            fs::copy(known, target)?;
            return Ok(());
        }
    }
    let mut input = http::download(&installer_url(manifest))?;
    std::io::copy(&mut input, &mut fs::File::create(target)?)?;
    Ok(())
}

/// Kept between trials: it takes a few minutes and 200 MB.
fn installed(manifest: &Manifest) -> PathBuf {
    let name = format!(
        "{}-{}-{}",
        manifest.loader.id(),
        manifest.loader_version,
        manifest.minecraft
    );
    paths::data().join("servers").join(name)
}

pub fn is_installed(manifest: &Manifest) -> bool {
    let folder = installed(manifest);
    folder.join(launcher(manifest, cfg!(windows))).exists()
}

fn install(
    manifest: &Manifest,
    java: &Path,
    prism: Option<&Path>,
    cancel: &AtomicBool,
    progress: Progress,
) -> Result<PathBuf> {
    let target = installed(manifest);
    if is_installed(manifest) {
        return Ok(target);
    }
    progress(0, 0, "Installing the server");
    let staging = target.with_extension("part");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    installer(manifest, prism, &staging.join("installer.jar"))?;
    let mut command = Command::new(java);
    command
        .args(["-jar", "installer.jar"])
        .args(installer_arguments(manifest));
    let mut run = Running::start(command, &staging)?;
    let limit = Instant::now() + Duration::from_secs(15 * 60);
    let mut last = String::new();
    let code = loop {
        match run.lines.recv_timeout(Duration::from_millis(200)) {
            Ok(line) if !line.trim().is_empty() => {
                progress(0, 0, line.trim());
                last = line;
            }
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break run.child.wait()?,
        }
        if cancel.load(Ordering::Relaxed) || Instant::now() > limit {
            bail!("The installation of the server was stopped");
        }
    };
    if !code.success() || !staging.join(launcher(manifest, cfg!(windows))).exists() {
        bail!("The server could not be installed: {}", last.trim());
    }
    let _ = fs::remove_file(staging.join("installer.jar"));
    let _ = fs::remove_file(staging.join("installer.jar.log"));
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::rename(staging, &target)?;
    Ok(target)
}

/// A program and what it writes. Dropping it ends the program.
struct Running {
    child: Child,
    lines: mpsc::Receiver<String>,
    errors: Arc<Mutex<String>>,
}

impl Running {
    fn start(mut command: Command, folder: &Path) -> Result<Self> {
        let mut child = command
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Java cannot be started")?;
        let (sender, lines) = mpsc::channel();
        let output = child.stdout.take().context("no output")?;
        std::thread::spawn(move || {
            for line in BufReader::new(output).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line).trim_end().to_owned();
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let errors = Arc::new(Mutex::new(String::new()));
        let (stderr, kept) = (child.stderr.take().context("no output")?, errors.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let mut kept = kept.lock().unwrap();
                *kept += &String::from_utf8_lossy(&line);
                kept.push('\n');
            }
        });
        Ok(Self {
            child,
            lines,
            errors,
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Clone, Debug)]
pub enum Outcome {
    /// Players could have joined, after this time.
    Started(Duration),
    Failed(crash::Report),
    TimedOut,
}

/// Class reserved to the client that a mod wanted on the server.
pub fn client_class(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once("Attempted to load class ")?;
    let (class, rest) = rest.split_once(' ')?;
    rest.contains("invalid dist DEDICATED_SERVER")
        .then_some(class)
}

pub struct Trial<'a> {
    pub prism: Option<&'a Path>,
    /// Only the user can accept Minecraft's license.
    pub accepts_eula: bool,
    pub limit: Duration,
}

/// Starts a server with the mods and files of the server pack, then stops it.
pub fn test(
    project: &Project,
    store: &Store,
    sides: &BTreeMap<String, Found>,
    options: &Trial,
    cancel: &AtomicBool,
    progress: Progress,
) -> Result<Outcome> {
    if !options.accepts_eula {
        bail!("Read Minecraft's license first, and accept it: {EULA}");
    }
    let manifest = &project.manifest;
    check(manifest)?;
    let (mods, content) = export::server_files(project, sides);
    if let Some((key, _)) = mods.iter().find(|(_, file)| !store.has(file)) {
        bail!(
            "{} is not on this computer: get the missing files first",
            manifest.mods[key].name
        );
    }
    let java = java::find(java_major(&manifest.minecraft), options.prism)?;
    let loader = install(manifest, &java, options.prism, cancel, progress)?;

    let folder = project.state().join("server");
    if folder.exists() {
        fs::remove_dir_all(&folder)?;
    }
    fs::create_dir_all(&folder)?;
    for path in crate::project::files(&loader) {
        let target = folder.join(&path);
        fs::create_dir_all(target.parent().context("no parent folder")?)?;
        if fs::hard_link(loader.join(&path), &target).is_err() {
            fs::copy(loader.join(&path), &target)?;
        }
    }
    let total = mods.len();
    for (done, (_, file)) in mods.iter().enumerate() {
        progress(done, total, "Copying the mods");
        store.place(file, &folder.join(paths::safe(&file.path)?))?;
    }
    for path in &content {
        paths::write(&folder.join(path), fs::read(project.content().join(path))?)?;
    }
    paths::write(
        &folder.join("user_jvm_args.txt"),
        format!("-Xmx{}M\n", manifest.memory),
    )?;
    paths::write(&folder.join("eula.txt"), "eula=true\n")?;
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    paths::write(
        &folder.join("server.properties"),
        // Only this computer can reach it.
        format!(
            "server-ip=127.0.0.1\nserver-port={port}\nenable-rcon=false\nenable-query=false\n\
             max-tick-time=-1\nlevel-seed=grindstone\n"
        ),
    )?;

    let mut command = Command::new(&java);
    command
        .args(start_arguments(manifest, cfg!(windows)).split(' '))
        .arg("nogui");
    let since = SystemTime::now();
    let started = Instant::now();
    let mut run = Running::start(command, &folder)?;
    let mut client_classes = Vec::new();
    let mut ready = None;
    loop {
        match run.lines.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                client_classes.extend(client_class(&line).map(str::to_owned));
                if ready.is_none() && line.contains("]: Done (") && line.contains("For help") {
                    ready = Some(started.elapsed());
                    let _ = run
                        .child
                        .stdin
                        .as_mut()
                        .context("no input")?
                        .write_all(b"stop\n");
                } else if ready.is_none() && !line.starts_with('\t') {
                    progress(0, 0, line.rsplit("]: ").next().unwrap_or(&line));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if cancel.load(Ordering::Relaxed) {
            bail!("The trial was stopped");
        }
        let elapsed = started.elapsed();
        match ready {
            // It has nothing left to prove.
            Some(ready) if elapsed > ready + Duration::from_secs(60) => break,
            None if elapsed > options.limit => return Ok(Outcome::TimedOut),
            _ => {}
        }
    }
    if let Some(ready) = ready {
        return Ok(Outcome::Started(ready));
    }
    let errors = folder.join("errors.log");
    fs::write(&errors, &*run.errors.lock().unwrap())?;
    let mut report = crash::find(&folder, &errors, since);
    client_classes.dedup();
    if let Some(class) = client_classes.first() {
        report.causes.insert(
            0,
            format!("A mod for the client wants {class}, which servers do not have"),
        );
    }
    if report.description.is_empty() {
        report.description = "The server stopped before it was ready".into();
    }
    report.file = report.file.or_else(|| {
        let log = folder.join("logs/latest.log");
        log.exists().then_some(log)
    });
    Ok(Outcome::Failed(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_never_accept_the_license_nor_run_a_version() {
        let mut manifest = Manifest {
            minecraft: "1.21.1".into(),
            loader: Loader::NeoForge,
            loader_version: "21.1.228".into(),
            memory: 4096,
            ..Manifest::default()
        };
        let scripts = scripts(&manifest);
        assert_eq!(scripts.len(), 4);
        for (name, text) in &scripts {
            assert!(*name == "README.txt" || !text.contains("eula"), "{name}");
        }
        let old = Manifest {
            minecraft: "1.12.2".into(),
            loader: Loader::Forge,
            loader_version: "14.23.5.2864".into(),
            ..manifest.clone()
        };
        assert_eq!(
            start_arguments(&old, false),
            "-Xmx4096M -jar forge-1.12.2-14.23.5.2864.jar"
        );
        assert!(super::scripts(&old)[2].1.contains("Java 8."));
        manifest.loader_version = "1\"; rm -rf ~; \"".into();
        assert!(super::scripts(&manifest).is_empty());
    }

    #[test]
    fn a_mod_for_the_client_is_recognized() {
        let line = "java.lang.RuntimeException: Attempted to load class \
                    net/minecraft/client/gui/screens/Screen for invalid dist DEDICATED_SERVER";
        assert_eq!(
            client_class(line),
            Some("net/minecraft/client/gui/screens/Screen")
        );
    }
}
