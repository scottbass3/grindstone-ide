//! Archives made from the project alone: the same project always gives the same archive.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use zip::{CompressionMethod, DateTime, ZipWriter, write::SimpleFileOptions};

use crate::{
    Progress,
    jar::Jar,
    pack::{File, Loader, Side, slug},
    problems::{self, Problem, Severity},
    project::{Project, files, is_personal},
    rights::{self, Target},
    server,
    side::Found,
    store::Store,
};

#[derive(Clone, Debug)]
pub struct Archive {
    pub path: PathBuf,
    pub size: u64,
    /// Files that the platform provides.
    pub linked: usize,
    pub included: usize,
}

/// Folders and files of the game that a server never reads.
const CLIENT_CONTENT: &[&str] = &[
    "resourcepacks/",
    "shaderpacks/",
    "screenshots/",
    "schematics/",
    "options.txt",
    "optionsof.txt",
    "optionsshaders.txt",
    "servers.dat",
    "kubejs/client_scripts/",
];

/// Help for editors, which the game does not use.
fn is_for_editors(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(name, "jsconfig.json" | "tsconfig.json") || path.starts_with(".vscode/")
}

/// Files of the project to ship, by path in the game folder.
fn content(project: &Project) -> Vec<String> {
    files(&project.content())
        .into_iter()
        .filter(|path| !is_personal(path) && !is_for_editors(path))
        .filter(|path| !project.rules.ignores(path))
        .collect()
}

pub fn file_name(project: &Project, target: Target) -> String {
    let manifest = &project.manifest;
    let mut name = match slug(&manifest.name) {
        name if name.is_empty() => "pack".to_owned(),
        name => name,
    };
    let version: String = manifest
        .version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".-+_".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    if !version.is_empty() {
        name += &format!("-{version}");
    }
    match target {
        Target::Modrinth => name + ".mrpack",
        Target::CurseForge => name + "-curseforge.zip",
        Target::Server => name + "-server.zip",
    }
}

/// Where archives go unless the user chooses another folder.
pub fn folder(project: &Project) -> PathBuf {
    project.state().join("exports")
}

struct Writer {
    zip: ZipWriter<BufWriter<fs::File>>,
    names: std::collections::HashSet<String>,
}

impl Writer {
    fn options(name: &str) -> SimpleFileOptions {
        let extension = name.rsplit('.').next().unwrap_or_default();
        let is_packed = matches!(extension, "jar" | "zip" | "png" | "ogg");
        SimpleFileOptions::default()
            // The date of the build would make every archive different.
            .last_modified_time(DateTime::default())
            .compression_method(if is_packed {
                CompressionMethod::Stored
            } else {
                CompressionMethod::Deflated
            })
            .unix_permissions(if extension == "sh" { 0o755 } else { 0o644 })
    }

    fn start(&mut self, name: &str, size: u64) -> Result<()> {
        // Two names that only differ by their case are the same file on Windows.
        if !self.names.insert(name.to_lowercase()) {
            bail!("Two files of the archive have the same name: {name}");
        }
        let options = Self::options(name).large_file(size > u64::from(u32::MAX));
        self.zip.start_file(name, options)?;
        Ok(())
    }

    fn text(&mut self, name: &str, text: &str) -> Result<()> {
        self.start(name, text.len() as u64)?;
        self.zip.write_all(text.as_bytes())?;
        Ok(())
    }

    fn copy(&mut self, name: &str, source: &Path) -> Result<()> {
        let mut file = fs::File::open(source).with_context(|| format!("{name} cannot be read"))?;
        self.start(name, file.metadata()?.len())?;
        std::io::copy(&mut file, &mut self.zip)?;
        Ok(())
    }
}

/// Files that this computer has to have for this archive.
pub fn missing(project: &Project, store: &Store, target: Target) -> Vec<String> {
    project
        .enabled()
        // What a platform provides is only named, but only the jar tells its side.
        .filter(|(_, file)| target != Target::CurseForge || !rights::is_linked(file, target))
        .filter(|(_, file)| !store.has(file))
        .map(|(key, _)| project.manifest.mods[key].name.clone())
        .collect()
}

