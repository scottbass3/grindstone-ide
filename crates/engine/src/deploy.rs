//! Copying the server pack to a server, on this computer or through SSH. Only what changed
//! moves, and files that the pack did not bring are never touched.

use std::{
    collections::BTreeMap,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, bail};

use crate::{
    Progress, export, paths,
    project::Project,
    server,
    side::Found,
    store::{Store, hash_file},
};

/// What the last deployment brought, kept on the server.
const LIST: &str = ".grindstone-deployed";
/// Files that a deployment replaced or removed, except for the mods.
const BACKUP: &str = ".grindstone-backup";
const NEW: &str = ".grindstone-new";
/// Whoever runs the server adapts it.
const ONLY_ONCE: &str = "user_jvm_args.txt";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Folder(PathBuf),
    Ssh { host: String, folder: String },
}

impl Destination {
    /// A full path, or `user@host:folder`.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if Path::new(text).is_absolute() {
            return Ok(Self::Folder(text.into()));
        }
        let (host, folder) = text
            .split_once(':')
            .context("Give a full path, or user@host:folder")?;
        let is_plain = |c: char| c.is_ascii_alphanumeric() || "@.-_".contains(c);
        // It could otherwise become an option of ssh.
        if host.is_empty() || host.starts_with('-') || !host.chars().all(is_plain) {
            bail!("{host:?} is not the name of a server");
        }
        let folder = folder.strip_prefix("~/").unwrap_or(folder);
        if folder.trim_matches(['/', '.', '~']).is_empty() || folder.contains(['\n', '\0']) {
            bail!("Give the folder of the server after the colon");
        }
        Ok(Self::Ssh {
            host: host.into(),
            folder: folder.into(),
        })
    }
}

impl std::fmt::Display for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Destination::Folder(path) => write!(f, "{}", path.display()),
            Destination::Ssh { host, folder } => write!(f, "{host}:{folder}"),
        }
    }
}

#[derive(Clone)]
enum Origin {
    File(PathBuf),
    Text(String),
}

#[derive(Clone)]
pub struct Plan {
    pub destination: Destination,
    /// New or changed files, by path on the server.
    pub sent: Vec<String>,
    pub removed: Vec<String>,
    pub unchanged: usize,
    /// Mods on the server that the pack does not have.
    pub foreign: Vec<String>,
    origins: BTreeMap<String, Origin>,
    list: String,
}

type List = BTreeMap<String, String>;

fn read_list(text: &str) -> List {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        // The server could have been changed by someone else.
        .filter(|(_, path)| paths::safe(path).is_ok())
        .map(|(hash, path)| (path.to_owned(), hash.to_owned()))
        .collect()
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Runs a shell command on the server, with what to give it.
fn ssh(host: &str, command: &str, input: Option<Stdio>) -> Result<String> {
    let program = std::env::var_os("GRINDSTONE_SSH").unwrap_or("ssh".into());
    let output = Command::new(program)
        // Nobody could answer a question.
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "--", host])
        .arg(command)
        .stdin(input.unwrap_or_else(Stdio::null))
        .output()
        .context("ssh cannot be started")?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        bail!(
            "{host} answered: {}. The connection must work without a password, with a key",
            reason.trim().lines().last().unwrap_or("nothing")
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The last list, and the names of the mods that are there.
fn read(destination: &Destination) -> Result<(List, Vec<String>)> {
    match destination {
        Destination::Folder(folder) => {
            let list = fs::read_to_string(folder.join(LIST)).unwrap_or_default();
            let mods = fs::read_dir(folder.join("mods")).into_iter().flatten();
            let names = mods
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned());
            Ok((read_list(&list), names.collect()))
        }
        Destination::Ssh { host, folder } => {
            let folder = quote(folder);
            let command = format!(
                "if [ -d {folder} ]; then cd {folder} && {{ cat {LIST} 2>/dev/null; echo; \
                 echo ---; ls -1 mods 2>/dev/null; }}; else echo; echo ---; fi; true"
            );
            let answer = ssh(host, &command, None)?;
            let (list, mods) = answer
                .split_once("\n---\n")
                .context("The server gave an unexpected answer")?;
            Ok((read_list(list), mods.lines().map(str::to_owned).collect()))
        }
    }
}

