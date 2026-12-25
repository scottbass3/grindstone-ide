//! Adding, removing, updating and finding again the files of the lock.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;

use crate::{
    Progress, curseforge, github, http,
    jar::{Inspector, Jar, Kind},
    modrinth,
    pack::{self, CurseForge, Entry, File},
    project::{Project, files},
    store::{Hashes, Store, hash_file},
};

/// A file that could not be downloaded, with what the user can do about it.
#[derive(Clone, Debug)]
pub struct Missing {
    pub key: String,
    pub file: File,
    pub reason: String,
}

fn download(store: &Store, url: &str, file: &File) -> Result<()> {
    store.receive(http::download(url)?, file)
}

/// Downloads what this computer does not have yet.
pub fn fetch(project: &Project, store: &Store, progress: Progress) -> Result<Vec<Missing>> {
    let missing = project.missing(store);
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    // The same file is often on Modrinth, even when it came from CurseForge.
    let unknown: Vec<String> = missing
        .iter()
        .filter(|(_, file)| file.modrinth.is_none())
        .map(|(_, file)| file.sha512.clone())
        .collect();
    let mut urls: HashMap<String, String> = HashMap::new();
    if !unknown.is_empty()
        && let Ok(found) = modrinth::identify(&unknown)
    {
        for version in found.values() {
            for file in &version.files {
                urls.insert(file.hashes.sha512.clone(), file.url.clone());
            }
        }
    }
    let on_curseforge: Vec<u32> = missing
        .iter()
        .filter(|(_, file)| {
            file.modrinth.is_none() && file.github.is_none() && !urls.contains_key(&file.sha512)
        })
        .filter_map(|(_, file)| file.curseforge.as_ref().map(|source| source.file))
        .collect();
    let mut curseforge_reason = None;
    let mut refused = HashSet::new();
    if !on_curseforge.is_empty() {
        match curseforge::Client::open().map(|client| client.files(&on_curseforge)) {
            None => {
                curseforge_reason = Some("Needs a CurseForge key, or a manual download".to_owned())
            }
            Some(Err(error)) => curseforge_reason = Some(format!("CurseForge: {error:#}")),
            Some(Ok(found)) => {
                for (_, file) in &missing {
                    let Some(source) = &file.curseforge else {
                        continue;
                    };
                    match found.iter().find(|found| found.id == source.file) {
                        Some(curseforge::File {
                            download_url: Some(url),
                            ..
                        }) => {
                            urls.entry(file.sha512.clone())
                                .or_insert_with(|| url.clone());
                        }
                        Some(_) => {
                            refused.insert(source.file);
                        }
                        None => {}
                    }
                }
            }
        }
    }

    let done = AtomicUsize::new(0);
    let total = missing.len();
    let get = |(key, file): &(String, File)| -> Option<Missing> {
        let url = file
            .modrinth
            .as_ref()
            .map(|source| &source.url)
            .or_else(|| urls.get(&file.sha512))
            .or(file.github.as_ref().map(|source| &source.url));
        let reason = match (url, &file.curseforge) {
            (Some(url), _) => download(store, url, file)
                .err()
                .map(|error| format!("{error:#}")),
            (None, Some(source)) if refused.contains(&source.file) => {
                Some("Its author only allows downloads from the CurseForge website".into())
            }
            (None, Some(_)) => Some(
                curseforge_reason
                    .clone()
                    .unwrap_or("No longer available on CurseForge".into()),
            ),
            (None, None) => Some("Local file: ask the person who added it".into()),
        };
        let done = done.fetch_add(1, Ordering::Relaxed) + 1;
        progress(done, total, file.file_name());
        reason.map(|reason| Missing {
            key: key.clone(),
            file: file.clone(),
            reason,
        })
    };
    // More at once gives nothing and annoys the platforms.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(6).build()?;
    Ok(pool.install(|| missing.par_iter().filter_map(get).collect()))
}

