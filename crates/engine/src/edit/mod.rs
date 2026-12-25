//! Reading and changing config files without losing comments or formatting.

mod comments;
mod ignored;
mod json5;
mod merge;
mod toml;
mod values;

use anyhow::Result;
use serde_json::Value;

pub use ignored::{Ignored, changed_keys, join_key, split_key};
pub use merge::merge;
pub use values::{Content, Values, invalid, read, same};

pub enum Document {
    Json(json5::Document),
    Toml(toml::Document),
}

/// Formats that can be edited key by key.
pub fn is_structured(name: &str) -> bool {
    matches!(
        extension(name),
        "toml" | "json" | "json5" | "jsonc" | "mcmeta"
    )
}

pub(crate) fn extension(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, extension)| extension)
}

impl Document {
    pub fn parse(name: &str, text: &str) -> Result<Self> {
        Ok(if extension(name) == "toml" {
            Self::Toml(toml::Document::parse(text)?)
        } else {
            Self::Json(json5::Document::parse(text)?)
        })
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Json(document) => document.text(),
            Self::Toml(document) => document.text(),
        }
    }

    pub fn set(&mut self, path: &[String], value: &Value) -> Result<()> {
        match self {
            Self::Json(document) => document.set(path, value),
            Self::Toml(document) => document.set(path, value),
        }
    }

    pub fn remove(&mut self, path: &[String]) -> Result<()> {
        match self {
            Self::Json(document) => document.remove(path),
            Self::Toml(document) => document.remove(path),
        }
    }
}