/// Compares the server pack with what the server has. Nothing is changed.
pub fn plan(
    project: &Project,
    store: &Store,
    sides: &BTreeMap<String, Found>,
    destination: Destination,
) -> Result<Plan> {
    let (mods, content) = export::server_files(project, sides);
    if let Some((key, _)) = mods.iter().find(|(_, file)| !store.has(file)) {
        bail!(
            "{} is not on this computer: get the missing files first",
            project.manifest.mods[key].name
        );
    }
    if let Destination::Folder(folder) = &destination
        && (folder.starts_with(&project.root) || project.root.starts_with(folder))
    {
        bail!("The server cannot be in the folder of the project");
    }
    let (last, on_server) = read(&destination)?;

    let mut wanted = List::new();
    let mut origins = BTreeMap::new();
    for (name, text) in server::scripts(&project.manifest) {
        if name == ONLY_ONCE && last.contains_key(name) {
            wanted.insert(name.to_owned(), last[name].clone());
            continue;
        }
        wanted.insert(name.to_owned(), crate::store::hash_text(&text));
        origins.insert(name.to_owned(), Origin::Text(text));
    }
    for (_, file) in &mods {
        wanted.insert(file.path.clone(), file.sha1.clone());
        origins.insert(file.path.clone(), Origin::File(store.path(&file.sha512)));
    }
    for path in content {
        let origin = project.content().join(&path);
        wanted.insert(path.clone(), hash_file(&origin)?.sha1);
        origins.insert(path, Origin::File(origin));
    }
    if let Some(path) = wanted.keys().find(|path| path.contains('\n')) {
        bail!("{path:?} is not a usable name for a file");
    }

    let is_known = |path: &String, hash: &String| last.get(path) == Some(hash);
    let sent: Vec<String> = wanted
        .iter()
        .filter(|(path, hash)| !is_known(path, hash))
        .map(|(path, _)| path.clone())
        .collect();
    let removed = last.keys().filter(|path| !wanted.contains_key(*path));
    let is_ours = |name: &String| {
        let path = format!("mods/{name}");
        last.contains_key(&path) || wanted.contains_key(&path)
    };
    origins.retain(|path, _| sent.contains(path));
    Ok(Plan {
        unchanged: wanted.len() - sent.len(),
        removed: removed.cloned().collect(),
        foreign: on_server
            .into_iter()
            .filter(|name| name.ends_with(".jar") && !is_ours(name))
            .collect(),
        list: wanted
            .iter()
            .map(|(path, hash)| format!("{hash} {path}\n"))
            .collect(),
        sent,
        origins,
        destination,
    })
}

