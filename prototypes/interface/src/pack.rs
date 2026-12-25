use std::path::{Path, PathBuf};

use gpui_kit::component::tree::TreeItem;
use serde::Deserialize;
use serde::de::IgnoredAny;

#[derive(Clone)]
pub struct Pack {
    pub root: PathBuf,
    pub name: String,
    pub minecraft: String,
    pub loader: String,
    pub mods: usize,
}

/// Subset of `minecraftinstance.json`, written by the CurseForge app.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CurseForgeInstance {
    name: Option<String>,
    game_version: Option<String>,
    base_mod_loader: Option<Loader>,
    #[serde(default)]
    installed_addons: Vec<IgnoredAny>,
}

#[derive(Deserialize)]
struct Loader {
    name: String,
}

impl Pack {
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        let root = root.canonicalize()?;
        let folder = root
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let instance = std::fs::read(root.join("minecraftinstance.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CurseForgeInstance>(&bytes).ok());
        let unknown = || "?".to_owned();
        Ok(match instance {
            Some(instance) => Self {
                root,
                name: instance.name.unwrap_or(folder),
                minecraft: instance.game_version.unwrap_or_else(unknown),
                loader: instance
                    .base_mod_loader
                    .map_or_else(unknown, |loader| loader.name),
                mods: instance.installed_addons.len(),
            },
            None => Self {
                root,
                name: folder,
                minecraft: unknown(),
                loader: unknown(),
                mods: 0,
            },
        })
    }

    pub fn tree(&self) -> Vec<Node> {
        list_folder(&self.root, &self.root)
    }

    /// Reported as warnings: some mods accept comments and trailing commas.
    pub fn invalid_json(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        for folder in ["config", "defaultconfigs", "kubejs"] {
            check_json(&self.root, &self.root.join(folder), &mut problems);
        }
        problems.sort_by(|a, b| a.path.cmp(&b.path));
        problems
    }
}

#[derive(Clone, Debug)]
pub struct Problem {
    pub path: String,
    /// Zero-based, like `column`.
    pub line: u32,
    pub column: u32,
    pub message: String,
    pub is_error: bool,
}

/// `TreeItem` is not `Send`, so the background thread builds this instead.
pub struct Node {
    id: String,
    name: String,
    children: Option<Vec<Node>>,
}

impl From<Node> for TreeItem {
    fn from(node: Node) -> Self {
        let item = TreeItem::new(node.id, node.name);
        match node.children {
            Some(children) => item
                .folder(true)
                .children(children.into_iter().map(Into::into)),
            None => item,
        }
    }
}

fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

fn list_folder(root: &Path, folder: &Path) -> Vec<Node> {
    let mut nodes = Vec::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" || name == ".probe" {
            continue;
        }
        let path = entry.path();
        // `file_type` does not follow symlinks, which rules out loops.
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        nodes.push(Node {
            id: relative_path(root, &path),
            name,
            children: is_folder.then(|| list_folder(root, &path)),
        });
    }
    nodes.sort_by_cached_key(|node| (node.children.is_none(), node.name.to_lowercase()));
    nodes
}

fn check_json(root: &Path, folder: &Path, problems: &mut Vec<Problem>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            check_json(root, &path, problems);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "json")
            && path.file_name().is_some_and(|name| name != "jsconfig.json")
            && let Ok(bytes) = std::fs::read(&path)
            && let Err(error) = serde_json::from_slice::<IgnoredAny>(&bytes)
        {
            problems.push(Problem {
                path: relative_path(root, &path),
                line: error.line().saturating_sub(1) as u32,
                column: error.column().saturating_sub(1) as u32,
                message: format!("Not strict JSON: {error}"),
                is_error: false,
            });
        }
    }
}
