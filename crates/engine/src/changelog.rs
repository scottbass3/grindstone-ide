//! A first text of what changed since the last published version, for its author to review.

use std::{fs, path::PathBuf};

use anyhow::{Result, bail};

use crate::{
    git::Repository,
    pack::Manifest,
    paths,
    project::{MANIFEST, Project},
    summary::{Line, Topic},
};

pub const FOLDER: &str = "changelogs";

fn file_name(version: &str) -> Result<String> {
    let version = version.trim();
    if version.is_empty() {
        bail!("Give the pack a version number first");
    }
    let name = format!("{FOLDER}/{version}.md");
    paths::safe(&name)?;
    if version.contains('/') {
        bail!("A version number cannot contain “/”");
    }
    Ok(name)
}

/// Path of the text for the current version, inside the project.
pub fn path(project: &Project) -> Result<String> {
    file_name(&project.manifest.version)
}

pub fn read(project: &Project) -> Option<String> {
    let path = project.root.join(path(project).ok()?);
    let text = fs::read_to_string(path).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

pub fn save(project: &Project, text: &str) -> Result<PathBuf> {
    let path = project.root.join(path(project)?);
    paths::write(&path, text)?;
    Ok(path)
}

/// The state of the project when the previous version was published: its mark, or the
/// last saved version before the number changed.
pub fn since(project: &Project, repository: &Repository) -> Option<String> {
    let current = &project.manifest.version;
    if let Some(tag) = repository
        .marks()
        .into_iter()
        .find(|tag| tag.trim_start_matches('v') != current)
    {
        return Some(tag);
    }
    let number = |version: &str| {
        let bytes = repository.show(version, MANIFEST)?;
        let manifest: Manifest = toml::from_str(&String::from_utf8(bytes).ok()?).ok()?;
        Some(manifest.version)
    };
    let mut newer = None;
    for id in repository.versions_of(MANIFEST) {
        if number(&id).is_some_and(|found| found != *current) {
            // Without a newer one, the new number is not saved yet.
            return Some(newer.map_or("HEAD".into(), |newer: String| repository.before(&newer)));
        }
        newer = Some(id);
    }
    None
}

pub fn write(project: &Project, lines: &[Line]) -> String {
    let mut text = String::new();
    let mut section = |title: &str, items: Vec<String>| {
        if items.is_empty() {
            return;
        }
        if !text.is_empty() {
            text += "\n";
        }
        text += &format!("## {title}\n\n");
        for item in items {
            text += &format!("- {}\n", escape(&item));
        }
    };
    // Notes are for the team, and the version is already in the title.
    let is_public = |line: &&Line| {
        let private = line.text.starts_with("Note about ") || line.text.starts_with("Version: ");
        let own = line
            .path
            .as_deref()
            .is_some_and(|path| path.starts_with(FOLDER));
        !private && !own
    };
    let of = |topic: Topic| {
        lines
            .iter()
            .filter(is_public)
            .filter(move |l| l.topic == topic)
    };

    section(
        "Pack",
        of(Topic::Pack).map(|line| line.text.clone()).collect(),
    );
    let (mut added, mut removed, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    for line in of(Topic::Mods) {
        let name = |ends: [&str; 2]| ends.into_iter().find_map(|end| line.text.strip_suffix(end));
        // Players see no difference with a mod that is not there.
        if let Some(name) = name([" added", " enabled"]) {
            added.push(name.to_owned());
        } else if let Some(name) = name([" removed", " disabled"]) {
            removed.push(name.to_owned());
        } else {
            changed.push(line.text.clone());
        }
    }
    section("Added", added);
    section("Removed", removed);
    section("Updated", changed);
    for topic in [Topic::Scripts, Topic::Configs, Topic::Files] {
        section(
            topic.label(),
            of(topic).map(|line| line.text.clone()).collect(),
        );
    }
    if text.is_empty() {
        text = "No visible change.\n".into();
    }
    format!(
        "# {} {}\n\n{text}",
        project.manifest.name, project.manifest.version
    )
}

/// Names of files are full of underscores, which Markdown would read as emphasis.
fn escape(text: &str) -> String {
    let mut escaped = String::new();
    for c in text.chars() {
        if matches!(c, '_' | '*' | '`' | '<' | '[' | ']') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}
