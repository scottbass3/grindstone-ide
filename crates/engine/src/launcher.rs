//! What starts the game: Prism Launcher, or the IDE itself.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::{
    Progress, account, game,
    pack::Manifest,
    paths::{self, Settings},
    prism::{OWN_FOLDER, Prism},
    project::Local,
    run::game_folder,
    version::java_major,
    wrapper,
};

/// Written in an instance of the IDE, to start it.
const SUMMARY: &str = "game.json";

#[derive(Clone)]
pub enum Launcher {
    Prism(Prism),
    /// The IDE, with the folder where it installs the game.
    Own(PathBuf),
}

impl Launcher {
    /// The one that the user chose, or Prism if it is installed.
    pub fn open() -> Result<Self> {
        let settings = Settings::load();
        if settings.uses_own_launcher() {
            return Self::own();
        }
        Ok(Self::Prism(Prism::open(&settings.prism()?)?))
    }

    pub fn own() -> Result<Self> {
        let root = paths::data().join("game");
        fs::create_dir_all(&root)?;
        Ok(Self::Own(root.canonicalize()?))
    }

    pub fn name(&self) -> &'static str {
        match self {
            Launcher::Prism(_) => "Prism Launcher",
            Launcher::Own(_) => "Java",
        }
    }

    /// Folder of the game's libraries and of Java. Both launchers have the same layout.
    pub fn root(&self) -> &Path {
        match self {
            Launcher::Prism(prism) => &prism.root,
            Launcher::Own(root) => root,
        }
    }

    pub fn instances_folder(&self) -> PathBuf {
        match self {
            Launcher::Prism(prism) => prism.instances_folder(),
            Launcher::Own(root) => root.join("instances"),
        }
    }

    pub fn instance(&self, id: &str) -> Result<PathBuf> {
        if !crate::prism::valid_id(id) {
            bail!("invalid instance name: {id:?}");
        }
        Ok(self.instances_folder().join(id))
    }

    pub fn log(&self) -> PathBuf {
        match self {
            Launcher::Prism(prism) => prism.log(),
            Launcher::Own(root) => root.join("launch.log"),
        }
    }

    /// The instance of a project, which each launcher has.
    pub fn known<'a>(&self, local: &'a Local) -> Option<&'a String> {
        match self {
            Launcher::Prism(_) => local.instance.as_ref(),
            Launcher::Own(_) => local.own_instance.as_ref(),
        }
    }

    pub fn remember(&self, local: &mut Local, id: String) {
        match self {
            Launcher::Prism(_) => local.instance = Some(id),
            Launcher::Own(_) => local.own_instance = Some(id),
        }
    }

    /// Creates an empty instance for a project and returns its ID.
    pub fn create(&self, manifest: &Manifest, project: &Path, purpose: &str) -> Result<String> {
        let is_plain = |c: char| c.is_alphanumeric() || " -_".contains(c);
        let base: String = manifest
            .name
            .chars()
            .map(|c| if is_plain(c) { c } else { '-' })
            .collect();
        let base = format!("{} ({purpose})", base.trim());
        let id = std::iter::once(base.clone())
            .chain((2..).map(|number| format!("{base} {number}")))
            .find(|id| !self.instances_folder().join(id).exists())
            .unwrap();
        // Prism watches its instance folder: the instance must appear there complete.
        let staging = self.root().join(format!(".grindstone-{id}"));
        if staging.exists() {
            fs::remove_dir_all(&staging)?;
        }
        fs::create_dir_all(game_folder(&staging))?;
        fs::create_dir_all(staging.join(OWN_FOLDER))?;
        fs::write(
            staging.join(OWN_FOLDER).join("project"),
            project.to_string_lossy().as_bytes(),
        )?;
        self.write(&staging, &id, manifest)?;
        fs::create_dir_all(self.instances_folder())?;
        fs::rename(&staging, self.instance(&id)?)?;
        Ok(id)
    }

    fn write(&self, folder: &Path, id: &str, manifest: &Manifest) -> Result<()> {
        match self {
            Launcher::Prism(prism) => prism.write_files(folder, id, manifest),
            Launcher::Own(_) => {
                let summary = serde_json::to_vec_pretty(&game::summary(manifest))?;
                paths::write(&folder.join(OWN_FOLDER).join(SUMMARY), summary)
            }
        }
    }

    /// The instance of a project, unless it was deleted or belongs to something else.
    pub fn owned(&self, id: &str, project: &Path) -> Option<PathBuf> {
        let folder = self.instance(id).ok()?;
        let owner = fs::read_to_string(folder.join(OWN_FOLDER).join("project")).ok()?;
        (Path::new(owner.trim_end()) == project).then_some(folder)
    }

    /// Follows changes of version, loader and memory.
    pub fn update(&self, id: &str, manifest: &Manifest) -> Result<()> {
        self.write(&self.instance(id)?, id, manifest)
    }

    fn files(root: &Path) -> game::Files {
        game::Files {
            root: root.to_owned(),
            other: Settings::load().prism().ok(),
        }
    }

    /// Downloads what the game needs. Prism does it by itself when it starts.
    pub fn install(&self, manifest: &Manifest, progress: Progress) -> Result<()> {
        if let Launcher::Own(root) = self {
            Self::files(root).prepare(manifest, progress)?;
        }
        Ok(())
    }

    /// `extra` has the options of Prism: `--offline name` and `--world name`.
    pub fn launch(&self, id: &str, extra: &[String]) -> Result<Child> {
        let root = match self {
            Launcher::Prism(prism) => return prism.launch(id, extra),
            Launcher::Own(root) => root,
        };
        let option = |name: &str| {
            let at = extra.iter().position(|text| text == name)?;
            extra.get(at + 1)
        };
        let player = Player::new(option("--offline"))?;
        let folder = self.instance(id)?;
        let own = folder.join(OWN_FOLDER);
        let summary: Value = serde_json::from_slice(&fs::read(own.join(SUMMARY))?)?;
        let manifest = game::from_summary(&summary)?;
        let installed = Self::files(root).prepare(&manifest, &crate::silent)?;
        let game = game_folder(&folder);
        fs::create_dir_all(&game)?;

        let mut arguments = vec![
            "-Xms512M".to_owned(),
            format!("-Xmx{}M", manifest.memory.max(512)),
        ];
        arguments.extend(installed.jvm);
        arguments.push(installed.main_class);
        arguments.extend(installed.arguments);
        if let Some(world) = option("--world") {
            let version = manifest.minecraft.split('.').map(str::parse::<u32>);
            if version.map(|part| part.unwrap_or(0)).lt([1, 20]) {
                bail!("Opening a world by itself needs Minecraft 1.20 or later");
            }
            arguments.extend(["--quickPlaySingleplayer".into(), world.clone()]);
        }
        let values = [
            ("game_directory", game.display().to_string()),
            ("auth_player_name", player.name),
            ("auth_uuid", player.id),
            ("auth_access_token", player.token.clone()),
            ("auth_session", player.token),
            ("user_type", player.kind.to_owned()),
            ("clientid", String::new()),
            ("auth_xuid", String::new()),
        ];
        for text in &mut arguments {
            for (key, value) in &values {
                *text = text.replace(&format!("${{{key}}}"), value);
            }
        }

        let log = fs::File::create(self.log())?;
        let mut command = Command::new(wrapper::installed()?);
        command.arg("wrap").arg(&installed.java);
        if java_major(&manifest.minecraft) > 8 {
            // The command of a program can be read by everyone on the computer.
            let file = own.join("arguments");
            game::write_private(&file, &game::argument_file(&arguments))?;
            command.arg(format!("@{}", file.display()));
            command.env(wrapper::ARGUMENTS, file);
        } else {
            command.args(&arguments);
        }
        command
            .current_dir(&game)
            .env("INST_DIR", &folder)
            .env("INST_NAME", id)
            .env("INST_ID", id)
            .env("INST_MC_DIR", &game)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log);
        // Interrupting the tool must not close the game.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command.spawn().context("The game cannot be started")
    }
}

