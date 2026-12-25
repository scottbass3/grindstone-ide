//! Sending archives to the platforms, only when the user asks for it.

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use serde_json::json;

use crate::{
    Progress, http, modrinth, pack::Loader, project::Project, rights::Target, secrets::Secret,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Channel {
    #[default]
    Release,
    Beta,
    Alpha,
}

impl Channel {
    pub const ALL: [Channel; 3] = [Channel::Release, Channel::Beta, Channel::Alpha];

    pub fn id(self) -> &'static str {
        match self {
            Channel::Release => "release",
            Channel::Beta => "beta",
            Channel::Alpha => "alpha",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|channel| channel.id() == text)
    }
}

pub struct Release<'a> {
    pub archive: &'a Path,
    /// Sent with a CurseForge archive.
    pub server: Option<&'a Path>,
    pub changelog: &'a str,
    pub channel: Channel,
    /// Otherwise it waits on the platform for its author to make it visible.
    pub visible: bool,
}

/// What to know before publishing a pack that came from a platform.
pub fn origin_warning(project: &Project) -> Option<String> {
    let origin = project.manifest.origin.as_ref()?;
    let publish = &project.manifest.publish;
    let own = [
        publish.modrinth.as_ref().map(|id| format!("modrinth:{id}")),
        publish.curseforge.map(|id| format!("curseforge:{id}")),
    ];
    if own.iter().flatten().any(|id| id == origin) {
        return None;
    }
    Some(format!(
        "This pack was imported from {origin}. Importing it does not give the right to publish it \
         again: check that you are its author, or that its author agrees"
    ))
}

pub fn secret(target: Target) -> Option<Secret> {
    match target {
        Target::Modrinth => Some(Secret::ModrinthToken),
        Target::CurseForge => Some(Secret::CurseForgeToken),
        Target::Server => None,
    }
}

/// The project on the platform, as written in `pack.toml`.
pub fn destination(project: &Project, target: Target) -> Option<String> {
    let publish = &project.manifest.publish;
    match target {
        Target::Modrinth => publish.modrinth.clone(),
        Target::CurseForge => publish.curseforge.map(|id| id.to_string()),
        Target::Server => None,
    }
}

/// Returns the address of what was sent, for its author to look at it.
pub fn send(
    project: &Project,
    target: Target,
    release: &Release,
    progress: Progress,
) -> Result<String> {
    let destination = destination(project, target)
        .with_context(|| format!("Tell which project of {target} to publish to first"))?;
    let secret = secret(target).context("A server pack has no platform of its own")?;
    let token = secret
        .read()
        .with_context(|| format!("Publishing on {target} needs a token of your account"))?;
    if release.changelog.trim().is_empty() {
        bail!("Write what changed in this version first");
    }
    match target {
        Target::Modrinth => to_modrinth(project, &destination, &token, release, progress),
        _ => to_curseforge(project, &destination, &token, release, progress),
    }
}

fn sent<'a>(progress: Progress<'a>) -> impl Fn(u64, u64) + 'a {
    move |done, total| {
        let megabytes = |bytes: u64| (bytes / 1_000_000) as usize;
        progress(megabytes(done), megabytes(total), "MB sent");
    }
}

fn title(project: &Project) -> String {
    let manifest = &project.manifest;
    format!("{} {}", manifest.name, manifest.version)
}

fn to_modrinth(
    project: &Project,
    destination: &str,
    token: &str,
    release: &Release,
    progress: Progress,
) -> Result<String> {
    #[derive(Deserialize)]
    struct Created {
        id: String,
    }

    let manifest = &project.manifest;
    let headers = [("Authorization", token)];
    let found: modrinth::Project = http::get(
        &modrinth::url(&format!("/project/{}", http::encode(destination))),
        &headers,
    )
    .context("The project of this pack was not found on Modrinth")?;
    if found.project_type != "modpack" {
        bail!("{} is not a modpack on Modrinth", found.title);
    }
    let data = json!({
        "project_id": found.id,
        "name": title(project),
        "version_number": manifest.version,
        "changelog": release.changelog,
        "dependencies": [],
        "game_versions": [manifest.minecraft],
        "version_type": release.channel.id(),
        "loaders": [manifest.loader.id()],
        "featured": false,
        "status": if release.visible { "listed" } else { "draft" },
        "file_parts": ["pack"],
        "primary_file": "pack",
    });
    let files = [http::Part {
        name: "pack",
        path: release.archive,
    }];
    let created: Created = http::upload(
        &modrinth::url("/version"),
        &headers,
        ("data", &data),
        &files,
        sent(progress),
    )?;
    Ok(format!(
        "https://modrinth.com/modpack/{}/version/{}",
        found.slug, created.id
    ))
}

fn curseforge_url(path: &str) -> String {
    let base = std::env::var("GRINDSTONE_CURSEFORGE_UPLOAD")
        .unwrap_or("https://minecraft.curseforge.com".into());
    format!("{base}/api{path}")
}

fn to_curseforge(
    project: &Project,
    destination: &str,
    token: &str,
    release: &Release,
    progress: Progress,
) -> Result<String> {
    #[derive(Deserialize)]
    struct GameVersion {
        id: u32,
        name: String,
    }
    #[derive(Deserialize)]
    struct Created {
        id: u32,
    }

    let manifest = &project.manifest;
    let headers = [("X-Api-Token", token)];
    let known: Vec<GameVersion> = http::get(&curseforge_url("/game/versions"), &headers)?;
    let loader = match manifest.loader {
        Loader::NeoForge => "NeoForge",
        Loader::Fabric => "Fabric",
    };
    let find = |name: &str| -> Vec<u32> {
        let same = known.iter().filter(|found| found.name == name);
        same.map(|found| found.id).collect()
    };
    let mut versions = find(&manifest.minecraft);
    if versions.is_empty() {
        bail!("CurseForge does not know Minecraft {}", manifest.minecraft);
    }
    versions.extend(find(loader));

    let url = curseforge_url(&format!("/projects/{destination}/upload-file"));
    let send = |path: &Path, data: serde_json::Value| -> Result<Created> {
        let files = [http::Part { name: "file", path }];
        http::upload(&url, &headers, ("metadata", &data), &files, sent(progress))
    };
    let mut data = json!({
        "changelog": release.changelog,
        "changelogType": "markdown",
        "displayName": title(project),
        "releaseType": release.channel.id(),
        "isMarkedForManualRelease": !release.visible,
        "gameVersions": versions,
    });
    let created = send(release.archive, data.clone())?;
    if let Some(server) = release.server {
        data["displayName"] = format!("{} - server", title(project)).into();
        data["parentFileID"] = created.id.into();
        // Those of the first file apply.
        data.as_object_mut().unwrap().remove("gameVersions");
        send(server, data).with_context(|| {
            format!(
                "The pack was sent (file {}), but not its server pack",
                created.id
            )
        })?;
    }
    Ok(format!(
        "https://authors.curseforge.com/#/projects/{destination}/files/{}",
        created.id
    ))
}