/// Looks for the files of the pack on Modrinth, by their hash, and for the side their
/// pages declare. Returns how many were found.
pub fn find_on_modrinth(project: &mut Project) -> Result<usize> {
    let unknown: Vec<String> = project
        .lock
        .files
        .values()
        .filter(|file| file.modrinth.is_none())
        .map(|file| file.sha512.clone())
        .collect();
    let mut found = 0;
    if !unknown.is_empty() {
        let versions = modrinth::identify(&unknown)?;
        for file in project.lock.files.values_mut() {
            if file.modrinth.is_some() {
                continue;
            }
            let source = versions.get(&file.sha512).and_then(|version| {
                let same = |found: &&modrinth::VersionFile| found.hashes.sha512 == file.sha512;
                Some(version.source(version.files.iter().find(same)?))
            });
            found += usize::from(source.is_some());
            file.modrinth = source;
        }
        project.save()?;
    }
    let without_side = |file: &&File| {
        let source = file.modrinth.as_ref();
        file.is_mod() && source.is_some_and(|source| source.side.is_none())
    };
    let ids: BTreeSet<String> = project
        .lock
        .files
        .values()
        .filter(without_side)
        .filter_map(|file| Some(file.modrinth.as_ref()?.project.clone()))
        .collect();
    if !ids.is_empty() {
        let ids: Vec<String> = ids.into_iter().collect();
        let sides: HashMap<String, _> = modrinth::projects(&ids)?
            .into_iter()
            .filter_map(|project| Some((project.id.clone(), project.side()?)))
            .collect();
        for file in project.lock.files.values_mut().filter(|file| file.is_mod()) {
            if let Some(source) = &mut file.modrinth
                && source.side.is_none()
            {
                source.side = sides.get(&source.project).copied();
            }
        }
    }
    project.save()?;
    Ok(found)
}

/// Changes what the author decided about a mod.
pub fn decide(project: &mut Project, key: &str, change: impl FnOnce(&mut Entry)) -> Result<()> {
    let entry = project.manifest.mods.get_mut(key);
    change(entry.with_context(|| format!("no mod named {key}"))?);
    project.save()
}

/// Takes missing files from a file or a folder, such as the downloads.
pub fn provide(project: &Project, store: &Store, path: &Path) -> Result<Vec<String>> {
    let missing = project.missing(store);
    let candidates: Vec<PathBuf> = if path.is_dir() {
        // Names can change while downloading, sizes do not.
        let sizes: HashSet<u64> = missing.iter().map(|(_, file)| file.size).collect();
        std::fs::read_dir(path)?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.metadata()
                    .is_ok_and(|data| data.is_file() && sizes.contains(&data.len()))
            })
            .collect()
    } else {
        vec![path.to_owned()]
    };
    let mut found = Vec::new();
    for candidate in candidates {
        let hashes = hash_file(&candidate)?;
        let matches = missing
            .iter()
            .find(|(_, file)| file.sha512 == hashes.sha512);
        if let Some((key, _)) = matches {
            store.add(&candidate)?;
            found.push(key.clone());
        }
    }
    if found.is_empty() && !path.is_dir() {
        bail!("{} is not one of the missing files", path.display());
    }
    Ok(found)
}

/// A mod found while searching.
#[derive(Clone, Debug)]
pub struct Found {
    pub source: Source,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Modrinth(String),
    CurseForge(u32),
    /// A file of a release.
    GitHub {
        repository: String,
        release: String,
        asset: Box<github::Asset>,
    },
}

/// Files of the release at this address, or of the latest one of the repository.
fn on_github(project: &Project, address: &str) -> Result<Vec<Found>> {
    let (repository, release) = github::release(address)?;
    let manifest = &project.manifest;
    let files = github::candidates(&release, manifest.loader, &manifest.minecraft, None);
    if files.is_empty() {
        bail!(
            "The release {} of {repository} has no mod for {}",
            release.tag_name,
            manifest.loader
        );
    }
    let found = files.into_iter().map(|asset| Found {
        name: asset.name.clone(),
        description: format!("Release {} of {repository}, on GitHub", release.tag_name),
        source: Source::GitHub {
            repository: repository.clone(),
            release: release.tag_name.clone(),
            asset: Box::new(asset.clone()),
        },
    });
    Ok(found.collect())
}