struct Player {
    name: String,
    id: String,
    token: String,
    kind: &'static str,
}

impl Player {
    /// Playing offline is for an account that owns the game, when it cannot be reached.
    fn new(offline: Option<&String>) -> Result<Self> {
        if let Some(name) = offline {
            let profile = account::current().context(
                "Sign in once with the Microsoft account that owns Minecraft: it can then be \
                 played offline",
            )?;
            let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
            if name.is_empty() || name.len() > 16 || !name.chars().all(is_name) {
                bail!("{name:?} is not the name of a player");
            }
            let is_own = *name == profile.name;
            return Ok(Self {
                id: if is_own { profile.id } else { offline_id(name) },
                name: name.clone(),
                token: "0".into(),
                kind: "legacy",
            });
        }
        let session = account::session()?;
        Ok(Self {
            name: session.profile.name,
            id: session.profile.id,
            token: session.token,
            kind: "msa",
        })
    }
}

/// Always the same for a name, so that worlds recognize the player.
fn offline_id(name: &str) -> String {
    let mut bytes: Vec<u8> = Sha256::digest(format!("OfflinePlayer:{name}"))[..16].to_vec();
    bytes[6] = bytes[6] & 0x0f | 0x30;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn players_keep_their_number() {
        assert_eq!(offline_id("Test"), offline_id("Test"));
        assert_ne!(offline_id("Test"), offline_id("test"));
        assert_eq!(offline_id("Test").len(), 32);
        assert_eq!(offline_id("Test").as_bytes()[12], b'3');
    }
}
