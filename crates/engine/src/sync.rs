//! Keeps the project and its instance in step, without ever losing a change.
//!
//! The last synchronized state of each file is the base of a three-way
//! comparison: it tells which side changed.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    Progress, edit,
    pack::File,
    paths,
    project::{Project, files},
    store::{self, Store},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    /// Changed on both sides, in ways that cannot be merged.
    Both,
    Instance,
    Project,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    /// Inside the game folder.
    pub path: String,
    pub side: Side,
    /// What happened on that side. For [`Side::Both`], what the instance did.
    pub kind: Kind,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pushed {
    pub written: usize,
    pub removed: usize,
    /// Left alone: the instance has other changes.
    pub conflicts: Vec<String>,
    /// To be pushed once the game is closed.
    pub waiting: usize,
}

/// Jars and packs put in the instance, by path, with their SHA-512.
#[derive(Default, Serialize, Deserialize)]
struct Placed {
    files: BTreeMap<String, String>,
}

pub struct Sync<'a> {
    project: &'a Project,
    game: &'a Path,
    base: PathBuf,
}

/// The game reads these files again on `/reload` or when a world opens.
fn is_reloadable(path: &str) -> bool {
    ["kubejs/server_scripts/", "kubejs/data/"]
        .iter()
        .any(|folder| path.starts_with(folder))
}

fn read(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    let path = root.join(paths::safe(path)?);
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| path.display().to_string()),
    }
}

fn write(root: &Path, path: &str, bytes: Option<&[u8]>) -> Result<()> {
    let target = root.join(paths::safe(path)?);
    match bytes {
        Some(bytes) => paths::write(&target, bytes),
        None => match fs::remove_file(&target) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).with_context(|| target.display().to_string())
            }
            _ => Ok(()),
        },
    }
}

