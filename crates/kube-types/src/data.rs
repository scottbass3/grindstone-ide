//! Identifiers and recipe schemas, read from assets and data packs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rayon::prelude::*;
use serde_json::Value;

use crate::jars::Jar;

#[derive(Default)]
pub struct Data {
    pub registries: BTreeMap<String, BTreeSet<String>>,
    pub tags: BTreeMap<String, BTreeSet<String>>,
    pub recipe_ids: BTreeSet<String>,
    pub recipe_types: BTreeSet<String>,
    pub schemas: BTreeMap<String, Value>,
    models: HashSet<String>,
    language: HashSet<(String, String)>,
}

const DATA_REGISTRIES: &[&str] = &[
    "enchantment",
    "damage_type",
    "dimension",
    "dimension_type",
    "loot_table",
    "jukebox_song",
    "painting_variant",
    "trim_material",
    "trim_pattern",
    "worldgen/biome",
    "worldgen/structure",
    "worldgen/configured_feature",
    "worldgen/placed_feature",
];

const TAG_REGISTRIES: &[&str] = &[
    "item",
    "block",
    "fluid",
    "entity_type",
    "enchantment",
    "damage_type",
    "game_event",
    "point_of_interest_type",
    "worldgen/biome",
    "worldgen/structure",
];

const LANGUAGE_KINDS: &[(&str, &str)] = &[
    ("item", "item"),
    ("block", "block"),
    ("entity", "entity_type"),
    ("effect", "mob_effect"),
    ("fluid", "fluid"),
];

fn read_entry(jar: &Jar, entry: &str, data: &mut Data) {
    let mut parts = entry.splitn(3, '/');
    let (Some(root), Some(namespace), Some(path)) = (parts.next(), parts.next(), parts.next())
    else {
        return;
    };
    let Some(path) = path.strip_suffix(".json") else {
        return;
    };
    let json = || {
        let text = jar.read_text(entry)?;
        serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok()
    };
    let id = |path: &str| format!("{namespace}:{path}");
    if root == "assets" {
        if let Some(name) = path.strip_prefix("blockstates/") {
            data.add("block", id(name));
        } else if let Some(name) = path.strip_prefix("models/item/") {
            data.models.insert(id(name));
        } else if path == "sounds" {
            for name in json()
                .iter()
                .filter_map(Value::as_object)
                .flat_map(|o| o.keys())
            {
                data.add("sound_event", id(name));
            }
        } else if path == "lang/en_us" {
            for key in json()
                .iter()
                .filter_map(Value::as_object)
                .flat_map(|o| o.keys())
            {
                let mut key = key.splitn(3, '.');
                if let (Some(kind), Some(namespace), Some(name)) =
                    (key.next(), key.next(), key.next())
                    && let Some((_, registry)) =
                        LANGUAGE_KINDS.iter().find(|(known, _)| *known == kind)
                {
                    data.language
                        .insert(((*registry).to_owned(), format!("{namespace}:{name}")));
                }
            }
        }
        return;
    }
    if root != "data" {
        return;
    }
    if let Some(name) = path.strip_prefix("kubejs/recipe_schema/") {
        if let Some(schema) = json() {
            data.schemas.insert(id(name), schema);
        }
    } else if let Some(name) = path.strip_prefix("recipe/") {
        data.recipe_ids.insert(id(name));
        if let Some(kind) = json().as_ref().and_then(|recipe| recipe["type"].as_str()) {
            data.recipe_types.insert(full_id(kind, "minecraft"));
        }
    } else if let Some(tag) = path.strip_prefix("tags/") {
        for registry in TAG_REGISTRIES {
            if let Some(name) = tag
                .strip_prefix(registry)
                .and_then(|rest| rest.strip_prefix('/'))
            {
                data.tags
                    .entry((*registry).to_owned())
                    .or_default()
                    .insert(id(name));
            }
        }
    } else {
        for registry in DATA_REGISTRIES {
            if let Some(name) = path
                .strip_prefix(registry)
                .and_then(|rest| rest.strip_prefix('/'))
            {
                data.add(registry, id(name));
            }
        }
    }
}

