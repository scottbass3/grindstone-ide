//! Turns an existing instance into a project. The instance is only read.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;
use serde::Deserialize;
use walkdir::WalkDir;

use crate::{
    Progress,
    archive::Extracted,
    git::Repository,
    jar, modrinth,
    pack::{CurseForge, Entry, File, Loader, Lock, Manifest, Modrinth, Side, slug},
    paths,
    prism::{loader_uid, read_settings},
    project::{Project, Rules},
    store::Store,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Prism,
    CurseForge,
    ModrinthApp,
    Folder,
    ModrinthArchive,
    CurseForgeArchive,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Prism => "Prism Launcher",
            Kind::CurseForge => "CurseForge",
            Kind::ModrinthApp => "Modrinth App",
            Kind::Folder => "Folder",
            Kind::ModrinthArchive => "Modrinth archive",
            Kind::CurseForgeArchive => "CurseForge archive",
        }
    }
}

/// An instance, before looking at its files. Empty versions are to be asked.
#[derive(Clone, Debug)]
pub struct Source {
    pub kind: Kind,
    /// The game folder, which contains `mods`.
    pub game: PathBuf,
    /// `mods` is left empty until the import.
    pub manifest: Manifest,
    known: HashMap<String, Known>,
    /// Files that an archive only names.
    pub listed: Vec<Listed>,
    /// Sides told by an archive, by path.
    pub(crate) sides: HashMap<String, Side>,
    /// What to tell the user about an archive.
    pub notes: Vec<String>,
    /// Folder of an archive, deleted with the last copy of this.
    pub(crate) extracted: Option<Arc<Extracted>>,
}

impl Source {
    pub(crate) fn new(kind: Kind, game: PathBuf, manifest: Manifest) -> Self {
        Self {
            kind,
            game,
            manifest,
            known: HashMap::new(),
            listed: Vec::new(),
            sides: HashMap::new(),
            notes: Vec::new(),
            extracted: None,
        }
    }
}

/// A file to download, whose origin and hashes are known.
#[derive(Clone, Debug)]
pub struct Listed {
    pub name: String,
    pub file: File,
    pub optional: bool,
    pub side: Option<Side>,
}

/// What the launcher knows about a file, by name.
#[derive(Clone, Debug, Default)]
struct Known {
    name: String,
    sha1: Option<String>,
    sha512: Option<String>,
    modrinth: Option<Modrinth>,
    curseforge: Option<CurseForge>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Content,
    Personal,
    Runtime,
    Backup,
    Unknown,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Reason::Content => "Pack content",
            Reason::Personal => "Personal settings",
            Reason::Runtime => "Written by the game",
            Reason::Backup => "Backup copy",
            Reason::Unknown => "Unknown, your choice",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub path: String,
    pub size: u64,
    pub reason: Reason,
    pub included: bool,
}

/// Everything found in an instance, to be reviewed before creating the project.
#[derive(Clone, Debug)]
pub struct Survey {
    pub source: Source,
    /// Jars and packs, which go to the lock and the store.
    pub packages: Vec<Candidate>,
    pub files: Vec<Candidate>,
}

/// Files and size under one folder of the instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub path: String,
    pub is_folder: bool,
    pub files: usize,
    pub included: usize,
    pub size: u64,
    pub reason: Reason,
}

const CONTENT: &[&str] = &[
    "config",
    "configureddefaults",
    "data",
    "datapacks",
    "defaultconfigs",
    "emotes",
    "global_packs",
    "icon.png",
    "kubejs",
    "mods",
    "moonlight-global-datapacks",
    "openloader",
    "patchouli_books",
    "resourcepacks",
    "resources",
    "schematics",
    "scripts",
    "structures",
];

const PERSONAL: &[&str] = &[
    "options.txt",
    "optionsof.txt",
    "optionsshaders.txt",
    "servers.dat",
    "servers.dat_old",
    "screenshots",
    "xaero",
    "XaeroWaypoints",
    "XaeroWorldMap",
    "journeymap",
];

