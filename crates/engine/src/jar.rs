//! What a mod's jar says about itself.

use std::{
    collections::HashMap,
    fs,
    io::{BufReader, Cursor, Read, Seek},
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context as _, Result};
use memchr::memmem;
use rayon::prelude::*;
use serde_json::Value;
use zip::ZipArchive;

use crate::pack::Loader;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Jar {
    pub mods: Vec<Mod>,
    /// Mods found in the jars inside this one.
    pub nested: Vec<Mod>,
    /// Loaders this jar has metadata for.
    pub loaders: Vec<Loader>,
    /// Only has metadata for a loader that is not supported, such as old Forge.
    pub foreign: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mod {
    pub id: String,
    pub name: String,
    pub version: String,
    pub loader: Loader,
    pub also_known_as: Vec<String>,
    pub dependencies: Vec<Dependency>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Dependency {
    pub id: String,
    pub range: String,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Required,
    Optional,
    Incompatible,
}

impl Jar {
    pub fn mods_for(&self, loader: Loader) -> impl Iterator<Item = &Mod> {
        self.mods.iter().filter(move |found| found.loader == loader)
    }

    /// The mod this jar is known for.
    pub fn main(&self, loader: Loader) -> Option<&Mod> {
        self.mods_for(loader).next().or(self.mods.first())
    }
}

fn entry(archive: &mut ZipArchive<impl Read + Seek>, name: &str) -> Option<Vec<u8>> {
    let mut file = archive.by_name(name).ok()?;
    let mut data = Vec::new();
    // Real metadata is far smaller: this stops zip bombs.
    file.by_ref().take(256 << 20).read_to_end(&mut data).ok()?;
    Some(data)
}

pub fn inspect(path: &Path) -> Result<Jar> {
    let file = fs::File::open(path).with_context(|| path.display().to_string())?;
    read(std::io::BufReader::new(file), 0).with_context(|| path.display().to_string())
}

fn read(input: impl Read + Seek, depth: usize) -> Result<Jar> {
    let mut archive = ZipArchive::new(input)?;
    let mut jar = Jar::default();
    if let Some(data) = entry(&mut archive, "META-INF/neoforge.mods.toml") {
        let manifest = entry(&mut archive, "META-INF/MANIFEST.MF").unwrap_or_default();
        jar.mods
            .extend(neoforge(&data, &manifest).unwrap_or_default());
        jar.loaders.push(Loader::NeoForge);
    }
    if let Some(data) = entry(&mut archive, "fabric.mod.json") {
        jar.mods.extend(fabric(&data));
        jar.loaders.push(Loader::Fabric);
    }
    jar.foreign = jar.loaders.is_empty()
        && ["META-INF/mods.toml", "quilt.mod.json", "mcmod.info"]
            .iter()
            .any(|name| archive.index_for_name(name).is_some());
    if depth < 4 {
        let nested: Vec<String> = archive
            .file_names()
            .filter(|name| name.starts_with("META-INF/") && name.ends_with(".jar"))
            .map(str::to_owned)
            .collect();
        for name in nested {
            let Some(data) = entry(&mut archive, &name) else {
                continue;
            };
            if let Ok(inner) = read(Cursor::new(data), depth + 1) {
                jar.nested.extend(inner.mods);
                jar.nested.extend(inner.nested);
            }
        }
    }
    Ok(jar)
}

fn text(value: &toml::Value, key: &str) -> String {
    value
        .get(key)
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn neoforge(data: &[u8], manifest: &[u8]) -> Option<Vec<Mod>> {
    let file: toml::Table = String::from_utf8_lossy(data)
        .trim_start_matches('\u{feff}')
        .parse()
        .ok()?;
    let manifest = String::from_utf8_lossy(manifest);
    let jar_version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("Implementation-Version:"))
        .unwrap_or_default()
        .trim();
    let mods = file.get("mods")?.as_array()?;
    let language = text(&toml::Value::Table(file.clone()), "modLoader");
    let read = |value: &toml::Value| {
        let id = text(value, "modId");
        let version = text(value, "version").replace("${file.jarVersion}", jar_version);
        let mut dependencies: Vec<Dependency> = file
            .get("dependencies")
            .and_then(|all| all.get(&id))
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .map(|dependency| {
                let mandatory = dependency.get("mandatory").and_then(toml::Value::as_bool);
                Dependency {
                    id: text(dependency, "modId"),
                    range: text(dependency, "versionRange"),
                    kind: match text(dependency, "type").to_lowercase().as_str() {
                        "optional" | "discouraged" => Kind::Optional,
                        "incompatible" => Kind::Incompatible,
                        "" if mandatory == Some(false) => Kind::Optional,
                        _ => Kind::Required,
                    },
                }
            })
            .collect();
        // Mods written in another language than Java need the mod that runs it.
        if !matches!(
            language.as_str(),
            "" | "javafml" | "lowcodefml" | "minecraft"
        ) && !dependencies.iter().any(|known| known.id == language)
        {
            dependencies.push(Dependency {
                id: language.clone(),
                range: String::new(),
                kind: Kind::Required,
            });
        }
        let name = text(value, "displayName");
        Mod {
            name: if name.is_empty() { id.clone() } else { name },
            id,
            version,
            loader: Loader::NeoForge,
            also_known_as: Vec::new(),
            dependencies,
        }
    };
    Some(mods.iter().map(read).collect())
}

fn fabric(data: &[u8]) -> Option<Mod> {
    let source = String::from_utf8_lossy(data);
    let file: Value = serde_json::from_str(&source)
        // Fabric accepts line breaks inside texts.
        .or_else(|_| serde_json::from_str(&source.replace(['\n', '\r', '\t'], " ")))
        .ok()?;
    let id = file["id"].as_str()?.to_owned();
    let mut dependencies = Vec::new();
    for (field, kind) in [("depends", Kind::Required), ("breaks", Kind::Incompatible)] {
        for (id, range) in file[field].as_object().into_iter().flatten() {
            let range = match range {
                Value::Array(ranges) => ranges
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("||"),
                range => range.as_str().unwrap_or("*").to_owned(),
            };
            dependencies.push(Dependency {
                id: id.clone(),
                range,
                kind,
            });
        }
    }
    Some(Mod {
        name: file["name"].as_str().unwrap_or(&id).to_owned(),
        version: file["version"].as_str().unwrap_or_default().to_owned(),
        loader: Loader::Fabric,
        also_known_as: file["provides"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect(),
        dependencies,
        id,
    })
}

/// Remembers the jars already read, by hash.
#[derive(Default)]
pub struct Inspector {
    known: Mutex<HashMap<String, Arc<Jar>>>,
}

impl Inspector {
    /// Jars that cannot be read are left out.
    pub fn inspect(&self, files: Vec<(String, std::path::PathBuf)>) -> HashMap<String, Arc<Jar>> {
        let missing: Vec<_> = {
            let known = self.known.lock().unwrap();
            files
                .iter()
                .filter(|(hash, _)| !known.contains_key(hash))
                .collect()
        };
        let read: Vec<_> = missing
            .par_iter()
            .filter_map(|(hash, path)| Some((hash.clone(), Arc::new(inspect(path).ok()?))))
            .collect();
        let mut known = self.known.lock().unwrap();
        known.extend(read);
        files
            .into_iter()
            .filter_map(|(hash, _)| Some((hash.clone(), known.get(&hash)?.clone())))
            .collect()
    }
}

/// Reads the entries of a jar and of those inside it, until one is accepted.
fn any_entry(
    input: impl Read + Seek,
    wanted: &mut dyn FnMut(&str, &mut dyn Read) -> Result<bool>,
) -> Result<bool> {
    let mut archive = ZipArchive::new(input)?;
    for at in 0..archive.len() {
        let mut entry = archive.by_index(at)?;
        let name = entry.name().to_owned();
        if name.ends_with(".jar") {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            if any_entry(Cursor::new(bytes), wanted).unwrap_or(false) {
                return Ok(true);
            }
        } else if wanted(&name, &mut entry)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a jar contains a class, written `a/b/C`.
pub fn has_class(path: &Path, class: &str) -> bool {
    let file = format!("{class}.class");
    let found = |input| any_entry(input, &mut |name, _| Ok(name == file));
    fs::File::open(path).is_ok_and(|input| found(BufReader::new(input)).unwrap_or(false))
}

/// Whether the code or the mixins of a jar name a class, written `a/b/C`.
pub fn names_class(path: &Path, class: &str) -> bool {
    let dotted = class.replace('/', ".");
    let (slashes, dots) = (memmem::Finder::new(class), memmem::Finder::new(&dotted));
    let mut bytes = Vec::new();
    let mut names = |name: &str, entry: &mut dyn Read| {
        if !name.ends_with(".class") && !name.ends_with(".json") {
            return Ok(false);
        }
        bytes.clear();
        entry.read_to_end(&mut bytes)?;
        Ok(slashes.find(&bytes).is_some() || dots.find(&bytes).is_some())
    };
    fs::File::open(path)
        .is_ok_and(|input| any_entry(BufReader::new(input), &mut names).unwrap_or(false))
}
