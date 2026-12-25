//! Instances in the format of Prism Launcher, the only launcher used for now.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

use crate::{
    http,
    pack::{Loader, Manifest},
    paths, wrapper,
};

/// Everything the tool adds to an instance, outside the game folder.
pub const OWN_FOLDER: &str = "grindstone";

pub struct Prism {
    pub root: PathBuf,
    settings: Vec<(String, String)>,
}

/// Values use the escaping of Qt's `QSettings`.
fn quote(value: &str) -> String {
    let mut result = String::from("\"");
    for c in value.chars() {
        match c {
            '"' | '\\' => result.extend(['\\', c]),
            '\n' => result.push_str("\\n"),
            c if c.is_ascii() => result.push(c),
            c => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    result.push_str(&format!("\\x{unit:04x}"));
                }
            }
        }
    }
    result.push('"');
    result
}

fn unquote(value: &str) -> String {
    let inner = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(value);
    let mut units: Vec<u16> = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            units.extend(c.encode_utf16(&mut [0; 2]).iter());
            continue;
        }
        match chars.next() {
            Some('x') => {
                let mut code = 0u32;
                while let Some(digit) = chars.peek().and_then(|c| c.to_digit(16)) {
                    code = code.wrapping_mul(16).wrapping_add(digit);
                    chars.next();
                }
                units.push(code as u16);
            }
            Some('n') => units.push(b'\n'.into()),
            Some(c) => units.extend(c.encode_utf16(&mut [0; 2]).iter()),
            None => {}
        }
    }
    String::from_utf16_lossy(&units)
}

pub fn read_settings(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), unquote(value)))
        .collect()
}

/// Replaces or adds values, leaving the other lines alone.
fn write_settings(text: &str, values: &[(&str, &str)]) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if lines.is_empty() {
        lines.push("[General]".into());
    }
    for (key, value) in values {
        let line = format!("{key}={}", quote(value));
        let known = lines
            .iter_mut()
            .find(|line| line.split_once('=').is_some_and(|(known, _)| known == *key));
        match known {
            Some(old) => {
                if old.split_once('=').map(|(_, old)| unquote(old)).as_deref() != Some(value) {
                    *old = line;
                }
            }
            None => lines.insert(1, line),
        }
    }
    lines.join("\n") + "\n"
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('.') && !id.contains(['/', '\\', ':', '\0'])
}

