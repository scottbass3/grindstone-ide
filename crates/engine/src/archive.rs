//! Packs received as an archive: `.mrpack`, CurseForge's `.zip`, or an exported instance.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;
use serde::Deserialize;
use zip::ZipArchive;

use crate::{
    Progress, curseforge, http,
    import::{self, Kind, Listed, Source},
    modrinth,
    pack::{CurseForge, File, GitHub, Loader, Manifest, Modrinth, Side},
    paths,
    store::Store,
};

/// More than any pack: a small archive can hide a huge one.
const MAX_SIZE: u64 = 16 << 30;
const MAX_FILES: usize = 300_000;

/// A folder that only lasts as long as it is used.
#[derive(Debug)]
pub struct Extracted(PathBuf);

impl Drop for Extracted {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Zip = ZipArchive<BufReader<fs::File>>;

fn text(zip: &mut Zip, name: &str) -> Option<String> {
    let file = zip.by_name(name).ok()?;
    std::io::read_to_string(std::io::Read::take(file, 64 << 20)).ok()
}

/// Copies what is below `from` into a folder, except for unsafe or strange entries.
/// Returns the paths that were written.
fn extract(zip: &mut Zip, from: &str, into: &Path, budget: &mut u64) -> Result<Vec<String>> {
    let mut written = Vec::new();
    for at in 0..zip.len() {
        let mut entry = zip.by_index(at)?;
        let name = entry.name().replace('\\', "/");
        let Some(path) = name.strip_prefix(from) else {
            continue;
        };
        if path.is_empty() || entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let target = into.join(paths::safe(path)?);
        fs::create_dir_all(target.parent().context("no parent folder")?)?;
        let mut limited = std::io::Read::take(&mut entry, *budget + 1);
        let size = std::io::copy(&mut limited, &mut fs::File::create(&target)?)?;
        *budget = budget
            .checked_sub(size)
            .context("This archive is too large to be a pack")?;
        written.push(path.to_owned());
    }
    Ok(written)
}

pub fn open(path: &Path, store: &Store, progress: Progress) -> Result<Source> {
    let input = fs::File::open(path).with_context(|| format!("{} is not here", path.display()))?;
    let mut zip =
        ZipArchive::new(BufReader::new(input)).context("This file is not an archive of a pack")?;
    if zip.len() > MAX_FILES {
        bail!("This archive has too many files to be a pack");
    }
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let folder = paths::data().join("imports").join(format!(
        "{}-{}-{count}",
        crate::wrapper::now(),
        std::process::id()
    ));
    fs::create_dir_all(&folder)?;
    let extracted = Arc::new(Extracted(folder.clone()));
    let mut budget = MAX_SIZE;
    progress(0, 0, "Reading the archive");
    let mut source = if let Some(index) = text(&mut zip, "modrinth.index.json") {
        modrinth_pack(&mut zip, &index, folder, &mut budget)?
    } else if let Some(index) = text(&mut zip, "manifest.json") {
        curseforge_pack(&mut zip, &index, folder, store, &mut budget, progress)?
    } else {
        extract(&mut zip, "", &folder, &mut budget)?;
        instance(&folder, path)?
    };
    source.extracted = Some(extracted);
    Ok(source)
}

/// An instance exported by Prism, or a folder of the game, sometimes inside another folder.
fn instance(folder: &Path, archive: &Path) -> Result<Source> {
    let inner = fs::read_dir(folder)?.flatten().map(|entry| entry.path());
    let mut found = std::iter::once(folder.to_owned())
        .chain(inner.filter(|path| path.is_dir()))
        .filter_map(|folder| import::detect(&folder).ok());
    let mut source = found.next().context(
        "This archive is not a pack: it has neither an index of Modrinth or CurseForge, nor an \
         instance",
    )?;
    if source.kind == Kind::Folder {
        let name = archive.file_stem().unwrap_or_default();
        source.manifest.name = name.to_string_lossy().into_owned();
    }
    Ok(source)
}

fn base(name: String, version: String, minecraft: String) -> Manifest {
    Manifest {
        name,
        version: if version.trim().is_empty() {
            "1.0.0".into()
        } else {
            version
        },
        minecraft,
        memory: 4096,
        ..Manifest::default()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    #[serde(default)]
    version_id: String,
    #[serde(default)]
    name: String,
    files: Vec<IndexFile>,
    dependencies: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexFile {
    path: String,
    hashes: modrinth::Hashes,
    env: Option<Env>,
    downloads: Vec<String>,
    #[serde(default)]
    file_size: u64,
}

#[derive(Deserialize)]
struct Env {
    #[serde(default)]
    client: String,
    #[serde(default)]
    server: String,
}

/// Where an address of the index comes from, for the ones that can be used again.
fn origin(file: &mut File, url: &str) {
    if let Some(rest) = url.strip_prefix("https://cdn.modrinth.com/data/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if let [project, "versions", version, _] = parts[..] {
            file.modrinth = Some(Modrinth {
                project: project.to_owned(),
                version: version.to_owned(),
                url: url.to_owned(),
                side: None,
            });
        }
    } else if let Some(rest) = url.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if let [owner, name, "releases", "download", release, _] = parts[..] {
            file.github = Some(GitHub {
                repository: format!("{owner}/{name}"),
                release: release.to_owned(),
                url: url.to_owned(),
            });
        }
    }
}

fn modrinth_pack(zip: &mut Zip, index: &str, folder: PathBuf, budget: &mut u64) -> Result<Source> {
    let index: Index = serde_json::from_str(index).context("The index of this pack is damaged")?;
    let version = |name: &str| index.dependencies.get(name).cloned();
    let minecraft = version("minecraft").unwrap_or_default();
    let mut manifest = base(index.name, index.version_id, minecraft);
    let names = [
        ("neoforge", Loader::NeoForge),
        ("fabric-loader", Loader::Fabric),
        ("forge", Loader::Forge),
        ("quilt-loader", Loader::Quilt),
    ];
    if let Some((loader, version)) = names
        .iter()
        .find_map(|(name, loader)| Some((*loader, version(name)?)))
    {
        manifest.loader = loader;
        manifest.loader_version = version;
    }

    let mut source = Source::new(Kind::ModrinthArchive, folder.clone(), manifest);
    let mut without_origin = Vec::new();
    for found in index.files {
        paths::safe(&found.path)?;
        let mut file = File {
            path: found.path,
            size: found.file_size,
            sha1: found.hashes.sha1.to_lowercase(),
            sha512: found.hashes.sha512.to_lowercase(),
            ..File::default()
        };
        let is_hash = |text: &str, length: usize| {
            text.len() == length && text.bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        if !is_hash(&file.sha512, 128) || !is_hash(&file.sha1, 40) {
            bail!("The index of this pack has a wrong hash for {}", file.path);
        }
        for url in &found.downloads {
            if file.modrinth.is_none() && file.github.is_none() {
                origin(&mut file, url);
            }
        }
        if file.modrinth.is_none() && file.github.is_none() {
            without_origin.push(file.file_name().to_owned());
        }
        let (client, server) = found
            .env
            .map_or(Default::default(), |env| (env.client, env.server));
        let stem = file.file_name();
        source.listed.push(Listed {
            name: stem.rsplit_once('.').map_or(stem, |(stem, _)| stem).into(),
            optional: client == "optional" || server == "optional",
            side: match (client.as_str(), server.as_str()) {
                ("unsupported", _) => Some(Side::Server),
                (_, "unsupported") => Some(Side::Client),
                _ => None,
            },
            file,
        });
    }
    name_them(&mut source.listed);
    if !without_origin.is_empty() {
        source.notes.push(format!(
            "The IDE does not download from where these files are, so that they will have to be \
             added by hand: {}",
            without_origin.join(", ")
        ));
    }

    extract(zip, "overrides/", &folder, budget)?;
    for path in extract(zip, "client-overrides/", &folder, budget)? {
        source.sides.insert(path, Side::Client);
    }
    let staging = folder.join(".server-overrides");
    let mut left_out = 0;
    for path in extract(zip, "server-overrides/", &staging, budget)? {
        let target = folder.join(&path);
        if !path.starts_with("mods/") || target.exists() {
            left_out += 1;
            continue;
        }
        fs::create_dir_all(target.parent().context("no parent folder")?)?;
        fs::rename(staging.join(&path), target)?;
        source.sides.insert(path, Side::Server);
    }
    let _ = fs::remove_dir_all(&staging);
    if left_out > 0 {
        source.notes.push(format!(
            "{left_out} files are only for the server, and were left out: a project has the same \
             files on both sides"
        ));
    }
    Ok(source)
}

/// The index only has names of files. Without the network, they are enough.
fn name_them(listed: &mut [Listed]) {
    let id = |listed: &Listed| Some(listed.file.modrinth.as_ref()?.project.clone());
    let ids: HashSet<String> = listed.iter().filter_map(id).collect();
    let ids: Vec<String> = ids.into_iter().collect();
    let Ok(projects) = modrinth::projects(&ids) else {
        return;
    };
    let projects: HashMap<&str, &modrinth::Project> = projects
        .iter()
        .map(|project| (project.id.as_str(), project))
        .collect();
    for listed in listed {
        if let Some(source) = &mut listed.file.modrinth
            && let Some(project) = projects.get(source.project.as_str())
        {
            listed.name.clone_from(&project.title);
            source.side = project.side();
        }
    }
}

#[derive(Deserialize)]
struct CurseForgeIndex {
    minecraft: CurseForgeGame,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    files: Vec<CurseForgeFile>,
    #[serde(default)]
    overrides: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CurseForgeGame {
    version: String,
    #[serde(default)]
    mod_loaders: Vec<CurseForgeLoader>,
}

#[derive(Deserialize)]
struct CurseForgeLoader {
    id: String,
    #[serde(default)]
    primary: bool,
}

#[derive(Deserialize)]
struct CurseForgeFile {
    #[serde(rename = "projectID")]
    project: u32,
    #[serde(rename = "fileID")]
    file: u32,
    #[serde(default = "yes")]
    required: bool,
}

fn yes() -> bool {
    true
}

fn curseforge_pack(
    zip: &mut Zip,
    index: &str,
    folder: PathBuf,
    store: &Store,
    budget: &mut u64,
    progress: Progress,
) -> Result<Source> {
    let index: CurseForgeIndex =
        serde_json::from_str(index).context("The index of this pack is damaged")?;
    let mut manifest = base(index.name, index.version, index.minecraft.version);
    let loaders = &index.minecraft.mod_loaders;
    let loader = loaders.iter().find(|loader| loader.primary);
    if let Some(loader) = loader.or(loaders.first()) {
        let (name, version) = loader.id.split_once('-').unwrap_or((&loader.id, ""));
        manifest.loader = Loader::parse(name)
            .with_context(|| format!("This pack uses {name}, which is not supported"))?;
        manifest.loader_version = version.to_owned();
    }
    let mut source = Source::new(Kind::CurseForgeArchive, folder.clone(), manifest);
    let overrides = index.overrides.unwrap_or("overrides".into());
    let overrides = format!("{}/", overrides.trim_matches('/'));
    extract(zip, &overrides, &folder, budget)?;
    if index.files.is_empty() {
        return Ok(source);
    }

    let client = curseforge::Client::open().context(
        "This archive only has the numbers of its mods: a CurseForge key is needed to know \
         them. Without one, install the pack with the CurseForge app or Prism Launcher, then \
         import that instance",
    )?;
    let ids: Vec<u32> = index.files.iter().map(|file| file.file).collect();
    let projects: Vec<u32> = index.files.iter().map(|file| file.project).collect();
    let files = client.files(&ids)?;
    let projects = client.projects(&projects)?;
    let hashes: Vec<String> = files
        .iter()
        .filter_map(|file| file.sha1().map(str::to_lowercase))
        .collect();
    // Modrinth often has the same files, and tells the hash that the project needs.
    let same = modrinth::identify_sha1(&hashes).unwrap_or_default();

    let done = AtomicUsize::new(0);
    let total = index.files.len();
    let find = |wanted: &CurseForgeFile| -> Result<Listed, String> {
        let project = projects.iter().find(|project| project.id == wanted.project);
        let label = project.map_or_else(
            || format!("project {}", wanted.project),
            |project| project.name.clone(),
        );
        let found = files.iter().find(|file| file.id == wanted.file);
        let found = found.ok_or_else(|| format!("{label}: no longer on CurseForge"))?;
        let at = done.fetch_add(1, Ordering::Relaxed) + 1;
        progress(at, total, &found.file_name);
        let folder = project.map_or("mods", curseforge::Project::folder);
        let sha1 = found.sha1().map(str::to_lowercase).unwrap_or_default();
        let twin = same.get(&sha1).and_then(|version| {
            let file = version.files.iter().find(|file| file.hashes.sha1 == sha1)?;
            Some((version, file))
        });
        let path = format!("{folder}/{}", found.file_name);
        paths::safe(&path).map_err(|error| error.to_string())?;
        let file = match twin {
            Some((version, twin)) => File {
                size: twin.size,
                sha1,
                sha512: twin.hashes.sha512.clone(),
                modrinth: Some(version.source(twin)),
                ..File::default()
            },
            None => {
                let page = format!("https://www.curseforge.com/projects/{}", wanted.project);
                let url = found.download_url.as_deref().ok_or_else(|| {
                    format!("{label}: only on the website of CurseForge ({page})")
                })?;
                let receive = || {
                    store.receive_new(http::download(url)?, |hashes| {
                        if !sha1.is_empty() && !hashes.sha1.eq_ignore_ascii_case(&sha1) {
                            bail!("damaged while downloading");
                        }
                        Ok(())
                    })
                };
                let hashes = receive().map_err(|error| format!("{label}: {error:#}"))?;
                File {
                    size: hashes.size,
                    sha1: hashes.sha1,
                    sha512: hashes.sha512,
                    ..File::default()
                }
            }
        };
        Ok(Listed {
            name: label,
            optional: !wanted.required,
            side: None,
            file: File {
                path,
                curseforge: Some(CurseForge {
                    project: wanted.project,
                    file: wanted.file,
                }),
                ..file
            },
        })
    };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(6).build()?;
    let found: Vec<_> = pool.install(|| index.files.par_iter().map(find).collect());
    for found in found {
        match found {
            Ok(listed) => source.listed.push(listed),
            Err(reason) => source
                .notes
                .push(format!("Left out, to be added by hand: {reason}")),
        }
    }
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_come_from_the_addresses() {
        let mut file = File::default();
        origin(
            &mut file,
            "https://cdn.modrinth.com/data/AAAA/versions/BBBB/a.jar",
        );
        assert_eq!(file.modrinth.unwrap().version, "BBBB");
        let mut file = File::default();
        origin(
            &mut file,
            "https://github.com/a/b/releases/download/v1/c.jar",
        );
        assert_eq!(file.github.unwrap().repository, "a/b");
        let mut file = File::default();
        origin(&mut file, "https://example.com/a.jar");
        assert!(file.modrinth.is_none() && file.github.is_none());
    }
}
