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
}

impl Secret {
    fn name(self) -> &'static str {
        match self {
            Secret::CurseForgeKey => "curseforge-api-key",
            Secret::ModrinthToken => "modrinth-token",
            Secret::CurseForgeToken => "curseforge-upload-token",
        }
    }

    /// For servers that build packs, which have no keychain.
    pub fn variable(self) -> &'static str {
        match self {
            Secret::CurseForgeKey => "CURSEFORGE_API_KEY",
            Secret::ModrinthToken => "MODRINTH_TOKEN",
            Secret::CurseForgeToken => "CURSEFORGE_UPLOAD_TOKEN",
        }
    }

    fn entry(self) -> Result<keyring::Entry> {
        keyring::Entry::new("grindstone-ide", self.name())
            .context("the system keychain cannot be used")
    }

    pub fn read(self) -> Option<String> {
        std::env::var(self.variable())
            .ok()
            .filter(|text| !text.trim().is_empty())
            .or_else(|| self.entry().ok()?.get_password().ok())
    }

    /// An empty text forgets the current one.
    pub fn save(self, text: &str) -> Result<()> {
        let entry = self.entry()?;
        let result = if text.trim().is_empty() {
            match entry.delete_credential() {
                Err(keyring::Error::NoEntry) => Ok(()),
                result => result,
            }
        } else {
            entry.set_password(text.trim())
        };
        result.context("the system keychain refused the change")
    }
}