pub fn build(
    project: &Project,
    store: &Store,
    sides: &BTreeMap<String, Found>,
    target: Target,
    folder: &Path,
    progress: Progress,
) -> Result<Archive> {
    let missing = missing(project, store, target);
    if let Some(first) = missing.first() {
        bail!(
            "{} files of the pack are not on this computer, such as {first}: get them first",
            missing.len()
        );
    }
    fs::create_dir_all(folder)?;
    let path = folder.join(file_name(project, target));
    let staging = path.with_extension("part");
    let mut writer = Writer {
        zip: ZipWriter::new(BufWriter::new(fs::File::create(&staging)?)),
        names: Default::default(),
    };
    let result = match target {
        Target::Modrinth => modrinth(project, store, sides, &mut writer, progress),
        Target::CurseForge => curseforge(project, store, sides, &mut writer, progress),
        Target::Server => server_pack(project, store, sides, &mut writer, progress),
    }
    .and_then(|counts| {
        writer.zip.finish()?.flush()?;
        Ok(counts)
    });
    let (linked, included) = result.inspect_err(|_| {
        let _ = fs::remove_file(&staging);
    })?;
    fs::rename(&staging, &path)?;
    Ok(Archive {
        size: path.metadata()?.len(),
        path,
        linked,
        included,
    })
}

fn side_of(sides: &BTreeMap<String, Found>, key: &str) -> Side {
    sides.get(key).map_or(Side::Both, |found| found.side)
}

/// Copies files of the store, then the content of the project, below `overrides`.
fn overrides(
    project: &Project,
    store: &Store,
    included: &[(String, &File)],
    writer: &mut Writer,
    progress: Progress,
) -> Result<()> {
    let content = content(project);
    let total = included.len() + content.len();
    for (done, (name, file)) in included.iter().enumerate() {
        progress(done, total, file.file_name());
        writer.copy(name, &store.path(&file.sha512))?;
    }
    for (done, path) in content.iter().enumerate() {
        progress(included.len() + done, total, path);
        writer.copy(&format!("overrides/{path}"), &project.content().join(path))?;
    }
    Ok(())
}

fn modrinth(
    project: &Project,
    store: &Store,
    sides: &BTreeMap<String, Found>,
    writer: &mut Writer,
    progress: Progress,
) -> Result<(usize, usize)> {
    let manifest = &project.manifest;
    let mut linked = Vec::new();
    let mut included = Vec::new();
    for (key, file) in project.enabled() {
        let side = side_of(sides, key);
        let Some(url) = rights::modrinth_url(file) else {
            let folder = match side {
                Side::Both => "overrides",
                Side::Client => "client-overrides",
                Side::Server => "server-overrides",
            };
            included.push((format!("{folder}/{}", file.path), file));
            continue;
        };
        let needed = if manifest.mods[key].optional {
            "optional"
        } else {
            "required"
        };
        let on = |here: Side| {
            if side == Side::Both || side == here {
                needed
            } else {
                "unsupported"
            }
        };
        linked.push(json!({
            "path": file.path,
            "hashes": { "sha1": file.sha1, "sha512": file.sha512 },
            "env": { "client": on(Side::Client), "server": on(Side::Server) },
            "downloads": [url],
            "fileSize": file.size,
        }));
    }
    let loader = match manifest.loader {
        Loader::NeoForge => "neoforge",
        Loader::Fabric => "fabric-loader",
        Loader::Forge => "forge",
        Loader::Quilt => "quilt-loader",
    };
    let index = json!({
        "formatVersion": 1,
        "game": "minecraft",
        "versionId": manifest.version,
        "name": manifest.name,
        "files": linked,
        "dependencies": { "minecraft": manifest.minecraft, loader: manifest.loader_version },
    });
    writer.text("modrinth.index.json", &pretty(&index)?)?;
    overrides(project, store, &included, writer, progress)?;
    Ok((linked.len(), included.len()))
}

fn pretty(value: &Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)? + "\n")
}

