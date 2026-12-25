mod classes;
mod data;
mod emit;
mod jars;
mod kube;

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context as _, Result, bail};

use classes::{Classes, Type, internal_name};
use jars::JavaRuntime;
use kube::{Binding, Target};

fn list(folder: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

fn jars_in(folder: &Path) -> Vec<PathBuf> {
    let mut paths = list(folder);
    paths.retain(|path| path.extension().is_some_and(|extension| extension == "jar"));
    paths
}

fn component_version(instance: &Path, uid: &str) -> Result<String> {
    let pack: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(instance.join("mmc-pack.json"))?)?;
    pack["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|component| component["uid"] == uid)
        .and_then(|component| component["version"].as_str())
        .map(str::to_owned)
        .with_context(|| format!("no {uid} in this instance"))
}

/// Libraries listed by the launcher for one component.
fn component_libraries(prism: &Path, uid: &str, version: &str) -> Result<Vec<PathBuf>> {
    let path = prism.join(format!("meta/{uid}/{version}.json"));
    let meta: serde_json::Value = serde_json::from_str(&fs::read_to_string(path)?)?;
    Ok(meta["libraries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|library| {
            let mut parts = library["name"].as_str()?.split(':');
            let (group, name, version) = (parts.next()?, parts.next()?, parts.next()?);
            Some(prism.join(format!(
                "libraries/{}/{name}/{version}/{name}-{version}.jar",
                group.replace('.', "/")
            )))
        })
        .filter(|path| path.exists())
        .collect())
}

fn game_jars(prism: &Path, instance: &Path) -> Result<Vec<PathBuf>> {
    let minecraft = component_version(instance, "net.minecraft")?;
    let neoforge = component_version(instance, "net.neoforged")?;
    let libraries = prism.join("libraries");
    let patched = libraries.join(format!("net/neoforged/neoforge/{neoforge}"));
    let mut paths = vec![
        patched.join(format!("neoforge-{neoforge}-client.jar")),
        patched.join(format!("neoforge-{neoforge}-universal.jar")),
    ];
    for folder in list(&libraries.join("net/minecraft/client")) {
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with(&format!("{minecraft}-")) {
            paths.push(folder.join(format!("client-{name}-srg.jar")));
            paths.push(folder.join(format!("client-{name}-extra.jar")));
        }
    }
    let game = instance.join("minecraft");
    // Fabric mods remapped by Sinytra Connector come before their originals.
    paths.extend(jars_in(&game.join("mods/.connector")));
    paths.extend(jars_in(&game.join("mods")));
    paths.extend(component_libraries(prism, "net.neoforged", &neoforge)?);
    paths.extend(component_libraries(prism, "net.minecraft", &minecraft)?);
    if !paths[0].exists() {
        bail!(
            "this instance was never launched: {} is missing",
            paths[0].display()
        );
    }
    Ok(paths)
}

fn scripts(folder: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for path in list(folder) {
        if path.is_dir() {
            found.extend(scripts(&path));
        } else if path.extension().is_some_and(|extension| extension == "js")
            && let Ok(text) = fs::read_to_string(&path)
        {
            found.push((path, text));
        }
    }
    found
}

fn string_literals(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        if line.starts_with("//") {
            continue;
        }
        let mut chars = line.chars();
        while let Some(quote) = chars.next() {
            if quote == '\'' || quote == '"' {
                found.push(chars.by_ref().take_while(|c| *c != quote).collect());
            }
        }
    }
    found
}

fn is_id(text: &str) -> bool {
    let text = text.strip_prefix('#').unwrap_or(text);
    text.split_once(':').is_some_and(|(namespace, path)| {
        let valid = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-./".contains(c))
        };
        valid(namespace) && valid(path)
    })
}

