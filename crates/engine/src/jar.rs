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

use crate::pack::{Loader, Side};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Jar {
    pub mods: Vec<Mod>,
    /// Mods found in the jars inside this one.
    pub nested: Vec<Mod>,
    /// Loaders this jar has metadata for.
    pub loaders: Vec<Loader>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mod {
    pub id: String,
    pub name: String,
    pub version: String,
    pub loader: Loader,
    pub license: String,
    /// Only when the loader enforces it.
    pub side: Option<Side>,
    /// It has something to start on the client, and nowhere else.
    pub starts_on_client: bool,
    pub also_known_as: Vec<String>,
    pub dependencies: Vec<Dependency>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Dependency {
    pub id: String,
    pub range: String,
    pub kind: Kind,
    /// Where the dependency is needed.
    pub side: Side,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Required,
    Optional,
    Incompatible,
}

impl Jar {
    /// Mods with the metadata that this loader reads.
    pub fn mods_for(&self, loader: Loader) -> impl Iterator<Item = &Mod> {
        let has = |wanted: &&Loader| self.mods.iter().any(|found| found.loader == **wanted);
        let read = loader.runs().iter().find(has).copied();
        self.mods
            .iter()
            .filter(move |found| Some(found.loader) == read)
    }

    /// Mods made for Fabric, which Connector can run on NeoForge.
    pub fn for_connector(&self) -> impl Iterator<Item = &Mod> {
        let is_fabric = |found: &&Mod| found.loader == Loader::Fabric;
        self.mods.iter().filter(is_fabric)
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
        let found = forge_like(&data, &manifest, Loader::NeoForge);
        jar.mods.extend(found.unwrap_or_default());
        jar.loaders.push(Loader::NeoForge);
    }
    if let Some(data) = entry(&mut archive, "META-INF/mods.toml") {
        let manifest = entry(&mut archive, "META-INF/MANIFEST.MF").unwrap_or_default();
        let found = forge_like(&data, &manifest, Loader::Forge);
        jar.mods.extend(found.unwrap_or_default());
        jar.loaders.push(Loader::Forge);
    } else if let Some(data) = entry(&mut archive, "mcmod.info") {
        jar.mods.extend(old_forge(&data));
        jar.loaders.push(Loader::Forge);
    }
    if let Some(data) = entry(&mut archive, "fabric.mod.json") {
        jar.mods.extend(fabric(&data));
        jar.loaders.push(Loader::Fabric);
    }
    if let Some(data) = entry(&mut archive, "quilt.mod.json") {
        jar.mods.extend(quilt(&data));
        jar.loaders.push(Loader::Quilt);
    }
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

/// `mods.toml`, whose format NeoForge kept.
fn forge_like(data: &[u8], manifest: &[u8], loader: Loader) -> Option<Vec<Mod>> {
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
    let of_file = |key| text(&toml::Value::Table(file.clone()), key);
    let (language, license) = (of_file("modLoader"), of_file("license"));
    let is_for_client = file.get("clientSideOnly").and_then(toml::Value::as_bool);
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
                    side: Side::parse(&text(dependency, "side")).unwrap_or(Side::Both),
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
                side: Side::Both,
            });
        }
        let name = text(value, "displayName");
        Mod {
            name: if name.is_empty() { id.clone() } else { name },
            id,
            version,
            loader,
            license: license.trim().to_owned(),
            side: (is_for_client == Some(true)).then_some(Side::Client),
            starts_on_client: false,
            also_known_as: Vec::new(),
            dependencies,
        }
    };
    Some(mods.iter().map(read).collect())
}

/// Loaders accept line breaks inside texts.
fn lenient_json(data: &[u8]) -> Option<Value> {
    let source = String::from_utf8_lossy(data);
    let source = source.trim_start_matches('\u{feff}');
    serde_json::from_str(source)
        .or_else(|_| serde_json::from_str(&source.replace(['\n', '\r', '\t'], " ")))
        .ok()
}

/// `mcmod.info`, until Minecraft 1.12. It is only informative: what a mod requires is
/// usually written in its code.
fn old_forge(data: &[u8]) -> Vec<Mod> {
    let Some(file) = lenient_json(data) else {
        return Vec::new();
    };
    let list = file.as_array().or(file["modList"].as_array());
    let read = |found: &Value| {
        let text = |key: &str| found[key].as_str().unwrap_or_default().to_owned();
        let id = text("modid");
        let requires = found["requiredMods"].as_array().into_iter().flatten();
        let is_followed = found["useDependencyInformation"].as_bool() == Some(true);
        let dependencies = requires
            .filter(|_| is_followed)
            .filter_map(|wanted| {
                let wanted = wanted.as_str()?;
                let (id, range) = wanted.split_once('@').unwrap_or((wanted, ""));
                Some(Dependency {
                    id: id.to_owned(),
                    range: range.to_owned(),
                    kind: Kind::Required,
                    side: Side::Both,
                })
            })
            .collect();
        (!id.is_empty()).then(|| Mod {
            name: Some(text("name"))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| id.clone()),
            version: text("version"),
            loader: Loader::Forge,
            license: String::new(),
            side: None,
            starts_on_client: false,
            also_known_as: Vec::new(),
            dependencies,
            id,
        })
    };
    list.into_iter().flatten().filter_map(read).collect()
}