const RUNTIME: &[&str] = &[
    ".cache",
    ".fabric",
    ".mixin.out",
    ".sable",
    "backups",
    "cache",
    "command_history.txt",
    "coremods",
    "crash-reports",
    "debug",
    "downloads",
    "dynamic-data-pack-cache",
    "dynamic-resource-pack-cache",
    "fabricloader.log",
    "libraries",
    "local",
    "logs",
    "minecraftinstance.json",
    "moddata",
    "natives",
    "profile.json",
    "realms_persistence.json",
    "saves",
    "server-resource-packs",
    "simplebackups",
    "texturepacks",
    "usercache.json",
    "usernamecache.json",
    "versions",
    "webcache2",
];

/// Written by mods among the configs.
const RUNTIME_RULES: &[&str] = &[
    "config/ars_nouveau/search_index/",
    "config/jei/world/",
    "config/luckperms/",
    "config/spark/activity.json",
    "config/spark/tmp/",
    "config/spark/tmp-client/",
    "kubejs/probe/",
];

const BACKUPS: &[&str] = &["*.bak", "*.old", "*.tmp", "*~"];

fn default_rules() -> Rules {
    Rules {
        ignored: RUNTIME_RULES
            .iter()
            .chain(BACKUPS)
            .map(|rule| (*rule).to_owned())
            .collect(),
        ..Rules::default()
    }
}

/// `*-3.bak` files made by NeoForge end in `.bak`, those of others vary.
fn is_backup(path: &str) -> bool {
    let rules = Rules {
        ignored: BACKUPS.iter().map(|rule| (*rule).to_owned()).collect(),
        ..Rules::default()
    };
    rules.ignores(path) || path.contains("_backup")
}

pub(crate) fn classify(path: &str) -> Reason {
    let top = path.split('/').next().unwrap_or(path);
    let known = |list: &[&str]| list.iter().any(|name| name.eq_ignore_ascii_case(top));
    if known(RUNTIME) || default_rules().ignores(path) && !is_backup(path) {
        Reason::Runtime
    } else if known(PERSONAL) {
        Reason::Personal
    } else if !known(CONTENT) {
        Reason::Unknown
    } else if is_backup(path) {
        Reason::Backup
    } else {
        Reason::Content
    }
}

/// Jars and packs are downloaded again rather than saved in the project.
fn is_package(path: &str) -> bool {
    let Some((folder, name)) = path.split_once('/') else {
        return false;
    };
    let name = name.strip_suffix(".disabled").unwrap_or(name);
    match folder {
        "mods" => !name.contains('/') && name.ends_with(".jar"),
        "resourcepacks" | "shaderpacks" => !name.contains('/') && name.ends_with(".zip"),
        _ => false,
    }
}

fn json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    serde_json::from_slice(&bytes).with_context(|| format!("{} cannot be read", path.display()))
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Finds what kind of instance a folder is, and what it runs.
pub fn detect(folder: &Path) -> Result<Source> {
    let folder = folder
        .canonicalize()
        .with_context(|| format!("no such folder: {}", folder.display()))?;
    // The game folder may be given instead of the instance.
    let parent = folder
        .parent()
        .filter(|_| matches!(folder_name(&folder).as_str(), "minecraft" | ".minecraft"));
    let mut source = if let Some(root) = [Some(folder.as_path()), parent]
        .into_iter()
        .flatten()
        .find(|root| root.join("mmc-pack.json").exists())
    {
        prism(root)?
    } else if folder.join("minecraftinstance.json").exists() {
        curseforge(&folder)?
    } else {
        let modrinth = folder
            .parent()
            .filter(|parent| folder_name(parent) == "profiles")
            .and_then(Path::parent)
            .is_some_and(|root| root.join("app.db").exists());
        let game = [folder.join("minecraft"), folder.join(".minecraft")]
            .into_iter()
            .find(|game| game.join("mods").is_dir())
            .unwrap_or_else(|| folder.clone());
        if !["mods", "config", "kubejs"]
            .iter()
            .any(|name| game.join(name).is_dir())
        {
            bail!(
                "There is no instance in {}: it has no mods or config folder",
                folder.display()
            );
        }
        let kind = if modrinth {
            Kind::ModrinthApp
        } else {
            Kind::Folder
        };
        let manifest = Manifest {
            name: folder_name(&folder),
            ..Manifest::default()
        };
        Source::new(kind, game, manifest)
    };
    if source.manifest.minecraft.is_empty() || source.manifest.loader_version.is_empty() {
        guess_versions(&mut source);
    }
    if source.manifest.version.is_empty() {
        source.manifest.version = "1.0.0".into();
    }
    if source.manifest.memory == 0 {
        source.manifest.memory = 4096;
    }
    Ok(source)
}