fn same(path: &str, a: Option<&[u8]>, b: Option<&[u8]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => edit::same(path, a, b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

fn kind(before: bool, after: bool) -> Kind {
    match (before, after) {
        (false, _) => Kind::Added,
        (_, false) => Kind::Deleted,
        _ => Kind::Modified,
    }
}

struct Versions {
    base: Option<Vec<u8>>,
    project: Option<Vec<u8>>,
    instance: Option<Vec<u8>>,
}

impl Versions {
    fn difference(&self, path: &str) -> Option<Difference> {
        let (base, project, instance) = (
            self.base.as_deref(),
            self.project.as_deref(),
            self.instance.as_deref(),
        );
        if same(path, project, instance) {
            return None;
        }
        let side = match (same(path, base, project), same(path, base, instance)) {
            (false, true) => Side::Project,
            (true, _) => Side::Instance,
            (false, false) => Side::Both,
        };
        let changed = if side == Side::Project {
            project
        } else {
            instance
        };
        Some(Difference {
            path: path.to_owned(),
            side,
            kind: kind(base.is_some(), changed.is_some()),
        })
    }
}

impl<'a> Sync<'a> {
    /// `game` is the game folder of the project's instance.
    pub fn new(project: &'a Project, game: &'a Path) -> Self {
        Self {
            base: project.state().join("base"),
            project,
            game,
        }
    }

    /// Forgets the last synchronized state, for a new instance.
    pub fn reset(&self) -> Result<()> {
        for path in [self.base.clone(), self.placed_path()] {
            if path.is_dir() {
                fs::remove_dir_all(path)?;
            } else if path.exists() {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    fn placed_path(&self) -> PathBuf {
        self.project.state().join("placed.json")
    }

    fn placed(&self) -> Placed {
        fs::read(self.placed_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn versions(&self, path: &str) -> Result<Versions> {
        Ok(Versions {
            base: read(&self.base, path)?,
            project: read(&self.project.content(), path)?,
            instance: read(self.game, path)?,
        })
    }

    /// Files known to the project, now or at the last synchronization.
    fn known(&self) -> BTreeSet<String> {
        files(&self.project.content())
            .into_iter()
            .chain(files(&self.base))
            .collect()
    }

    pub fn differences(&self) -> Result<Vec<Difference>> {
        use rayon::prelude::*;

        let known: Vec<String> = self.known().into_iter().collect();
        let mut found: Vec<Difference> = known
            .par_iter()
            .map(|path| Ok(self.versions(path)?.difference(path)))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        found.sort_by(|a, b| (a.side, &a.path).cmp(&(b.side, &b.path)));
        Ok(found)
    }

    /// Files that only the instance has, in the folders that the project uses.
    /// Mods generate most of them.
    pub fn unknown(&self) -> Vec<String> {
        let known = self.known();
        let folders: BTreeSet<&str> = known
            .iter()
            .filter_map(|path| path.split_once('/').map(|(folder, _)| folder))
            .filter(|folder| !matches!(*folder, "mods" | "shaderpacks" | "resourcepacks"))
            .collect();
        folders
            .into_iter()
            .flat_map(|folder| {
                files(&self.game.join(folder))
                    .into_iter()
                    .map(move |path| format!("{folder}/{path}"))
            })
            .filter(|path| !known.contains(path) && !self.project.rules.ignores(path))
            .collect()
    }

    /// Jars added to the instance by hand.
    pub fn unknown_mods(&self) -> Vec<String> {
        let placed = self.placed();
        let known: BTreeSet<&str> = self
            .project
            .lock
            .files
            .values()
            .map(|file| file.path.as_str())
            .collect();
        fs::read_dir(self.game.join("mods"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(".jar"))
            .map(|name| format!("mods/{name}"))
            .filter(|path| !known.contains(path.as_str()) && !placed.files.contains_key(path))
            .collect()
    }

    /// Sends the project's changes to the instance.
    pub fn push(&self, store: &Store, running: bool, progress: Progress) -> Result<Pushed> {
        let mut pushed = Pushed::default();
        self.push_files(store, running, progress, &mut pushed)?;
        for path in self.known() {
            let versions = self.versions(&path)?;
            let Some(difference) = versions.difference(&path) else {
                // Same meaning on both sides: this is the new common state.
                if !same(&path, versions.base.as_deref(), versions.project.as_deref()) {
                    write(&self.base, &path, versions.project.as_deref())?;
                }
                continue;
            };
            let bytes = match difference.side {
                Side::Instance => continue,
                Side::Project => versions.project.clone(),
                // The instance keeps its own changes, which stay to be pulled.
                Side::Both => match (&versions.base, &versions.instance, &versions.project) {
                    (Some(base), Some(instance), Some(project)) => {
                        edit::merge(&path, base, instance, project).map(String::into_bytes)
                    }
                    _ => None,
                },
            };
            if difference.side == Side::Both && bytes.is_none() {
                pushed.conflicts.push(path);
                continue;
            }
            if running && !is_reloadable(&path) {
                pushed.waiting += 1;
                continue;
            }
            write(self.game, &path, bytes.as_deref())?;
            write(&self.base, &path, versions.project.as_deref())?;
            match bytes {
                Some(_) => pushed.written += 1,
                None => pushed.removed += 1,
            }
        }
        Ok(pushed)
    }

    fn push_files(
        &self,
        store: &Store,
        running: bool,
        progress: Progress,
        pushed: &mut Pushed,
    ) -> Result<()> {
        let mut placed = self.placed();
        let wanted: BTreeMap<&str, &File> = self
            .project
            .enabled()
            .map(|(_, file)| (file.path.as_str(), file))
            .collect();
        let is_there = |file: &File| {
            placed.files.get(&file.path) == Some(&file.sha512)
                && self
                    .game
                    .join(&file.path)
                    .metadata()
                    .is_ok_and(|data| data.len() == file.size)
        };
        let to_place: Vec<&File> = wanted
            .values()
            .copied()
            .filter(|file| !is_there(file))
            .collect();
        let to_remove: Vec<String> = placed
            .files
            .keys()
            .filter(|path| !wanted.contains_key(path.as_str()))
            .cloned()
            .collect();
        if running {
            pushed.waiting += to_place.len() + to_remove.len();
            return Ok(());
        }
        if let Some(file) = to_place.iter().find(|file| !store.has(file)) {
            bail!("{} was not downloaded yet", file.path);
        }
        for path in to_remove {
            write(self.game, &path, None)?;
            placed.files.remove(&path);
            pushed.removed += 1;
        }
        let total = to_place.len();
        let result = to_place.into_iter().enumerate().try_for_each(|(at, file)| {
            progress(at, total, file.file_name());
            store.place(file, &self.game.join(paths::safe(&file.path)?))?;
            placed.files.insert(file.path.clone(), file.sha512.clone());
            pushed.written += 1;
            anyhow::Ok(())
        });
        paths::write(&self.placed_path(), serde_json::to_vec(&placed)?)?;
        result
    }

    /// Brings files of the instance into the project, as they are.
    pub fn pull(&self, paths: &[String]) -> Result<()> {
        for path in paths {
            let bytes = read(self.game, path)?;
            write(&self.project.content(), path, bytes.as_deref())?;
            write(&self.base, path, bytes.as_deref())?;
        }
        Ok(())
    }

    /// Replaces the instance's files with those of the project.
    pub fn discard(&self, paths: &[String]) -> Result<()> {
        for path in paths {
            let bytes = read(&self.project.content(), path)?;
            write(self.game, path, bytes.as_deref())?;
            write(&self.base, path, bytes.as_deref())?;
        }
        Ok(())
    }

    /// A jar of the instance as an entry of the lock, once in the store.
    pub fn take_mod(&self, store: &Store, path: &str) -> Result<File> {
        let store::Hashes { size, sha1, sha512 } =
            store.add(&self.game.join(paths::safe(path)?))?;
        let mut placed = self.placed();
        placed.files.insert(path.to_owned(), sha512.clone());
        paths::write(&self.placed_path(), serde_json::to_vec(&placed)?)?;
        Ok(File {
            path: path.to_owned(),
            size,
            sha1,
            sha512,
            ..File::default()
        })
    }

    /// The project's and the instance's versions of a file, as text.
    pub fn texts(&self, path: &str) -> Result<(String, String)> {
        let versions = self.versions(path)?;
        let text = |bytes: Option<Vec<u8>>| {
            String::from_utf8(bytes.unwrap_or_default())
                .ok()
                .context("this file is not text")
        };
        Ok((text(versions.project)?, text(versions.instance)?))
    }
}
