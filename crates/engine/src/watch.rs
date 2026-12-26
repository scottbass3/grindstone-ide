//! Tells when files of the project or of its instance change, whoever changes them.

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    time::{Duration, Instant},
};

use anyhow::Result;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::{
    import::{self, Reason},
    project::{LOCK, MANIFEST, RULES},
};

/// Programs write a file in several steps, and often many files at once.
const QUIET: Duration = Duration::from_millis(400);
/// A program that never stops writing must not hide the others.
const LONGEST: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    pub project: bool,
    pub instance: bool,
}

pub struct Watcher {
    /// Stops watching when dropped.
    _system: RecommendedWatcher,
    receiver: Receiver<Changed>,
}

/// Where a changed file is, unless it does not matter.
fn sort(path: &Path, root: &Path, game: Option<&Path>) -> Changed {
    let mut changed = Changed::default();
    // The instance first: it could be inside the project's folder, and never the opposite.
    if let Some(inside) = game.and_then(|game| path.strip_prefix(game).ok()) {
        let inside = inside.to_string_lossy().replace('\\', "/");
        changed.instance = matches!(import::classify(&inside), Reason::Content | Reason::Unknown);
    } else if let Ok(inside) = path.strip_prefix(root) {
        let inside = inside.to_string_lossy().replace('\\', "/");
        changed.project = [MANIFEST, LOCK, RULES].contains(&inside.as_str())
            || inside.starts_with("content/") && !inside.starts_with("content/.probe")
            // These change when something is staged, committed or received.
            || inside == ".git/index"
            || inside.starts_with(".git/refs/")
            || inside == ".git/HEAD";
    }
    changed
}

impl Watcher {
    pub fn new(root: &Path, game: Option<&Path>) -> Result<Self> {
        let root = root.canonicalize()?;
        let game = game.and_then(|game| game.canonicalize().ok());
        let (sender, receiver) = channel();
        let (own_root, own_game) = (root.clone(), game.clone());
        let mut system = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            for path in &event.paths {
                let changed = sort(path, &own_root, own_game.as_deref());
                if changed != Changed::default() {
                    let _ = sender.send(changed);
                }
            }
        })?;
        let mut folders: Vec<(PathBuf, RecursiveMode)> = vec![
            (root.clone(), RecursiveMode::NonRecursive),
            (root.join("content"), RecursiveMode::Recursive),
            (root.join(".git"), RecursiveMode::NonRecursive),
            (root.join(".git/refs"), RecursiveMode::Recursive),
        ];
        if let Some(game) = game {
            // Worlds and logs change all the time while the game runs.
            for entry in std::fs::read_dir(&game)?.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let matters = matches!(import::classify(&name), Reason::Content | Reason::Unknown);
                if matters && entry.path().is_dir() {
                    folders.push((entry.path(), RecursiveMode::Recursive));
                }
            }
            folders.push((game, RecursiveMode::NonRecursive));
        }
        for (folder, mode) in folders {
            if folder.is_dir() {
                system.watch(&folder, mode)?;
            }
        }
        Ok(Self {
            _system: system,
            receiver,
        })
    }

    /// Waits for changes, then until they calm down. `None` when `limit` passes before.
    pub fn wait(&self, limit: Duration) -> Option<Changed> {
        let mut changed = self.receiver.recv_timeout(limit).ok()?;
        let start = Instant::now();
        while start.elapsed() < LONGEST {
            match self.receiver.recv_timeout(QUIET) {
                Ok(other) => {
                    changed.project |= other.project;
                    changed.instance |= other.instance;
                }
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }
        Some(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_that_matter_are_told() {
        let folder = tempfile::tempdir().unwrap();
        let (root, game) = (folder.path().join("pack"), folder.path().join("game"));
        for path in [
            "pack/content/config",
            "pack/.ide",
            "game/config",
            "game/saves/a",
            "game/logs",
        ] {
            std::fs::create_dir_all(folder.path().join(path)).unwrap();
        }
        let watcher = Watcher::new(&root, Some(&game)).unwrap();
        std::fs::write(root.join(".ide/state"), "x").unwrap();
        std::fs::write(game.join("saves/a/level.dat"), "x").unwrap();
        std::fs::write(game.join("logs/latest.log"), "x").unwrap();
        assert_eq!(watcher.wait(Duration::from_millis(300)), None);
        std::fs::write(root.join("content/config/a.toml"), "a = 1").unwrap();
        let changed = watcher.wait(Duration::from_secs(5)).unwrap();
        assert!(changed.project && !changed.instance);
        std::fs::write(game.join("config/a.toml"), "a = 2").unwrap();
        let changed = watcher.wait(Duration::from_secs(5)).unwrap();
        assert!(changed.instance && !changed.project);
    }
}
