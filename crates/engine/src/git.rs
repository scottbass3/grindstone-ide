//! Versions of the project, through the `git` program.

use std::{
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
        self.git(&["fetch", "--quiet", "origin"])?;
        let Some(upstream) = self.upstream()? else {
            return Ok(Update::Nothing);
        };
        let (_, received) = self.distance()?;
        if received == 0 {
            return Ok(Update::Nothing);
        }
        self.git_accepting(&["merge", "--quiet", "-m", MERGED, &upstream], &[0, 1])?;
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
        self.git(&["commit", "--quiet", "-m", MERGED])?;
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
        mods: pack::merge(&base.mods, &ours.mods, &theirs.mods).ok()?,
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