#[derive(Deserialize)]
struct Components {
    components: Vec<Component>,
}

#[derive(Deserialize)]
struct Component {
    uid: String,
    #[serde(default)]
    version: String,
}

fn prism(root: &Path) -> Result<Source> {
    let components: Components = json(&root.join("mmc-pack.json"))?;
    let version = |uid: &str| {
        components
            .components
            .iter()
            .find(|component| component.uid == uid)
            .map(|component| component.version.clone())
    };
    let settings =
        read_settings(&fs::read_to_string(root.join("instance.cfg")).unwrap_or_default());
    let setting = |key: &str| {
        settings
            .iter()
            .find(|(known, value)| known == key && !value.is_empty())
            .map(|(_, value)| value.clone())
    };
    let loader = Loader::ALL
        .into_iter()
        .find(|loader| version(loader_uid(*loader)).is_some())
        .unwrap_or_default();
    let game = [root.join("minecraft"), root.join(".minecraft")]
        .into_iter()
        .find(|game| game.is_dir())
        .context("this instance has no game folder")?;
    let memory = setting("MaxMemAlloc")
        .filter(|_| setting("OverrideMemory").as_deref() == Some("true"))
        .and_then(|memory| memory.parse().ok())
        .unwrap_or_default();
    let known = prism_index(&game);
    let source = Source::new(
        Kind::Prism,
        game,
        Manifest {
            name: setting("name").unwrap_or_else(|| folder_name(root)),
            version: setting("ManagedPackVersionName")
                .filter(|version| version.len() < 30)
                .unwrap_or_default(),
            minecraft: version("net.minecraft").unwrap_or_default(),
            loader,
            loader_version: version(loader_uid(loader)).unwrap_or_default(),
            publish: Default::default(),
            memory,
            origin: setting("ManagedPackID").and_then(|id| {
                let platform = match setting("ManagedPackType")?.as_str() {
                    "flame" => "curseforge",
                    "modrinth" => "modrinth",
                    _ => return None,
                };
                Some(format!("{platform}:{id}"))
            }),
            mods: BTreeMap::new(),
            notes: BTreeMap::new(),
        },
    );
    Ok(Source { known, ..source })
}