/// Modrinth first, then CurseForge if there is a key. The address of a repository of GitHub
/// gives the files of its releases.
pub fn search(project: &Project, query: &str) -> Result<Vec<Found>> {
    if query.trim().starts_with("https://github.com/") {
        return on_github(project, query);
    }
    let manifest = &project.manifest;
    let mut found: Vec<Found> = modrinth::search(query, &manifest.minecraft, manifest.loader)?
        .into_iter()
        .filter(|hit| modrinth::folder(&hit.project_type).is_some())
        .map(|hit| Found {
            source: Source::Modrinth(hit.project_id),
            name: hit.title,
            description: hit.description,
        })
        .collect();
    if let Some(client) = curseforge::Client::open() {
        let more = client.search(query, &manifest.minecraft, manifest.loader)?;
        for hit in more {
            if !found
                .iter()
                .any(|known| known.name.eq_ignore_ascii_case(&hit.name))
            {
                found.push(Found {
                    source: Source::CurseForge(hit.id),
                    name: hit.name,
                    description: hit.summary,
                });
            }
        }
    }
    Ok(found)
}

fn add_entry(project: &mut Project, store: &Store, name: Option<&str>, file: File) -> String {
    let jar = file
        .is_mod()
        .then(|| crate::jar::inspect(&store.path(&file.sha512)).ok())
        .flatten();
    let main = jar
        .as_ref()
        .and_then(|jar| jar.main(project.manifest.loader));
    let stem = file
        .file_name()
        .rsplit_once('.')
        .map_or(file.file_name(), |(stem, _)| stem);
    let name = name
        .map(str::to_owned)
        .or_else(|| main.map(|main| main.name.clone()))
        .unwrap_or_else(|| stem.to_owned());
    let key = project.free_key(main.map_or(&name, |main| &main.id));
    project.manifest.mods.insert(
        key.clone(),
        Entry {
            name,
            ..Entry::default()
        },
    );
    project.lock.files.insert(key.clone(), file);
    key
}

fn is_present(project: &Project, modrinth: &str) -> bool {
    project.lock.files.values().any(|file| {
        file.modrinth
            .as_ref()
            .is_some_and(|source| source.project == modrinth)
    })
}

fn modrinth_file(store: &Store, folder: &str, version: &modrinth::Version) -> Result<File> {
    let source = version.file().context("this version has no file")?;
    let file = File {
        path: format!("{folder}/{}", source.filename),
        size: source.size,
        sha1: source.hashes.sha1.clone(),
        sha512: source.hashes.sha512.clone(),
        modrinth: Some(version.source(source)),
        ..File::default()
    };
    crate::paths::safe(&file.path)?;
    if !store.has(&file) {
        download(store, &source.url, &file)?;
    }
    Ok(file)
}

fn curseforge_file(store: &Store, found: &curseforge::File) -> Result<File> {
    let path = format!("mods/{}", found.file_name);
    crate::paths::safe(&path)?;
    let url = found.download_url.as_deref().with_context(|| {
        format!(
            "The author of {} only allows downloads from the CurseForge website: \
             download it there, then add the file",
            found.file_name
        )
    })?;
    let sha1 = found
        .sha1()
        .context("CurseForge gives no hash for this file")?;
    let hashes = store.receive_new(http::download(url)?, |hashes| {
        if !hashes.sha1.eq_ignore_ascii_case(sha1) {
            bail!("{} was damaged while downloading", found.file_name);
        }
        Ok(())
    })?;
    Ok(File {
        path,
        size: hashes.size,
        sha1: hashes.sha1,
        sha512: hashes.sha512,
        curseforge: Some(CurseForge {
            project: found.mod_id,
            file: found.id,
        }),
        ..File::default()
    })
}

