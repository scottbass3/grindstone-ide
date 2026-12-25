//! CurseForge's API, with the key of the user.

use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::json;

use crate::{http, pack::Loader};

const MINECRAFT: u32 = 432;

fn entry() -> Result<keyring::Entry> {
    keyring::Entry::new("grindstone-ide", "curseforge-api-key")
        .context("the system keychain cannot be used")
}

pub fn key() -> Option<String> {
    entry().ok()?.get_password().ok()
}

/// An empty key removes the current one.
pub fn set_key(key: &str) -> Result<()> {
    let entry = entry()?;
    let result = if key.trim().is_empty() {
        match entry.delete_credential() {
            Err(keyring::Error::NoEntry) => Ok(()),
            result => result,
        }
    } else {
        entry.set_password(key.trim())
    };
    result.context("the system keychain refused the change")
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
                "https://api.curseforge.com/v1/mods/files",
                &self.headers(),
                &json!({ "fileIds": ids }),
            )?;
            found.extend(answer.data);
        }
        Ok(found)
    }

    /// Compatible files of a project, most recent first.
    pub fn versions(&self, project: u32, minecraft: &str, loader: Loader) -> Result<Vec<File>> {
        let loader = match loader {
            Loader::NeoForge => 6,
            Loader::Fabric => 4,
        };
        let url = format!(
            "https://api.curseforge.com/v1/mods/{project}/files?gameVersion={}&modLoaderType={loader}&pageSize=50",
            http::encode(minecraft)
        );
        let mut answer: Data<Vec<File>> = http::get(&url, &self.headers())?;
        answer.data.sort_by(|a, b| b.file_date.cmp(&a.file_date));
        Ok(answer.data)
    }

    pub fn search(&self, query: &str, minecraft: &str, loader: Loader) -> Result<Vec<Project>> {
        let loader = match loader {
            Loader::NeoForge => 6,
            Loader::Fabric => 4,
        };
        let url = format!(
            "https://api.curseforge.com/v1/mods/search?gameId={MINECRAFT}&classId=6&pageSize=20&sortField=2&sortOrder=desc&gameVersion={}&modLoaderType={loader}&searchFilter={}",
            http::encode(minecraft),
            http::encode(query)
        );
        Ok(http::get::<Data<Vec<Project>>>(&url, &self.headers())?.data)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Project {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub summary: String,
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
