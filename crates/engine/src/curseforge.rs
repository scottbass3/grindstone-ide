//! CurseForge's API, with the key of the user.

use anyhow::Result;
use serde::Deserialize;
use serde_json::json;

use crate::{http, pack::Loader, secrets::Secret};

const MINECRAFT: u32 = 432;

/// The key of official builds, which must never be in the repository.
const OWN_KEY: Option<&str> = option_env!("GRINDSTONE_CURSEFORGE_KEY");

/// The key of the user, or the one of this build.
pub fn key() -> Option<String> {
    let own = OWN_KEY.filter(|key| !key.is_empty());
    Secret::CurseForgeKey
        .read()
        .or_else(|| own.map(str::to_owned))
}

pub fn has_own_key() -> bool {
    OWN_KEY.is_some_and(|key| !key.is_empty())
}

fn url(path: &str) -> String {
    let base = std::env::var("GRINDSTONE_CURSEFORGE");
    format!(
        "{}{path}",
        base.unwrap_or("https://api.curseforge.com/v1".into())
    )
}

fn loader_number(loader: Loader) -> u32 {
    match loader {
        Loader::Forge => 1,
        Loader::Fabric => 4,
        Loader::Quilt => 5,
        Loader::NeoForge => 6,
    }
}

/// An empty key removes the current one.
pub fn set_key(key: &str) -> Result<()> {
    Secret::CurseForgeKey.save(key)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct File {
    pub id: u32,
    pub mod_id: u32,
    pub file_name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub release_type: u32,
    #[serde(default)]
    pub file_date: String,
    /// Absent when the author does not allow other applications.
    pub download_url: Option<String>,
    #[serde(default)]
    pub hashes: Vec<Hash>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Hash {
    pub value: String,
    /// 1 is SHA-1, 2 is MD5.
    pub algo: u32,
}

impl File {
    pub fn sha1(&self) -> Option<&str> {
        self.hashes
            .iter()
            .find(|hash| hash.algo == 1)
            .map(|hash| hash.value.as_str())
    }
}

#[derive(Deserialize)]
struct Data<T> {
    data: T,
}

pub struct Client {
    key: String,
}

impl Client {
    /// `None` when the user has not given a key.
    pub fn open() -> Option<Self> {
        Some(Self { key: key()? })
    }

    fn headers(&self) -> [(&str, &str); 1] {
        [("x-api-key", &self.key)]
    }

    pub fn files(&self, ids: &[u32]) -> Result<Vec<File>> {
        let mut found = Vec::new();
        for ids in ids.chunks(500) {
            let answer: Data<Vec<File>> = http::post(
                &url("/mods/files"),
                &self.headers(),
                &json!({ "fileIds": ids }),
            )?;
            found.extend(answer.data);
        }
        Ok(found)
    }

    pub fn projects(&self, ids: &[u32]) -> Result<Vec<Project>> {
        let mut found = Vec::new();
        for ids in ids.chunks(500) {
            let answer: Data<Vec<Project>> =
                http::post(&url("/mods"), &self.headers(), &json!({ "modIds": ids }))?;
            found.extend(answer.data);
        }
        Ok(found)
    }

    /// Compatible files of a project, most recent first.
    pub fn versions(&self, project: u32, minecraft: &str, loader: Loader) -> Result<Vec<File>> {
        let loader = loader_number(loader);
        let path = format!(
            "/mods/{project}/files?gameVersion={}&modLoaderType={loader}&pageSize=50",
            http::encode(minecraft)
        );
        let mut answer: Data<Vec<File>> = http::get(&url(&path), &self.headers())?;
        answer.data.sort_by(|a, b| b.file_date.cmp(&a.file_date));
        Ok(answer.data)
    }

    pub fn search(&self, query: &str, minecraft: &str, loader: Loader) -> Result<Vec<Project>> {
        let loader = loader_number(loader);
        let path = format!(
            "/mods/search?gameId={MINECRAFT}&classId=6&pageSize=20&sortField=2&sortOrder=desc&gameVersion={}&modLoaderType={loader}&searchFilter={}",
            http::encode(minecraft),
            http::encode(query)
        );
        Ok(http::get::<Data<Vec<Project>>>(&url(&path), &self.headers())?.data)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: u32,
    pub name: String,
    /// Mods, resource packs or shaders.
    #[serde(default)]
    pub class_id: Option<u32>,
    #[serde(default)]
    pub summary: String,
}

impl Project {
    /// Folder of the game for its files.
    pub fn folder(&self) -> &'static str {
        match self.class_id {
            Some(12) => "resourcepacks",
            Some(6552) => "shaderpacks",
            _ => "mods",
        }
    }
}

/// The most recent stable file, or the most recent one if there is none.
pub fn preferred(files: &[File]) -> Option<&File> {
    files
        .iter()
        .find(|file| file.release_type == 1)
        .or(files.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_that_cannot_be_downloaded_are_read() {
        let file: File = serde_json::from_str(
            r#"{"id": 1, "gameId": 432, "modId": 2, "fileName": "a.jar", "downloadUrl": null,
                "hashes": [{"value": "md5", "algo": 2}, {"value": "abc", "algo": 1}]}"#,
        )
        .unwrap();
        assert_eq!(
            (file.download_url.as_deref(), file.sha1()),
            (None, Some("abc"))
        );
    }
}
