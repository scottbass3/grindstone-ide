//! What changed between two versions, in words rather than in lines.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

use anyhow::Result;
use serde_json::Value;

use crate::{
    edit::{self, Content},
    git::{Change, Repository, Status},
    jar::Inspector,
    pack::{File, Loader, Lock, Manifest},
    paths,
    project::{LOCK, MANIFEST, Project, RULES},
    store::Store,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Topic {
    Pack,
    Mods,
    Scripts,
    Configs,
    Files,
}

impl Topic {
    pub fn label(self) -> &'static str {
        match self {
            Topic::Pack => "Pack",
            Topic::Mods => "Mods",
            Topic::Scripts => "Scripts and data",
            Topic::Configs => "Settings",
            Topic::Files => "Other files",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub topic: Topic,
    pub text: String,
    /// Inside the project, to show the detail.
    pub path: Option<String>,
    /// Files it is about.
    pub files: usize,
}

/// Values shown for one file before only counting them.
const VALUES: usize = 4;
/// Files of one folder listed before only counting them.
const FILES: usize = 8;

/// A side of the comparison: a version, or the project's folder now.
struct Side<'a> {
    repository: &'a Repository,
    project: &'a Project,
    version: Option<&'a str>,
}

impl Side<'_> {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        match self.version {
            Some(version) => self.repository.show(version, path),
            None => fs::read(self.project.root.join(paths::safe(path).ok()?)).ok(),
        }
    }

    fn parse<T: Default>(&self, path: &str, parse: impl Fn(&str) -> Result<T>) -> T {
        self.read(path)
            .and_then(|bytes| parse(&String::from_utf8(bytes).ok()?).ok())
            .unwrap_or_default()
    }
}

fn shown(value: Option<&Value>) -> String {
    let text = match value {
        None => return "nothing".into(),
        Some(Value::String(text)) => format!("\"{text}\""),
        Some(value) => value.to_string(),
    };
    if text.chars().count() > 40 {
        return text.chars().take(39).chain(['…']).collect();
    }
    text
}

fn values(path: &str, before: &[u8], after: &[u8]) -> Option<Vec<String>> {
    let (Content::Values(old), Content::Values(new)) =
        (edit::read(path, before), edit::read(path, after))
    else {
        return None;
    };
    let changed = edit::changed_keys(path, before, after)?;
    Some(
        changed
            .iter()
            .map(|key| {
                let (old, new) = (old.get(key), new.get(key));
                let name = key.join(".");
                match (old, new) {
                    (None, new) => format!("{name} set to {}", shown(new)),
                    (Some(_), None) => format!("{name} removed"),
                    // Long lists are only told apart by their detail.
                    (Some(Value::Array(_)), Some(Value::Array(_))) => {
                        format!("the list {name} changed")
                    }
                    (old, new) => format!("{name} from {} to {}", shown(old), shown(new)),
                }
            })
            .collect(),
    )
}

/// Version of a mod, or the name of its file when it cannot tell.
fn versions(
    loader: Loader,
    store: &Store,
    inspector: &Inspector,
    old: &File,
    new: &File,
) -> (String, String) {
    let files = [old, new]
        .into_iter()
        .filter(|file| store.has(file))
        .map(|file| (file.sha512.clone(), store.path(&file.sha512)))
        .collect();
    let jars = inspector.inspect(files);
    let version = |file: &File| {
        let version = &jars.get(&file.sha512)?.main(loader)?.version;
        (!version.is_empty() && !version.contains('$')).then(|| version.clone())
    };
    match (version(old), version(new)) {
        (Some(old), Some(new)) if old != new => (old, new),
        _ => (old.file_name().to_owned(), new.file_name().to_owned()),
    }
}

struct Pack {
    manifest: Manifest,
    lock: Lock,
}

fn note(name: &str, note: Option<&String>) -> String {
    match note {
        Some(note) => format!("Note about {name}: \"{note}\""),
        None => format!("Note about {name} removed"),
    }
}

