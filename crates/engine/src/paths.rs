//! Folders of the application and of the launchers it knows.

use std::{
    env, fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

fn home() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn platform_data() -> PathBuf {
    if cfg!(target_os = "macos") {
        home().join("Library/Application Support")
    } else if cfg!(windows) {
        env::var_os("APPDATA").map_or_else(|| home().join("AppData/Roaming"), PathBuf::from)
    } else {
        env::var_os("XDG_DATA_HOME")
            .filter(|path| Path::new(path).is_absolute())
            .map_or_else(|| home().join(".local/share"), PathBuf::from)
    }
}

/// `GRINDSTONE_HOME` keeps everything in one folder, for tests and portable use.
pub fn data() -> PathBuf {
    env::var_os("GRINDSTONE_HOME")
        .map_or_else(|| platform_data().join("grindstone-ide"), PathBuf::from)
}

/// Where projects are created unless the user chooses another folder.
pub fn projects() -> PathBuf {
    match env::var_os("GRINDSTONE_HOME") {
        Some(home) => PathBuf::from(home).join("projects"),
        None => home().join("Grindstone"),
    }
}

fn existing(candidates: Vec<PathBuf>) -> Vec<PathBuf> {
    candidates
        .into_iter()
        .filter(|path| path.is_dir())
        .collect()
}

pub fn prism_folder() -> Option<PathBuf> {
    let candidates = vec![
        platform_data().join("PrismLauncher"),
        home().join(".var/app/org.prismlauncher.PrismLauncher/data/PrismLauncher"),
    ];
    existing(candidates)
        .into_iter()
        .find(|path| path.join("prismlauncher.cfg").exists())
}

/// Instances of every launcher found on this computer.
pub fn known_instances() -> Vec<PathBuf> {
    let mut parents = vec![
        home().join("curseforge/minecraft/Instances"),
        home().join("Documents/curseforge/minecraft/Instances"),
        platform_data().join("ModrinthApp/profiles"),
        platform_data().join("com.modrinth.theseus/profiles"),
    ];
    parents.extend(prism_folder().and_then(|root| {
        crate::prism::Prism::open(&root)
            .ok()
            .map(|prism| prism.instances_folder())
    }));
    let mut found: Vec<PathBuf> = existing(parents)
        .iter()
        .filter_map(|parent| fs::read_dir(parent).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && !path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'))
        })
        // Instances built from a project are not packs to import.
        .filter(|path| !path.join(crate::prism::OWN_FOLDER).is_dir())
        .collect();
    found.sort();
    found
}

/// A path read from a file is only trusted if it stays inside the folder it is joined to.
pub fn safe(path: &str) -> Result<&Path> {
    let path = Path::new(path);
    let inside = path
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let hides = path.to_string_lossy().contains(['\\', ':', '\0']);
    if path.as_os_str().is_empty() || !inside || hides {
        bail!("unsafe path: {}", path.display());
    }
    Ok(path)
}

/// The text with simple line endings, and whether it had those of Windows. A mix is left as is.
pub fn simple_lines(text: String) -> (String, bool) {
    let windows = text.matches("\r\n").count();
    if windows == 0 || windows != text.matches('\n').count() {
        return (text, false);
    }
    (text.replace("\r\n", "\n"), true)
}

/// Replaces a file in one step, so that a crash never leaves half of it.
pub fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    let folder = path.parent().context("no parent folder")?;
    fs::create_dir_all(folder)?;
    let name = path.file_name().context("no file name")?.to_string_lossy();
    let staging = folder.join(format!(".{name}.grindstone-new"));
    fs::write(&staging, bytes).with_context(|| format!("cannot write {}", path.display()))?;
    fs::rename(&staging, path).with_context(|| format!("cannot write {}", path.display()))
}

/// Preferences of this computer, never shared with a project.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub recent: Vec<PathBuf>,
    pub prism: Option<PathBuf>,
    /// `prism`, `own`, or nothing to choose by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launcher: Option<String>,
    /// Whether a merge starts with the changes that are not in conflict.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub apply_non_conflicting: bool,
}

impl Settings {
    fn path() -> PathBuf {
        data().join("settings.toml")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        write(&Self::path(), toml::to_string(self)?)
    }

    pub fn remember(root: &Path) -> Result<()> {
        let mut settings = Self::load();
        settings.recent.retain(|known| known != root);
        settings.recent.insert(0, root.to_owned());
        settings.recent.truncate(10);
        settings.save()
    }

    /// Whether the IDE starts the game itself: if asked, or without Prism.
    pub fn uses_own_launcher(&self) -> bool {
        match self.launcher.as_deref() {
            Some("own") => true,
            Some("prism") => false,
            _ => self.prism().is_err() && crate::account::client().is_some(),
        }
    }

    pub fn prism(&self) -> Result<PathBuf> {
        self.prism
            .clone()
            .or_else(prism_folder)
            .context("Prism Launcher was not found on this computer")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_leave_their_folder() {
        assert!(safe("mods/a.jar").is_ok());
        for path in [
            "",
            "../a",
            "mods/../../a",
            "/etc/passwd",
            "C:\\a",
            "mods\\..\\a",
        ] {
            assert!(safe(path).is_err(), "{path}");
        }
    }
}
