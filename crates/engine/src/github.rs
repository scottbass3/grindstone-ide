//! Releases of GitHub: mods that are only there, and versions of a pack.

use std::{
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest as _, Sha256};

use crate::{
    Progress, http,
    pack::{File, GitHub, Loader},
    project::Project,
    publish::{Channel, Release as Publication},
    secrets::Secret,
    store::Store,
};

#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    upload_url: String,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    /// `sha256:…`, for the files sent since 2025.
    #[serde(default)]
    pub digest: Option<String>,
    pub browser_download_url: String,
}

fn url(path: &str) -> String {
    let base = std::env::var("GRINDSTONE_GITHUB").unwrap_or("https://api.github.com".into());
    format!("{base}{path}")
}

const ACCEPT: (&str, &str) = ("Accept", "application/vnd.github+json");

/// `owner/name`, from an address or from itself.
pub fn repository(address: &str) -> Option<String> {
    let rest = address.trim();
    let rest = rest
        .strip_prefix("https://github.com/")
        .or(rest.strip_prefix("git@github.com:"))
        .unwrap_or(rest);
    let mut parts = rest.split('/');
    let owner = parts.next()?;
    let name = parts.next()?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    let is_plain = |text: &str| {
        !text.is_empty()
            && !text.starts_with('.')
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    (is_plain(owner) && is_plain(name)).then(|| format!("{owner}/{name}"))
}

/// Tag of an address such as `https://github.com/owner/name/releases/tag/v1`.
fn tag(address: &str) -> Option<&str> {
    let (_, tag) = address.split_once("/releases/tag/")?;
    let tag = tag.split(['?', '#']).next()?;
    (!tag.is_empty()).then_some(tag)
}

/// The release of an address, or the latest stable one of its repository.
pub fn release(address: &str) -> Result<(String, Release)> {
    let repository = repository(address).context("This is not the address of a repository")?;
    let path = match tag(address) {
        // Already encoded, as it comes from an address.
        Some(tag) => format!("/repos/{repository}/releases/tags/{tag}"),
        None => format!("/repos/{repository}/releases/latest"),
    };
    let found = http::get(&url(&path), &[ACCEPT])
        .with_context(|| format!("No release of {repository} was found on GitHub"))?;
    Ok((repository, found))
}

/// Files that can be mods for this loader, the most likely first.
pub fn candidates<'a>(
    release: &'a Release,
    loader: Loader,
    minecraft: &str,
    previous: Option<&str>,
) -> Vec<&'a Asset> {
    let is_help = |name: &str| {
        ["-sources", "-source", "-dev", "-api", "-javadoc", "-slim"]
            .iter()
            .any(|word| name.contains(word))
    };
    let of_loader = |name: &str, loader: Loader| match loader {
        // Also in the name of the other one.
        Loader::Forge => name.replace("neoforge", "").contains("forge"),
        loader => name.contains(loader.id()),
    };
    let start = |name: &str| {
        let end = name.find(|c: char| c.is_ascii_digit());
        name[..end.unwrap_or(name.len())].to_lowercase()
    };
    let mut found: Vec<(i32, &Asset)> = release
        .assets
        .iter()
        .filter(|asset| asset.name.to_lowercase().ends_with(".jar"))
        .filter_map(|asset| {
            let name = asset.name.to_lowercase();
            if is_help(&name) {
                return None;
            }
            let named: Vec<Loader> = Loader::ALL
                .into_iter()
                .filter(|loader| of_loader(&name, *loader))
                .collect();
            let runs = loader.runs().iter().any(|own| named.contains(own));
            if !named.is_empty() && !runs {
                return None;
            }
            let is_like = previous.is_some_and(|previous| start(previous) == start(&asset.name));
            let score = i32::from(runs) * 2
                + i32::from(name.contains(minecraft)) * 4
                + i32::from(is_like) * 8;
            Some((score, asset))
        })
        .collect();
    found.sort_by_key(|(score, _)| -score);
    let best = found.first().map_or(0, |(score, _)| *score);
    // What is clearly better hides the rest.
    if best > 0 {
        found.retain(|(score, _)| *score == best);
    }
    found.into_iter().map(|(_, asset)| asset).collect()
}

struct Hashing<R> {
    inner: R,
    hash: Arc<Mutex<Sha256>>,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.hash.lock().unwrap().update(&buffer[..count]);
        Ok(count)
    }
}

/// Downloads a file of a release into the store.
pub fn receive(store: &Store, repository: &str, tag: &str, asset: &Asset) -> Result<File> {
    let path = format!("mods/{}", asset.name);
    crate::paths::safe(&path)?;
    let hash = Arc::new(Mutex::new(Sha256::new()));
    let input = Hashing {
        inner: http::download(&asset.browser_download_url)?,
        hash: hash.clone(),
    };
    let hashes = store.receive_new(input, |hashes| {
        let found = std::mem::take(&mut *hash.lock().unwrap()).finalize();
        let found: String = found.iter().map(|byte| format!("{byte:02x}")).collect();
        let is_other = asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .is_some_and(|expected| !expected.eq_ignore_ascii_case(&found));
        if is_other || hashes.size != asset.size {
            bail!("{} was damaged while downloading", asset.name);
        }
        Ok(())
    })?;
    Ok(File {
        path,
        size: hashes.size,
        sha1: hashes.sha1,
        sha512: hashes.sha512,
        github: Some(GitHub {
            repository: repository.to_owned(),
            release: tag.to_owned(),
            url: asset.browser_download_url.clone(),
        }),
        ..File::default()
    })
}

