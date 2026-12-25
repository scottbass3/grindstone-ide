//! `pack.toml`, what the author wants, and `pack.lock`, the exact files that provide it.

use std::{collections::BTreeMap, fmt, fs, path::Path};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Loader {
    #[default]
    NeoForge,
    Fabric,
    Forge,
    Quilt,
}

impl Loader {
    pub const ALL: [Loader; 4] = [
        Loader::NeoForge,
        Loader::Fabric,
        Loader::Forge,
        Loader::Quilt,
    ];

    /// Name used by Modrinth and by our own files.
    pub fn id(self) -> &'static str {
        match self {
            Loader::NeoForge => "neoforge",
            Loader::Fabric => "fabric",
            Loader::Forge => "forge",
            Loader::Quilt => "quilt",
        }
    }

    /// Whether versions and metadata follow the conventions of Fabric.
    pub fn is_like_fabric(self) -> bool {
        matches!(self, Loader::Fabric | Loader::Quilt)
    }

    /// Loaders whose mods it runs, its own first.
    pub fn runs(self) -> &'static [Loader] {
        match self {
            Loader::NeoForge => &[Loader::NeoForge],
            Loader::Fabric => &[Loader::Fabric],
            Loader::Forge => &[Loader::Forge],
            Loader::Quilt => &[Loader::Quilt, Loader::Fabric],
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|loader| loader.id().eq_ignore_ascii_case(text))
    }
}

impl fmt::Display for Loader {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Loader::NeoForge => "NeoForge",
            Loader::Fabric => "Fabric",
            Loader::Forge => "Forge",
            Loader::Quilt => "Quilt",
        })
    }
}

/// Where a mod has something to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Both,
    Client,
    Server,
}

impl Side {
    pub const ALL: [Side; 3] = [Side::Both, Side::Client, Side::Server];

    pub fn label(self) -> &'static str {
        match self {
            Side::Both => "Client and server",
            Side::Client => "Client only",
            Side::Server => "Server only",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.to_lowercase().as_str() {
            "both" | "*" => Some(Side::Both),
            "client" => Some(Side::Client),
            "server" => Some(Side::Server),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub minecraft: String,
    pub loader: Loader,
    pub loader_version: String,
    /// Memory given to the game, in MB.
    pub memory: u32,
    /// Pack this project was imported from, recalled before publishing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Publish::is_empty")]
    pub publish: Publish,
    #[serde(default)]
    pub mods: BTreeMap<String, Entry>,
    /// Decisions to remember about files, by path in the project.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, String>,
}

/// Projects of the platforms where the pack is published.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Publish {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modrinth: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curseforge: Option<u32>,
    /// `owner/name` of the repository that has the releases.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
}

impl std::fmt::Display for Publish {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let modrinth = self.modrinth.as_deref().unwrap_or("nothing");
        let curseforge = self
            .curseforge
            .map_or("nothing".into(), |id| id.to_string());
        write!(f, "{modrinth} on Modrinth and {curseforge} on CurseForge")?;
        match &self.github {
            Some(repository) => write!(f, ", releases in {repository}"),
            None => Ok(()),
        }
    }
}