/// Adds the latest compatible version of a mod, with the mods it requires.
/// The project is only changed if everything could be downloaded.
pub fn add(
    project: &mut Project,
    store: &Store,
    source: &Source,
    progress: Progress,
) -> Result<Vec<String>> {
    let mut changed = project.clone();
    let mut added = Vec::new();
    match source {
        Source::Modrinth(id) => add_modrinth(&mut changed, store, id, &mut added, progress)?,
        Source::CurseForge(id) => {
            let (minecraft, loader) = (&project.manifest.minecraft, project.manifest.loader);
            let client = curseforge::Client::open().context("Needs a CurseForge key")?;
            let versions = client.versions(*id, minecraft, loader)?;
            let found = curseforge::preferred(&versions)
                .with_context(|| format!("No version for Minecraft {minecraft} and {loader}"))?;
            progress(0, 1, &found.file_name);
            let file = curseforge_file(store, found)?;
            added.push(add_entry(&mut changed, store, None, file));
        }
        Source::GitHub {
            repository,
            release,
            asset,
        } => {
            progress(0, 1, &asset.name);
            let file = github::receive(store, repository, release, asset)?;
            if let Some((key, _)) = changed
                .lock
                .files
                .iter()
                .find(|(_, known)| known.sha512 == file.sha512 || known.path == file.path)
            {
                bail!("{} is already in the pack", changed.manifest.mods[key].name);
            }
            added.push(add_entry(&mut changed, store, None, file));
        }
    }
    changed.save()?;
    *project = changed;
    Ok(added)
}

fn add_modrinth(
    project: &mut Project,
    store: &Store,
    id: &str,
    added: &mut Vec<String>,
    progress: Progress,
) -> Result<()> {
    let mut waiting = vec![id.to_owned()];
    while let Some(id) = waiting.pop() {
        let found = modrinth::project(&id)?;
        if is_present(project, &found.id) {
            if added.is_empty() {
                bail!("{} is already in the pack", found.title);
            }
            continue;
        }
        let folder = modrinth::folder(&found.project_type)
            .with_context(|| format!("{} is not a mod", found.title))?;
        let versions =
            modrinth::versions(&found, &project.manifest.minecraft, project.manifest.loader)?;
        let version = modrinth::preferred(&versions).with_context(|| {
            format!(
                "{} has no version for Minecraft {} and {}",
                found.title, project.manifest.minecraft, project.manifest.loader
            )
        })?;
        progress(added.len(), added.len() + waiting.len() + 1, &found.title);
        let file = modrinth_file(store, folder, version)?;
        added.push(add_entry(project, store, Some(&found.title), file));
        waiting.extend(
            version
                .dependencies
                .iter()
                .filter(|dependency| dependency.dependency_type == "required")
                .filter_map(|dependency| dependency.project_id.clone())
                .filter(|id| !is_present(project, id)),
        );
    }
    Ok(())
}

/// Adds a jar or a pack from this computer.
pub fn add_file(project: &mut Project, store: &Store, path: &Path) -> Result<String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("this file has no usable name")?;
    let folder = match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("jar") => "mods",
        Some("zip") => {
            if is_shader(path) {
                "shaderpacks"
            } else {
                "resourcepacks"
            }
        }
        _ => bail!("Only jar and zip files can be added"),
    };
    let Hashes { size, sha1, sha512 } = store.add(path)?;
    add_known(
        project,
        store,
        File {
            path: format!("{folder}/{name}"),
            size,
            sha1,
            sha512,
            ..File::default()
        },
    )
}

/// Adds a file that is already in the store, after looking for its origin.
pub fn add_known(project: &mut Project, store: &Store, mut file: File) -> Result<String> {
    if let Some((key, _)) = project
        .lock
        .files
        .iter()
        .find(|(_, known)| known.sha512 == file.sha512 || known.path == file.path)
    {
        bail!(
            "{} is already in the pack",
            project.manifest.mods.get(key).map_or(key, |e| &e.name)
        );
    }
    if let Ok(found) = modrinth::identify(std::slice::from_ref(&file.sha512))
        && let Some(version) = found.get(&file.sha512)
    {
        file.modrinth = version
            .files
            .iter()
            .find(|found| found.hashes.sha512 == file.sha512)
            .map(|found| version.source(found));
    }
    let key = add_entry(project, store, None, file);
    project.save()?;
    Ok(key)
}

