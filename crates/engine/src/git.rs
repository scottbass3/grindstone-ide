//! Versions of the project, through the `git` program.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, bail};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    edit,
    pack::{self, Lock, Manifest},
    paths,
    project::{LOCK, MANIFEST},
};

const MERGED: &str = "Combine my changes with the team's";

#[derive(Clone)]
pub struct Repository {
    root: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Added,
    Modified,
    Deleted,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub status: Status,
    pub tracked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedVersion {
    pub id: String,
    pub author: String,
    pub date: String,
    pub message: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Update {
    /// Nothing new on the shared repository.
    Nothing,
    /// Versions received.
    Received(usize),
    /// Files that both sides changed and that need a choice.
    Conflicts(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub is_current: bool,
    /// On this computer, and not only on the shared repository.
    pub is_local: bool,
    pub author: String,
    pub date: String,
}

/// What both sides changed in the list of mods, or in the settings of the pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackConflict {
    /// To be given back with the choice.
    pub key: String,
    pub name: String,
    pub mine: String,
    pub theirs: String,
}

/// Before the keys of conflicts that are not mods.
const SETTING: &str = "setting:";
const NOTE: &str = "note:";

fn command() -> Command {
    let mut command = Command::new("git");
    command
        .stdin(Stdio::null())
        // Messages are read by this module.
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

fn run(command: &mut Command, accepted: &[i32]) -> Result<Vec<u8>> {
    let output = command.output().context("git is not installed")?;
    if !output
        .status
        .code()
        .is_some_and(|code| accepted.contains(&code))
    {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("{}", explain(error.trim()));
    }
    Ok(output.stdout)
}

/// The usual failures, in words that do not require knowing git.
fn explain(error: &str) -> String {
    let known = [
        (
            "Please tell me who you are",
            "Git does not know your name yet: set it with \"git config --global user.name\" and \"user.email\"",
        ),
        (
            "could not read Username",
            "The shared repository asks for an account: sign in with your git tools, or use an SSH address",
        ),
        (
            "Permission denied (publickey",
            "The shared repository refused your SSH key",
        ),
        (
            "Could not resolve host",
            "The shared repository cannot be reached: check your connection",
        ),
        (
            "Repository not found",
            "The shared repository was not found, or your account cannot see it",
        ),
        (
            "No configured push destination",
            "This project has no shared repository yet",
        ),
    ];
    known
        .iter()
        .find(|(text, _)| error.contains(text))
        .map_or_else(|| error.to_owned(), |(_, message)| (*message).to_owned())
}

/// Copies a shared project into a new folder.
pub fn clone(address: &str, folder: &Path) -> Result<Repository> {
    if fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some()) {
        bail!("{} is not empty", folder.display());
    }
    run(
        command()
            .args(["clone", "--quiet", "--"])
            .arg(address)
            .arg(folder),
        &[0],
    )?;
    let repository = Repository::new(folder);
    let checked = repository.check_out_only_branch().and_then(|()| {
        if !folder.join(MANIFEST).exists() {
            bail!("There is no Grindstone project at this address");
        }
        Ok(())
    });
    if let Err(error) = checked {
        // Otherwise, trying again would fail because the folder is not empty.
        fs::remove_dir_all(folder)?;
        return Err(error);
    }
    Ok(repository)
}

/// Patch between two files that may not exist, outside of any repository.
pub fn compare(before: &Path, after: &Path) -> Result<String> {
    let existing = |path: &Path| {
        if path.exists() {
            path.to_owned()
        } else {
            PathBuf::from("/dev/null")
        }
    };
    let mut command = command();
    command
        .args([
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-index",
        ])
        .args(["--src-prefix=a/", "--dst-prefix=b/", "--"])
        .arg(existing(before))
        .arg(existing(after));
    let patch = run(&mut command, &[0, 1])?;
    Ok(String::from_utf8_lossy(&patch).into_owned())
}

impl Repository {
    /// Git leaves the folder empty when the default branch of the shared repository
    /// has another name than the one that was sent there.
    fn check_out_only_branch(&self) -> Result<()> {
        if self
            .git(&["rev-parse", "--quiet", "--verify", "HEAD"])
            .is_ok()
        {
            return Ok(());
        }
        let branches = self.line(&[
            "for-each-ref",
            "--format=%(refname:lstrip=3)",
            "refs/remotes/origin",
        ])?;
        let mut branches = branches.lines().filter(|name| *name != "HEAD");
        if let (Some(branch), None) = (branches.next(), branches.next()) {
            self.git(&["checkout", "--quiet", branch])?;
        }
        Ok(())
    }

    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
        }
    }

