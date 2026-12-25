//! Where everything is: items, recipes, mods, and the files of the project that name them.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::Path,
    sync::Arc,
};

use anyhow::Result;
use rayon::prelude::*;

use crate::{
    jar::Jar,
    pack::Loader,
    problems::{Problem, Severity},
    project::{Project, files},
    store::Store,
};

pub use grindstone_kube_types::catalog::{Catalog, Item, Recipe, is_id};

/// A place in a file of `content`. Lines and columns start at zero.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub text: String,
}

/// Identifiers named by the files of the project.
#[derive(Clone, Debug, Default)]
pub struct Mentions {
    places: BTreeMap<String, Vec<Place>>,
}

const LARGEST: u64 = 4 << 20;
const LONGEST_LINE: usize = 160;

/// Text files only: anything with a zero byte is not one.
fn read_text(path: &Path) -> Option<String> {
    if fs::metadata(path).ok()?.len() > LARGEST {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.iter().take(4096).any(|byte| *byte == 0) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn place(path: &str, line: usize, column: usize, text: &str) -> Place {
    let trimmed = text.trim();
    let mut shown: String = trimmed.chars().take(LONGEST_LINE).collect();
    if shown.len() < trimmed.len() {
        shown.push('…');
    }
    Place {
        path: path.to_owned(),
        line,
        column,
        text: shown,
    }
}

/// Identifiers of a line, with their columns. Those of tags keep their `#`.
fn ids_in(line: &str) -> Vec<(usize, &str)> {
    let part_of_id = |c: char| {
        c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || matches!(c, '_' | '-' | '.' | '/' | ':' | '#')
    };
    let mut found = Vec::new();
    let mut start = None;
    for (at, c) in line.char_indices().chain([(line.len(), ' ')]) {
        match (part_of_id(c), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                let word = line[from..at].trim_end_matches(['.', ':', '/']);
                if is_id(word) {
                    found.push((from, word));
                }
                start = None;
            }
            _ => {}
        }
    }
    found
}

/// Identifier at a column of a line, counted in characters.
pub fn id_at(line: &str, column: usize) -> Option<&str> {
    ids_in(line).into_iter().map(|(_, id)| id).find(|id| {
        line.match_indices(id).any(|(byte, id)| {
            let start = line[..byte].chars().count();
            (start..=start + id.chars().count()).contains(&column)
        })
    })
}

pub fn mentions(project: &Project) -> Mentions {
    let content = project.content();
    let found: Vec<(String, Place)> = files(&content)
        .par_iter()
        .filter_map(|path| Some((path, read_text(&content.join(path))?)))
        .flat_map_iter(|(path, text)| {
            let mut found = Vec::new();
            for (number, line) in text.lines().enumerate() {
                for (byte, id) in ids_in(line) {
                    let column = line[..byte].chars().count();
                    found.push((id.to_owned(), place(path, number, column, line)));
                }
            }
            found
        })
        .collect();
    let mut places: BTreeMap<String, Vec<Place>> = BTreeMap::new();
    for (id, place) in found {
        places.entry(id).or_default().push(place);
    }
    places.values_mut().for_each(|places| places.sort());
    Mentions { places }
}

impl Mentions {
    pub fn of(&self, id: &str) -> &[Place] {
        self.places.get(id).map_or(&[], Vec::as_slice)
    }

    /// Files that name something of these namespaces, with how many times.
    pub fn of_namespaces(&self, namespaces: &BTreeSet<String>) -> BTreeMap<String, usize> {
        let mut files = BTreeMap::new();
        for (id, places) in &self.places {
            let id = id.trim_start_matches('#');
            if id
                .split_once(':')
                .is_some_and(|(namespace, _)| namespaces.contains(namespace))
            {
                for place in places {
                    *files.entry(place.path.clone()).or_default() += 1;
                }
            }
        }
        files
    }
}

/// Used by data packs and scripts without belonging to a mod.
const SHARED: &[&str] = &[
    "minecraft",
    "c",
    "forge",
    "neoforge",
    "fabric",
    "kubejs",
    "common",
    "java",
    "https",
    "http",
];

/// Identifiers of the scripts that belong to no mod of the pack.
pub fn unknown_mods(
    project: &Project,
    jars: &HashMap<String, Arc<Jar>>,
    catalog: &Catalog,
    mentions: &Mentions,
) -> Vec<Problem> {
    let mut known: BTreeSet<&str> = SHARED.iter().copied().collect();
    known.extend(catalog.namespaces.iter().map(String::as_str));
    for jar in jars.values() {
        known.extend(
            jar.mods
                .iter()
                .chain(&jar.nested)
                .map(|found| found.id.as_str()),
        );
    }
    // The pack can add its own names, in its assets, its data or its startup scripts.
    let own: BTreeSet<String> = files(&project.content())
        .iter()
        .filter_map(|path| {
            let mut parts = path
                .split('/')
                .skip_while(|part| !matches!(*part, "assets" | "data"));
            parts.next()?;
            Some(parts.next()?.to_owned())
        })
        .chain(mentions.places.iter().filter_map(|(id, places)| {
            let created = places
                .iter()
                .any(|place| place.path.starts_with("kubejs/startup_scripts/"));
            Some(id.split_once(':').filter(|_| created)?.0.to_owned())
        }))
        .collect();
    let mut problems = Vec::new();
    for (id, places) in &mentions.places {
        let Some((namespace, _)) = id.trim_start_matches('#').split_once(':') else {
            continue;
        };
        if known.contains(namespace) || own.contains(namespace) {
            continue;
        }
        for place in places {
            let line = place.text.trim_start();
            let checked = place.path.starts_with("kubejs/server_scripts/")
                || place.path.starts_with("kubejs/client_scripts/");
            // Only whole strings: comments and pieces of code are not identifiers.
            let quoted = ['"', '\'', '`']
                .iter()
                .any(|quote| line.contains(&format!("{quote}{id}{quote}")));
            if !checked || !quoted || line.starts_with("//") || line.starts_with('*') {
                continue;
            }
            problems.push(Problem {
                severity: Severity::Warning,
                message: format!("{id} belongs to {namespace}, which is not in the pack"),
                path: format!("content/{}", place.path),
                line: place.line,
                column: place.column,
            });
        }
    }
    problems
}

/// Reads the enabled mods. Those of the game are added if it was launched once.
pub fn catalog(project: &Project, store: &Store, prism: Option<&Path>) -> Result<Catalog> {
    let mods: Vec<_> = project
        .enabled()
        .filter(|(_, file)| file.is_mod() && store.has(file))
        .map(|(_, file)| store.path(&file.sha512))
        .collect();
    let catalog = grindstone_kube_types::catalog::read(
        prism.unwrap_or(Path::new("")),
        &mods,
        &project.manifest.minecraft,
    );
    crate::release_memory();
    catalog
}

/// Key of the mod that contains a recipe.
pub fn owner<'a>(project: &'a Project, recipe: &Recipe) -> Option<&'a String> {
    // The store names files by their hash.
    project
        .lock
        .files
        .iter()
        .find(|(_, file)| recipe.jar.starts_with(&file.sha512))
        .map(|(key, _)| key)
}