fn settings(old: &Manifest, new: &Manifest) -> Vec<String> {
    let loader = |manifest: &Manifest| format!("{} {}", manifest.loader, manifest.loader_version);
    let memory = |manifest: &Manifest| format!("{} MB", manifest.memory);
    [
        ("Name", old.name.clone(), new.name.clone()),
        ("Version", old.version.clone(), new.version.clone()),
        ("Minecraft", old.minecraft.clone(), new.minecraft.clone()),
        ("Mod loader", loader(old), loader(new)),
        ("Memory", memory(old), memory(new)),
    ]
    .into_iter()
    .filter(|(_, old, new)| old != new)
    .map(|(label, old, new)| match old.trim() {
        "" => format!("{label}: {new}"),
        old => format!("{label}: {old} → {new}"),
    })
    .collect()
}

fn mods(old: &Pack, new: &Pack, store: &Store, inspector: &Inspector) -> Vec<String> {
    let mut lines = Vec::new();
    let keys: BTreeSet<&String> = old
        .manifest
        .mods
        .keys()
        .chain(new.manifest.mods.keys())
        .collect();
    for key in keys {
        let (before, after) = match (old.manifest.mods.get(key), new.manifest.mods.get(key)) {
            (None, Some(entry)) => {
                lines.push(format!("{} added", entry.name));
                continue;
            }
            (Some(entry), None) => {
                lines.push(format!("{} removed", entry.name));
                continue;
            }
            (Some(before), Some(after)) => (before, after),
            (None, None) => continue,
        };
        let name = &after.name;
        if let (Some(old_file), Some(new_file)) = (old.lock.files.get(key), new.lock.files.get(key))
            && old_file.sha512 != new_file.sha512
        {
            let loader = new.manifest.loader;
            let (from, to) = versions(loader, store, inspector, old_file, new_file);
            lines.push(format!("{name} changed from {from} to {to}"));
        }
        if before.disabled != after.disabled {
            let state = if after.disabled {
                "disabled"
            } else {
                "enabled"
            };
            lines.push(format!("{name} {state}"));
        }
        if before.note != after.note {
            lines.push(note(name, after.note.as_ref()));
        }
    }
    lines
}

fn topic(path: &str) -> Topic {
    let is_script = path.starts_with("kubejs/")
        && !path.starts_with("kubejs/config/")
        && !path.starts_with("kubejs/assets/");
    if is_script || path.starts_with("datapacks/") || path.starts_with("data/") {
        Topic::Scripts
    } else if edit::is_structured(path) || path.starts_with("config/") {
        Topic::Configs
    } else {
        Topic::Files
    }
}

/// `before` and `after` are versions. Without `after`, the project's folder now.
pub fn compare(
    project: &Project,
    repository: &Repository,
    before: &str,
    after: Option<&str>,
    store: &Store,
    inspector: &Inspector,
) -> Result<Vec<Line>> {
    let side = |version| Side {
        repository,
        project,
        version,
    };
    let changes = repository.changed_between(before, after)?;
    Ok(describe(
        &side(Some(before)),
        &side(after),
        &changes,
        store,
        inspector,
    ))
}