fn is_shader(path: &Path) -> bool {
    std::fs::File::open(path)
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
        .is_some_and(|archive| {
            archive
                .file_names()
                .any(|name| name.starts_with("shaders/"))
        })
}

pub fn remove(project: &mut Project, key: &str) -> Result<()> {
    if project.manifest.mods.remove(key).is_none() {
        bail!("no mod named {key}");
    }
    project.lock.files.remove(key);
    project.save()
}

pub fn set_disabled(project: &mut Project, key: &str, disabled: bool) -> Result<()> {
    let entry = project
        .manifest
        .mods
        .get_mut(key)
        .with_context(|| format!("no mod named {key}"))?;
    entry.disabled = disabled;
    project.save()
}

/// Remembers a decision about a mod, or about a file of the project. Empty to forget it.
pub fn set_note(project: &mut Project, target: &str, text: &str) -> Result<()> {
    let text = Some(text.trim().to_owned()).filter(|text| !text.is_empty());
    if let Some(entry) = project.manifest.mods.get_mut(target) {
        entry.note = text;
    } else if let Some(text) = text {
        project.manifest.notes.insert(target.to_owned(), text);
    } else {
        project.manifest.notes.remove(target);
    }
    project.save()
}

/// Enabled mods that stop working without this one.
pub fn dependents(project: &Project, jars: &HashMap<String, Arc<Jar>>, key: &str) -> Vec<String> {
    let loader = project.manifest.loader;
    let jar_of = |key: &str| jars.get(&project.lock.files.get(key)?.sha512);
    let Some(removed) = jar_of(key) else {
        return Vec::new();
    };
    let gone: BTreeSet<&str> = removed
        .mods_for(loader)
        .map(|found| found.id.as_str())
        .collect();
    project
        .enabled()
        .filter(|(other, _)| *other != key)
        .filter(|(other, _)| {
            jar_of(other).is_some_and(|jar| {
                jar.mods_for(loader).any(|found| {
                    found.dependencies.iter().any(|dependency| {
                        dependency.kind == Kind::Required && gone.contains(dependency.id.as_str())
                    })
                })
            })
        })
        .map(|(other, _)| project.manifest.mods[other].name.clone())
        .collect()
}

/// Metadata of every jar this computer has, by SHA-512.
pub fn inspect(
    project: &Project,
    store: &Store,
    inspector: &Inspector,
) -> HashMap<String, Arc<Jar>> {
    let jars = project
        .lock
        .files
        .values()
        .filter(|file| file.is_mod() && store.has(file))
        .map(|file| (file.sha512.clone(), store.path(&file.sha512)))
        .collect();
    inspector.inspect(jars)
}

#[derive(Clone, Debug)]
pub struct Available {
    pub key: String,
    pub name: String,
    pub from: String,
    pub to: String,
    target: Target,
}

#[derive(Clone, Debug)]
enum Target {
    Modrinth(Box<modrinth::Version>),
    CurseForge(Box<curseforge::File>),
    GitHub(String, String, Box<github::Asset>),
}

impl Available {
    /// `None` when the file would stay the same.
    pub(crate) fn modrinth(
        key: &str,
        name: String,
        file: &File,
        version: &modrinth::Version,
    ) -> Option<Self> {
        let new = version.file()?;
        if version.id == file.modrinth.as_ref()?.version || new.hashes.sha512 == file.sha512 {
            return None;
        }
        Some(Self {
            key: key.to_owned(),
            name,
            from: file.file_name().to_owned(),
            to: match version.version_type.as_str() {
                "alpha" | "beta" => format!("{} ({})", new.filename, version.version_type),
                _ => new.filename.clone(),
            },
            target: Target::Modrinth(Box::new(version.clone())),
        })
    }