impl Publish {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What the author of the pack checked about the right to distribute a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Permission {
    /// The real license, when the file does not tell it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// Where its author agreed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
    /// On CurseForge's list of approved mods.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approved: bool,
}

impl Permission {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A mod, a resource pack or a shader pack.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Entry {
    pub name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Decided by the author, when the detection is wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Players can do without it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Permission::is_empty")]
    pub permission: Permission,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lock {
    pub version: u32,
    #[serde(default)]
    pub files: BTreeMap<String, File>,
}

impl Default for Lock {
    fn default() -> Self {
        Self {
            version: 1,
            files: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    /// Inside the game folder.
    pub path: String,
    pub size: u64,
    pub sha1: String,
    pub sha512: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modrinth: Option<Modrinth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curseforge: Option<CurseForge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<GitHub>,
}

/// A file attached to a release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHub {
    /// `owner/name`.
    pub repository: String,
    pub release: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modrinth {
    pub project: String,
    pub version: String,
    pub url: String,
    /// What its page declares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurseForge {
    pub project: u32,
    pub file: u32,
}

impl File {
    pub fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub fn is_mod(&self) -> bool {
        self.path.starts_with("mods/")
    }

    /// Page where the file can be found by hand.
    pub fn page(&self) -> Option<String> {
        if let Some(source) = &self.modrinth {
            return Some(format!(
                "https://modrinth.com/project/{}/version/{}",
                source.project, source.version
            ));
        }
        if let Some(source) = &self.curseforge {
            return Some(format!(
                "https://www.curseforge.com/projects/{}",
                source.project
            ));
        }
        let source = self.github.as_ref()?;
        Some(format!(
            "https://github.com/{}/releases/tag/{}",
            source.repository, source.release
        ))
    }
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).context("pack.toml cannot be read")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("no Grindstone project here: {}", path.display()))?;
        Self::parse(&text)
    }

    /// Only touches what changed, to keep the author's comments.
    pub fn save(&self, path: &Path) -> Result<()> {
        let fresh = toml::to_string(self)?;
        let text = fs::read_to_string(path)
            .ok()
            .and_then(|old| updated(&old, &fresh))
            .filter(|text| Self::parse(text).is_ok_and(|read| read == *self))
            .unwrap_or(fresh);
        paths::write(path, text)
    }
}

/// Brings the text up to date, and keeps its comments.
pub(crate) fn updated(old: &str, new: &str) -> Option<String> {
    let mut document: toml_edit::DocumentMut = old.parse().ok()?;
    let new: toml_edit::DocumentMut = new.parse().ok()?;
    update(document.as_table_mut(), new.as_table());
    Some(document.to_string())
}

fn update(old: &mut toml_edit::Table, new: &toml_edit::Table) {
    old.retain(|key, _| new.contains_key(key));
    for (key, item) in new {
        match (old.get_mut(key), item) {
            (Some(toml_edit::Item::Table(old)), toml_edit::Item::Table(new)) => update(old, new),
            (Some(toml_edit::Item::Value(old)), toml_edit::Item::Value(new)) => {
                if old.clone().decorated("", "").to_string()
                    != new.clone().decorated("", "").to_string()
                {
                    let decor = old.decor().clone();
                    *old = new.clone();
                    *old.decor_mut() = decor;
                }
            }
            _ => {
                old.insert(key, item.clone());
            }
        }
    }
}

const LOCK_HEADER: &str = "# Written by Grindstone IDE. Do not edit by hand.\n";

impl Lock {
    pub fn parse(text: &str) -> Result<Self> {
        let lock: Self = toml::from_str(text).context("pack.lock cannot be read")?;
        if lock.version != 1 {
            bail!("pack.lock was written by a newer version of Grindstone IDE");
        }
        // A project may come from someone else.
        for file in lock.files.values() {
            paths::safe(&file.path)?;
            let hex = |text: &str, length| {
                text.len() == length && text.bytes().all(|byte| byte.is_ascii_hexdigit())
            };
            if !hex(&file.sha512, 128) || !hex(&file.sha1, 40) {
                bail!("pack.lock has an invalid hash for {}", file.path);
            }
        }
        Ok(lock)
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::parse(&fs::read_to_string(path)?)
    }

