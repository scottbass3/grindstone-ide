//! Keys of the user on the platforms, in the keychain of the system.

use anyhow::{Context as _, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret {
    /// Reads the files of CurseForge.
    CurseForgeKey,
    /// Publishes on Modrinth.
    ModrinthToken,
    /// Publishes on CurseForge, which has another key for it.
    CurseForgeToken,
    /// Publishes releases on GitHub.
    GitHubToken,
    /// Keeps the Microsoft account signed in.
    MicrosoftSession,
}

impl Secret {
    fn name(self) -> &'static str {
        match self {
            Secret::CurseForgeKey => "curseforge-api-key",
            Secret::ModrinthToken => "modrinth-token",
            Secret::CurseForgeToken => "curseforge-upload-token",
            Secret::GitHubToken => "github-token",
            Secret::MicrosoftSession => "microsoft-session",
        }
    }

    /// For servers that build packs, which have no keychain.
    pub fn variable(self) -> &'static str {
        match self {
            Secret::CurseForgeKey => "CURSEFORGE_API_KEY",
            Secret::ModrinthToken => "MODRINTH_TOKEN",
            Secret::CurseForgeToken => "CURSEFORGE_UPLOAD_TOKEN",
            Secret::GitHubToken => "GITHUB_TOKEN",
            Secret::MicrosoftSession => "GRINDSTONE_MICROSOFT_SESSION",
        }
    }

    pub fn read(self) -> Option<String> {
        std::env::var(self.variable())
            .ok()
            .filter(|text| !text.trim().is_empty())
            .or_else(|| load(self.name()))
    }

    /// An empty text forgets the current one.
    pub fn save(self, text: &str) -> Result<()> {
        store(self.name(), text)
    }
}

/// Tests must not touch the keychain of whoever runs them.
#[cfg(debug_assertions)]
fn test_file(name: &str) -> Option<std::path::PathBuf> {
    let folder = std::env::var_os("GRINDSTONE_KEYCHAIN")?;
    Some(std::path::Path::new(&folder).join(name.replace('/', "-")))
}

#[cfg(not(debug_assertions))]
fn test_file(_: &str) -> Option<std::path::PathBuf> {
    None
}

fn entry(name: &str) -> Result<keyring::Entry> {
    keyring::Entry::new("grindstone-ide", name).context("the system keychain cannot be used")
}

pub(crate) fn load(name: &str) -> Option<String> {
    match test_file(name) {
        Some(path) => std::fs::read_to_string(path).ok(),
        None => entry(name).ok()?.get_password().ok(),
    }
}

pub(crate) fn store(name: &str, text: &str) -> Result<()> {
    let text = text.trim();
    if let Some(path) = test_file(name) {
        return match text {
            "" => std::fs::remove_file(path).or(Ok(())),
            text => crate::paths::write(&path, text),
        };
    }
    let entry = entry(name)?;
    let result = match text {
        "" => match entry.delete_credential() {
            Err(keyring::Error::NoEntry) => Ok(()),
            result => result,
        },
        text => entry.set_password(text),
    };
    result.context("the system keychain refused the change")
}
