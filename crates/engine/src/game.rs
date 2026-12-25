//! Installing the game from Mojang's servers, and a loader from its own.
//!
//! The folder has the layout of Prism Launcher's: what one has can be copied for the other.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Progress, http, java,
    pack::{Loader, Manifest},
    paths,
    prism::loader_uid,
    server,
    store::hash_file,
    version::java_major,
};

const RUNTIMES: &str = "https://piston-meta.mojang.com/v1/products/java-runtime/\
     2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
const VERSIONS: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

/// What to download, and where it goes in the folder of the game.
#[derive(Clone, Debug)]
struct Wanted {
    url: String,
    path: String,
    sha1: Option<String>,
    size: Option<u64>,
    executable: bool,
}

pub struct Files {
    pub root: PathBuf,
    /// Folder of another launcher, whose files are copied rather than downloaded again.
    pub other: Option<PathBuf>,
}

/// What starts the game, once everything is there.
#[derive(Clone, Debug)]
pub struct Installed {
    pub java: PathBuf,
    pub main_class: String,
    pub jvm: Vec<String>,
    pub arguments: Vec<String>,
}

/// Names of the systems for Mojang.
fn system() -> &'static str {
    match std::env::consts::OS {
        "macos" => "osx",
        other => other,
    }
}

#[derive(Default)]
struct Features {
    opens_world: bool,
}

fn is_allowed(rules: &Value, features: &Features) -> bool {
    let Some(rules) = rules.as_array() else {
        return true;
    };
    let applies = |rule: &&Value| {
        let os = &rule["os"];
        let is_system = os["name"].as_str().is_none_or(|name| name == system());
        let is_arch = os["arch"].as_str().is_none_or(|arch| match arch {
            "x86" => cfg!(target_arch = "x86"),
            "arm64" => cfg!(target_arch = "aarch64"),
            _ => false,
        });
        let asked = rule["features"].as_object().into_iter().flatten();
        let has_features = asked.into_iter().all(|(name, value)| {
            let has = name == "is_quick_play_singleplayer" && features.opens_world;
            value.as_bool() == Some(has)
        });
        // Only used to exclude old versions of systems.
        is_system && is_arch && has_features && os["version"].is_null()
    };
    let last = rules.iter().rfind(applies);
    last.is_some_and(|rule| rule["action"] == "allow")
}

/// `group:name:version[:classifier][@extension]`, as a path in a Maven repository.
fn maven_path(name: &str) -> Result<String> {
    let (name, extension) = name.split_once('@').unwrap_or((name, "jar"));
    let parts: Vec<&str> = name.split(':').collect();
    let (group, artifact, version, classifier) = match parts[..] {
        [group, artifact, version] => (group, artifact, version, String::new()),
        [group, artifact, version, classifier] => {
            (group, artifact, version, format!("-{classifier}"))
        }
        _ => bail!("{name:?} is not the name of a library"),
    };
    let path = format!(
        "{}/{artifact}/{version}/{artifact}-{version}{classifier}.{extension}",
        group.replace('.', "/")
    );
    paths::safe(&path)?;
    Ok(path)
}