fn write(origin: &Origin, target: &Path) -> Result<()> {
    fs::create_dir_all(target.parent().context("no parent folder")?)?;
    match origin {
        Origin::Text(text) => fs::write(target, text)?,
        Origin::File(path) => {
            fs::copy(path, target)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // Files of the store cannot be written.
        let is_script = target
            .extension()
            .is_some_and(|extension| extension == "sh");
        let mode = if is_script { 0o755 } else { 0o644 };
        fs::set_permissions(target, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// Stop the server first: a game that runs does not expect its mods to change.
pub fn run(plan: &Plan, progress: Progress) -> Result<()> {
    if plan.sent.is_empty() && plan.removed.is_empty() {
        return Ok(());
    }
    match &plan.destination {
        Destination::Folder(folder) => to_folder(plan, folder, progress),
        Destination::Ssh { host, folder } => to_ssh(plan, host, folder, progress),
    }
}

fn to_folder(plan: &Plan, folder: &Path, progress: Progress) -> Result<()> {
    fs::create_dir_all(folder)?;
    // Everything is copied before anything is replaced.
    let staging = folder.join(NEW);
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    for (done, (path, origin)) in plan.origins.iter().enumerate() {
        progress(done, plan.origins.len(), path);
        write(origin, &staging.join(path))?;
    }
    let backup = folder.join(BACKUP).join(stamp());
    for path in plan.removed.iter().chain(&plan.sent) {
        let target = folder.join(path);
        if !target.is_file() {
            continue;
        }
        if path.starts_with("mods/") {
            fs::remove_file(&target)?;
        } else {
            let kept = backup.join(path);
            fs::create_dir_all(kept.parent().context("no parent folder")?)?;
            fs::rename(&target, kept)?;
        }
    }
    for path in &plan.sent {
        let target = folder.join(path);
        fs::create_dir_all(target.parent().context("no parent folder")?)?;
        fs::rename(staging.join(path), target)?;
    }
    paths::write(&folder.join(LIST), &plan.list)?;
    let _ = fs::remove_dir_all(staging);
    Ok(())
}

fn stamp() -> String {
    crate::wrapper::now().to_string()
}

/// Runs on the server, inside its folder.
const APPLY: &str = r#"set -e
new="$1"; backup="$2"
aside() {
    [ -f "$1" ] || return 0
    case "$1" in
        mods/*) rm -f -- "$1" ;;
        *) mkdir -p -- "$backup/$(dirname -- "$1")"; mv -- "$1" "$backup/$1" ;;
    esac
}
while IFS= read -r path; do aside "$path"; done < "$new/removed"
while IFS= read -r path; do
    aside "$path"
    mkdir -p -- "$(dirname -- "$path")"
    mv -- "$new/files/$path" "$path"
done < "$new/sent"
mv -- "$new/list" "$3"
rm -rf -- "$new"
"#;

fn to_ssh(plan: &Plan, host: &str, folder: &str, progress: Progress) -> Result<()> {
    let staging = paths::data().join("deploy").join(stamp());
    let _cleanup = Cleanup(staging.clone());
    for (done, (path, origin)) in plan.origins.iter().enumerate() {
        progress(done, plan.origins.len(), path);
        write(origin, &staging.join("files").join(path))?;
    }
    fs::create_dir_all(&staging)?;
    let lines = |paths: &[String]| -> String { paths.iter().map(|p| format!("{p}\n")).collect() };
    fs::write(staging.join("removed"), lines(&plan.removed))?;
    fs::write(staging.join("sent"), lines(&plan.sent))?;
    fs::write(staging.join("list"), &plan.list)?;
    fs::write(staging.join("apply.sh"), APPLY)?;

    progress(0, 0, "Sending to the server");
    let mut tar = Command::new("tar")
        .arg("-C")
        .arg(&staging)
        .args(["-cf", "-", "."])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("tar cannot be started")?;
    let output = tar.stdout.take().context("no output")?;
    let quoted = quote(folder);
    let command = format!(
        "set -e; mkdir -p -- {quoted}; cd -- {quoted}; rm -rf {NEW}; mkdir {NEW}; \
         tar -xf - -C {NEW}; sh {NEW}/apply.sh {NEW} {BACKUP}/{} {LIST}",
        stamp()
    );
    let result = ssh(host, &command, Some(output.into()));
    let is_complete = tar.wait()?.success();
    result?;
    if !is_complete {
        let mut reason = String::new();
        if let Some(mut errors) = tar.stderr.take() {
            errors.read_to_string(&mut reason)?;
        }
        bail!("The files could not be sent: {}", reason.trim());
    }
    Ok(())
}

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_cannot_become_commands() {
        let parse = |text: &str| Destination::parse(text).ok();
        assert_eq!(
            parse("me@host:servers/pack"),
            Some(Destination::Ssh {
                host: "me@host".into(),
                folder: "servers/pack".into()
            })
        );
        assert!(matches!(parse("/srv/pack"), Some(Destination::Folder(_))));
        for wrong in [
            "-oProxyCommand=x:a",
            "host:",
            "host:/",
            "host:~",
            "a b:c",
            "pack",
        ] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
        assert_eq!(quote("a'b"), r"'a'\''b'");
    }

    #[test]
    fn a_changed_list_cannot_reach_other_files() {
        let list = read_list("aa mods/a.jar\nbb ../../etc/passwd\ncc /etc/passwd\n");
        assert_eq!(list.keys().collect::<Vec<_>>(), ["mods/a.jar"]);
    }
}