/// A range of Quilt: a text, a list of choices, or `any` and `all`.
fn quilt_range(range: &Value) -> String {
    let join = |list: &Vec<Value>, by: &str| -> String {
        let parts: Vec<String> = list.iter().map(quilt_range).collect();
        parts.join(by)
    };
    match range {
        Value::String(text) => text.clone(),
        Value::Array(list) => join(list, "||"),
        Value::Object(rules) => match (&rules.get("any"), &rules.get("all")) {
            (Some(Value::Array(list)), _) => join(list, "||"),
            (_, Some(Value::Array(list))) => join(list, " "),
            _ => "*".into(),
        },
        _ => "*".into(),
    }
}

fn quilt(data: &[u8]) -> Option<Mod> {
    let file = lenient_json(data)?;
    let loader = &file["quilt_loader"];
    let id = loader["id"].as_str()?.to_owned();
    let mut dependencies = Vec::new();
    for (field, kind) in [("depends", Kind::Required), ("breaks", Kind::Incompatible)] {
        for wanted in loader[field].as_array().into_iter().flatten() {
            // A list means that any of them is enough.
            let Some(id) = wanted.as_str().or(wanted["id"].as_str()) else {
                continue;
            };
            let is_optional = wanted["optional"].as_bool() == Some(true);
            dependencies.push(Dependency {
                id: id.rsplit(':').next().unwrap_or(id).to_owned(),
                range: quilt_range(&wanted["versions"]),
                kind: if is_optional { Kind::Optional } else { kind },
                side: Side::Both,
            });
        }
    }
    let metadata = &loader["metadata"];
    let license = &metadata["license"];
    let starts = &loader["entrypoints"];
    Some(Mod {
        name: metadata["name"].as_str().unwrap_or(&id).to_owned(),
        version: loader["version"].as_str().unwrap_or_default().to_owned(),
        loader: Loader::Quilt,
        license: license
            .as_str()
            .or(license["id"].as_str())
            .unwrap_or_default()
            .to_owned(),
        side: match file["minecraft"]["environment"].as_str() {
            Some("client") => Some(Side::Client),
            Some("dedicated_server") => Some(Side::Server),
            _ => None,
        },
        starts_on_client: !starts["client_init"].is_null()
            && starts["init"].is_null()
            && starts["server_init"].is_null(),
        also_known_as: loader["provides"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|known| known.as_str().or(known["id"].as_str()))
            .map(|id| id.rsplit(':').next().unwrap_or(id).to_owned())
            .collect(),
        dependencies,
        id,
    })
}

fn fabric(data: &[u8]) -> Option<Mod> {
    let file = lenient_json(data)?;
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
                side: Side::Both,
            });
        }
    }
    Some(Mod {
        name: file["name"].as_str().unwrap_or(&id).to_owned(),
        version: file["version"].as_str().unwrap_or_default().to_owned(),
        loader: Loader::Fabric,
        license: match &file["license"] {
            Value::Array(names) => names
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" OR "),
            name => name.as_str().unwrap_or_default().to_owned(),
        },
        starts_on_client: file["entrypoints"]["client"].is_array()
            && file["entrypoints"]["main"].is_null()
            && file["entrypoints"]["server"].is_null(),
        side: match file["environment"].as_str() {
            Some("client") => Some(Side::Client),
            Some("server") => Some(Side::Server),
            _ => None,
        },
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
    clues: Mutex<HashMap<String, Clues>>,
}

/// What the code of a jar suggests about where it runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clues {
    /// Every class that the loader starts is reserved to this side.
    pub entry: Option<Side>,
    /// It only changes the code of the client, and brings no data.
    pub looks_client: bool,
}