/// What two versions of the same library have in common.
fn identity(name: &str) -> String {
    let mut parts: Vec<&str> = name.split('@').next().unwrap_or(name).split(':').collect();
    if parts.len() > 2 {
        parts.remove(2);
    }
    parts.join(":")
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn wanted(artifact: &Value, path: String) -> Option<Wanted> {
    Some(Wanted {
        url: text(&artifact["url"])?,
        path,
        sha1: text(&artifact["sha1"]),
        size: artifact["size"].as_u64(),
        executable: false,
    })
}

struct Library {
    name: String,
    /// In `libraries`.
    path: String,
    /// `None` for what the installer makes.
    download: Option<Wanted>,
    is_native: bool,
}

/// Libraries of a version for this system.
fn libraries(version: &Value) -> Result<Vec<Library>> {
    let mut found = Vec::new();
    for library in version["libraries"].as_array().into_iter().flatten() {
        if !is_allowed(&library["rules"], &Features::default()) {
            continue;
        }
        let name = library["name"].as_str().context("a library has no name")?;
        let artifact = &library["downloads"]["artifact"];
        let path = match artifact["path"].as_str() {
            Some(path) => paths::safe(path).map(|_| path.to_owned())?,
            None => maven_path(name)?,
        };
        let target = format!("libraries/{path}");
        // Only natives, for old versions.
        let has_jar = library["downloads"].is_null() || !artifact.is_null();
        if has_jar {
            found.push(Library {
                name: name.to_owned(),
                download: if artifact.is_null() {
                    let base = library["url"]
                        .as_str()
                        .unwrap_or("https://libraries.minecraft.net/");
                    Some(Wanted {
                        url: format!("{}/{path}", base.trim_end_matches('/')),
                        path: target.clone(),
                        sha1: text(&library["sha1"]),
                        size: library["size"].as_u64(),
                        executable: false,
                    })
                } else {
                    wanted(artifact, target.clone())
                },
                path: target,
                is_native: false,
            });
        }
        if let Some(classifier) = library["natives"][system()].as_str() {
            let classifier = classifier.replace("${arch}", "64");
            let native = &library["downloads"]["classifiers"][&classifier];
            let path = match native["path"].as_str() {
                Some(path) => paths::safe(path).map(|_| path.to_owned())?,
                None => maven_path(&format!("{name}:{classifier}"))?,
            };
            let path = format!("libraries/{path}");
            found.push(Library {
                name: format!("{name}:{classifier}"),
                download: wanted(native, path.clone()),
                path,
                is_native: true,
            });
        }
    }
    Ok(found)
}

impl Files {
    fn has(&self, wanted: &Wanted) -> bool {
        self.root
            .join(&wanted.path)
            .metadata()
            .is_ok_and(|data| wanted.size.is_none_or(|size| data.len() == size))
    }

    /// Downloads or copies one file, checked before it takes its place.
    fn get(&self, wanted: &Wanted) -> Result<()> {
        paths::safe(&wanted.path)?;
        let target = self.root.join(&wanted.path);
        fs::create_dir_all(target.parent().context("no parent folder")?)?;
        let mut staging = target.clone().into_os_string();
        staging.push(".part");
        let staging = PathBuf::from(staging);
        let is_right = |path: &Path| -> Result<bool> {
            let hashes = hash_file(path)?;
            Ok(wanted.size.is_none_or(|size| size == hashes.size)
                && wanted
                    .sha1
                    .as_ref()
                    .is_none_or(|sha1| hashes.sha1.eq_ignore_ascii_case(sha1)))
        };
        let copy = self.other.as_ref().map(|other| other.join(&wanted.path));
        let mut is_here = false;
        // Without a hash, the file of another program is not worth more than a download.
        if wanted.sha1.is_some()
            && let Some(copy) = copy.filter(|copy| copy.is_file())
        {
            fs::copy(copy, &staging)?;
            is_here = is_right(&staging)?;
        }
        if !is_here {
            let mut last = None;
            for _ in 0..3 {
                let download = || -> Result<bool> {
                    let mut input = http::download_game(&wanted.url)?;
                    std::io::copy(&mut input, &mut fs::File::create(&staging)?)?;
                    is_right(&staging)
                };
                match download() {
                    Ok(true) => {
                        is_here = true;
                        break;
                    }
                    Ok(false) => last = Some(anyhow::anyhow!("the file is damaged")),
                    Err(error) => last = Some(error),
                }
            }
            if !is_here {
                let _ = fs::remove_file(&staging);
                return Err(last.context("no answer")?)
                    .with_context(|| format!("{} could not be downloaded", wanted.url));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = if wanted.executable { 0o755 } else { 0o644 };
            fs::set_permissions(&staging, fs::Permissions::from_mode(mode))?;
        }
        fs::rename(staging, target)?;
        Ok(())
    }

    fn get_all(&self, wanted: Vec<Wanted>, what: &str, progress: Progress) -> Result<()> {
        let mut seen = HashSet::new();
        let missing: Vec<Wanted> = wanted
            .into_iter()
            .filter(|wanted| seen.insert(wanted.path.clone()) && !self.has(wanted))
            .collect();
        let done = AtomicUsize::new(0);
        let get = |wanted: &Wanted| {
            let result = self.get(wanted);
            progress(
                done.fetch_add(1, Ordering::Relaxed) + 1,
                missing.len(),
                what,
            );
            result
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build()?;
        pool.install(|| missing.par_iter().try_for_each(get))
    }

    /// A description, kept once it is known.
    fn describe(&self, path: &str, url: &str, sha1: Option<String>) -> Result<Value> {
        let wanted = Wanted {
            url: url.to_owned(),
            path: path.to_owned(),
            sha1,
            size: None,
            executable: false,
        };
        if !self.has(&wanted) {
            // Prism has another format for them.
            let alone = Files {
                root: self.root.clone(),
                other: None,
            };
            alone.get(&wanted)?;
        }
        let bytes = fs::read(self.root.join(path))?;
        serde_json::from_slice(&bytes).with_context(|| format!("{path} is damaged"))
    }

    fn vanilla(&self, minecraft: &str) -> Result<Value> {
        #[derive(Deserialize)]
        struct Answer {
            versions: Vec<Known>,
        }
        #[derive(Deserialize)]
        struct Known {
            id: String,
            url: String,
            sha1: String,
        }
        let path = format!("meta/net.minecraft/{minecraft}.json");
        paths::safe(&path)?;
        if self.root.join(&path).exists() {
            return self.describe(&path, "", None);
        }
        let answer: Answer = http::get(VERSIONS, &[])?;
        let known = answer
            .versions
            .into_iter()
            .find(|known| known.id == minecraft)
            .with_context(|| format!("Minecraft {minecraft} does not exist"))?;
        self.describe(&path, &known.url, Some(known.sha1))
    }

    fn client(&self, version: &Value, minecraft: &str) -> Result<Wanted> {
        let path =
            format!("libraries/com/mojang/minecraft/{minecraft}/minecraft-{minecraft}-client.jar");
        wanted(&version["downloads"]["client"], path).context("this version has no client")
    }

    fn assets(&self, version: &Value, progress: Progress) -> Result<String> {
        let index = &version["assetIndex"];
        let id = index["id"].as_str().context("this version has no assets")?;
        let path = format!("assets/indexes/{id}.json");
        let url = index["url"].as_str().unwrap_or_default();
        let list = self.describe(&path, url, text(&index["sha1"]))?;
        let mut wanted = Vec::new();
        for (_, object) in list["objects"].as_object().into_iter().flatten() {
            let hash = object["hash"].as_str().unwrap_or_default();
            if hash.len() != 40 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                bail!("the list of assets is damaged");
            }
            let place = format!("{}/{hash}", &hash[..2]);
            wanted.push(Wanted {
                url: format!("https://resources.download.minecraft.net/{place}"),
                path: format!("assets/objects/{place}"),
                sha1: Some(hash.to_owned()),
                size: object["size"].as_u64(),
                executable: false,
            });
        }
        self.get_all(wanted, "Sounds and texts of the game", progress)?;
        Ok(id.to_owned())
    }

    /// The Java that Mojang gives with this version, or one of this computer.
    fn java(&self, version: &Value, minecraft: &str, progress: Progress) -> Result<PathBuf> {
        let component = version["javaVersion"]["component"]
            .as_str()
            .unwrap_or("jre-legacy");
        paths::safe(component)?;
        let major = version["javaVersion"]["majorVersion"].as_u64();
        let major = major.map_or_else(|| java_major(minecraft), |major| major as u32);
        let folder = format!("java/{component}");
        let marker = self.root.join(format!("{folder}/.complete"));
        let home = self.root.join(&folder);
        let program = [home.join("jre.bundle/Contents/Home/bin"), home.join("bin")]
            .map(|bin| bin.join(java::program()));
        let installed = || program.iter().find(|path| path.exists()).cloned();
        if marker.exists()
            && let Some(java) = installed()
        {
            return Ok(java);
        }
        let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => "linux",
            ("linux", "x86") => "linux-i386",
            ("macos", "aarch64") => "mac-os-arm64",
            ("macos", _) => "mac-os",
            ("windows", "aarch64") => "windows-arm64",
            ("windows", "x86_64") => "windows-x64",
            ("windows", _) => "windows-x86",
            _ => "",
        };
        let all: Value = http::get(RUNTIMES, &[])?;
        let manifest = &all[platform][component][0]["manifest"];
        let Some(url) = manifest["url"].as_str() else {
            // Mojang has nothing for this system.
            return java::find(major, self.other.as_deref());
        };
        let path = format!("meta/java/{component}.json");
        // A new version of Java replaces the list.
        let _ = fs::remove_file(self.root.join(&path));
        let list = self.describe(&path, url, text(&manifest["sha1"]))?;
        let mut files = Vec::new();
        let mut links = Vec::new();
        for (name, file) in list["files"].as_object().into_iter().flatten() {
            paths::safe(name)?;
            let target = format!("{folder}/{name}");
            match file["type"].as_str() {
                Some("file") => {
                    let raw = &file["downloads"]["raw"];
                    let mut file_wanted =
                        wanted(raw, target).context("the list of Java is damaged")?;
                    file_wanted.executable = file["executable"].as_bool() == Some(true);
                    files.push(file_wanted);
                }
                Some("link") => links.push((target, text(&file["target"]).unwrap_or_default())),
                _ => {}
            }
        }
        self.get_all(files, "Java", progress)?;
        for (path, target) in links {
            self.link(&path, &target)?;
        }
        fs::write(&marker, "")?;
        installed().context("Java was downloaded, but its program is not there")
    }

    #[cfg(unix)]
    fn link(&self, path: &str, target: &str) -> Result<()> {
        // Folders between the one of this Java and the link.
        let depth = path.split('/').count().saturating_sub(3);
        let up = target.split('/').filter(|part| *part == "..").count();
        let is_inside = !target.is_empty() && !target.starts_with('/') && up <= depth;
        let path = self.root.join(path);
        if !is_inside {
            bail!("the list of Java has an unexpected link");
        }
        fs::create_dir_all(path.parent().context("no parent folder")?)?;
        let _ = fs::remove_file(&path);
        std::os::unix::fs::symlink(target, path)?;
        Ok(())
    }

    #[cfg(not(unix))]
    fn link(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    /// The description of the version that the loader makes.
    fn loader(
        &self,
        manifest: &Manifest,
        vanilla: &Value,
        java: &Path,
        progress: Progress,
    ) -> Result<Value> {
        let (minecraft, version) = (&manifest.minecraft, &manifest.loader_version);
        let path = match manifest.loader {
            // The same version of Forge can exist for two versions of the game.
            Loader::NeoForge => format!("meta/net.neoforged/{version}.json"),
            loader => format!("meta/{}/{minecraft}-{version}.json", loader_uid(loader)),
        };
        paths::safe(&path)?;
        let base = match manifest.loader {
            Loader::Fabric => "https://meta.fabricmc.net/v2",
            Loader::Quilt => "https://meta.quiltmc.org/v3",
            Loader::NeoForge | Loader::Forge => {
                return self.install(manifest, vanilla, java, &path, progress);
            }
        };
        let url = format!(
            "{base}/versions/loader/{}/{}/profile/json",
            http::encode(minecraft),
            http::encode(version)
        );
        self.describe(&path, &url, None).with_context(|| {
            format!(
                "{} {version} for Minecraft {minecraft} was not found",
                manifest.loader
            )
        })
    }

    /// Does what the installer of Forge or NeoForge would, inside this folder.
    fn install(
        &self,
        manifest: &Manifest,
        vanilla: &Value,
        java: &Path,
        path: &str,
        progress: Progress,
    ) -> Result<Value> {
        let kept = self.root.join(path);
        // Written last.
        if let Ok(bytes) = fs::read(&kept)
            && let Ok(version) = serde_json::from_slice(&bytes)
        {
            return Ok(version);
        }
        let (loader, number) = (manifest.loader, &manifest.loader_version);
        progress(0, 0, &format!("Installing {loader} {number}"));
        let work = self
            .root
            .join(format!(".installing-{}", std::process::id()));
        let _cleanup = Cleanup(work.clone());
        if work.exists() {
            fs::remove_dir_all(&work)?;
        }
        fs::create_dir_all(&work)?;
        let installer = work.join("installer.jar");
        server::installer(manifest, self.other.as_deref(), &installer)
            .with_context(|| format!("{loader} {number} could not be downloaded"))?;
        let mut archive = zip::ZipArchive::new(fs::File::open(&installer)?)?;
        let mut read = |name: &str| -> Result<Vec<u8>> {
            let mut bytes = Vec::new();
            let name = name.trim_start_matches('/');
            archive
                .by_name(name)
                .with_context(|| format!("the installer has no {name}"))?
                .read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        let profile: Value = serde_json::from_slice(&read("install_profile.json")?)?;
        let Some(name) = profile["json"].as_str() else {
            bail!(
                "This version of {loader} is too old for the launcher of the IDE: choose a more \
                 recent one, or Prism Launcher in the settings"
            );
        };
        let version: Value = serde_json::from_slice(&read(name)?)?;

        // Values that the steps of the installation use.
        let mut values: HashMap<String, String> = HashMap::new();
        for (key, sides) in profile["data"].as_object().into_iter().flatten() {
            let value = sides["client"].as_str().unwrap_or_default();
            let value = if let Some(name) = bracketed(value, '[', ']') {
                self.library(name)?.display().to_string()
            } else if let Some(literal) = bracketed(value, '\'', '\'') {
                literal.to_owned()
            } else {
                let file = work.join(value.rsplit('/').next().unwrap_or("file"));
                fs::write(&file, read(value)?)?;
                file.display().to_string()
            };
            values.insert(key.clone(), value);
        }
        for at in 0..archive.len() {
            let mut entry = archive.by_index(at)?;
            let Some(path) = entry.name().strip_prefix("maven/").map(str::to_owned) else {
                continue;
            };
            if entry.is_file() {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                paths::write(
                    &self.root.join("libraries").join(paths::safe(&path)?),
                    bytes,
                )?;
            }
        }

        let client = self.client(vanilla, &manifest.minecraft)?;
        for (key, value) in [
            ("SIDE", "client".to_owned()),
            (
                "MINECRAFT_JAR",
                self.root.join(&client.path).display().to_string(),
            ),
            ("MINECRAFT_VERSION", manifest.minecraft.clone()),
            ("ROOT", self.root.display().to_string()),
            ("INSTALLER", installer.display().to_string()),
            (
                "LIBRARY_DIR",
                self.root.join("libraries").display().to_string(),
            ),
        ] {
            values.insert(key.into(), value);
        }
        let mut wanted = Vec::new();
        for description in [&profile, &version] {
            let found = libraries(description)?;
            wanted.extend(found.into_iter().filter_map(|library| library.download));
        }
        self.get_all(wanted, "Libraries of the loader", progress)?;

        let steps: Vec<&Value> = profile["processors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|step| {
                let sides = step["sides"].as_array();
                sides.is_none_or(|sides| sides.iter().any(|side| side == "client"))
            })
            .collect();
        for (done, step) in steps.iter().enumerate() {
            let label = format!("Installing {loader} {number}");
            progress(done, steps.len(), &label);
            self.step(step, &values, vanilla, java, &work)
                .with_context(|| format!("{loader} {number} could not be installed"))?;
        }
        paths::write(&kept, serde_json::to_vec_pretty(&version)?)?;
        Ok(version)
    }

    fn library(&self, name: &str) -> Result<PathBuf> {
        Ok(self.root.join("libraries").join(maven_path(name)?))
    }

    /// Runs one program of an installation.
    fn step(
        &self,
        step: &Value,
        values: &HashMap<String, String>,
        vanilla: &Value,
        java: &Path,
        work: &Path,
    ) -> Result<()> {
        let value = |text: &str| -> Result<String> {
            if let Some(name) = bracketed(text, '[', ']') {
                return Ok(self.library(name)?.display().to_string());
            }
            let mut result = text.to_owned();
            for (key, value) in values {
                result = result.replace(&format!("{{{key}}}"), value);
            }
            Ok(result)
        };
        let arguments = step["args"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|text| value(text.as_str().unwrap_or_default()))
            .collect::<Result<Vec<_>>>()?;
        let mut outputs = Vec::new();
        for (path, sha1) in step["outputs"].as_object().into_iter().flatten() {
            outputs.push((
                PathBuf::from(value(path)?),
                value(sha1.as_str().unwrap_or_default())?,
            ));
        }
        let is_done = || {
            outputs.iter().all(|(path, sha1)| {
                hash_file(path).is_ok_and(|found| found.sha1.eq_ignore_ascii_case(sha1))
            })
        };
        if !outputs.is_empty() && is_done() {
            return Ok(());
        }
        let after = |name: &str| {
            let at = arguments.iter().position(|text| text == name)?;
            arguments.get(at + 1)
        };
        // The same file, checked and possibly already here.
        if after("--task").is_some_and(|task| task == "DOWNLOAD_MOJMAPS")
            && let Some(output) = after("--output")
            && let Ok(path) = Path::new(output).strip_prefix(&self.root)
            && let Some(mappings) = wanted(
                &vanilla["downloads"]["client_mappings"],
                path.to_string_lossy().into_owned(),
            )
        {
            return if self.has(&mappings) {
                Ok(())
            } else {
                self.get(&mappings)
            };
        }

        let program = self.library(step["jar"].as_str().context("a step has no program")?)?;
        let mut classpath = vec![program.clone()];
        for name in step["classpath"].as_array().into_iter().flatten() {
            classpath.push(self.library(name.as_str().unwrap_or_default())?);
        }
        for path in arguments.iter().map(Path::new) {
            if path.starts_with(&self.root) && path.extension().is_some() {
                fs::create_dir_all(path.parent().context("no parent folder")?)?;
            }
        }
        let output = Command::new(java)
            .arg("-cp")
            .arg(std::env::join_paths(&classpath)?)
            .arg(main_class(&program)?)
            .args(&arguments)
            .current_dir(work)
            .stdin(Stdio::null())
            .output()
            .context("Java cannot be started")?;
        if !output.status.success() {
            let text = [output.stdout, output.stderr].concat();
            let text = String::from_utf8_lossy(&text).into_owned();
            let lines: Vec<&str> = text.lines().rev().take(8).collect();
            let lines: Vec<&str> = lines.into_iter().rev().collect();
            bail!("a step of the installer failed:\n{}", lines.join("\n"));
        }
        if !is_done() {
            bail!("a step of the installer gave an unexpected file");
        }
        Ok(())
    }

    /// Installs what is missing. Nothing is downloaded when everything is there.
    pub fn prepare(&self, manifest: &Manifest, progress: Progress) -> Result<Installed> {
        fs::create_dir_all(&self.root)?;
        // Two windows could install at the same time.
        let lock = fs::File::create(self.root.join(".lock"))?;
        lock.lock()?;
        progress(0, 0, "Looking at the files of the game");
        let minecraft = &manifest.minecraft;
        let vanilla = self.vanilla(minecraft)?;
        let client = self.client(&vanilla, minecraft)?;
        self.get_all(vec![client.clone()], "Minecraft", progress)?;
        let java = self.java(&vanilla, minecraft, progress)?;
        let loader = self.loader(manifest, &vanilla, &java, progress)?;

        let own = libraries(&loader)?;
        let replaced: HashSet<String> = own.iter().map(|found| identity(&found.name)).collect();
        let mut all = own;
        all.extend(
            libraries(&vanilla)?
                .into_iter()
                .filter(|library| !replaced.contains(&identity(&library.name))),
        );
        let downloads = all.iter().filter_map(|library| library.download.clone());
        self.get_all(downloads.collect(), "Libraries", progress)?;
        if let Some(missing) = all
            .iter()
            .find(|library| !self.root.join(&library.path).is_file())
        {
            // The next try installs the loader again.
            let _ = fs::remove_dir_all(self.root.join("meta").join(loader_uid(manifest.loader)));
            bail!("{} is missing: try again", missing.name);
        }
        let assets = self.assets(&vanilla, progress)?;
        let natives = self.natives(minecraft, &all)?;

        // Loaders look for the game by this name.
        let id = loader["id"].as_str().unwrap_or(minecraft);
        paths::safe(id)?;
        let game = self.root.join(format!("versions/{id}/{id}.jar"));
        let source = self.root.join(&client.path);
        let size = |path: &Path| path.metadata().map(|data| data.len()).ok();
        if size(&game) != size(&source) {
            fs::create_dir_all(game.parent().context("no parent folder")?)?;
            let _ = fs::remove_file(&game);
            if fs::hard_link(&source, &game).is_err() {
                fs::copy(&source, &game)?;
            }
        }
        let mut classpath: Vec<PathBuf> = all
            .iter()
            .filter(|library| !library.is_native)
            .map(|library| self.root.join(&library.path))
            .collect();
        classpath.push(game);

        let values = [
            ("natives_directory", natives.display().to_string()),
            ("launcher_name", "grindstone-ide".into()),
            ("launcher_version", env!("CARGO_PKG_VERSION").into()),
            (
                "classpath",
                std::env::join_paths(&classpath)?
                    .into_string()
                    .ok()
                    .context("the folder of the game has an unusable name")?,
            ),
            (
                "classpath_separator",
                if cfg!(windows) { ";" } else { ":" }.into(),
            ),
            (
                "library_directory",
                self.root.join("libraries").display().to_string(),
            ),
            ("version_name", id.to_owned()),
            ("version_type", "Grindstone IDE".into()),
            (
                "assets_root",
                self.root.join("assets").display().to_string(),
            ),
            (
                "game_assets",
                self.root.join("assets").display().to_string(),
            ),
            ("assets_index_name", assets),
            ("user_properties", "{}".into()),
        ];
        let fill = |text: String| {
            let replace = |text: String, (key, value): &(&str, String)| {
                text.replace(&format!("${{{key}}}"), value)
            };
            values.iter().fold(text, replace)
        };
        let (mut jvm, mut arguments) = arguments(&vanilla, &loader);
        jvm.extend(self.logging(minecraft)?);
        let main_class = loader["mainClass"]
            .as_str()
            .or(vanilla["mainClass"].as_str());
        for text in jvm.iter_mut().chain(&mut arguments) {
            *text = fill(std::mem::take(text));
        }
        Ok(Installed {
            java,
            main_class: main_class.context("nothing to start")?.to_owned(),
            jvm,
            arguments,
        })
    }

    /// Old versions need their native libraries as files.
    fn natives(&self, minecraft: &str, all: &[Library]) -> Result<PathBuf> {
        let folder = self.root.join("natives").join(minecraft);
        fs::create_dir_all(&folder)?;
        for library in all.iter().filter(|library| library.is_native) {
            let mut archive = zip::ZipArchive::new(fs::File::open(self.root.join(&library.path))?)?;
            for at in 0..archive.len() {
                let mut entry = archive.by_index(at)?;
                let name = entry.name().to_owned();
                if !entry.is_file() || name.starts_with("META-INF/") {
                    continue;
                }
                let target = folder.join(paths::safe(&name)?);
                if target
                    .metadata()
                    .is_ok_and(|data| data.len() == entry.size())
                {
                    continue;
                }
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                paths::write(&target, bytes)?;
            }
        }
        Ok(folder)
    }

    /// Until 1.18, a message in the chat could run code through the log of the game.
    fn logging(&self, minecraft: &str) -> Result<Vec<String>> {
        let mut numbers = minecraft.split('.').map(|part| part.parse().unwrap_or(0));
        let version: [u32; 3] = std::array::from_fn(|_| numbers.next().unwrap_or(0));
        if version > [1, 18, 0] {
            return Ok(Vec::new());
        }
        const CONFIG: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Configuration status="WARN">
    <Appenders>
        <Console name="SysOut" target="SYSTEM_OUT">
            <PatternLayout pattern="[%d{HH:mm:ss}] [%t/%level] [%logger]: %msg{nolookups}%n"/>
        </Console>
        <RollingRandomAccessFile name="File" fileName="logs/latest.log" filePattern="logs/%d{yyyy-MM-dd}-%i.log.gz">
            <PatternLayout pattern="[%d{HH:mm:ss}] [%t/%level] [%logger]: %msg{nolookups}%n"/>
            <Policies>
                <TimeBasedTriggeringPolicy/>
                <OnStartupTriggeringPolicy/>
            </Policies>
        </RollingRandomAccessFile>
    </Appenders>
    <Loggers>
        <Root level="info">
            <AppenderRef ref="SysOut"/>
            <AppenderRef ref="File"/>
        </Root>
    </Loggers>
</Configuration>
"#;
        let path = self.root.join("log4j2.xml");
        paths::write(&path, CONFIG)?;
        Ok(vec![
            format!("-Dlog4j.configurationFile={}", path.display()),
            "-Dlog4j2.formatMsgNoLookups=true".into(),
        ])
    }
}

/// Arguments of a version, then those that the loader adds.
fn arguments(vanilla: &Value, loader: &Value) -> (Vec<String>, Vec<String>) {
    let read = |list: &Value| -> Vec<String> {
        let mut found = Vec::new();
        for argument in list.as_array().into_iter().flatten() {
            if let Some(text) = argument.as_str() {
                found.push(text.to_owned());
            } else if is_allowed(&argument["rules"], &Features::default()) {
                match &argument["value"] {
                    Value::String(text) => found.push(text.clone()),
                    Value::Array(list) => {
                        found.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                    _ => {}
                }
            }
        }
        found
    };
    let mut jvm = read(&vanilla["arguments"]["jvm"]);
    if jvm.is_empty() {
        jvm = [
            "-Djava.library.path=${natives_directory}",
            "-cp",
            "${classpath}",
        ]
        .map(str::to_owned)
        .to_vec();
    }
    jvm.extend(read(&loader["arguments"]["jvm"]));
    let mut game = read(&vanilla["arguments"]["game"]);
    // Old versions of a loader repeat those of the game.
    let old = [loader, vanilla]
        .into_iter()
        .find_map(|version| version["minecraftArguments"].as_str());
    if let Some(old) = old {
        game = old.split_whitespace().map(str::to_owned).collect();
    }
    game.extend(read(&loader["arguments"]["game"]));
    (jvm, game)
}

fn bracketed(text: &str, start: char, end: char) -> Option<&str> {
    text.strip_prefix(start)?.strip_suffix(end)
}

fn main_class(jar: &Path) -> Result<String> {
    let mut archive = zip::ZipArchive::new(fs::File::open(jar)?)?;
    let mut text = String::new();
    archive
        .by_name("META-INF/MANIFEST.MF")?
        .read_to_string(&mut text)?;
    // Long lines continue on the next one, after a space.
    let text = text.replace("\r\n", "\n").replace("\n ", "");
    text.lines()
        .find_map(|line| line.strip_prefix("Main-Class:"))
        .map(|name| name.trim().to_owned())
        .context("a program of the installer cannot be started")
}

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Text that `java @file` reads as these arguments.
pub fn argument_file(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|text| {
            let text = text.replace('\\', r"\\").replace('"', "\\\"");
            format!("\"{text}\"\n")
        })
        .collect()
}

/// Writes a file that only this user can read.
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    let _ = fs::remove_file(path);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())?;
    Ok(())
}