fn main() -> Result<()> {
    let arguments: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [prism, instance, output, rest @ ..] = arguments.as_slice() else {
        bail!(
            "usage: static-types-prototype <prism folder> <instance folder> <.probe folder> [depth]"
        );
    };
    if output.file_name().is_none_or(|name| name != ".probe") {
        bail!("the output folder is replaced, so it must be named .probe");
    }
    let depth = rest
        .first()
        .and_then(|text| text.to_str()?.parse().ok())
        .unwrap_or(2);
    let start = Instant::now();
    let mut last = start;
    let mut step = |text: String| {
        println!("{:>6} ms  {text}", last.elapsed().as_millis());
        last = Instant::now();
    };

    let jars = jars::open_all(&game_jars(prism, instance)?);
    let runtime = list(&prism.join("java"))
        .iter()
        .find_map(|folder| JavaRuntime::open(&folder.join("lib/modules")).ok())
        .context("no Java runtime downloaded by the launcher")?;
    let mut classes = Classes::new(&jars, &runtime);
    step(format!(
        "{} jars, {} classes known",
        jars.len(),
        classes.known()
    ));

    let data = data::read(&jars);
    step(format!(
        "{} recipes, {} recipe types, {} schemas",
        data.recipe_ids.len(),
        data.recipe_types.len(),
        data.schemas.len()
    ));
    for (registry, ids) in &data.registries {
        println!("           {registry}: {}", ids.len());
    }
    for (registry, ids) in &data.tags {
        println!("           {registry} tags: {}", ids.len());
    }

    kube::apply_mixins(&mut classes, &jars);
    let plugins = kube::read_plugins(&classes, &jars);
    step(format!(
        "{} bindings, {} event groups, {} events, {} classes changed by mixins",
        plugins.bindings.len(),
        plugins.groups.len(),
        plugins
            .groups
            .iter()
            .map(|group| group.events.len())
            .sum::<usize>(),
        classes.patches.len()
    ));

    let scripts = scripts(&instance.join("minecraft/kubejs"));
    let mut loaded = BTreeSet::new();
    for (_, text) in &scripts {
        for (at, call) in text.match_indices("loadClass(") {
            if let Some(name) = string_literals(&text[at + call.len()..]).into_iter().next() {
                loaded.insert(name);
            }
        }
    }
    let mut seeds: Vec<String> = loaded.iter().map(|name| internal_name(name)).collect();
    seeds.extend(emit::INPUT_CLASSES.iter().map(|name| (*name).to_owned()));
    for (_, binding) in &plugins.bindings {
        match binding {
            Binding::Class(name) | Binding::Value(Type::Class(name, _)) => seeds.push(name.clone()),
            Binding::Value(_) => {}
        }
    }
    for event in plugins.groups.iter().flat_map(|group| &group.events) {
        seeds.push(event.class.clone());
        if let Some(Target::Class(name)) = &event.target {
            seeds.push(name.clone());
        }
    }
    let emitter = emit::Emitter::new(&classes, &data, &plugins, seeds, depth);
    step(format!("{} classes kept at depth {depth}", emitter.count()));
    if output.exists() {
        fs::remove_dir_all(output)?;
    }
    emitter.write(output)?;
    step("types written".into());
    println!("{:>6} ms  total", start.elapsed().as_millis());

    println!("\nScripts of the pack: {}", scripts.len());
    for name in &loaded {
        if !emitter.has(&internal_name(name)) {
            println!("  class not found: {name}");
        }
    }
    let mut known = 0;
    let mut unknown = BTreeSet::new();
    for id in scripts.iter().flat_map(|(_, text)| string_literals(text)) {
        if !is_id(&id) {
            continue;
        }
        let found = match id.strip_prefix('#') {
            Some(tag) => data.tags.values().any(|tags| tags.contains(tag)),
            None => {
                data.recipe_ids.contains(&id)
                    || data.registries.values().any(|ids| ids.contains(&id))
                    || data.tags.values().any(|tags| tags.contains(&id))
            }
        };
        if found {
            known += 1;
        } else {
            unknown.insert(id);
        }
    }
    println!("  identifiers recognized: {known}, unknown: {unknown:?}");
    Ok(())
}