    fn git<A: AsRef<OsStr>>(&self, arguments: &[A]) -> Result<Vec<u8>> {
        self.git_accepting(arguments, &[0])
    }

    fn git_accepting<A: AsRef<OsStr>>(&self, arguments: &[A], codes: &[i32]) -> Result<Vec<u8>> {
        let mut command = command();
        // Paths are given as they are, never as patterns.
        // The result of a variant is a folder inside the project, but not a part of it.
        if let Some(parent) = self.root.parent() {
            command.env("GIT_CEILING_DIRECTORIES", parent);
        }
        command
            .arg("--literal-pathspecs")
            .arg("-C")
            .arg(&self.root)
            .args(arguments);
        run(&mut command, codes)
    }

    fn line<A: AsRef<OsStr>>(&self, arguments: &[A]) -> Result<String> {
        let output = self.git(arguments)?;
        Ok(String::from_utf8_lossy(&output).trim().to_owned())
    }

    pub fn exists(&self) -> bool {
        self.root.join(".git").exists()
    }

    pub fn init(&self) -> Result<()> {
        self.git(&["init", "--quiet", "--initial-branch=main"])?;
        Ok(())
    }

    pub fn branch(&self) -> Result<String> {
        self.line(&["branch", "--show-current"])
    }

    pub fn changes(&self) -> Result<Vec<Change>> {
        let arguments = ["status", "--porcelain=v1", "-z", "--untracked-files=all"];
        Ok(parse_status(&String::from_utf8_lossy(
            &self.git(&arguments)?,
        )))
    }

    /// Patch of one file since the last saved version.
    pub fn patch(&self, change: &Change) -> Result<String> {
        let mut arguments = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
        arguments.extend(["--src-prefix=a/", "--dst-prefix=b/"]);
        if change.tracked {
            arguments.extend(["HEAD", "--", &change.path]);
        } else {
            arguments.extend(["--no-index", "--", "/dev/null", &change.path]);
        }
        // `--no-index` exits with 1 when it finds differences.
        let patch = self.git_accepting(&arguments, &[0, 1])?;
        Ok(String::from_utf8_lossy(&patch).into_owned())
    }

    /// Content of a file in a version, or in one side of a conflict (`:1`, `:2`, `:3`).
    pub fn show(&self, version: &str, path: &str) -> Option<Vec<u8>> {
        self.git(&["show", &format!("{version}:{path}")]).ok()
    }

