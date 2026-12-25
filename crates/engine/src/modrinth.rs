//! The parts of Modrinth's API that a project needs.

use std::collections::HashMap;

use anyhow::Result;
use serde::Deserialize;
use serde_json::json;

use crate::{
    http,
    pack::{self, Side},
};

#[derive(Clone, Debug, Deserialize)]
pub struct Version {
    pub id: String,
    pub project_id: String,
    #[serde(default)]
    pub version_number: String,
    #[serde(default)]
    pub version_type: String,
    #[serde(default)]
    pub date_published: String,
    pub files: Vec<VersionFile>,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct VersionFile {
    pub url: String,
    pub filename: String,
    #[serde(default)]
    pub primary: bool,
    pub size: u64,
    pub hashes: Hashes,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Hashes {
    pub sha1: String,
    pub sha512: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Dependency {
    pub project_id: Option<String>,
    pub version_id: Option<String>,
    pub dependency_type: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Project {
    pub id: String,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub project_type: String,
    #[serde(default)]
    client_side: String,
    #[serde(default)]
    server_side: String,
    /// One for each kind of version, when they differ.
    #[serde(default)]
    environment: Vec<String>,
}

impl Project {
    /// Where its author says it is needed. What Modrinth calls a mod for servers also
    /// runs when playing alone, so that players need it too.
    pub fn side(&self) -> Option<Side> {
        if matches!(self.environment.as_slice(), [only] if only == "dedicated_server_only") {
            return Some(Side::Server);
        }
        let is_known = |side: &str| matches!(side, "required" | "optional" | "unsupported");
        match (self.client_side.as_str(), self.server_side.as_str()) {
            ("required" | "optional", "unsupported") => Some(Side::Client),
            (client, server) if is_known(client) && is_known(server) => Some(Side::Both),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Hit {
    pub project_id: String,
    pub title: String,
    pub description: String,
    pub author: String,
    pub downloads: u64,
    pub project_type: String,
}

impl Version {
    pub fn file(&self) -> Option<&VersionFile> {
        self.files
            .iter()
            .find(|file| file.primary)
            .or(self.files.first())
    }

    pub fn source(&self, file: &VersionFile) -> pack::Modrinth {
        pack::Modrinth {
            project: self.project_id.clone(),
            version: self.id.clone(),
            url: file.url.clone(),
            side: None,
        }
    }
}

/// Folder of the game for each kind of project.
pub fn folder(project_type: &str) -> Option<&'static str> {
    match project_type {
        "mod" => Some("mods"),
        "resourcepack" => Some("resourcepacks"),
        "shader" => Some("shaderpacks"),
        _ => None,
    }
}

pub(crate) fn url(path: &str) -> String {
    let base = std::env::var("GRINDSTONE_MODRINTH").unwrap_or("https://api.modrinth.com/v2".into());
    format!("{base}{path}")
}

fn list(items: &[impl AsRef<str>]) -> String {
    let items: Vec<&str> = items.iter().map(AsRef::as_ref).collect();
    http::encode(&json!(items).to_string())
}

fn accepted(loader: pack::Loader) -> Vec<&'static str> {
    loader.runs().iter().map(|loader| loader.id()).collect()
}

/// Versions that contain these files, by SHA-512.
pub fn identify(hashes: &[String]) -> Result<HashMap<String, Version>> {
    identify_by("sha512", hashes)
}

pub fn identify_sha1(hashes: &[String]) -> Result<HashMap<String, Version>> {
    identify_by("sha1", hashes)
}

fn identify_by(algorithm: &str, hashes: &[String]) -> Result<HashMap<String, Version>> {
    let mut found = HashMap::new();
    for hashes in hashes.chunks(500) {
        let body = json!({ "hashes": hashes, "algorithm": algorithm });
        found.extend(http::post::<HashMap<String, Version>>(
            &url("/version_files"),
            &[],
            &body,
        )?);
    }
    Ok(found)
}

/// Latest compatible version of each file, by the SHA-512 of the current one.
pub fn latest(
    hashes: &[String],
    minecraft: &str,
    loader: pack::Loader,
) -> Result<HashMap<String, Version>> {
    let mut found = HashMap::new();
    for hashes in hashes.chunks(500) {
        let body = json!({
            "hashes": hashes,
            "algorithm": "sha512",
            "loaders": accepted(loader),
            "game_versions": [minecraft],
        });
        found.extend(http::post::<HashMap<String, Version>>(
            &url("/version_files/update"),
            &[],
            &body,
        )?);
    }
    Ok(found)
}

pub fn projects(ids: &[String]) -> Result<Vec<Project>> {
    let mut found = Vec::new();
    for ids in ids.chunks(100) {
        found.extend(http::get::<Vec<Project>>(
            &url(&format!("/projects?ids={}", list(ids))),
            &[],
        )?);
    }
    Ok(found)
}

pub fn project(id: &str) -> Result<Project> {
    http::get(&url(&format!("/project/{}", http::encode(id))), &[])
}

pub fn search(query: &str, minecraft: &str, loader: pack::Loader) -> Result<Vec<Hit>> {
    #[derive(Deserialize)]
    struct Answer {
        hits: Vec<Hit>,
    }
    let kinds = [
        "project_type:mod",
        "project_type:resourcepack",
        "project_type:shader",
    ];
    // Resource packs and shaders have no mod loader.
    let mut loaders: Vec<String> = accepted(loader)
        .iter()
        .map(|id| format!("categories:{id}"))
        .collect();
    loaders.extend(kinds[1..].iter().map(|kind| (*kind).to_owned()));
    let facets = json!([kinds, loaders, [format!("versions:{minecraft}")]]);
    let path = format!(
        "/search?limit=30&query={}&facets={}",
        http::encode(query),
        http::encode(&facets.to_string())
    );
    Ok(http::get::<Answer>(&url(&path), &[])?.hits)
}

/// Compatible versions, most recent first.
pub fn versions(project: &Project, minecraft: &str, loader: pack::Loader) -> Result<Vec<Version>> {
    let mut path = format!(
        "/project/{}/version?game_versions={}",
        http::encode(&project.id),
        list(&[minecraft])
    );
    if project.project_type == "mod" {
        path += &format!("&loaders={}", list(&accepted(loader)));
    }
    let mut versions: Vec<Version> = http::get(&url(&path), &[])?;
    versions.sort_by(|a, b| b.date_published.cmp(&a.date_published));
    Ok(versions)
}

/// The most recent stable version, or the most recent one if there is none.
pub fn preferred(versions: &[Version]) -> Option<&Version> {
    versions
        .iter()
        .find(|version| version.version_type == "release")
        .or(versions.first())
}