/// What is kept of a pack to start its instance.
pub fn summary(manifest: &Manifest) -> Value {
    json!({
        "minecraft": manifest.minecraft,
        "loader": manifest.loader.id(),
        "loader_version": manifest.loader_version,
        "memory": manifest.memory,
    })
}

pub fn from_summary(value: &Value) -> Result<Manifest> {
    let read = |key: &str| text(&value[key]).context("this instance is damaged");
    Ok(Manifest {
        minecraft: read("minecraft")?,
        loader: Loader::parse(&read("loader")?).context("unknown loader")?,
        loader_version: read("loader_version")?,
        memory: value["memory"].as_u64().unwrap_or(4096) as u32,
        mods: BTreeMap::new(),
        ..Manifest::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libraries_have_their_place_in_a_repository() {
        for (name, path) in [
            ("a.b:c:1.0", "a/b/c/1.0/c-1.0.jar"),
            ("a.b:c:1.0:natives", "a/b/c/1.0/c-1.0-natives.jar"),
            ("a:c:1.0:data@lzma", "a/c/1.0/c-1.0-data.lzma"),
        ] {
            assert_eq!(maven_path(name).unwrap(), path);
        }
        assert!(maven_path("a:..:1").is_err());
        assert!(maven_path("a").is_err());
        assert_eq!(identity("a:b:1:c"), identity("a:b:2:c"));
        assert_ne!(identity("a:b:1:c"), identity("a:b:1"));
    }

    #[test]
    fn rules_follow_the_system() {
        let allowed = |rules: Value| is_allowed(&rules, &Features::default());
        assert!(allowed(Value::Null));
        assert!(allowed(json!([{ "action": "allow" }])));
        assert!(allowed(json!([
            { "action": "allow", "os": { "name": system() } }
        ])));
        assert!(!allowed(json!([
            { "action": "allow" },
            { "action": "disallow", "os": { "name": system() } }
        ])));
        assert!(!allowed(json!([
            { "action": "allow", "features": { "is_demo_user": true } }
        ])));
    }

    #[test]
    fn the_loader_completes_the_arguments_of_the_game() {
        let vanilla = json!({
            "arguments": {
                "jvm": ["-cp", "${classpath}"],
                "game": ["--username", "${auth_player_name}",
                    { "rules": [{ "action": "allow", "features": { "is_demo_user": true } }],
                      "value": "--demo" }],
            }
        });
        let loader = json!({ "arguments": { "jvm": ["-Da=b"], "game": ["--more"] } });
        let (jvm, game) = arguments(&vanilla, &loader);
        assert_eq!(jvm, ["-cp", "${classpath}", "-Da=b"]);
        assert_eq!(game, ["--username", "${auth_player_name}", "--more"]);

        let old = json!({ "minecraftArguments": "--username ${auth_player_name}" });
        let loader = json!({ "minecraftArguments": "--username ${auth_player_name} --tweak" });
        let (jvm, game) = arguments(&old, &loader);
        assert_eq!(jvm[1..], ["-cp", "${classpath}"]);
        assert_eq!(game.last().unwrap(), "--tweak");
    }

    #[test]
    fn arguments_are_quoted_for_java() {
        let text = argument_file(&["a b".into(), r#"C:\x "y""#.into()]);
        assert_eq!(text, "\"a b\"\n\"C:\\\\x \\\"y\\\"\"\n");
    }
}
