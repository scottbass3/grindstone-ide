//! Instances on disk, in the format of Prism Launcher.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

/// Everything the tool adds to an instance, outside the game folder.
pub const OWN_FOLDER: &str = "grindstone";

pub struct Prism {
    root: PathBuf,
    settings: Vec<(String, String)>,
}

pub struct NewInstance<'a> {
    pub id: &'a str,
    pub minecraft: &'a str,
    pub neoforge: &'a str,
    pub memory: u32,
    pub source: &'a Path,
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
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut result = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        result.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    result
}

fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from).with_context(|| from.display().to_string())? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

impl Prism {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let text = fs::read_to_string(root.join("prismlauncher.cfg"))
            .context("this is not a Prism Launcher folder")?;
        let settings = text
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_owned(), unquote(value)))
            .collect();
        Ok(Self { root, settings })
    }

    fn setting(&self, key: &str) -> Option<&str> {
        self.settings
            .iter()
            .find(|(known, value)| known == key && !value.is_empty())
            .map(|(_, value)| value.as_str())
    }

    pub fn instance(&self, id: &str) -> Result<PathBuf> {
        if id.is_empty() || id.starts_with('.') || id.contains(['/', '\\', ':']) {
            bail!("invalid instance name: {id:?}");
        }
        let folder = self.setting("InstanceDir").unwrap_or("instances");
        Ok(self.root.join(folder).join(id))
    }

    pub fn log(&self) -> PathBuf {
        self.root.join("logs/PrismLauncher-0.log")
    }

    pub fn create(&self, new: &NewInstance) -> Result<PathBuf> {
        let folder = self.instance(new.id)?;
        if folder.exists() {
            bail!("{} already exists", folder.display());
        }
        // Prism watches its instance folder: the instance must appear there complete.
        let staging = self.root.join(format!(".grindstone-{}", new.id));
        if staging.exists() {
            fs::remove_dir_all(&staging)?;
        }
        copy_folder(new.source, &staging.join("minecraft"))?;
        fs::create_dir_all(staging.join(OWN_FOLDER))?;
        fs::write(
            staging.join("mmc-pack.json"),
            serde_json::to_string_pretty(&self.components(new)?)?,
        )?;
        fs::write(staging.join("instance.cfg"), self.configuration(new)?)?;
        fs::rename(&staging, &folder)?;
        Ok(folder)
    }

    /// On launch, Prism checks dependencies between components but never adds them.
    fn components(&self, new: &NewInstance) -> Result<Value> {
        let mut list = vec![
            ("net.minecraft".to_owned(), new.minecraft.to_owned()),
            ("net.neoforged".to_owned(), new.neoforge.to_owned()),
        ];
        let mut at = 0;
        while let Some((uid, version)) = list.get(at).cloned() {
            let path = self.root.join(format!("meta/{uid}/{version}.json"));
            let text = fs::read_to_string(&path)
                .with_context(|| format!("Prism has not downloaded {uid} {version} yet"))?;
            let meta: Value = serde_json::from_str(&text)?;
            for required in meta["requires"].as_array().into_iter().flatten() {
                let version = required["equals"]
                    .as_str()
                    .or(required["suggests"].as_str());
                let (Some(uid), Some(version)) = (required["uid"].as_str(), version) else {
                    continue;
                };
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
                let important = uid == "net.minecraft";
                let dependency = !matches!(uid.as_str(), "net.minecraft" | "net.neoforged");
                json!({
                    "uid": uid, "version": version,
                    "important": important, "dependencyOnly": dependency,
                })
            })
            .collect();
        Ok(json!({ "components": components, "formatVersion": 1 }))
    }

    fn configuration(&self, new: &NewInstance) -> Result<String> {
        let own = std::env::current_exe()?;
        let own = own.to_str().context("this program has a non-UTF-8 path")?;
        let mut wrapper = format!("\"{own}\" wrap");
        // An instance's commands replace the global ones, so those are carried over.
        if let Some(global) = self.setting("WrapperCommand") {
            wrapper = format!("{wrapper} {global}");
        }
        let memory = new.memory.to_string();
        let mut values = vec![
            ("ConfigVersion", "1.3"),
            ("InstanceType", "OneSix"),
            ("name", new.id),
            ("OverrideCommands", "true"),
            ("WrapperCommand", &wrapper),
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
        let mut text = String::from("[General]\n");
        for (key, value) in values {
            text.push_str(&format!("{key}={}\n", quote(value)));
        }
        Ok(text)
    }

    pub fn launch(&self, id: &str, extra: &[String]) -> Result<Child> {
        use std::os::unix::process::CommandExt;

        if !self.instance(id)?.join("instance.cfg").exists() {
            bail!("no instance named {id:?}");
        }
        Command::new("prismlauncher")
            .arg("--dir")
            .arg(&self.root)
            .args(["--launch", id])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Interrupting the tool must not close the game.
            .process_group(0)
            .spawn()
            .context("could not start prismlauncher")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_is_reversible() {
        for text in [r#""/a b/tool" wrap"#, r"C:\a\b", "plain"] {
            assert_eq!(unquote(&quote(text)), text);
        }
        assert_eq!(quote("é"), r#""\x00e9""#);
    }
}