    pub fn text(&self) -> Result<String> {
        Ok(format!("{LOCK_HEADER}{}", toml::to_string(self)?))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        paths::write(path, self.text()?)
    }
}

/// Merges entry by entry. The error lists the entries changed on both sides.
pub fn merge<T: Clone + PartialEq>(
    base: &BTreeMap<String, T>,
    ours: &BTreeMap<String, T>,
    theirs: &BTreeMap<String, T>,
) -> Result<BTreeMap<String, T>, Vec<String>> {
    let (merged, conflicts) = merge_choosing(base, ours, theirs, &BTreeMap::new());
    if conflicts.is_empty() {
        Ok(merged)
    } else {
        Err(conflicts)
    }
}

/// Like `merge`, with the side to keep for some entries: `true` for ours. Also lists the
/// conflicts left, where ours is kept meanwhile.
pub fn merge_choosing<T: Clone + PartialEq>(
    base: &BTreeMap<String, T>,
    ours: &BTreeMap<String, T>,
    theirs: &BTreeMap<String, T>,
    choices: &BTreeMap<String, bool>,
) -> (BTreeMap<String, T>, Vec<String>) {
    let mut merged = ours.clone();
    let mut conflicts = Vec::new();
    for key in base.keys().chain(theirs.keys()).chain(ours.keys()) {
        let (base, ours, theirs) = (base.get(key), ours.get(key), theirs.get(key));
        match choices.get(key) {
            Some(true) => continue,
            Some(false) => {
                match theirs {
                    Some(value) => merged.insert(key.clone(), value.clone()),
                    None => merged.remove(key),
                };
                continue;
            }
            None => {}
        }
        if theirs == base || theirs == ours {
            continue;
        }
        if ours != base {
            if !conflicts.contains(key) {
                conflicts.push(key.clone());
            }
            continue;
        }
        match theirs {
            Some(value) => merged.insert(key.clone(), value.clone()),
            None => merged.remove(key),
        };
    }
    (merged, conflicts)
}

/// Lowercase letters, digits and dashes.
pub fn slug(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest {
            name: "Test".into(),
            version: "1.0.0".into(),
            minecraft: "1.21.1".into(),
            loader_version: "21.1.228".into(),
            memory: 4096,
            mods: [(
                "create".into(),
                Entry {
                    name: "Create".into(),
                    ..Entry::default()
                },
            )]
            .into(),
            ..Manifest::default()
        }
    }

    #[test]
    fn saving_keeps_comments() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("pack.toml");
        let mut manifest = manifest();
        manifest.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            format!("# Our pack\n{text}note = \"pinned\" # breaks quests\n"),
        )
        .unwrap();

        manifest = Manifest::load(&path).unwrap();
        manifest.version = "1.1.0".into();
        manifest.mods.insert(
            "jei".into(),
            Entry {
                name: "JEI".into(),
                ..Entry::default()
            },
        );
        manifest.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# Our pack\n"), "{text}");
        assert!(text.contains("note = \"pinned\" # breaks quests"), "{text}");
        assert_eq!(Manifest::load(&path).unwrap(), manifest);
    }

    #[test]
    fn entries_changed_on_one_side_are_merged() {
        let map = |entries: &[(&str, i32)]| -> BTreeMap<String, i32> {
            entries.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
        };
        let base = map(&[("a", 1), ("b", 1), ("c", 1)]);
        let ours = map(&[("a", 2), ("b", 1), ("c", 1), ("d", 1)]);
        let theirs = map(&[("a", 1), ("b", 3)]);
        assert_eq!(
            merge(&base, &ours, &theirs),
            Ok(map(&[("a", 2), ("b", 3), ("d", 1)]))
        );
        assert_eq!(
            merge(&base, &ours, &map(&[("a", 9)])),
            Err(vec!["a".into()])
        );
    }

    #[test]
    fn a_lock_cannot_write_outside_the_game() {
        let lock = |path: &str| {
            let (sha1, sha512) = ("0".repeat(40), "0".repeat(128));
            Lock::parse(&format!(
                "version = 1\n[files.a]\npath = {path:?}\nsize = 1\nsha1 = \"{sha1}\"\nsha512 = \"{sha512}\"\n"
            ))
        };
        assert!(lock("mods/a.jar").is_ok());
        assert!(lock("../a.jar").is_err());
    }
}