    /// Saves every change as a new version.
    pub fn save(&self, message: &str) -> Result<()> {
        if message.trim().is_empty() {
            bail!("Describe this version in a few words first");
        }
        let changes = self.changes()?;
        if let Some(conflict) = changes.iter().find(|c| c.status == Status::Conflict) {
            bail!("Resolve the conflict in {} first", conflict.path);
        }
        if changes.is_empty() && !self.is_merging() {
            bail!("There is nothing new to save");
        }
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "-m", message.trim()])?;
        Ok(())
    }

    /// Puts files back as they were in the last saved version.
    pub fn restore(&self, change: &Change) -> Result<()> {
        if change.status == Status::Conflict {
            bail!("Resolve the conflict in {} first", change.path);
        }
        if self.show("HEAD", &change.path).is_some() {
            self.git(&["checkout", "--quiet", "HEAD", "--", &change.path])?;
        } else {
            self.git(&[
                "rm",
                "--quiet",
                "--cached",
                "--ignore-unmatch",
                "--",
                &change.path,
            ])?;
            fs::remove_file(self.root.join(paths::safe(&change.path)?))?;
        }
        Ok(())
    }

    pub fn history(&self, count: usize) -> Result<Vec<SavedVersion>> {
        let count = format!("-{count}");
        let output = self.git(&[
            "log",
            &count,
            "-z",
            "--date=short",
            "--format=%H%x1f%an%x1f%ad%x1f%s",
        ])?;
        Ok(String::from_utf8_lossy(&output)
            .split('\0')
            .filter_map(|line| {
                let mut fields = line.split('\x1f').map(str::to_owned);
                Some(SavedVersion {
                    id: fields.next()?,
                    author: fields.next()?,
                    date: fields.next()?,
                    message: fields.next()?,
                })
            })
            .collect())
    }

    /// Published versions that led to this one, the last one first.
    pub fn marks(&self) -> Vec<String> {
        let arguments = ["tag", "--merged", "HEAD", "--sort=-creatordate"];
        let names = self.line(&arguments).unwrap_or_default();
        names.lines().map(str::to_owned).collect()
    }

    /// Remembers that this state was published. Returns whether the mark is new.
    pub fn mark(&self, name: &str) -> Result<bool> {
        let reference = format!("refs/tags/{name}");
        if self
            .git(&["rev-parse", "--quiet", "--verify", &reference])
            .is_ok()
        {
            return Ok(false);
        }
        self.git(&["tag", "--", name])?;
        Ok(true)
    }

    /// Saved versions that changed a file, the last one first.
    pub fn versions_of(&self, path: &str) -> Vec<String> {
        let found = self.line(&["log", "--first-parent", "--format=%H", "--", path]);
        found
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn remote(&self) -> Option<String> {
        self.line(&["remote", "get-url", "origin"]).ok()
    }

    pub fn set_remote(&self, address: &str) -> Result<()> {
        let address = address.trim();
        if address.is_empty() || address.starts_with('-') {
            bail!("This is not the address of a repository");
        }
        let action = match self.remote() {
            Some(_) => "set-url",
            None => "add",
        };
        self.git(&["remote", action, "origin", address])?;
        Ok(())
    }

    fn upstream(&self) -> Result<Option<String>> {
        let name = format!("origin/{}", self.branch()?);
        let exists = self
            .git(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/remotes/{name}"),
            ])
            .is_ok();
        Ok(exists.then_some(name))
    }

    /// Versions to share, and versions to get according to the last contact.
    pub fn distance(&self) -> Result<(usize, usize)> {
        let count = |range: &str| -> Result<usize> {
            Ok(self.line(&["rev-list", "--count", range])?.parse()?)
        };
        match self.upstream()? {
            Some(upstream) => Ok((
                count(&format!("{upstream}..HEAD"))?,
                count(&format!("HEAD..{upstream}"))?,
            )),
            None => Ok((count("HEAD")?, 0)),
        }
    }

    pub fn is_merging(&self) -> bool {
        self.git(&["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])
            .is_ok()
    }

    /// Receives the versions of the team and merges them.
    pub fn get(&self) -> Result<Update> {
        if self.remote().is_none() {
            bail!("This project has no shared repository yet");
        }
        if self.is_merging() {
            bail!("Finish the current merge first");
        }
        if !self.changes()?.is_empty() {
            bail!("Save a version of your changes before getting those of the team");
        }
        self.fetch()?;
        let Some(upstream) = self.upstream()? else {
            return Ok(Update::Nothing);
        };
        self.merge(&upstream, MERGED)
    }

    /// Contacts the shared repository. Nothing changes in the project.
    pub fn fetch(&self) -> Result<()> {
        self.git(&["fetch", "--quiet", "--prune", "origin"])?;
        Ok(())
    }

    /// Like `fetch`, for when nobody waits for it: never asks for a password.
    pub fn look(&self) -> Result<()> {
        let mut command = command();
        command
            .env("SSH_ASKPASS_REQUIRE", "never")
            .env("GIT_ASKPASS", "true")
            .env("GCM_INTERACTIVE", "never");
        let has_own_ssh = std::env::var_os("GIT_SSH_COMMAND").is_some()
            || std::env::var_os("GIT_SSH").is_some()
            || self.line(&["config", "core.sshCommand"]).is_ok();
        if !has_own_ssh {
            command.env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
        }
        command
            .arg("-C")
            .arg(&self.root)
            .args(["fetch", "--quiet", "--prune", "origin"]);
        run(&mut command, &[0])?;
        Ok(())
    }

    /// Version just before another one, to be compared with it.
    pub fn before(&self, version: &str) -> String {
        /// Known by git without having been saved.
        const NOTHING: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
        self.line(&["rev-parse", "--verify", "--quiet", &format!("{version}^")])
            .unwrap_or_else(|_| NOTHING.to_owned())
    }

    /// Identifier of the last saved version.
    pub fn head(&self) -> Result<String> {
        self.line(&["rev-parse", "HEAD"])
    }

    /// Files that the team changed since the last version in common, with their author.
    pub fn incoming(&self) -> Result<BTreeMap<String, String>> {
        let Some(upstream) = self.upstream()? else {
            return Ok(BTreeMap::new());
        };
        let output = self.git(&[
            "log",
            "--reverse",
            "--no-merges",
            "--name-only",
            "-z",
            "--format=%x1e%an%x1f",
            &format!("HEAD..{upstream}"),
        ])?;
        let mut files = BTreeMap::new();
        for version in String::from_utf8_lossy(&output).split('\x1e').skip(1) {
            let Some((author, paths)) = version.split_once('\x1f') else {
                continue;
            };
            for path in paths.split('\0').map(|path| path.trim_matches('\n')) {
                if !path.is_empty() {
                    files.insert(path.to_owned(), author.to_owned());
                }
            }
        }
        Ok(files)
    }

    pub fn branches(&self) -> Result<Vec<Branch>> {
        let current = self.branch()?;
        let output = self.line(&[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%1f%(authorname)%1f%(committerdate:short)",
            "refs/heads",
            "refs/remotes/origin",
        ])?;
        let mut branches: Vec<Branch> = Vec::new();
        for line in output.lines() {
            let mut fields = line.split('\x1f');
            let (Some(reference), Some(author), Some(date)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let local = reference.strip_prefix("refs/heads/");
            let Some(name) = local.or(reference.strip_prefix("refs/remotes/origin/")) else {
                continue;
            };
            if name == "HEAD" {
                continue;
            }
            match branches.iter_mut().find(|known| known.name == name) {
                Some(known) => known.is_local |= local.is_some(),
                None => branches.push(Branch {
                    name: name.to_owned(),
                    is_current: name == current,
                    is_local: local.is_some(),
                    author: author.to_owned(),
                    date: date.to_owned(),
                }),
            }
        }
        branches.sort_by_key(|branch| !branch.is_current);
        Ok(branches)
    }

    /// The most recent of the local branch and the shared one.
    pub fn tip(&self, branch: &str) -> Result<String> {
        let (local, shared) = (
            format!("refs/heads/{branch}"),
            format!("refs/remotes/origin/{branch}"),
        );
        let exists = |name: &str| {
            self.git(&["rev-parse", "--verify", "--quiet", name])
                .is_ok()
        };
        Ok(match (exists(&local), exists(&shared)) {
            (true, true) => {
                let behind = self.line(&["rev-list", "--count", &format!("{shared}..{local}")])?;
                if behind == "0" { shared } else { local }
            }
            (true, false) => local,
            (false, true) => shared,
            (false, false) => bail!("There is no branch named {branch}"),
        })
    }

    /// Starts a branch from the current version. Unsaved changes follow.
    pub fn create_branch(&self, name: &str) -> Result<String> {
        let name = pack::slug(name);
        if name.is_empty() {
            bail!("Give this branch a name");
        }
        if self.tip(&name).is_ok() {
            bail!("There is already a branch named {name}");
        }
        self.git(&["checkout", "--quiet", "-b", &name])?;
        Ok(name)
    }

    fn need_saved(&self, action: &str) -> Result<()> {
        if self.is_merging() {
            bail!("Finish the current merge first");
        }
        if !self.changes()?.is_empty() {
            bail!("Save a version of your changes before {action}");
        }
        Ok(())
    }

    pub fn switch(&self, branch: &str) -> Result<()> {
        self.need_saved("changing branch")?;
        self.tip(branch)?;
        self.git(&["checkout", "--quiet", branch])
            .map_err(|error| {
                if error.to_string().contains("already") {
                    anyhow::anyhow!("The branch {branch} is open in its own folder, to be tried")
                } else {
                    error
                }
            })?;
        Ok(())
    }

    /// Brings the versions of another branch into the current one.
    pub fn combine(&self, branch: &str) -> Result<Update> {
        self.need_saved("combining branches")?;
        let tip = self.tip(branch)?;
        self.merge(&tip, &format!("Bring in the branch {branch}"))
    }

    /// Opens a branch in a folder of its own, next to the current work.
    pub fn open_aside(&self, branch: &str, folder: &Path) -> Result<()> {
        self.tip(branch)?;
        self.git(&["worktree", "prune"])?;
        if folder.join(MANIFEST).exists() {
            return Ok(());
        }
        let folder = folder.to_string_lossy().into_owned();
        self.git(&["worktree", "add", "--quiet", &folder, branch])
            .map_err(|error| {
                if error.to_string().contains("already") {
                    anyhow::anyhow!("The branch {branch} is the one you are working on")
                } else {
                    error
                }
            })?;
        Ok(())
    }

    /// Deletes a folder made by `open_aside`. Its branch stays.
    pub fn close_aside(&self, folder: &Path) -> Result<()> {
        let other = Self::new(folder);
        if !other.changes()?.is_empty() {
            bail!("This copy has changes that were not saved");
        }
        // The state of the IDE is ignored by git, which would refuse to delete it.
        self.git(&["worktree", "remove", "--force", &folder.to_string_lossy()])?;
        Ok(())
    }

    /// Folder of the project itself, when this one was made to try a branch.
    pub fn main_folder(&self) -> Result<PathBuf> {
        let common = self.line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let folder = Path::new(&common).parent();
        Ok(folder.context("no project folder")?.to_owned())
    }

    /// Last version in common with another one.
    pub fn common(&self, other: &str) -> Result<String> {
        self.line(&["merge-base", "HEAD", other])
    }

    /// Files that differ between two versions, or with the project's folder now.
    pub fn changed_between(&self, before: &str, after: Option<&str>) -> Result<Vec<Change>> {
        let mut arguments = vec!["diff", "--name-status", "--no-renames", "-z", before];
        arguments.extend(after);
        arguments.push("--");
        let output = self.git(&arguments)?;
        let output = String::from_utf8_lossy(&output).into_owned();
        let mut fields = output.split('\0');
        let mut changes = Vec::new();
        while let (Some(code), Some(path)) = (fields.next(), fields.next()) {
            changes.push(Change {
                path: path.to_owned(),
                status: match code {
                    "A" => Status::Added,
                    "D" => Status::Deleted,
                    "U" => Status::Conflict,
                    _ => Status::Modified,
                },
                tracked: true,
            });
        }
        if after.is_none() {
            changes.extend(self.changes()?.into_iter().filter(|change| !change.tracked));
        }
        Ok(changes)
    }

    /// Patch of one file between two versions, or with the project's folder now.
    pub fn patch_between(&self, before: &str, after: Option<&str>, path: &str) -> Result<String> {
        let mut arguments = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
        arguments.extend(["--src-prefix=a/", "--dst-prefix=b/", before]);
        arguments.extend(after);
        arguments.extend(["--", path]);
        Ok(String::from_utf8_lossy(&self.git(&arguments)?).into_owned())
    }

    fn merge(&self, other: &str, message: &str) -> Result<Update> {
        let received = self.line(&["rev-list", "--count", &format!("HEAD..{other}")])?;
        let received: usize = received.parse()?;
        if received == 0 {
            return Ok(Update::Nothing);
        }
        self.git_accepting(&["merge", "--quiet", "-m", message, other], &[0, 1])?;
        if !self.is_merging() {
            return Ok(Update::Received(received));
        }
        for path in self.conflicts()? {
            if let Some(merged) = self.merge_file(&path) {
                paths::write(&self.root.join(paths::safe(&path)?), merged)?;
                self.git(&["add", "--", &path])?;
            }
        }
        let conflicts = self.conflicts()?;
        if !conflicts.is_empty() {
            return Ok(Update::Conflicts(conflicts));
        }
        self.finish_merge()?;
        Ok(Update::Received(received))
    }

    /// The three sides of a file in conflict: common version, mine, and the team's.
    fn sides<T>(&self, path: &str, parse: impl Fn(&str) -> Result<T>) -> Result<[T; 3]> {
        let read = |side: &str| {
            let bytes = self
                .show(side, path)
                // Not in conflict: only this version matters.
                .or_else(|| self.show(":0", path))
                .with_context(|| format!("{path} cannot be read"))?;
            parse(&String::from_utf8(bytes)?)
        };
        if self.show(":1", path).is_some() {
            return Ok([read(":1")?, read(":2")?, read(":3")?]);
        }
        // Git already combined it, line by line.
        let version = |name: &str| {
            let bytes = self
                .show(name, path)
                .with_context(|| format!("{path} cannot be read"))?;
            parse(&String::from_utf8(bytes)?)
        };
        let base = self.line(&["merge-base", "HEAD", "MERGE_HEAD"])?;
        Ok([version(&base)?, version("HEAD")?, version("MERGE_HEAD")?])
    }

    fn merged_pack(&self, choices: &BTreeMap<String, bool>) -> Result<MergedPack> {
        let manifests = self.sides(MANIFEST, Manifest::parse)?;
        let locks = self.sides(LOCK, Lock::parse)?;
        Ok(MergedPack::new(manifests, locks, choices))
    }

    pub fn has_pack_conflict(&self) -> Result<bool> {
        let conflicts = self.conflicts()?;
        Ok(conflicts
            .iter()
            .any(|path| path == MANIFEST || path == LOCK))
    }

    /// What is left to choose in the list of mods, mod by mod.
    pub fn pack_conflicts(&self, choices: &BTreeMap<String, bool>) -> Result<Vec<PackConflict>> {
        Ok(self.merged_pack(choices)?.conflicts)
    }

    /// Writes the list of mods once everything is chosen: `true` keeps mine.
    pub fn settle_pack(&self, choices: &BTreeMap<String, bool>) -> Result<()> {
        let merged = self.merged_pack(choices)?;
        if let Some(conflict) = merged.conflicts.first() {
            bail!("Choose what to do with {} first", conflict.name);
        }
        self.resolve(MANIFEST, &toml::to_string(&merged.manifest)?)?;
        self.resolve(LOCK, &merged.lock.text()?)
    }

    pub fn conflicts(&self) -> Result<Vec<String>> {
        Ok(self
            .changes()?
            .into_iter()
            .filter(|change| change.status == Status::Conflict)
            .map(|change| change.path)
            .collect())
    }

    /// Merges mod by mod or key by key what git merges line by line.
    fn merge_file(&self, path: &str) -> Option<String> {
        let sides = [":1", ":2", ":3"].map(|side| self.show(side, path));
        let [Some(base), Some(ours), Some(theirs)] = sides else {
            return None;
        };
        let text = |bytes| String::from_utf8(bytes).ok();
        match path {
            MANIFEST => {
                let [base, ours, theirs] =
                    [base, ours, theirs].map(|bytes| Manifest::parse(&text(bytes)?).ok());
                merge_manifests(&base?, &ours?, &theirs?).and_then(|m| toml::to_string(&m).ok())
            }
            LOCK => {
                let [base, ours, theirs] =
                    [base, ours, theirs].map(|bytes| Lock::parse(&text(bytes)?).ok());
                let (base, mut ours, theirs) = (base?, ours?, theirs?);
                ours.files = pack::merge(&base.files, &ours.files, &theirs.files).ok()?;
                ours.text().ok()
            }
            _ => edit::merge(path, &base, &ours, &theirs),
        }
    }

    /// Writes the result of a conflict solved by the user.
    pub fn resolve(&self, path: &str, text: &str) -> Result<()> {
        paths::write(&self.root.join(paths::safe(path)?), text)?;
        self.git(&["add", "--", path])?;
        Ok(())
    }

    /// Keeps one whole side of a conflict.
    pub fn choose(&self, path: &str, mine: bool) -> Result<()> {
        let side = if mine { ":2" } else { ":3" };
        let target = self.root.join(paths::safe(path)?);
        match self.show(side, path) {
            Some(bytes) => {
                paths::write(&target, bytes)?;
                self.git(&["add", "--", path])?;
            }
            // This side deleted the file.
            None => {
                self.git(&["rm", "--quiet", "--force", "--ignore-unmatch", "--", path])?;
            }
        }
        Ok(())
    }

    pub fn finish_merge(&self) -> Result<()> {
        if !self.is_merging() {
            bail!("There is no merge to finish");
        }
        if let Some(path) = self.conflicts()?.first() {
            bail!("Resolve the conflict in {path} first");
        }
        // Git prepared the message when the merge began.
        self.git(&["commit", "--quiet", "--no-edit", "--cleanup=strip"])?;
        Ok(())
    }

    /// Goes back to the last version saved before getting those of the team.
    pub fn cancel_merge(&self) -> Result<()> {
        self.git(&["merge", "--abort"])?;
        Ok(())
    }

    /// Sends the saved versions. Those of the team are received first.
    pub fn share(&self) -> Result<Update> {
        let update = self.get()?;
        if matches!(update, Update::Conflicts(_)) {
            return Ok(update);
        }
        let branch = self.branch()?;
        self.git(&["push", "--quiet", "--set-upstream", "origin", &branch])?;
        Ok(update)
    }
}

struct MergedPack {
    manifest: Manifest,
    lock: Lock,
    conflicts: Vec<PackConflict>,
}

impl MergedPack {
    fn new(
        [base, ours, theirs]: [Manifest; 3],
        [lock_base, lock_ours, lock_theirs]: [Lock; 3],
        choices: &BTreeMap<String, bool>,
    ) -> Self {
        let mut conflicts = Vec::new();
        // A mod is settled in both files at once, for them to stay consistent.
        let (mods, mut keys) = pack::merge_choosing(&base.mods, &ours.mods, &theirs.mods, choices);
        let (files, others) = pack::merge_choosing(
            &lock_base.files,
            &lock_ours.files,
            &lock_theirs.files,
            choices,
        );
        keys.extend(others);
        for key in keys.into_iter().collect::<BTreeSet<String>>() {
            let side = |manifest: &Manifest, lock: &Lock| {
                let before = (base.mods.get(&key), lock_base.files.get(&key));
                describe_mod(before, (manifest.mods.get(&key), lock.files.get(&key)))
            };
            let entry = [&ours, &theirs, &base]
                .into_iter()
                .find_map(|manifest| manifest.mods.get(&key));
            conflicts.push(PackConflict {
                name: entry.map_or_else(|| key.clone(), |entry| entry.name.clone()),
                mine: side(&ours, &lock_ours),
                theirs: side(&theirs, &lock_theirs),
                key,
            });
        }

        let mut choose = |name: &str, label: &str, values: [&str; 3]| -> bool {
            let [base, mine, other] = values;
            let key = format!("{SETTING}{name}");
            if other == base || other == mine {
                return true;
            }
            if mine == base {
                return false;
            }
            choices.get(&key).copied().unwrap_or_else(|| {
                conflicts.push(PackConflict {
                    key,
                    name: label.to_owned(),
                    mine: format!("set it to {mine}"),
                    theirs: format!("set it to {other}"),
                });
                true
            })
        };
        let mut manifest = ours.clone();
        macro_rules! setting {
            ($field:ident, $label:literal) => {{
                let values = [&base, &ours, &theirs].map(|side| side.$field.to_string());
                let values = [&values[0], &values[1], &values[2]].map(String::as_str);
                if !choose(stringify!($field), $label, values) {
                    manifest.$field = theirs.$field.clone();
                }
            }};
        }
        setting!(name, "Name of the pack");
        setting!(version, "Version of the pack");
        setting!(minecraft, "Minecraft version");
        setting!(loader, "Mod loader");
        setting!(loader_version, "Mod loader version");
        setting!(memory, "Memory");
        setting!(publish, "Where the pack is published");

        let notes: BTreeMap<String, bool> = choices
            .iter()
            .filter_map(|(key, mine)| Some((key.strip_prefix(NOTE)?.to_owned(), *mine)))
            .collect();
        let (merged, left) = pack::merge_choosing(&base.notes, &ours.notes, &theirs.notes, &notes);
        for path in left.into_iter().collect::<BTreeSet<String>>() {
            let side = |manifest: &Manifest| match manifest.notes.get(&path) {
                Some(note) => format!("wrote \"{note}\""),
                None => "removed it".to_owned(),
            };
            conflicts.push(PackConflict {
                key: format!("{NOTE}{path}"),
                name: format!("Note about {path}"),
                mine: side(&ours),
                theirs: side(&theirs),
            });
        }
        manifest.notes = merged;
        manifest.mods = mods;
        Self {
            manifest,
            lock: Lock { files, ..lock_ours },
            conflicts,
        }
    }
}

type ModState<'a> = (Option<&'a pack::Entry>, Option<&'a pack::File>);

/// What one side did to a mod, as the end of a sentence.
fn describe_mod(before: ModState, after: ModState) -> String {
    let file = |state: ModState| state.1.map(|file| file.file_name().to_owned());
    match (before.0, after.0) {
        (Some(_), None) => "removed it".into(),
        (None, None) => "did not add it".into(),
        (None, Some(_)) => format!("added {}", file(after).unwrap_or_default()),
        (Some(old), Some(new)) => {
            let mut changes = Vec::new();
            if file(before) != file(after) || before.1 != after.1 {
                changes.push(format!("changed it to {}", file(after).unwrap_or_default()));
            }
            if old.disabled != new.disabled {
                let state = if new.disabled { "disabled" } else { "enabled" };
                changes.push(format!("{state} it"));
            }
            if old.note != new.note {
                changes.push(match &new.note {
                    Some(note) => format!("noted \"{note}\""),
                    None => "removed its note".into(),
                });
            }
            if (old.side, old.optional) != (new.side, new.optional) {
                changes.push("changed where it is needed".into());
            }
            if old.permission != new.permission {
                changes.push("changed the right to distribute it".into());
            }
            if old.name != new.name {
                changes.push(format!("renamed it {}", new.name));
            }
            if changes.is_empty() {
                changes.push("did not change it".into());
            }
            changes.join(" and ")
        }
    }
}

fn merge_manifests(base: &Manifest, ours: &Manifest, theirs: &Manifest) -> Option<Manifest> {
    fn value<T: Serialize + DeserializeOwned>(base: &T, ours: &T, theirs: &T) -> Option<T> {
        let [base, mine, other] = [base, ours, theirs].map(|v| serde_json::to_string(v).ok());
        let chosen = if other == base || other == mine {
            mine
        } else if mine == base {
            other
        } else {
            return None;
        };
        serde_json::from_str(&chosen?).ok()
    }
    Some(Manifest {
        name: value(&base.name, &ours.name, &theirs.name)?,
        version: value(&base.version, &ours.version, &theirs.version)?,
        minecraft: value(&base.minecraft, &ours.minecraft, &theirs.minecraft)?,
        loader: value(&base.loader, &ours.loader, &theirs.loader)?,
        loader_version: value(
            &base.loader_version,
            &ours.loader_version,
            &theirs.loader_version,
        )?,
        memory: value(&base.memory, &ours.memory, &theirs.memory)?,
        origin: value(&base.origin, &ours.origin, &theirs.origin)?,
        publish: value(&base.publish, &ours.publish, &theirs.publish)?,
        mods: pack::merge(&base.mods, &ours.mods, &theirs.mods).ok()?,
        notes: pack::merge(&base.notes, &ours.notes, &theirs.notes).ok()?,
    })
}

fn parse_status(output: &str) -> Vec<Change> {
    let mut fields = output.split('\0').filter(|field| !field.is_empty());
    let mut changes = Vec::new();
    while let Some(field) = fields.next() {
        let (Some(code), Some(path)) = (field.get(..2), field.get(3..)) else {
            continue;
        };
        // A rename is followed by the old path in its own field.
        if code.contains('R') || code.contains('C') {
            fields.next();
        }
        let status = match code {
            "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU" => Status::Conflict,
            "??" => Status::Added,
            _ if code.contains('D') => Status::Deleted,
            _ if code.contains('A') => Status::Added,
            _ => Status::Modified,
        };
        changes.push(Change {
            path: path.to_owned(),
            status,
            tracked: code != "??",
        });
    }
    changes.sort_by_key(|change| (change.status != Status::Conflict, change.path.clone()));
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_conflicts_renames_and_spaces() {
        let parsed = parse_status("UU b.js\0 M a b.toml\0R  new.js\0old.js\0?? é.json\0 D x.cfg\0");
        let summary: Vec<_> = parsed
            .iter()
            .map(|c| (c.path.as_str(), c.status, c.tracked))
            .collect();
        assert_eq!(
            summary,
            [
                ("b.js", Status::Conflict, true),
                ("a b.toml", Status::Modified, true),
                ("new.js", Status::Modified, true),
                ("x.cfg", Status::Deleted, true),
                ("é.json", Status::Added, false),
            ]
        );
    }
}