/// Reads the code of a jar, which takes longer than its metadata.
fn clues(path: &Path) -> Result<Clues> {
    let mut archive = ZipArchive::new(BufReader::new(fs::File::open(path)?))?;
    let mut entries = Vec::new();
    let (mut mixins, mut has_data) = (Vec::new(), false);
    let markers = [
        "Lnet/neoforged/fml/common/Mod;",
        "Lnet/minecraftforge/fml/common/Mod;",
    ]
    .map(memmem::Finder::new);
    let mut bytes = Vec::new();
    for at in 0..archive.len() {
        let mut file = archive.by_index(at)?;
        let name = file.name().to_owned();
        has_data |= name.starts_with("data/") && name.ends_with(".json");
        let is_mixins = name.ends_with(".json") && name.contains("mixin") && !name.contains('/');
        if !name.ends_with(".class") && !is_mixins {
            continue;
        }
        bytes.clear();
        file.read_to_end(&mut bytes)?;
        if is_mixins {
            mixins.extend(serde_json::from_slice::<Value>(&bytes));
        } else if markers.iter().any(|marker| marker.find(&bytes).is_some()) {
            entries.extend(grindstone_kube_types::dist::of(&bytes));
        }
    }
    let only = |wanted: &str| {
        !entries.is_empty()
            && entries
                .iter()
                .all(|sides| matches!(sides.as_slice(), [side] if side == wanted))
    };
    let count = |field: &str| -> usize {
        let lists = mixins.iter().filter_map(|config| config[field].as_array());
        lists.map(Vec::len).sum()
    };
    Ok(Clues {
        entry: if only("CLIENT") {
            Some(Side::Client)
        } else if only("DEDICATED_SERVER") {
            Some(Side::Server)
        } else {
            None
        },
        looks_client: !has_data && count("client") > 0 && count("mixins") + count("server") == 0,
    })
}

impl Inspector {
    pub fn clues(&self, files: Vec<(String, std::path::PathBuf)>) -> HashMap<String, Clues> {
        let missing: Vec<_> = {
            let known = self.clues.lock().unwrap();
            let is_missing = |(hash, _): &&(String, _)| !known.contains_key(hash);
            files.iter().filter(is_missing).collect()
        };
        let read: Vec<_> = missing
            .par_iter()
            .map(|(hash, path)| (hash.clone(), clues(path).unwrap_or_default()))
            .collect();
        let mut known = self.clues.lock().unwrap();
        known.extend(read);
        files
            .into_iter()
            .filter_map(|(hash, _)| Some((hash.clone(), *known.get(&hash)?)))
            .collect()
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fabric_mods_tell_their_side() {
        let read = |more: &str| {
            let text = format!(r#"{{"id": "a", "version": "1", "license": "MIT"{more}}}"#);
            let found = fabric(text.as_bytes()).unwrap();
            (found.side, found.starts_on_client)
        };
        assert_eq!(read(""), (None, false));
        assert_eq!(
            read(r#", "environment": "client""#),
            (Some(Side::Client), false)
        );
        assert_eq!(read(r#", "environment": "*""#), (None, false));
        let entries = r#", "entrypoints": {"client": ["a.Client"]}"#;
        assert_eq!(read(entries), (None, true));
        let entries = r#", "entrypoints": {"client": ["a.Client"], "main": ["a.Main"]}"#;
        assert_eq!(read(entries), (None, false));
    }

    #[test]
    fn metadata_of_the_other_loaders_is_read() {
        let forge = br#"
            modLoader = "javafml"
            license = "MIT"
            clientSideOnly = true
            [[mods]]
            modId = "a"
            version = "${file.jarVersion}"
            [[dependencies.a]]
            modId = "forge"
            mandatory = true
            versionRange = "[47,)"
        "#;
        let found = forge_like(forge, b"Implementation-Version: 1.2\n", Loader::Forge).unwrap();
        assert_eq!(
            (found[0].version.as_str(), found[0].side),
            ("1.2", Some(Side::Client))
        );
        assert_eq!(found[0].dependencies[0].range, "[47,)");

        let quilt = quilt(
            br#"{"schema_version": 1, "quilt_loader": {"id": "b", "version": "2.0",
                "metadata": {"name": "B", "license": {"id": "LGPL-3.0"}},
                "provides": [{"id": "group:old_b"}],
                "depends": ["c", {"id": "group:d", "versions": {"any": [">=1", "0.5"]}},
                    {"id": "e", "optional": true}]}}"#,
        )
        .unwrap();
        let wanted: Vec<_> = quilt
            .dependencies
            .iter()
            .map(|wanted| (wanted.id.as_str(), wanted.range.as_str(), wanted.kind))
            .collect();
        assert_eq!(
            wanted,
            [
                ("c", "*", Kind::Required),
                ("d", ">=1||0.5", Kind::Required),
                ("e", "*", Kind::Optional)
            ]
        );
        assert_eq!(
            (quilt.license.as_str(), &quilt.also_known_as[..]),
            ("LGPL-3.0", &["old_b".to_owned()][..])
        );

        let old =
            old_forge(b"[{\"modid\": \"f\", \"description\": \"two\nlines\", \"version\": \"3\"}]");
        assert_eq!((old[0].id.as_str(), old[0].name.as_str()), ("f", "f"));

        let jar = Jar {
            mods: vec![quilt, fabric(br#"{"id": "b", "version": "2"}"#).unwrap()],
            ..Jar::default()
        };
        let read = |loader| {
            jar.mods_for(loader)
                .map(|found| found.loader)
                .collect::<Vec<_>>()
        };
        assert_eq!(read(Loader::Quilt), [Loader::Quilt]);
        assert_eq!(read(Loader::Fabric), [Loader::Fabric]);
        assert!(read(Loader::Forge).is_empty());
    }
}