fn describe(
    before: &Side,
    after: &Side,
    changes: &[Change],
    store: &Store,
    inspector: &Inspector,
) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut add = |topic, text, path: Option<&str>| {
        lines.push(Line {
            topic,
            text,
            path: path.map(str::to_owned),
            files: 1,
        });
    };
    if changes
        .iter()
        .any(|change| change.path == MANIFEST || change.path == LOCK)
    {
        let read = |side: &Side| Pack {
            manifest: side.parse(MANIFEST, Manifest::parse),
            lock: side.parse(LOCK, Lock::parse),
        };
        let (old, new) = (read(before), read(after));
        for text in settings(&old.manifest, &new.manifest) {
            add(Topic::Pack, text, Some(MANIFEST));
        }
        for text in mods(&old, &new, store, inspector) {
            add(Topic::Mods, text, None);
        }
        let (old, new) = (&old.manifest.notes, &new.manifest.notes);
        for path in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            if old.get(path) != new.get(path) {
                add(Topic::Pack, note(path, new.get(path)), None);
            }
        }
    }
    if changes.iter().any(|change| change.path == RULES) {
        let text = "What the project ignores changed".to_owned();
        add(Topic::Pack, text, Some(RULES));
    }

    // Many files of one folder that came or left together are one change.
    let mut folders = Vec::new();
    let mut together: BTreeMap<(Topic, String, Status), Vec<&Change>> = BTreeMap::new();
    for change in changes {
        let Some(path) = change.path.strip_prefix("content/") else {
            continue;
        };
        if change.status == Status::Modified {
            let detail = || {
                let (old, new) = (before.read(&change.path)?, after.read(&change.path)?);
                values(path, &old, &new)
            };
            let text = match detail() {
                Some(values) if values.is_empty() => format!("{path}: only its layout changed"),
                Some(values) => {
                    let rest = values.len().saturating_sub(VALUES);
                    let mut text = format!("{path}: {}", values[..values.len() - rest].join(", "));
                    if rest > 0 {
                        text.push_str(&format!(", and {rest} more"));
                    }
                    text
                }
                None => format!("{path} changed"),
            };
            add(topic(path), text, Some(&change.path));
        } else {
            let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
            together
                .entry((topic(path), folder.to_owned(), change.status))
                .or_default()
                .push(change);
        }
    }
    for ((topic, folder, status), files) in together {
        let verb = match status {
            Status::Added => "added",
            Status::Deleted => "removed",
            _ => "in conflict",
        };
        if files.len() > FILES {
            folders.push(Line {
                topic,
                text: format!("{} files {verb} in {folder}", files.len()),
                path: None,
                files: files.len(),
            });
            continue;
        }
        for change in files {
            let path = change.path.trim_start_matches("content/");
            add(topic, format!("{path} {verb}"), Some(&change.path));
        }
    }
    lines.extend(folders);
    lines.sort_by_key(|line| line.topic);
    lines
}

/// A description to start from when saving a version.
pub fn message(lines: &[Line]) -> String {
    let of = |topic| {
        lines
            .iter()
            .filter(move |line| line.topic == topic)
            .collect::<Vec<_>>()
    };
    let mut parts = Vec::new();
    let mods = of(Topic::Mods);
    match mods.as_slice() {
        [] => {}
        few if few.len() <= 3 => parts.extend(few.iter().map(|line| line.text.clone())),
        many => parts.push(format!("{} changes in the mods", many.len())),
    }
    for (topic, one, many) in [
        (Topic::Pack, "", "pack settings"),
        (Topic::Scripts, "script", "scripts"),
        (Topic::Configs, "setting file", "setting files"),
        (Topic::Files, "file", "files"),
    ] {
        match of(topic).as_slice() {
            [] => {}
            // Long texts and lists of values are for the summary.
            [line] if topic == Topic::Pack && line.text.len() < 60 => parts.push(line.text.clone()),
            [line] if topic != Topic::Pack && line.files == 1 => {
                let path = line.path.as_deref().unwrap_or(&line.text);
                let name = path.rsplit('/').next().unwrap_or(path);
                parts.push(format!("{one} {name}"));
            }
            lines => {
                let files: usize = lines.iter().map(|line| line.files).sum();
                parts.push(format!("{files} {many}"));
            }
        }
    }
    let text = parts.join(", ");
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(topic: Topic, text: &str, path: Option<&str>) -> Line {
        Line {
            topic,
            text: text.into(),
            path: path.map(str::to_owned),
            files: 1,
        }
    }

    #[test]
    fn values_are_told_in_words() {
        let told = values(
            "a.toml",
            b"[speed]\nmax = 10\nold = true\nlist = [1]\n",
            b"[speed]\nmax = 20\nnew = \"x\"\nlist = [2]\n",
        );
        assert_eq!(
            told.unwrap(),
            [
                "the list speed.list changed",
                "speed.max from 10 to 20",
                "speed.new set to \"x\"",
                "speed.old removed",
            ]
        );
        assert_eq!(values("a.js", b"a", b"b"), None);
    }

    #[test]
    fn a_message_is_suggested() {
        let lines = [
            line(Topic::Mods, "Create added", None),
            line(
                Topic::Scripts,
                "x",
                Some("content/kubejs/server_scripts/main.js"),
            ),
            line(Topic::Configs, "a", Some("content/config/a.toml")),
            Line {
                files: 12,
                ..line(Topic::Configs, "12 files removed in config/b", None)
            },
        ];
        assert_eq!(
            message(&lines),
            "Create added, script main.js, 13 setting files"
        );
        assert_eq!(message(&[]), "");
    }
}