    pub(crate) fn curseforge(key: &str, name: String, file: &File, new: &curseforge::File) -> Self {
        Self {
            key: key.to_owned(),
            name,
            from: file.file_name().to_owned(),
            to: new.file_name.clone(),
            target: Target::CurseForge(Box::new(new.clone())),
        }
    }
}

/// Newer versions of the mods. Files only known by CurseForge need a key.
pub fn updates(project: &Project) -> Result<Vec<Available>> {
    let (minecraft, loader) = (&project.manifest.minecraft, project.manifest.loader);
    let mods: Vec<(&String, &File)> = project
        .lock
        .files
        .iter()
        .filter(|(_, file)| file.is_mod())
        .collect();
    let name = |key: &String| {
        project
            .manifest
            .mods
            .get(key)
            .map_or_else(|| key.clone(), |entry| entry.name.clone())
    };
    let hashes: Vec<String> = mods
        .iter()
        .filter(|(_, file)| file.modrinth.is_some())
        .map(|(_, file)| file.sha512.clone())
        .collect();
    let latest = modrinth::latest(&hashes, minecraft, loader)?;
    let mut found: Vec<Available> = mods
        .iter()
        .filter_map(|(key, file)| {
            Available::modrinth(key, name(key), file, latest.get(&file.sha512)?)
        })
        .collect();
    if let Some(client) = curseforge::Client::open() {
        for (key, file) in mods.iter().filter(|(_, file)| file.modrinth.is_none()) {
            let Some(source) = &file.curseforge else {
                continue;
            };
            let versions = client.versions(source.project, minecraft, loader)?;
            if let Some(new) = curseforge::preferred(&versions)
                && new.id > source.file
            {
                found.push(Available::curseforge(key, name(key), file, new));
            }
        }
    }
    for (key, file) in &mods {
        let (Some(source), None) = (&file.github, &file.modrinth) else {
            continue;
        };
        // A repository that is gone must not hide the other updates.
        let Ok((repository, release)) = github::release(&source.repository) else {
            continue;
        };
        if release.tag_name == source.release {
            continue;
        }
        let files = github::candidates(&release, loader, minecraft, Some(file.file_name()));
        if let [asset] = files[..] {
            found.push(Available {
                key: (*key).clone(),
                name: name(key),
                from: file.file_name().to_owned(),
                to: asset.name.clone(),
                target: Target::GitHub(
                    repository,
                    release.tag_name.clone(),
                    Box::new(asset.clone()),
                ),
            });
        }
    }
    found.sort_by_key(|update| update.name.to_lowercase());
    Ok(found)
}

/// Downloads what an update brings.
pub(crate) fn file_of(store: &Store, update: &Available) -> Result<File> {
    match &update.target {
        Target::Modrinth(version) => modrinth_file(store, "mods", version),
        Target::CurseForge(found) => curseforge_file(store, found),
        Target::GitHub(repository, release, asset) => {
            github::receive(store, repository, release, asset)
        }
    }
}

/// Replaces a file of the lock, whose entry keeps its key and its note.
pub fn update(project: &mut Project, store: &Store, update: &Available) -> Result<()> {
    let file = file_of(store, update)?;
    if !project.manifest.mods.contains_key(&update.key) {
        bail!("no mod named {}", update.key);
    }
    project.lock.files.insert(update.key.clone(), file);
    project.save()
}

/// Config files whose name starts like the mod's, to help cleaning up.
pub fn related_files(project: &Project, id: &str) -> Vec<String> {
    let plain = |text: &str| pack::slug(text).replace('-', "");
    let id = plain(id);
    files(&project.content())
        .into_iter()
        .filter(|path| {
            path.strip_prefix("config/").is_some_and(|rest| {
                let first = rest.split(['/', '.']).next().unwrap_or(rest);
                let first = plain(first);
                first == id
                    || ["client", "common", "server"]
                        .iter()
                        .any(|suffix| first.strip_suffix(suffix) == Some(&id))
            })
        })
        .collect()
}
