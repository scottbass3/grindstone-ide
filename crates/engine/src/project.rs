//! A modpack project: a folder tracked by git, from which the instance is built.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::{
    pack::{File, Lock, Manifest},
    paths,
    store::Store,
};

pub const MANIFEST: &str = "pack.toml";
pub const LOCK: &str = "pack.lock";
const RULES: &str = "rules.toml";

#[derive(Clone)]
pub struct Project {
    pub root: PathBuf,
    pub manifest: Manifest,
    pub lock: Lock,
    pub rules: Rules,
    pub local: Local,
}

/// Files of the instance that never belong to the project, shared with the team.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// Exact paths, folders ending with `/`, or names with one `*`.
    pub ignored: Vec<String>,
}

/// State of this computer, ignored by git.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Local {
    pub prism: Option<PathBuf>,
    pub instance: Option<String>,
}

impl Rules {
    pub fn ignores(&self, path: &str) -> bool {
        self.ignored.iter().any(|rule| {
            if rule.ends_with('/') {
                return path.starts_with(rule.as_str());
            }
            // Without a folder, a rule applies to file names anywhere.
            let target = if rule.contains('/') {
                path
            } else {
                path.rsplit('/').next().unwrap_or(path)
            };
            match rule.split_once('*') {
                Some((start, end)) => {
                    target.len() >= start.len() + end.len()
                        && target.starts_with(start)
                        && target.ends_with(end)
                }
                None => target == rule,
            }
        })
    }
}

/// Relative paths of the files in a folder, with `/` on every system.
pub fn files(root: &Path) -> Vec<String> {
    let mut found: Vec<String> = WalkDir::new(root)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name();
            entry.depth() == 0 || (name != ".git" && name != ".probe" && name != ".probe.new")
        })
        .flatten()
        // Links are left out: they could lead outside of the folder.
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| {
            Some(
                entry
                    .path()
                    .strip_prefix(root)
                    .ok()?
                    .to_str()?
                    .replace('\\', "/"),
            )
        })
        .collect();
    found.sort();
    found
}

impl Project {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("no such folder: {}", root.display()))?;
        let optional = |name: &str| fs::read_to_string(root.join(name)).unwrap_or_default();
        Ok(Self {
            manifest: Manifest::load(&root.join(MANIFEST))?,
            lock: Lock::load(&root.join(LOCK))?,
            rules: toml::from_str(&optional(RULES)).context("rules.toml cannot be read")?,
            local: toml::from_str(&optional(".ide/local.toml")).unwrap_or_default(),
            root,
        })
    }

    /// Fails if the folder already has something in it.
    pub fn create(root: &Path, manifest: Manifest, lock: Lock, rules: Rules) -> Result<Self> {
        if fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_some()) {
            bail!("{} is not empty", root.display());
        }
        fs::create_dir_all(root.join("content"))?;
        let project = Self {
            root: root.canonicalize()?,
            manifest,
            lock,
            rules,
            local: Local::default(),
        };
        project.save()?;
        project.save_rules()?;
        paths::write(
            &project.root.join(".gitignore"),
            "/.ide/\n/content/.probe/\n",
        )?;
        // Line endings belong to the mods that wrote the files.
        paths::write(&project.root.join(".gitattributes"), "* -text\n")?;
        Ok(project)
    }

    pub fn save(&self) -> Result<()> {
        self.manifest.save(&self.root.join(MANIFEST))?;
        self.lock.save(&self.root.join(LOCK))
    }

    pub fn save_rules(&self) -> Result<()> {
        let header = "# Files the game writes on its own, left out of the project.\n";
        let text = format!("{header}{}", toml::to_string_pretty(&self.rules)?);
        paths::write(&self.root.join(RULES), text)
    }

    pub fn save_local(&self) -> Result<()> {
        paths::write(
            &self.root.join(".ide/local.toml"),
            toml::to_string(&self.local)?,
        )
    }

    /// Files copied as they are into the game folder.
    pub fn content(&self) -> PathBuf {
        self.root.join("content")
    }

    pub fn state(&self) -> PathBuf {
        self.root.join(".ide")
    }

    pub fn is_enabled(&self, key: &str) -> bool {
        self.manifest
            .mods
            .get(key)
            .is_some_and(|entry| !entry.disabled)
    }

    /// Enabled files of the lock.
    pub fn enabled(&self) -> impl Iterator<Item = (&String, &File)> {
        self.lock
            .files
            .iter()
            .filter(|(key, _)| self.is_enabled(key))
    }

    /// Files that are not in the store of this computer yet.
    pub fn missing(&self, store: &Store) -> Vec<(String, File)> {
        self.enabled()
            .filter(|(_, file)| !store.has(file))
            .map(|(key, file)| (key.clone(), file.clone()))
            .collect()
    }

    /// A key for a new entry, from the mod's ID when it is known.
    pub fn free_key(&self, wanted: &str) -> String {
        let wanted = match crate::pack::slug(wanted) {
            slug if slug.is_empty() => "file".to_owned(),
            slug => slug,
        };
        let taken = |key: &String| {
            self.manifest.mods.contains_key(key) || self.lock.files.contains_key(key)
        };
        std::iter::once(wanted.clone())
            .chain((2..).map(|number| format!("{wanted}-{number}")))
            .find(|key| !taken(key))
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_cover_files_folders_and_names() {
        let rules = Rules {
            ignored: ["*.bak", "config/jei/world/", "config/a.json"]
                .map(str::to_owned)
                .into(),
        };
        for path in [
            "config/x/b.toml.bak",
            "config/jei/world/a/b",
            "config/a.json",
        ] {
            assert!(rules.ignores(path), "{path}");
        }
        for path in ["config/x/a.json", "config/jei/a", "config/a.jsonc"] {
            assert!(!rules.ignores(path), "{path}");
        }
    }
}
