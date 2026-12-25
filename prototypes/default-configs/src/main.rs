//! Compares two generations of the same configs, or a pack with its generated reference.

mod values;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use walkdir::WalkDir;

use values::{Content, same_items, same_lines};

const USAGE: &str = "usage: default-configs-prototype <reference> <other> [<second reference>]

Compares the config files of two folders. A second reference gives the values
that change on their own, which are then left out.";

type Files = BTreeMap<String, Vec<u8>>;

enum Difference {
    None,
    /// Comments, order or spacing.
    Formatting,
    Keys(Vec<Change>),
    Text(Option<String>),
}

struct Change {
    key: String,
    before: Option<Value>,
    after: Option<Value>,
}

fn files(root: &Path) -> Result<Files> {
    let mut files = Files::new();
    for entry in WalkDir::new(root) {
        let entry = entry.with_context(|| format!("reading {}", root.display()))?;
        if entry.file_type().is_file() {
            let name = entry.path().strip_prefix(root)?.to_string_lossy();
            files.insert(name.replace('\\', "/"), fs::read(entry.path())?);
        }
    }
    Ok(files)
}

fn difference(name: &str, before: &[u8], after: &[u8]) -> Difference {
    if before == after {
        return Difference::None;
    }
    let (before, after) = match (values::read(name, before), values::read(name, after)) {
        (Content::Values(before), Content::Values(after)) => (before, after),
        _ if same_lines(name, before, after) => return Difference::Formatting,
        (Content::Text(reason), _) | (_, Content::Text(reason)) => {
            return Difference::Text(reason);
        }
    };
    let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let changes: Vec<Change> = keys
        .into_iter()
        .filter(|key| before.get(*key) != after.get(*key))
        .map(|key| Change {
            key: key.clone(),
            before: before.get(key).cloned(),
            after: after.get(key).cloned(),
        })
        .collect();
    if changes.is_empty() {
        Difference::Formatting
    } else {
        Difference::Keys(changes)
    }
}

/// Files (with an empty key) and keys that differ between two references.
fn unstable(a: &Files, b: &Files) -> BTreeSet<(String, String)> {
    let mut result = BTreeSet::new();
    for name in a.keys().chain(b.keys()) {
        let (Some(before), Some(after)) = (a.get(name), b.get(name)) else {
            result.insert((name.clone(), String::new()));
            continue;
        };
        match difference(name, before, after) {
            Difference::None | Difference::Formatting => {}
            Difference::Text(_) => {
                result.insert((name.clone(), String::new()));
            }
            Difference::Keys(changes) => {
                result.extend(changes.into_iter().map(|c| (name.clone(), c.key)));
            }
        }
    }
    result
}

fn short(value: &Option<Value>) -> String {
    let Some(value) = value else {
        return "(absent)".into();
    };
    let text = value.to_string();
    match text.char_indices().nth(60) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (reference, other, second) = match arguments.as_slice() {
        [reference, other] => (reference, other, None),
        [reference, other, second] => (reference, other, Some(second)),
        _ => bail!(USAGE),
    };
    let reference = files(Path::new(reference))?;
    let other = files(Path::new(other))?;
    let ignored = match second {
        Some(second) => unstable(&reference, &files(Path::new(second))?),
        None => BTreeSet::new(),
    };
    let is_ignored = |name: &str, key: &str| ignored.contains(&(name.to_owned(), key.to_owned()));

    let mut counts = BTreeMap::<&str, usize>::new();
    let mut changed_keys = 0;
    let mut total_keys = 0;
    for (name, after) in &other {
        if let Content::Values(values) = values::read(name, after) {
            total_keys += values.len();
        }
        let Some(before) = reference.get(name) else {
            println!("only in the second   {name}");
            *counts.entry("only in the second").or_default() += 1;
            continue;
        };
        let kind = match difference(name, before, after) {
            Difference::None => "identical",
            Difference::Formatting => {
                println!("same values          {name}");
                "same values, different text"
            }
            Difference::Text(_) if is_ignored(name, "") => "changes on its own",
            Difference::Text(reason) => {
                let reason = reason.map(|r| format!(" ({})", r.lines().next().unwrap_or("")));
                println!("different text       {name}{}", reason.unwrap_or_default());
                "different text"
            }
            Difference::Keys(mut changes) => {
                changes.retain(|change| !is_ignored(name, &change.key));
                if changes.is_empty() {
                    "changes on its own"
                } else {
                    println!("different values     {name}");
                    changed_keys += changes.len();
                    for Change { key, before, after } in &changes {
                        let order = match (before, after) {
                            (Some(a), Some(b)) if same_items(a, b) => " (order only)",
                            _ => "",
                        };
                        println!("    {key}: {} -> {}{order}", short(before), short(after));
                    }
                    "different values"
                }
            }
        };
        *counts.entry(kind).or_default() += 1;
    }
    for name in reference.keys().filter(|name| !other.contains_key(*name)) {
        println!("only in the first    {name}");
        *counts.entry("only in the first").or_default() += 1;
    }

    println!();
    for (kind, count) in counts {
        println!("{count:6} files: {kind}");
    }
    println!("{changed_keys:6} keys changed out of {total_keys}");
    Ok(())
}