fn prism_index(game: &Path) -> HashMap<String, Known> {
    let mut known = HashMap::new();
    for folder in ["mods", "resourcepacks", "shaderpacks"] {
        let index = fs::read_dir(game.join(folder).join(".index"));
        for entry in index.into_iter().flatten().flatten() {
            let Some(file) = fs::read_to_string(entry.path())
                .ok()
                .and_then(|text| text.parse::<toml::Table>().ok())
            else {
                continue;
            };
            let text = |path: &[&str]| -> Option<String> {
                let (first, rest) = path.split_first()?;
                rest.iter()
                    .try_fold(file.get(*first)?, |value, key| value.get(key))?
                    .as_str()
                    .map(str::to_owned)
            };
            let number = |key: &str| -> Option<u32> {
                file.get("update")?
                    .get("curseforge")?
                    .get(key)?
                    .as_integer()?
                    .try_into()
                    .ok()
            };
            let Some(name) = text(&["filename"]) else {
                continue;
            };
            let hash = |format: &str| {
                text(&["download", "hash"])
                    .filter(|_| text(&["download", "hash-format"]).as_deref() == Some(format))
            };
            let modrinth = || {
                Some(Modrinth {
                    project: text(&["update", "modrinth", "mod-id"])?,
                    version: text(&["update", "modrinth", "version"])?,
                    url: text(&["download", "url"]).filter(|url| !url.is_empty())?,
                    side: None,
                })
            };
            let curseforge = || {
                Some(CurseForge {
                    project: number("project-id")?,
                    file: number("file-id")?,
                })
            };
            known.insert(
                format!("{folder}/{name}"),
                Known {
                    name: text(&["name"]).unwrap_or_default(),
                    sha1: hash("sha1"),
                    sha512: hash("sha512"),
                    modrinth: modrinth(),
                    curseforge: curseforge(),
                },
            );
        }
    }
    known
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CurseForgeInstance {
    name: Option<String>,
    game_version: Option<String>,
    base_mod_loader: Option<BaseLoader>,
    #[serde(rename = "projectID")]
    project_id: Option<u32>,
    #[serde(default)]
    installed_addons: Vec<Addon>,
    allocated_memory: Option<f64>,
    #[serde(default)]
    is_memory_override: bool,
}

#[derive(Deserialize)]
struct BaseLoader {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Addon {
    #[serde(rename = "addonID")]
    addon_id: u32,
    #[serde(default)]
    name: String,
    file_name_on_disk: Option<String>,
    installed_file: Option<InstalledFile>,
}

#[derive(Deserialize)]
struct InstalledFile {
    id: u32,
    #[serde(default)]
    hashes: Vec<InstalledHash>,
}

#[derive(Deserialize)]
struct InstalledHash {
    #[serde(rename = "type")]
    kind: u32,
    value: String,
}

fn curseforge(folder: &Path) -> Result<Source> {
    let instance: CurseForgeInstance = json(&folder.join("minecraftinstance.json"))?;
    let loader_name = instance
        .base_mod_loader
        .map(|loader| loader.name)
        .unwrap_or_default();
    // `neoforge-21.1.228`, or `fabric-0.16.10-1.21.1`.
    let mut parts = loader_name.splitn(2, '-');
    let loader = parts.next().unwrap_or_default();
    let loader = match Loader::parse(loader) {
        Some(loader) => loader,
        None if loader.is_empty() => Loader::default(),
        None => bail!("This instance uses {loader}, which is not supported"),
    };
    let minecraft = instance.game_version.unwrap_or_default();
    let loader_version = parts.next().unwrap_or_default();
    let loader_version = loader_version
        .strip_suffix(&format!("-{minecraft}"))
        .unwrap_or(loader_version);
    let mut known = HashMap::new();
    for addon in instance.installed_addons {
        let (Some(name), Some(file)) = (addon.file_name_on_disk, addon.installed_file) else {
            continue;
        };
        let name = name.trim_end_matches(".disabled").to_owned();
        let found = Known {
            name: addon.name,
            sha1: file
                .hashes
                .into_iter()
                .find(|hash| hash.kind == 1)
                .map(|hash| hash.value.to_lowercase()),
            curseforge: Some(CurseForge {
                project: addon.addon_id,
                file: file.id,
            }),
            ..Known::default()
        };
        for folder in ["mods", "resourcepacks", "shaderpacks"] {
            known.insert(format!("{folder}/{name}"), found.clone());
        }
    }
    let source = Source::new(
        Kind::CurseForge,
        folder.to_owned(),
        Manifest {
            name: instance.name.unwrap_or_else(|| folder_name(folder)),
            loader_version: loader_version.to_owned(),
            memory: instance
                .allocated_memory
                .filter(|_| instance.is_memory_override)
                .unwrap_or_default() as u32,
            origin: instance
                .project_id
                .filter(|id| *id != 0)
                .map(|id| format!("curseforge:{id}")),
            minecraft,
            loader,
            ..Manifest::default()
        },
    );
    Ok(Source { known, ..source })
}

/// The log of the last run names the versions, when no launcher does.
fn guess_versions(source: &mut Source) {
    let Ok(log) = fs::read(source.game.join("logs/latest.log")) else {
        return;
    };
    let log = String::from_utf8_lossy(&log[..log.len().min(256 * 1024)]).into_owned();
    let after = |marker: &str| {
        let rest = log.split_once(marker)?.1;
        let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && !".-+".contains(c));
        let found = rest[..end.unwrap_or(rest.len())].trim_end_matches('.');
        (!found.is_empty()).then(|| found.to_owned())
    };
    let manifest = &mut source.manifest;
    if let Some(version) = after("--fml.neoForgeVersion, ") {
        manifest.loader = Loader::NeoForge;
        manifest.loader_version = version;
        manifest.minecraft = after("--fml.mcVersion, ").unwrap_or_default();
    } else if let Some(version) = after("--fml.forgeVersion, ") {
        manifest.loader = Loader::Forge;
        manifest.loader_version = version;
        manifest.minecraft = after("--fml.mcVersion, ").unwrap_or_default();
    }
    for (loader, marker) in [
        (Loader::Fabric, "with Fabric Loader "),
        (Loader::Quilt, "with Quilt Loader "),
    ] {
        if let Some(version) = after(marker) {
            manifest.loader = loader;
            manifest.loader_version = version;
            manifest.minecraft = after("Loading Minecraft ").unwrap_or_default();
        }
    }
}

/// Lists and sorts the files of an instance.
pub fn survey(source: Source) -> Survey {
    let (mut packages, mut files) = (Vec::new(), Vec::new());
    let entries = WalkDir::new(&source.game)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            // Launchers and mods keep their own files next to the mods.
            let hidden_mods = entry.depth() == 2
                && name.starts_with('.')
                && entry.path().parent() == Some(&source.game.join("mods"));
            entry.depth() == 0 || !hidden_mods && !matches!(name.as_ref(), ".git" | ".probe")
        })
        .flatten()
        .filter(|entry| entry.file_type().is_file());
    for entry in entries {
        let Some(path) = entry
            .path()
            .strip_prefix(&source.game)
            .ok()
            .and_then(Path::to_str)
        else {
            continue;
        };
        let path = path.replace('\\', "/");
        let size = entry.metadata().map_or(0, |data| data.len());
        let package = is_package(&path);
        let reason = if package {
            Reason::Content
        } else {
            classify(&path)
        };
        let list = if package { &mut packages } else { &mut files };
        // Nothing is in an archive by accident.
        let is_chosen = source.extracted.is_some() && reason == Reason::Unknown;
        list.push(Candidate {
            included: reason == Reason::Content || is_chosen,
            path,
            size,
            reason,
        });
    }
    packages.sort_by(|a, b| a.path.cmp(&b.path));
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Survey {
        source,
        packages,
        files,
    }
}

