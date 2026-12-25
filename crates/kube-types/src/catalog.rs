//! Items, blocks and recipes of a pack, to search and navigate.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use anyhow::Result;
use rayon::prelude::*;
use serde_json::Value;

use crate::{
    data::{self, full_id},
    jars::{self, Jar},
    vanilla_jars,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    /// As shown in the game, in English.
    pub name: String,
    pub is_block: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recipe {
    pub id: String,
    pub kind: String,
    /// Name of the jar in the mods folder.
    pub jar: String,
    pub makes: Vec<String>,
    /// Items, and tags starting with `#`.
    pub uses: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub items: BTreeMap<String, Item>,
    pub recipes: Vec<Recipe>,
    /// Every namespace that something in the pack uses.
    pub namespaces: BTreeSet<String>,
    making: HashMap<String, Vec<usize>>,
    using: HashMap<String, Vec<usize>>,
    tags: HashMap<String, Vec<String>>,
}

const OUTPUTS: &[&str] = &["result", "results", "output", "outputs"];

/// Identifiers anywhere under a recipe's field.
fn ids(value: &Value, found: &mut Vec<String>) {
    fn add(id: String, found: &mut Vec<String>) {
        if !found.contains(&id) {
            found.push(id);
        }
    }
    match value {
        Value::String(id) if is_id(id) => add(id.clone(), found),
        Value::Array(values) => values.iter().for_each(|value| ids(value, found)),
        Value::Object(fields) => {
            for (field, value) in fields {
                match (field.as_str(), value) {
                    ("item" | "id" | "fluid" | "block", Value::String(id)) => {
                        add(full_id(id, "minecraft"), found);
                    }
                    ("tag" | "fluid_tag" | "fluidTag", Value::String(id)) => {
                        add(format!("#{}", full_id(id, "minecraft")), found);
                    }
                    ("type" | "group" | "category", _) => {}
                    _ => ids(value, found),
                }
            }
        }
        _ => {}
    }
}

/// `namespace:path`, with an optional `#`.
pub fn is_id(text: &str) -> bool {
    let text = text.strip_prefix('#').unwrap_or(text);
    let valid = |part: &str, slash: bool| {
        !part.is_empty()
            && !part.starts_with('/')
            && part.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'_' | b'-' | b'.')
                    || slash && b == b'/'
            })
    };
    text.split_once(':')
        .is_some_and(|(namespace, path)| valid(namespace, false) && valid(path, true))
}

fn read_recipe(jar: &Jar, entry: &str) -> Option<Recipe> {
    let (namespace, path) = entry.strip_prefix("data/")?.split_once('/')?;
    let path = path.strip_prefix("recipe/")?.strip_suffix(".json")?;
    let json: Value =
        serde_json::from_str(jar.read_text(entry)?.trim_start_matches('\u{feff}')).ok()?;
    let fields = json.as_object()?;
    let (mut makes, mut uses) = (Vec::new(), Vec::new());
    for (field, value) in fields {
        match field.as_str() {
            "type" | "group" | "category" | "neoforge:conditions" | "fabric:load_conditions" => {}
            name if OUTPUTS.contains(&name) => ids(value, &mut makes),
            _ => ids(value, &mut uses),
        }
    }
    Some(Recipe {
        id: format!("{namespace}:{path}"),
        kind: full_id(json["type"].as_str()?, "minecraft"),
        // Mods inside a jar are known by the jar that contains them.
        jar: jar.name.split('!').next().unwrap_or_default().to_owned(),
        makes,
        uses,
    })
}

fn names(jar: &Jar) -> Vec<(String, String)> {
    let mut names = Vec::new();
    for entry in &jar.entries {
        if !(entry.starts_with("assets/") && entry.ends_with("/lang/en_us.json")) {
            continue;
        }
        let Some(Value::Object(texts)) = jar
            .read_text(entry)
            .and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok())
        else {
            continue;
        };
        for (key, text) in texts {
            if let Value::String(text) = text
                && (key.starts_with("item.") || key.starts_with("block."))
            {
                names.push((key, text));
            }
        }
    }
    names
}

fn read_tags(jar: &Jar) -> Vec<(String, Vec<String>)> {
    jar.entries
        .iter()
        .filter_map(|entry| {
            let (namespace, path) = entry.strip_prefix("data/")?.split_once('/')?;
            let path = path.strip_prefix("tags/item/")?.strip_suffix(".json")?;
            let json: Value = serde_json::from_str(&jar.read_text(entry)?).ok()?;
            let values = json["values"]
                .as_array()?
                .iter()
                .filter_map(|value| value.as_str().or(value["id"].as_str()))
                .map(str::to_owned)
                .collect();
            Some((format!("#{namespace}:{path}"), values))
        })
        .collect()
}

