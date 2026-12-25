use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use gpui_kit::component::diff::DiffFile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Modified,
    Added,
    Deleted,
    Conflict,
}

impl Status {
    pub fn letter(self) -> &'static str {
        match self {
            Status::Modified => "M",
            Status::Added => "A",
            Status::Deleted => "D",
            Status::Conflict => "!",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub status: Status,
    pub tracked: bool,
}

/// Runs the `git` executable, to honor the user's configuration, credentials
/// and hooks.
#[derive(Clone)]
pub struct Repository {
    root: PathBuf,
}

impl Repository {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    fn git(&self, args: &[&str], accepted_codes: &[i32]) -> Result<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .output()
            .context("cannot run git: is it installed?")?;
        if !output
            .status
            .code()
            .is_some_and(|code| accepted_codes.contains(&code))
        {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn branch(&self) -> Result<String> {
        Ok(self
            .git(&["rev-parse", "--abbrev-ref", "HEAD"], &[0])?
            .trim()
            .to_owned())
    }

    pub fn changes(&self) -> Result<Vec<Change>> {
        let args = ["status", "--porcelain=v1", "-z", "--untracked-files=all"];
        Ok(parse_status(&self.git(&args, &[0])?))
    }

    pub fn diff(&self, change: &Change) -> Result<Vec<DiffFile>> {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
        args.extend(["--src-prefix=a/", "--dst-prefix=b/"]);
        if change.tracked {
            args.extend(["HEAD", "--", &change.path]);
        } else {
            args.extend(["--no-index", "--", "/dev/null", &change.path]);
        }
        // `--no-index` exits with 1 when it finds differences.
        let patch = self.git(&args, &[0, 1])?;
        DiffFile::parse(&patch).map_err(|error| anyhow::anyhow!("{error}"))
    }

    pub fn resolve(&self, path: &str, text: &str) -> Result<()> {
        std::fs::write(self.root.join(path), text)?;
        self.git(&["add", "--", path], &[0])?;
        Ok(())
    }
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
