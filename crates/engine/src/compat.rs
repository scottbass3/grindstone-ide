//! Loaders and versions of the game: which exist, what the IDE does with them, and what
//! the mods of a pack are made for.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;
use serde::Deserialize;

use crate::{
    Progress, curseforge, http, modrinth,
    mods::{self, Available},
    pack::{File, Loader},
    project::Project,
    store::Store,
    version,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    /// A pack was started with it, on this version of the IDE.
    Tried,
    /// Made to work, without a trial.
    Expected,
    Unsupported(&'static str),
}

fn numbers(minecraft: &str) -> Vec<u32> {
    let parts = minecraft.split('.');
    parts.map(|part| part.parse().unwrap_or(0)).collect()
}

pub fn support(loader: Loader, minecraft: &str) -> Support {
    let version = numbers(minecraft);
    if version < vec![1, 12] {
        return Support::Unsupported("Minecraft before 1.12 is not supported");
    }
    match loader {
        Loader::NeoForge if version < vec![1, 20, 5] => {
            Support::Unsupported("NeoForge is supported since Minecraft 1.20.5")
        }
        Loader::Fabric | Loader::Quilt if version < vec![1, 14] => {
            Support::Unsupported("This loader starts with Minecraft 1.14")
        }
        Loader::NeoForge | Loader::Fabric | Loader::Quilt if minecraft == "1.21.1" => {
            Support::Tried
        }
        Loader::Forge if minecraft == "1.20.1" => Support::Tried,
        _ => Support::Expected,
    }
}

/// What is missing on a supported combination, compared to the others.
pub fn limits(loader: Loader, minecraft: &str) -> Vec<&'static str> {
    let mut limits = Vec::new();
    if loader != Loader::NeoForge {
        limits.push("The types of KubeJS come from ProbeJS, which runs inside the game");
    }
    if numbers(minecraft) < vec![1, 13] {
        limits.push("Mods declare little about what they require: fewer problems are found");
    }
    limits
}

/// Stable versions of the game, most recent first.
pub fn games() -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Answer {
        versions: Vec<Known>,
    }
    #[derive(Deserialize)]
    struct Known {
        id: String,
        #[serde(rename = "type")]
        kind: String,
    }
    let answer: Answer = http::get(
        "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
        &[],
    )?;
    let stable = answer.versions.into_iter();
    Ok(stable
        .filter(|known| known.kind == "release" && numbers(&known.id) >= vec![1, 12])
        .map(|known| known.id)
        .collect())
}

/// NeoForge names its versions after the ones of the game: 21.1.x is for 1.21.1.
fn neoforge_prefix(minecraft: &str) -> String {
    let version = numbers(minecraft);
    let at = |ix: usize| version.get(ix).copied().unwrap_or(0);
    match version.first() {
        Some(1) => format!("{}.{}.", at(1), at(2)),
        _ => format!("{}.{}.{}.", at(0), at(1), at(2)),
    }
}

/// Versions of a loader for a version of the game, most recent first.
pub fn loaders(loader: Loader, minecraft: &str) -> Result<Vec<String>> {
    let minecraft = minecraft.trim();
    let mut found: Vec<String> = match loader {
        Loader::NeoForge => {
            #[derive(Deserialize)]
            struct Answer {
                versions: Vec<String>,
            }
            let answer: Answer = http::get(
                "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge",
                &[],
            )?;
            let prefix = neoforge_prefix(minecraft);
            let mut versions = answer.versions;
            versions.retain(|version| version.starts_with(&prefix));
            versions
        }
        Loader::Forge => {
            let mut all: HashMap<String, Vec<String>> = http::get(
                "https://files.minecraftforge.net/net/minecraftforge/forge/maven-metadata.json",
                &[],
            )?;
            let prefix = format!("{minecraft}-");
            all.remove(minecraft)
                .unwrap_or_default()
                .iter()
                .filter_map(|version| version.strip_prefix(&prefix))
                .map(str::to_owned)
                .collect()
        }
        Loader::Fabric | Loader::Quilt => {
            #[derive(Deserialize)]
            struct Known {
                loader: Named,
            }
            #[derive(Deserialize)]
            struct Named {
                version: String,
            }
            let base = match loader {
                Loader::Fabric => "https://meta.fabricmc.net/v2",
                _ => "https://meta.quiltmc.org/v3",
            };
            let url = format!("{base}/versions/loader/{}", http::encode(minecraft));
            let known: Vec<Known> = http::get(&url, &[])
                .with_context(|| format!("{loader} has nothing for Minecraft {minecraft}"))?;
            known
                .into_iter()
                .map(|known| known.loader.version)
                .collect()
        }
    };
    if found.is_empty() {
        bail!("{loader} has no version for Minecraft {minecraft}");
    }
    let is_stable = |version: &str| !version.contains('-');
    found.sort_by(|a, b| {
        is_stable(b)
            .cmp(&is_stable(a))
            .then_with(|| version::compare(b, a))
    });
    Ok(found)
}

/// What the mods of a pack become with a loader and a version of the game.
#[derive(Clone, Debug)]
pub struct Cell {
    pub loader: Loader,
    pub minecraft: String,
    /// Version to use instead of the current one, by key.
    pub found: BTreeMap<String, Available>,
    /// The current file already works there.
    pub same: Vec<String>,
    pub absent: Vec<String>,
    /// Platforms that could not be asked about them.
    pub unknown: Vec<String>,
}