impl Prism {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let text = fs::read_to_string(root.join("prismlauncher.cfg"))
            .context("this is not a Prism Launcher folder")?;
        Ok(Self {
            root,
            settings: read_settings(&text),
        })
    }

    fn setting(&self, key: &str) -> Option<&str> {
        self.settings
            .iter()
            .find(|(known, value)| known == key && !value.is_empty())
            .map(|(_, value)| value.as_str())
    }

    pub fn instances_folder(&self) -> PathBuf {
        self.root
            .join(self.setting("InstanceDir").unwrap_or("instances"))
    }

    pub fn instance(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            bail!("invalid instance name: {id:?}");
        }
        Ok(self.instances_folder().join(id))
    }

    pub fn log(&self) -> PathBuf {
        self.root.join("logs/PrismLauncher-0.log")
    }

    /// Creates an empty instance for a project and returns its ID.
    pub fn create(&self, manifest: &Manifest, project: &Path) -> Result<String> {
        self.create_named(manifest, project, "Grindstone")
    }

    pub(crate) fn create_named(
        &self,
        manifest: &Manifest,
        project: &Path,
        purpose: &str,
    ) -> Result<String> {
        let base: String = manifest
            .name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || " -_".contains(c) {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let base = format!("{} ({purpose})", base.trim());
        let id = std::iter::once(base.clone())
            .chain((2..).map(|number| format!("{base} {number}")))
            .find(|id| !self.instances_folder().join(id).exists())
            .unwrap();
        // Prism watches its instance folder: the instance must appear there complete.
        let staging = self.root.join(format!(".grindstone-{id}"));
        if staging.exists() {
            fs::remove_dir_all(&staging)?;
        }
        fs::create_dir_all(staging.join("minecraft"))?;
        fs::create_dir_all(staging.join(OWN_FOLDER))?;
        fs::write(
            staging.join(OWN_FOLDER).join("project"),
            project.to_string_lossy().as_bytes(),
        )?;
        self.write_files(&staging, &id, manifest)?;
        fs::create_dir_all(self.instances_folder())?;
        fs::rename(&staging, self.instance(&id)?)?;
        Ok(id)
    }

    /// The instance of a project, unless it was deleted or belongs to something else.
    pub fn owned(&self, id: &str, project: &Path) -> Option<PathBuf> {
        let folder = self.instance(id).ok()?;
        let owner = fs::read_to_string(folder.join(OWN_FOLDER).join("project")).ok()?;
        (Path::new(owner.trim_end()) == project).then_some(folder)
    }

    /// Follows changes of version, loader and memory.
    pub fn update(&self, id: &str, manifest: &Manifest) -> Result<()> {
        self.write_files(&self.instance(id)?, id, manifest)
    }

    fn write_files(&self, folder: &Path, id: &str, manifest: &Manifest) -> Result<()> {
        let path = folder.join("mmc-pack.json");
        let current: Value = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let version = |uid: &str| {
            current["components"]
                .as_array()
                .and_then(|list| list.iter().find(|component| component["uid"] == uid))
                .and_then(|component| component["version"].as_str())
        };
        if version("net.minecraft") != Some(&manifest.minecraft)
            || version(loader_uid(manifest.loader)) != Some(&manifest.loader_version)
        {
            let components = serde_json::to_string_pretty(&self.components(manifest)?)?;
            paths::write(&path, components)?;
        }

        let wrapper = wrapper::installed()?;
        let wrapper = wrapper
            .to_str()
            .context("this program has a non-UTF-8 path")?;
        let mut command = format!("\"{wrapper}\" wrap");
        // An instance's commands replace the global ones, so those are carried over.
        if let Some(global) = self.setting("WrapperCommand") {
            command = format!("{command} {global}");
        }
        let memory = manifest.memory.to_string();
        let mut values = vec![
            ("OverrideCommands", "true"),
            ("WrapperCommand", command.as_str()),
            // The tool is the console.
            ("OverrideConsole", "true"),
            ("ShowConsole", "false"),
            ("ShowConsoleOnError", "false"),
            ("OverrideMemory", "true"),
            ("MinMemAlloc", "512"),
            ("MaxMemAlloc", &memory),
        ];
        for key in ["PreLoadCommand", "PreLaunchCommand", "PostExitCommand"] {
            if let Some(value) = self.setting(key) {
                values.push((key, value));
            }
        }
        let path = folder.join("instance.cfg");
        let old = fs::read_to_string(&path).unwrap_or_default();
        if old.is_empty() {
            values.extend([
                ("ConfigVersion", "1.3"),
                ("InstanceType", "OneSix"),
                ("name", id),
            ]);
        }
        let new = write_settings(&old, &values);
        if new != old {
            paths::write(&path, new)?;
        }
        Ok(())
    }

    /// Prism's description of a component, from its cache or from its server.
    fn metadata(&self, uid: &str, version: &str) -> Result<Value> {
        let path = self.root.join(format!("meta/{uid}/{version}.json"));
        if let Ok(text) = fs::read_to_string(&path)
            && let Ok(meta) = serde_json::from_str(&text)
        {
            return Ok(meta);
        }
        let base = std::env::var("GRINDSTONE_PRISM_META")
            .unwrap_or("https://meta.prismlauncher.org/v1".into());
        http::get(&format!("{base}/{uid}/{}.json", http::encode(version)), &[])
            .with_context(|| format!("{uid} {version} is unknown to Prism Launcher"))
    }

    /// On launch, Prism checks dependencies between components but never adds them.
    fn components(&self, manifest: &Manifest) -> Result<Value> {
        let loader = loader_uid(manifest.loader);
        let mut list = vec![
            ("net.minecraft".to_owned(), manifest.minecraft.clone()),
            (loader.to_owned(), manifest.loader_version.clone()),
        ];
        let mut at = 0;
        while let Some((uid, version)) = list.get(at).cloned() {
            let meta = self.metadata(&uid, &version)?;
            for required in meta["requires"].as_array().into_iter().flatten() {
                let Some(uid) = required["uid"].as_str() else {
                    continue;
                };
                let version = required["equals"]
                    .as_str()
                    .or(required["suggests"].as_str())
                    // Fabric's mappings are versioned like the game.
                    .or((uid == "net.fabricmc.intermediary").then_some(&manifest.minecraft));
                let Some(version) = version else { continue };
                match list.iter().find(|(known, _)| known == uid) {
                    None => list.push((uid.to_owned(), version.to_owned())),
                    Some((_, known)) if required["equals"].is_string() && known != version => {
                        bail!("{} needs {uid} {version}, not {known}", list[at].0);
                    }
                    Some(_) => {}
                }
            }
            at += 1;
        }
        let components: Vec<Value> = list
            .iter()
            .map(|(uid, version)| {
                json!({
                    "uid": uid,
                    "version": version,
                    "important": uid == "net.minecraft",
                    "dependencyOnly": uid != "net.minecraft" && uid != loader,
                })
            })
            .collect();
        Ok(json!({ "components": components, "formatVersion": 1 }))
    }

    pub fn launch(&self, id: &str, extra: &[String]) -> Result<Child> {
        let program = std::env::var_os("GRINDSTONE_PRISM").unwrap_or("prismlauncher".into());
        let mut command = Command::new(&program);
        command
            .arg("--dir")
            .arg(&self.root)
            .args(["--launch", id])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Interrupting the tool must not close the game.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command
            .spawn()
            .with_context(|| format!("cannot start {}", program.to_string_lossy()))
    }
}

pub fn loader_uid(loader: Loader) -> &'static str {
    match loader {
        Loader::NeoForge => "net.neoforged",
        Loader::Fabric => "net.fabricmc.fabric-loader",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_is_reversible() {
        for text in [r#""/a b/tool" wrap"#, r"C:\a\b", "plain", "Été 🔥 z"] {
            assert_eq!(unquote(&quote(text)), text);
        }
        assert_eq!(quote("é"), r#""\x00e9""#);
    }

    #[test]
    fn settings_keep_what_prism_wrote() {
        let text = "[General]\nMaxMemAlloc=4096\nname=Test\nnotes=\n";
        let new = write_settings(
            text,
            &[("MaxMemAlloc", "8000"), ("name", "Test"), ("A", "b")],
        );
        assert_eq!(
            new,
            "[General]\nA=\"b\"\nMaxMemAlloc=\"8000\"\nname=Test\nnotes=\n"
        );
    }
}