pub fn full_id(id: &str, namespace: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("{namespace}:{id}")
    }
}

impl Data {
    fn add(&mut self, registry: &str, id: String) {
        self.registries
            .entry(registry.to_owned())
            .or_default()
            .insert(id);
    }

    fn merge(mut self, other: Data) -> Data {
        for (registry, ids) in other.registries {
            self.registries.entry(registry).or_default().extend(ids);
        }
        for (registry, ids) in other.tags {
            self.tags.entry(registry).or_default().extend(ids);
        }
        for (id, schema) in other.schemas {
            self.schemas.entry(id).or_insert(schema);
        }
        self.recipe_ids.extend(other.recipe_ids);
        self.recipe_types.extend(other.recipe_types);
        self.models.extend(other.models);
        self.language.extend(other.language);
        self
    }

    /// Language keys replace `/` with `.`, and also name tooltips: only models and
    /// block states tell which ones are real items and blocks.
    fn resolve_names(&mut self) {
        let blocks = self.registries.get("block").cloned().unwrap_or_default();
        let dotted: HashMap<String, &String> = self
            .models
            .iter()
            .map(|id| (id.replace('/', "."), id))
            .collect();
        let mut found = Vec::new();
        for (registry, name) in &self.language {
            match registry.as_str() {
                "item" => {
                    if let Some(id) = dotted.get(name) {
                        found.push(("item", (*id).clone()));
                    }
                }
                "block" => {
                    if let Some(id) = dotted.get(name).filter(|id| blocks.contains(**id)) {
                        found.push(("item", (*id).clone()));
                    }
                }
                other if !name.contains('.') => {
                    let registry = LANGUAGE_KINDS.iter().find(|(_, known)| *known == other);
                    found.push((registry.unwrap().1, name.clone()));
                }
                _ => {}
            }
        }
        for (registry, id) in found {
            self.add(registry, id);
        }
    }
}

pub fn read(jars: &[Jar]) -> Data {
    let mut data = jars
        .par_iter()
        .flat_map(|jar| {
            jar.entries
                .par_chunks(256)
                .map(move |entries| (jar, entries))
        })
        .map(|(jar, entries)| {
            let mut data = Data::default();
            for entry in entries {
                read_entry(jar, entry, &mut data);
            }
            data
        })
        .reduce(Data::default, Data::merge);
    data.resolve_names();
    data
}

pub struct RecipeKey {
    pub name: String,
    pub names: Vec<String>,
    pub component: Value,
    pub optional: bool,
    pub excluded: bool,
}

#[derive(Default)]
pub struct RecipeSchema {
    pub keys: Vec<RecipeKey>,
    pub constructors: Vec<Vec<String>>,
    pub functions: Vec<String>,
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

pub fn recipe_schema(data: &Data, id: &str) -> Option<RecipeSchema> {
    let json = data.schemas.get(id)?;
    let mut schema = json["parent"]
        .as_str()
        .and_then(|parent| recipe_schema(data, &full_id(parent, "minecraft")))
        .unwrap_or_default();
    if let Some(keys) = json["keys"].as_array() {
        if json["merge"]["keys"] != true {
            schema.keys.clear();
        }
        for key in keys {
            let name = key["name"].as_str()?.to_owned();
            let mut names = strings(&key["function_names"]);
            if names.is_empty() {
                names.push(name.clone());
                names.extend(strings(&key["alternative_names"]));
            }
            schema.keys.retain(|known| known.name != name);
            schema.keys.push(RecipeKey {
                name,
                names,
                component: key["type"].clone(),
                optional: !key["optional"].is_null() || key["default_optional"] == true,
                excluded: key["excluded"] == true,
            });
        }
    }
    if let Some(constructors) = json["constructors"].as_array() {
        if json["merge"]["constructors"] != true {
            schema.constructors.clear();
        }
        schema
            .constructors
            .extend(constructors.iter().map(|entry| strings(&entry["keys"])));
    }
    if let Some(functions) = json["functions"].as_object() {
        schema.functions.extend(functions.keys().cloned());
    }
    Some(schema)
}