fn tag_of(project: &Project) -> Result<String> {
    let version = project.manifest.version.trim();
    let is_plain = |c: char| c.is_ascii_alphanumeric() || ".-+_".contains(c);
    if version.is_empty() || !version.chars().all(is_plain) {
        bail!("{version:?} cannot name a release: use letters, digits, dots and dashes");
    }
    Ok(format!("v{version}"))
}

/// Adds archives to the release of the current version, which is created if needed.
/// Returns its address.
pub fn publish(
    project: &Project,
    archives: &[&Path],
    release: &Publication,
    progress: Progress,
) -> Result<String> {
    let destination = project
        .manifest
        .publish
        .github
        .as_deref()
        .and_then(repository)
        .context("Tell which repository of GitHub to publish to first")?;
    let token = Secret::GitHubToken
        .read()
        .context("Publishing on GitHub needs a token of your account")?;
    if release.changelog.trim().is_empty() {
        bail!("Write what changed in this version first");
    }
    let authorization = format!("Bearer {token}");
    let headers = [ACCEPT, ("Authorization", authorization.as_str())];
    let tag = tag_of(project)?;

    // Drafts have no tag yet, so that only the list has them.
    let list = url(&format!("/repos/{destination}/releases?per_page=100"));
    let known: Vec<Release> = http::get(&list, &headers)
        .with_context(|| format!("{destination} was not found on GitHub with this token"))?;
    let known = known.into_iter().find(|known| known.tag_name == tag);
    let target = match known {
        Some(known) => {
            for archive in archives {
                let name = file_name(archive)?;
                if known.assets.iter().any(|asset| asset.name == name) {
                    bail!("{name} is already in the release {tag}: change the version first");
                }
            }
            known
        }
        None => {
            let manifest = &project.manifest;
            let body = json!({
                "tag_name": tag,
                "name": format!("{} {}", manifest.name, manifest.version),
                "body": release.changelog,
                "draft": !release.visible,
                "prerelease": release.channel != Channel::Release,
            });
            let create = url(&format!("/repos/{destination}/releases"));
            http::post(&create, &headers, &body).context("GitHub refused to create the release")?
        }
    };
    let upload = target.upload_url.split('{').next().unwrap_or_default();
    let test = std::env::var("GRINDSTONE_GITHUB").ok();
    let is_expected = upload.starts_with("https://uploads.github.com/")
        || test.is_some_and(|base| upload.starts_with(&base));
    if !is_expected {
        bail!("GitHub answered with an unexpected address: {upload}");
    }
    for archive in archives {
        let name = file_name(archive)?;
        let address = format!("{upload}?name={}", http::encode(&name));
        let sent = |done: u64, total: u64| {
            let megabytes = |bytes: u64| (bytes / 1_000_000) as usize;
            progress(megabytes(done), megabytes(total), "MB sent");
        };
        http::send_file::<serde_json::Value>(&address, &headers, archive, sent)
            .with_context(|| format!("The release was created, but not its file {name}"))?;
    }
    Ok(target.html_url)
}

fn file_name(path: &Path) -> Result<String> {
    let name = path.file_name().context("no file name")?;
    Ok(name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_read() {
        for address in [
            "owner/name",
            "https://github.com/owner/name",
            "https://github.com/owner/name/releases/tag/v1.0%2B2",
            "git@github.com:owner/name.git",
        ] {
            assert_eq!(repository(address).as_deref(), Some("owner/name"));
        }
        for address in ["name", "https://example.com/a/b", "a/../b", "../a", "a/b c"] {
            assert_eq!(repository(address), None, "{address}");
        }
        assert_eq!(tag("https://github.com/a/b/releases/tag/v1#x"), Some("v1"));
    }

    #[test]
    fn the_file_for_the_loader_is_chosen() {
        let release = |names: &[&str]| Release {
            tag_name: "v1".into(),
            draft: false,
            html_url: String::new(),
            upload_url: String::new(),
            assets: names
                .iter()
                .map(|name| Asset {
                    name: (*name).to_owned(),
                    size: 1,
                    digest: None,
                    browser_download_url: String::new(),
                })
                .collect(),
        };
        let chosen = |names: &[&str], loader, previous| -> Vec<String> {
            candidates(&release(names), loader, "1.21.1", previous)
                .iter()
                .map(|asset| asset.name.clone())
                .collect()
        };
        let files = [
            "a-fabric-1.0.jar",
            "a-neoforge-1.0.jar",
            "a-forge-1.0.jar",
            "a-neoforge-1.0-sources.jar",
            "a.zip",
        ];
        assert_eq!(
            chosen(&files, Loader::NeoForge, None),
            ["a-neoforge-1.0.jar"]
        );
        assert_eq!(chosen(&files, Loader::Forge, None), ["a-forge-1.0.jar"]);
        assert_eq!(chosen(&files, Loader::Quilt, None), ["a-fabric-1.0.jar"]);
        assert_eq!(
            chosen(&["a-1.20.1.jar", "a-1.21.1.jar"], Loader::Fabric, None),
            ["a-1.21.1.jar"]
        );
        let two = ["a-1.0.jar", "b-1.0.jar"];
        assert_eq!(chosen(&two, Loader::Fabric, None).len(), 2);
        assert_eq!(
            chosen(&two, Loader::Fabric, Some("b-0.9.jar")),
            ["b-1.0.jar"]
        );
    }
}