impl Cell {
    pub fn available(&self) -> usize {
        self.found.len() + self.same.len()
    }

    /// Resource packs and shaders are not counted.
    pub fn total(&self) -> usize {
        self.available() + self.absent.len() + self.unknown.len()
    }
}

/// Asks the platforms about the enabled mods. CurseForge needs a key and one request for
/// each mod, which `ask_curseforge` allows.
pub fn check(
    project: &Project,
    loader: Loader,
    minecraft: &str,
    ask_curseforge: bool,
) -> Result<Cell> {
    let mut cell = Cell {
        loader,
        minecraft: minecraft.to_owned(),
        found: BTreeMap::new(),
        same: Vec::new(),
        absent: Vec::new(),
        unknown: Vec::new(),
    };
    let enabled: Vec<(&String, &File)> = project
        .enabled()
        .filter(|(_, file)| file.is_mod())
        .collect();
    let hashes: Vec<String> = enabled
        .iter()
        .filter(|(_, file)| file.modrinth.is_some())
        .map(|(_, file)| file.sha512.clone())
        .collect();
    let latest = modrinth::latest(&hashes, minecraft, loader)?;
    let client = ask_curseforge.then(curseforge::Client::open).flatten();
    let name = |key: &String| project.manifest.mods[key].name.clone();
    for (key, file) in enabled {
        if file.modrinth.is_some() {
            match latest.get(&file.sha512) {
                Some(version) => match Available::modrinth(key, name(key), file, version) {
                    Some(new) => drop(cell.found.insert(key.clone(), new)),
                    None => cell.same.push(key.clone()),
                },
                None => cell.absent.push(key.clone()),
            }
        } else if let (Some(client), Some(source)) = (&client, &file.curseforge) {
            let versions = client.versions(source.project, minecraft, loader)?;
            match curseforge::preferred(&versions) {
                Some(new) if new.id == source.file => cell.same.push(key.clone()),
                Some(new) => {
                    let new = Available::curseforge(key, name(key), file, new);
                    cell.found.insert(key.clone(), new);
                }
                None => cell.absent.push(key.clone()),
            }
        } else {
            cell.unknown.push(key.clone());
        }
    }
    Ok(cell)
}

/// One cell for each supported combination, in the order of `games`.
pub fn matrix(project: &Project, games: &[String], progress: Progress) -> Result<Vec<Cell>> {
    let wanted: Vec<(Loader, &String)> = games
        .iter()
        .flat_map(|game| Loader::ALL.map(|loader| (loader, game)))
        .filter(|(loader, game)| !matches!(support(*loader, game), Support::Unsupported(_)))
        .collect();
    let done = std::sync::atomic::AtomicUsize::new(0);
    let ask = |(loader, game): &(Loader, &String)| {
        let cell = check(project, *loader, game, false);
        let done = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        progress(done, wanted.len(), &format!("{loader} {game}"));
        cell
    };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build()?;
    pool.install(|| wanted.par_iter().map(ask).collect())
}

/// Moves the pack to another loader or version. Mods that do not exist there are disabled
/// if asked, and otherwise kept as they are. Nothing changes if a download fails.
pub fn change(
    project: &mut Project,
    store: &Store,
    cell: &Cell,
    loader_version: &str,
    disable_absent: bool,
    progress: Progress,
) -> Result<()> {
    if let Support::Unsupported(reason) = support(cell.loader, &cell.minecraft) {
        bail!("{reason}");
    }
    let is_plain = |c: char| c.is_ascii_alphanumeric() || ".-+_".contains(c);
    if loader_version.is_empty() || !loader_version.chars().all(is_plain) {
        bail!("{loader_version:?} is not a version of {}", cell.loader);
    }
    let mut changed = project.clone();
    for (done, (key, new)) in cell.found.iter().enumerate() {
        progress(done, cell.found.len(), &new.name);
        let file = mods::file_of(store, new)
            .with_context(|| format!("{} could not be downloaded", new.name))?;
        changed.lock.files.insert(key.clone(), file);
    }
    if disable_absent {
        for key in &cell.absent {
            if let Some(entry) = changed.manifest.mods.get_mut(key) {
                entry.disabled = true;
            }
        }
    }
    changed.manifest.loader = cell.loader;
    changed.manifest.minecraft.clone_from(&cell.minecraft);
    changed.manifest.loader_version = loader_version.to_owned();
    changed.save()?;
    *project = changed;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_of_neoforge_follow_the_game() {
        let found = ["1.21", "1.21.1", "26.1", "26.4.1"].map(neoforge_prefix);
        assert_eq!(found, ["21.0.", "21.1.", "26.1.0.", "26.4.1."]);
    }

    #[test]
    fn combinations_that_never_existed_are_refused() {
        let is_refused = |loader, game| matches!(support(loader, game), Support::Unsupported(_));
        assert!(is_refused(Loader::NeoForge, "1.20.1"));
        assert!(is_refused(Loader::Fabric, "1.12.2"));
        assert!(is_refused(Loader::Forge, "1.7.10"));
        assert!(!is_refused(Loader::Forge, "1.12.2"));
        assert!(!is_refused(Loader::NeoForge, "26.4.1"));
        assert_eq!(support(Loader::NeoForge, "1.21.1"), Support::Tried);
    }
}
