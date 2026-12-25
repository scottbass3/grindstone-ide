//! What the mods of a pack write when nobody configured them, to tell what the author
//! customized from what is only there because a mod wrote it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

use anyhow::{Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    Progress,
    edit::{self, Ignored},
    git,
    import::{self, Reason},
    lab::{self, End, Goal, Lab},
    launcher::Launcher,
    paths,
    project::{Project, files},
    store::Store,
};

/// Some mods crash at random while they write their first configs.
const ATTEMPTS: usize = 3;

/// Defaults written by one set of mods.
#[derive(Clone, Debug)]
pub struct Reference {
    folder: PathBuf,
    details: Details,
    /// Made with other mods or versions than the pack has now.
    pub outdated: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Details {
    /// Keys that changed between two launches. Without a key, the whole file did.
    unstable: BTreeMap<String, Vec<String>>,
    /// Some mods only write their configs once a world opens.
    world: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Exactly what the mod writes by itself.
    Default,
    /// With the number of values that differ, when the format can tell.
    Customized(Option<usize>),
    /// No mod of the pack wrote it.
    Unexpected,
}

/// What generating a reference taught.
#[derive(Clone, Debug, Default)]
pub struct Generated {
    pub files: usize,
    pub world: bool,
}

fn library() -> PathBuf {
    paths::data().join("defaults")
}

/// The same mods write the same defaults in every project.
fn identity(project: &Project) -> String {
    let manifest = &project.manifest;
    let mut hash = Sha256::new();
    hash.update(format!(
        "{} {} {}",
        manifest.minecraft, manifest.loader, manifest.loader_version
    ));
    let mods: BTreeSet<&str> = project
        .enabled()
        .filter(|(_, file)| file.is_mod())
        .map(|(_, file)| file.sha512.as_str())
        .collect();
    for file in mods {
        hash.update(file);
    }
    hash.finalize()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn last_used(project: &Project) -> PathBuf {
    project.state().join("defaults")
}

/// Files worth comparing among those of a game folder.
fn written_by_mods(game: &Path) -> Vec<String> {
    files(game)
        .into_iter()
        .filter(|path| {
            !path.starts_with("mods/")
                && matches!(import::classify(path), Reason::Content | Reason::Unknown)
        })
        .collect()
}

fn copy(game: &Path, target: &Path) -> Result<()> {
    if target.exists() {
        fs::remove_dir_all(target)?;
    }
    fs::create_dir_all(target)?;
    for path in written_by_mods(game) {
        paths::write(&target.join(&path), fs::read(game.join(&path))?)?;
    }
    Ok(())
}

/// Values that differ between two launches where nobody changed anything.
fn unstable(before: &Path, after: &Path) -> BTreeMap<String, Vec<String>> {
    written_by_mods(after)
        .into_par_iter()
        .filter_map(|path| {
            let old = fs::read(before.join(&path)).ok()?;
            let new = fs::read(after.join(&path)).ok()?;
            if edit::same(&path, &old, &new) {
                return None;
            }
            let keys = edit::changed_keys(&path, &old, &new).unwrap_or_default();
            let keys = keys.iter().map(|key| edit::join_key(key)).collect();
            Some((path, keys))
        })
        .collect()
}

/// Launches the pack twice in a throwaway instance, without its configs or scripts.
pub fn generate(
    project: &Project,
    store: &Store,
    launcher: Launcher,
    extra: &[String],
    cancel: &AtomicBool,
    progress: Progress,
) -> Result<Generated> {
    if !project.missing(store).is_empty() {
        bail!("Get the missing files of the pack first");
    }
    let mods: BTreeSet<String> = project.enabled().map(|(key, _)| key.clone()).collect();
    let work = library().join(format!("{}.new", identity(project)));
    let lab = Lab::create(project, launcher)?;
    let result = launches(&lab, project, store, &mods, &work, extra, cancel, progress);
    // The reason of a failure matters more than leftovers, which the next trial deletes.
    let removed = lab.remove();
    let generated = result.inspect_err(|_| {
        let _ = fs::remove_dir_all(&work);
    })?;
    removed?;
    let target = library().join(identity(project));
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::rename(&work, &target)?;
    paths::write(&last_used(project), identity(project))?;
    Ok(generated)
}

#[allow(clippy::too_many_arguments)]
fn launches(
    lab: &Lab,
    project: &Project,
    store: &Store,
    mods: &BTreeSet<String>,
    work: &Path,
    extra: &[String],
    cancel: &AtomicBool,
    progress: Progress,
) -> Result<Generated> {
    let limit = Duration::from_secs(20 * 60);
    let mut attempt = 1;
    loop {
        lab.fill(project, store, mods, false, progress)?;
        let options = lab::Options {
            goal: Goal::Menu,
            extra,
            limit,
            settle: Duration::from_secs(5),
        };
        match lab.run(&options, cancel, &step("First launch", progress))? {
            End::Reached => break,
            End::Crashed(_) | End::Broken(_) if attempt < ATTEMPTS => attempt += 1,
            End::Crashed(outcome) => bail!(
                "The pack crashes without its configs, {ATTEMPTS} times in a row: {}",
                outcome
                    .crash
                    .map(|crash| crash.description)
                    .unwrap_or(outcome.summary)
            ),
            End::Broken(_) => bail!("Some mods cannot load without the configs of the pack"),
            End::Closed(_) => bail!("The game was closed before its main menu"),
            End::TimedOut => bail!("The main menu did not appear after 20 minutes"),
        }
    }
    let first = work.join("first");
    copy(&lab.game(), &first)?;

    let options = lab::Options {
        goal: Goal::World,
        extra,
        limit: Duration::from_secs(10 * 60),
        settle: Duration::from_secs(10),
    };
    let end = lab.run(&options, cancel, &step("Second launch", progress))?;
    let content = work.join("files");
    copy(&lab.game(), &content)?;
    let details = Details {
        unstable: unstable(&first, &content),
        world: matches!(end, End::Reached),
    };
    fs::remove_dir_all(&first)?;
    paths::write(
        &work.join("details.json"),
        serde_json::to_string_pretty(&details)?,
    )?;
    Ok(Generated {
        files: files(&content).len(),
        world: details.world,
    })
}

fn step<'a>(name: &'a str, progress: Progress<'a>) -> impl Fn(usize, usize, &str) + Sync + 'a {
    move |done, total, text| progress(done, total, &format!("{name}: {text}"))
}

impl Reference {
    /// The defaults of these exact mods, or the last ones made for this project.
    pub fn open(project: &Project) -> Option<Self> {
        let exact = identity(project);
        let last = fs::read_to_string(last_used(project)).ok();
        [Some(exact.clone()), last]
            .into_iter()
            .flatten()
            .find_map(|name| {
                let folder = library().join(name.trim());
                let details = fs::read_to_string(folder.join("details.json")).ok()?;
                Some(Self {
                    details: serde_json::from_str(&details).ok()?,
                    folder,
                    outdated: name.trim() != exact,
                })
            })
    }

    pub fn has_world(&self) -> bool {
        self.details.world
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.folder.join("files").join(path)
    }

    /// Values that change on their own, which no comparison should count.
    fn ignored(&self, path: &str) -> Ignored {
        self.details
            .unstable
            .get(path)
            .map_or_else(Ignored::default, |keys| Ignored::new(keys.is_empty(), keys))
    }

    /// Whether a file is what a mod writes by itself.
    pub fn is_default(&self, path: &str, bytes: &[u8]) -> bool {
        fs::read(self.path(path))
            .is_ok_and(|default| self.ignored(path).same(path, &default, bytes))
    }

    fn origin(&self, path: &str, bytes: &[u8]) -> Option<Origin> {
        let Ok(default) = fs::read(self.path(path)) else {
            // Scripts, quests or textures are the author's: only configs belong to a mod.
            return path.starts_with("config/").then_some(Origin::Unexpected);
        };
        let ignored = self.ignored(path);
        if ignored.same(path, &default, bytes) {
            return Some(Origin::Default);
        }
        let keys = edit::changed_keys(path, &default, bytes)
            .map(|keys| keys.iter().filter(|key| !ignored.covers(key)).count());
        Some(Origin::Customized(keys))
    }

    /// Where the files of the project come from, for those that a mod may have written.
    pub fn origins(&self, project: &Project) -> BTreeMap<String, Origin> {
        let content = project.content();
        files(&content)
            .into_par_iter()
            .filter_map(|path| {
                let origin = self.origin(&path, &fs::read(content.join(&path)).ok()?)?;
                Some((path, origin))
            })
            .collect()
    }

    pub fn patch(&self, project: &Project, path: &str) -> Result<String> {
        let inside = paths::safe(path)?;
        git::compare(&self.path(path), &project.content().join(inside))
    }

    /// Unstable values of the files that the project has, not ignored yet.
    pub fn suggestions(&self, project: &Project) -> Vec<(String, String)> {
        let content = project.content();
        self.details
            .unstable
            .iter()
            .filter(|(path, _)| content.join(path).exists())
            .flat_map(|(path, keys)| {
                let known = project.rules.within(path);
                // A key covers those under it.
                let is_under = |key: &[String]| {
                    (1..key.len()).any(|len| keys.contains(&edit::join_key(&key[..len])))
                };
                keys.iter()
                    .filter(|key| {
                        let key = edit::split_key(key);
                        !known.covers(&key) && !is_under(&key)
                    })
                    .map(|key| (path.clone(), key.clone()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}