fn is_under(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Survey {
    /// Includes or leaves out a file, or everything in a folder.
    pub fn include(&mut self, path: &str, included: bool) {
        for file in self.packages.iter_mut().chain(&mut self.files) {
            if is_under(&file.path, path) {
                // Including a folder is not a reason to take what the game wrote there.
                file.included = included
                    && (file.path == path
                        || !matches!(file.reason, Reason::Backup)
                            && !(file.reason == Reason::Runtime
                                && CONTENT.iter().any(|top| is_under(&file.path, top))));
            }
        }
    }

    /// What is directly inside a folder of the instance, `""` being its root.
    pub fn groups(&self, folder: &str) -> Vec<Group> {
        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        for file in self
            .files
            .iter()
            .filter(|file| is_under(&file.path, folder))
        {
            let rest = file.path[folder.len()..].trim_start_matches('/');
            if rest.is_empty() {
                continue;
            }
            let (name, is_folder) = match rest.split_once('/') {
                Some((name, _)) => (name, true),
                None => (rest, false),
            };
            let path = if folder.is_empty() {
                name.to_owned()
            } else {
                format!("{folder}/{name}")
            };
            let group = groups.entry(path.clone()).or_insert(Group {
                path,
                is_folder,
                files: 0,
                included: 0,
                size: 0,
                reason: file.reason,
            });
            group.files += 1;
            group.size += file.size;
            group.included += usize::from(file.included);
            if file.reason == Reason::Content {
                group.reason = Reason::Content;
            }
        }
        let mut groups: Vec<Group> = groups.into_values().collect();
        groups.sort_by_key(|group| {
            let order = match group.reason {
                Reason::Content => 0,
                Reason::Unknown => 1,
                Reason::Personal => 2,
                Reason::Backup => 3,
                Reason::Runtime => 4,
            };
            (order, !group.is_folder, group.path.to_lowercase())
        });
        groups
    }

    pub fn included(&self) -> (usize, u64) {
        self.files
            .iter()
            .filter(|file| file.included)
            .fold((0, 0), |(count, size), file| (count + 1, size + file.size))
    }
}

pub struct Imported {
    pub project: Project,
    /// Files found on Modrinth, on CurseForge only, and nowhere.
    pub modrinth: usize,
    pub curseforge: usize,
    pub local: usize,
    /// Why Modrinth could not be asked.
    pub offline: Option<String>,
}

struct Package {
    file: File,
    disabled: bool,
    name: String,
    id: Option<String>,
}

fn read_package(source: &Source, store: &Store, candidate: &Candidate) -> Result<Package> {
    let origin = source.game.join(&candidate.path);
    let hashes = store.add(&origin)?;
    let path = candidate.path.trim_end_matches(".disabled").to_owned();
    // A launcher's index can be older than the file.
    let known = source.known.get(&path).filter(|known| match known {
        Known {
            sha512: Some(hash), ..
        } => hash.eq_ignore_ascii_case(&hashes.sha512),
        Known {
            sha1: Some(hash), ..
        } => hash.eq_ignore_ascii_case(&hashes.sha1),
        _ => false,
    });
    let metadata = path
        .starts_with("mods/")
        .then(|| jar::inspect(&store.path(&hashes.sha512)).ok())
        .flatten();
    let main = metadata
        .as_ref()
        .and_then(|jar| jar.main(source.manifest.loader));
    let stem = path.rsplit('/').next().unwrap_or(&path);
    let stem = stem.rsplit_once('.').map_or(stem, |(stem, _)| stem);
    let name = known
        .map(|known| known.name.clone())
        .filter(|name| !name.is_empty())
        .or_else(|| main.map(|main| main.name.clone()))
        .unwrap_or_else(|| stem.to_owned());
    Ok(Package {
        disabled: path != candidate.path,
        id: main.map(|main| main.id.clone()),
        name,
        file: File {
            size: hashes.size,
            sha1: hashes.sha1,
            sha512: hashes.sha512,
            modrinth: known.and_then(|known| known.modrinth.clone()),
            curseforge: known.and_then(|known| known.curseforge.clone()),
            path,
            ..File::default()
        },
    })
}

fn free_key(lock: &Lock, base: &str) -> String {
    std::iter::once(base.to_owned())
        .chain((2..).map(|number| format!("{base}-{number}")))
        .find(|key| !lock.files.contains_key(key))
        .unwrap()
}

/// Creates the project, with its first saved version.
pub fn create(
    survey: &Survey,
    root: &Path,
    store: &Store,
    ask_modrinth: bool,
    progress: Progress,
) -> Result<Imported> {
    let source = &survey.source;
    let mut manifest = source.manifest.clone();
    if manifest.minecraft.is_empty() || manifest.loader_version.is_empty() {
        bail!("The versions of Minecraft and of the loader are needed");
    }
    if root.starts_with(&source.game) {
        bail!("The project cannot be inside the instance");
    }
    if fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_some()) {
        bail!("{} is not empty", root.display());
    }

    let chosen: Vec<&Candidate> = survey
        .packages
        .iter()
        .filter(|file| file.included)
        .collect();
    let done = std::sync::atomic::AtomicUsize::new(0);
    let mut packages = chosen
        .par_iter()
        .map(|candidate| {
            let package = read_package(source, store, candidate);
            let done = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            progress(done, chosen.len(), &candidate.path);
            package
        })
        .collect::<Result<Vec<_>>>()?;

    let mut offline = None;
    if ask_modrinth && !packages.is_empty() {
        progress(0, 0, "Looking for the mods on Modrinth");
        let hashes: Vec<String> = packages.iter().map(|p| p.file.sha512.clone()).collect();
        match modrinth::identify(&hashes) {
            Ok(found) => {
                for package in &mut packages {
                    let Some(version) = found.get(&package.file.sha512) else {
                        continue;
                    };
                    let file = version
                        .files
                        .iter()
                        .find(|file| file.hashes.sha512 == package.file.sha512);
                    package.file.modrinth = file.map(|file| version.source(file));
                }
            }
            Err(error) => offline = Some(format!("{error:#}")),
        }
    }

    let mut lock = Lock::default();
    for package in packages {
        let base = package.id.as_deref().map(slug).filter(|id| !id.is_empty());
        let base = base.unwrap_or_else(|| match slug(&package.name) {
            name if name.is_empty() => "file".into(),
            name => name,
        });
        let key = free_key(&lock, &base);
        manifest.mods.insert(
            key.clone(),
            Entry {
                name: package.name,
                disabled: package.disabled,
                side: source.sides.get(&package.file.path).copied(),
                ..Entry::default()
            },
        );
        lock.files.insert(key, package.file);
    }
    for listed in &source.listed {
        let base = match slug(&listed.name) {
            name if name.is_empty() => "file".into(),
            name => name,
        };
        let key = free_key(&lock, &base);
        manifest.mods.insert(
            key.clone(),
            Entry {
                name: listed.name.clone(),
                optional: listed.optional,
                side: listed.side,
                ..Entry::default()
            },
        );
        lock.files.insert(key, listed.file.clone());
    }

    let project = Project::create(root, manifest, lock, default_rules())?;
    let files: Vec<&Candidate> = survey.files.iter().filter(|file| file.included).collect();
    for (at, file) in files.iter().enumerate() {
        if at % 50 == 0 {
            progress(at, files.len(), &file.path);
        }
        let target = project.content().join(paths::safe(&file.path)?);
        fs::create_dir_all(target.parent().unwrap())?;
        fs::copy(source.game.join(&file.path), &target)?;
        // Launchers may have made it read-only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o644))?;
        }
    }

    progress(0, 0, "Saving the first version");
    let repository = Repository::new(&project.root);
    repository.init()?;
    repository.save(&format!(
        "Import {} from {}",
        project.manifest.name,
        source.kind.label()
    ))?;

    let count = |test: fn(&File) -> bool| project.lock.files.values().filter(|f| test(f)).count();
    Ok(Imported {
        modrinth: count(|file| file.modrinth.is_some()),
        curseforge: count(|file| file.modrinth.is_none() && file.curseforge.is_some()),
        local: count(|file| {
            file.modrinth.is_none() && file.curseforge.is_none() && file.github.is_none()
        }),
        offline,
        project,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_sorted() {
        for (path, reason) in [
            ("config/a.toml", Reason::Content),
            ("config/a-1.toml.bak", Reason::Backup),
            ("config/jei/world/a.json", Reason::Runtime),
            ("logs/latest.log", Reason::Runtime),
            ("options.txt", Reason::Personal),
            ("something/a", Reason::Unknown),
        ] {
            assert_eq!(classify(path), reason, "{path}");
        }
        assert!(is_package("mods/a.jar.disabled"));
        assert!(!is_package("mods/.connector/a.jar"));
        assert!(!is_package("shaderpacks/a/b.zip"));
    }
}