fn curseforge(
    project: &Project,
    store: &Store,
    sides: &BTreeMap<String, Found>,
    writer: &mut Writer,
    progress: Progress,
) -> Result<(usize, usize)> {
    let manifest = &project.manifest;
    let mut linked = Vec::new();
    let mut included = Vec::new();
    for (key, file) in project.enabled() {
        match &file.curseforge {
            Some(source) => linked.push(json!({
                "projectID": source.project,
                "fileID": source.file,
                "required": !manifest.mods[key].optional,
            })),
            // This format only describes the client.
            None if side_of(sides, key) == Side::Server => {}
            None => included.push((format!("overrides/{}", file.path), file)),
        }
    }
    let index = json!({
        "minecraft": {
            "version": manifest.minecraft,
            "modLoaders": [{
                "id": format!("{}-{}", manifest.loader.id(), manifest.loader_version),
                "primary": true,
            }],
        },
        "manifestType": "minecraftModpack",
        "manifestVersion": 1,
        "name": manifest.name,
        "version": manifest.version,
        "author": "",
        "files": linked,
        "overrides": "overrides",
    });
    writer.text("manifest.json", &pretty(&index)?)?;
    overrides(project, store, &included, writer, progress)?;
    Ok((linked.len(), included.len()))
}

/// Files of a server, by path in its folder.
pub fn server_files(
    project: &Project,
    sides: &BTreeMap<String, Found>,
) -> (Vec<(String, File)>, Vec<String>) {
    let mods = project
        .enabled()
        .filter(|(key, file)| file.is_mod() && side_of(sides, key) != Side::Client)
        .map(|(key, file)| (key.clone(), file.clone()))
        .collect();
    let content = content(project)
        .into_iter()
        .filter(|path| !CLIENT_CONTENT.iter().any(|client| path.starts_with(client)))
        .collect();
    (mods, content)
}

/// The pack as its server has it, to check it on its own.
pub fn on_server(project: &Project, sides: &BTreeMap<String, Found>) -> Project {
    let mut project = project.clone();
    for (key, entry) in &mut project.manifest.mods {
        entry.disabled |= side_of(sides, key) == Side::Client;
    }
    project
}

fn server_pack(
    project: &Project,
    store: &Store,
    sides: &BTreeMap<String, Found>,
    writer: &mut Writer,
    progress: Progress,
) -> Result<(usize, usize)> {
    for (name, text) in server::scripts(&project.manifest) {
        writer.text(name, &text)?;
    }
    let (mods, content) = server_files(project, sides);
    let total = mods.len() + content.len();
    for (done, (_, file)) in mods.iter().enumerate() {
        progress(done, total, file.file_name());
        writer.copy(&file.path, &store.path(&file.sha512))?;
    }
    for (done, path) in content.iter().enumerate() {
        progress(mods.len() + done, total, path);
        writer.copy(path, &project.content().join(path))?;
    }
    Ok((0, mods.len()))
}

/// Everything to know before building or publishing for one target.
pub struct Review {
    pub rights: Vec<rights::Right>,
    /// Problems of the pack as this target gets it.
    pub problems: Vec<Problem>,
    pub missing: Vec<String>,
}

impl Review {
    pub fn new(
        project: &Project,
        store: &Store,
        jars: &HashMap<String, Arc<Jar>>,
        sides: &BTreeMap<String, Found>,
        target: Target,
    ) -> Self {
        let mut rights = rights::check(project, store, jars, target);
        if target == Target::Server {
            rights.retain(|right| side_of(sides, &right.key) != Side::Client);
        }
        let mut problems = match target {
            Target::Server => {
                problems::find_on(&on_server(project, sides), store, jars, Side::Server)
            }
            _ => problems::find(project, store, jars),
        };
        // Missing files are told apart.
        problems.retain(|problem| problem.severity != Severity::Info && !problem.is_local());
        Self {
            rights,
            problems,
            missing: missing(project, store, target),
        }
    }

    pub fn errors(&self) -> usize {
        let is_error = |problem: &&Problem| problem.severity == Severity::Error;
        self.problems.iter().filter(is_error).count()
    }

    pub fn blocking(&self) -> usize {
        let is_blocking = |right: &&rights::Right| right.verdict == rights::Verdict::Blocking;
        self.rights.iter().filter(is_blocking).count()
    }
}