/// Reads the jars of `mods`, and those of the game when the launcher has them.
pub fn read(prism: &Path, mods: &[std::path::PathBuf], minecraft: &str) -> Result<Catalog> {
    let mut paths = vanilla_jars(prism, minecraft);
    paths.extend(mods.iter().cloned());
    let jars = jars::open_all(&paths);
    let data = data::read(&jars);
    let texts: HashMap<String, String> = jars.par_iter().flat_map_iter(names).collect();

    let mut catalog = Catalog::default();
    let blocks = data.registries.get("block");
    for id in data
        .registries
        .get("item")
        .into_iter()
        .chain(blocks)
        .flatten()
    {
        let key = id.replace([':', '/'], ".");
        let is_block = blocks.is_some_and(|blocks| blocks.contains(id));
        let name = [format!("block.{key}"), format!("item.{key}")]
            .iter()
            .find_map(|key| texts.get(key).cloned())
            .unwrap_or_default();
        catalog.items.insert(id.clone(), Item { name, is_block });
    }
    catalog.recipes = jars
        .par_iter()
        .flat_map_iter(|jar| {
            jar.entries
                .iter()
                .filter(|entry| entry.contains("/recipe/"))
                .filter_map(move |entry| read_recipe(jar, entry))
        })
        .collect();
    catalog.recipes.sort_by(|a, b| a.id.cmp(&b.id));
    catalog.recipes.dedup_by(|a, b| a.id == b.id);
    for (tag, values) in jars.par_iter().flat_map_iter(read_tags).collect::<Vec<_>>() {
        catalog.tags.entry(tag).or_default().extend(values);
    }
    for (at, recipe) in catalog.recipes.iter().enumerate() {
        for id in &recipe.makes {
            catalog.making.entry(id.clone()).or_default().push(at);
        }
        for id in &recipe.uses {
            catalog.using.entry(id.clone()).or_default().push(at);
        }
    }
    for entry in jars.iter().flat_map(|jar| &jar.entries) {
        let mut parts = entry.split('/');
        if matches!(parts.next(), Some("assets" | "data"))
            && let (Some(namespace), Some(_)) = (parts.next(), parts.next())
            && !catalog.namespaces.contains(namespace)
        {
            catalog.namespaces.insert(namespace.to_owned());
        }
    }
    Ok(catalog)
}

impl Catalog {
    pub fn recipes_making(&self, id: &str) -> impl Iterator<Item = &Recipe> {
        let found = self.making.get(id).into_iter().flatten();
        found.map(|at| &self.recipes[*at])
    }

    /// What a tag contains, itself possibly made of tags.
    pub fn in_tag(&self, tag: &str) -> &[String] {
        self.tags.get(tag).map_or(&[], Vec::as_slice)
    }

    /// Tags that contain an item, directly or not.
    pub fn tags_of(&self, id: &str) -> BTreeSet<&str> {
        let mut found: BTreeSet<&str> = BTreeSet::new();
        let mut wanted = vec![id.to_owned()];
        while let Some(id) = wanted.pop() {
            for (tag, values) in &self.tags {
                if values.contains(&id) && found.insert(tag) {
                    wanted.push(tag.clone());
                }
            }
        }
        found
    }

    /// Recipes that name the item, or a tag it belongs to.
    pub fn recipes_using(&self, id: &str) -> Vec<&Recipe> {
        let found: BTreeSet<usize> = std::iter::once(id)
            .chain(self.tags_of(id))
            .filter_map(|id| self.using.get(id))
            .flatten()
            .copied()
            .collect();
        found.into_iter().map(|at| &self.recipes[at]).collect()
    }

    pub fn recipe(&self, id: &str) -> Option<&Recipe> {
        let at = self
            .recipes
            .binary_search_by(|recipe| recipe.id.as_str().cmp(id))
            .ok()?;
        Some(&self.recipes[at])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingredients_and_results_are_told_apart() {
        let recipe: Value = serde_json::from_str(
            r##"{"key": {"A": {"item": "minecraft:stick"}, "B": [{"tag": "c:ingots"}]},
                "pattern": ["A:b"], "count": 2}"##,
        )
        .unwrap();
        let mut found = Vec::new();
        ids(&recipe, &mut found);
        found.sort();
        assert_eq!(found, ["#c:ingots", "minecraft:stick"]);
        assert!(is_id("create:crushing/ore"));
        assert!(!is_id("http://x") && !is_id("A:b") && !is_id("12:30:00"));
    }
}