/// Mod that adds the items of a namespace.
pub fn mod_of<'a>(
    project: &'a Project,
    jars: &HashMap<String, Arc<Jar>>,
    namespace: &str,
) -> Option<&'a String> {
    let has = |nested: bool| {
        project.lock.files.iter().find(|(_, file)| {
            jars.get(&file.sha512).is_some_and(|jar| {
                let mods = if nested { &jar.nested } else { &jar.mods };
                mods.iter().any(|found| found.id == namespace)
            })
        })
    };
    has(false).or_else(|| has(true)).map(|(key, _)| key)
}

/// Namespaces of what a mod adds.
pub fn namespaces(
    project: &Project,
    jars: &HashMap<String, Arc<Jar>>,
    key: &str,
) -> BTreeSet<String> {
    let loader: Loader = project.manifest.loader;
    project
        .lock
        .files
        .get(key)
        .and_then(|file| jars.get(&file.sha512))
        .into_iter()
        .flat_map(|jar| {
            let native: Vec<String> = jar.mods_for(loader).map(|found| found.id.clone()).collect();
            if native.is_empty() {
                jar.mods.iter().map(|found| found.id.clone()).collect()
            } else {
                native
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    File(String),
    /// Key in `pack.toml`.
    Mod(String),
    Item(String),
    Recipe(String),
    Text(Place),
}

/// Results of one kind are limited, for the others to stay visible.
pub const LIMIT: usize = 60;

/// How well a name matches: the lowest is the best.
fn rank(name: &str, words: &[String]) -> Option<usize> {
    let name = name.to_lowercase();
    if !words.iter().all(|word| name.contains(word.as_str())) {
        return None;
    }
    let first = &words[0];
    let last = name.rsplit(['/', ':']).next().unwrap_or(&name);
    Some(match () {
        () if last == first => 0,
        () if last.starts_with(first.as_str()) => 1,
        () if last.contains(first.as_str()) => 2,
        () => 3,
    })
}

fn best<'a, T>(
    candidates: impl Iterator<Item = (&'a str, &'a str, T)>,
    words: &[String],
) -> Vec<T> {
    let mut found: Vec<(usize, usize, &str, T)> = candidates
        .filter_map(|(id, name, value)| {
            let rank = [rank(id, words), rank(name, words)]
                .into_iter()
                .flatten()
                .min()?;
            Some((rank, id.len(), id, value))
        })
        .collect();
    found.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
    found.truncate(LIMIT);
    found.into_iter().map(|(.., value)| value).collect()
}

/// Files, mods, items and recipes whose name has every word, then lines with the text.
pub fn search(project: &Project, catalog: Option<&Catalog>, query: &str) -> Vec<Hit> {
    let query = query.trim();
    let words: Vec<String> = query
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    let content = project.content();
    let paths = files(&content);
    let mut hits = Vec::new();
    let mods = project.manifest.mods.iter();
    hits.extend(best(
        mods.map(|(key, entry)| (key.as_str(), entry.name.as_str(), Hit::Mod(key.clone()))),
        &words,
    ));
    hits.extend(best(
        paths
            .iter()
            .map(|path| (path.as_str(), "", Hit::File(path.clone()))),
        &words,
    ));
    if let Some(catalog) = catalog {
        hits.extend(best(
            catalog
                .items
                .iter()
                .map(|(id, item)| (id.as_str(), item.name.as_str(), Hit::Item(id.clone()))),
            &words,
        ));
        hits.extend(best(
            catalog
                .recipes
                .iter()
                .map(|recipe| (recipe.id.as_str(), "", Hit::Recipe(recipe.id.clone()))),
            &words,
        ));
    }
    // One letter is on every line.
    if query.chars().count() > 1 {
        hits.extend(
            find_text(&content, &paths, query)
                .into_iter()
                .map(Hit::Text),
        );
    }
    hits
}

fn find_text(content: &Path, paths: &[String], query: &str) -> Vec<Place> {
    let wanted = query.to_lowercase();
    let mut places: Vec<Place> = paths
        .par_iter()
        .filter_map(|path| Some((path, read_text(&content.join(path))?)))
        .flat_map_iter(|(path, text)| {
            text.lines()
                .enumerate()
                .filter_map(|(number, line)| {
                    let lower = line.to_lowercase();
                    let at = lower.find(&wanted)?;
                    Some(place(path, number, lower[..at].chars().count(), line))
                })
                .take(LIMIT)
                .collect::<Vec<_>>()
        })
        .collect();
    places.sort();
    places.truncate(LIMIT * 5);
    places
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_found_in_code() {
        let line = r##"  event.shapeless('2x create:brass_ingot', ['#c:ingots/zinc', "minecraft:dirt"]) // see: here"##;
        let ids: Vec<&str> = ids_in(line).into_iter().map(|(_, id)| id).collect();
        assert_eq!(
            ids,
            ["create:brass_ingot", "#c:ingots/zinc", "minecraft:dirt"]
        );
        assert!(ids_in("https://a.b at 12:30 é:x").len() < 3);
    }

    #[test]
    fn an_identifier_is_found_under_the_cursor() {
        let line = "é = 'create:brass_ingot'";
        assert_eq!(id_at(line, 10), Some("create:brass_ingot"));
        assert_eq!(id_at(line, 1), None);
    }

    #[test]
    fn exact_names_come_first() {
        let words = vec!["brass".to_owned(), "ingot".to_owned()];
        let names = [
            "create:block/brass_ingot_block",
            "create:brass_ingot",
            "a:zinc",
        ];
        let found = best(names.iter().map(|name| (*name, "", *name)), &words);
        assert_eq!(
            found,
            ["create:brass_ingot", "create:block/brass_ingot_block"]
        );
    }
}
