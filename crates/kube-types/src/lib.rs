//! KubeJS types generated from a pack's jars, in the layout of ProbeJS.

pub mod catalog;
mod classes;
mod data;
pub mod dist;
mod emit;
mod jars;
mod kube;

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};

use classes::{Classes, Type, internal_name};
use jars::JavaRuntime;
use kube::{Binding, Target};

/// How far to follow the classes that scripts can reach.
const DEPTH: usize = 2;

pub struct Report {
    pub classes: usize,
    pub events: usize,
}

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

/// The game itself: its classes, then its assets and data.
fn vanilla_jars(prism: &Path, minecraft: &str) -> Vec<PathBuf> {
    let libraries = prism.join("libraries");
    let mut paths = Vec::new();
    for folder in list(&libraries.join("net/minecraft/client")) {
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with(&format!("{minecraft}-")) {
            paths.push(folder.join(format!("client-{name}-srg.jar")));
            paths.push(folder.join(format!("client-{name}-extra.jar")));
        }
    }
    if paths.is_empty() {
        paths.push(libraries.join(format!(
            "com/mojang/minecraft/{minecraft}/minecraft-{minecraft}-client.jar"
        )));
    }
    paths.retain(|path| path.exists());
    paths
}

fn game_jars(prism: &Path, mods: &Path, minecraft: &str, neoforge: &str) -> Result<Vec<PathBuf>> {
    let libraries = prism.join("libraries");
    let patched = libraries.join(format!("net/neoforged/neoforge/{neoforge}"));
    let mut paths = vec![
        patched.join(format!("neoforge-{neoforge}-client.jar")),
        patched.join(format!("neoforge-{neoforge}-universal.jar")),
    ];
    if !paths[0].exists() {
        bail!("launch the pack once first: NeoForge prepares the game's classes on first launch");
    }
    paths.extend(vanilla_jars(prism, minecraft));
    // Fabric mods remapped by Sinytra Connector come before their originals.
    paths.extend(jars_in(&mods.join(".connector")));
    paths.extend(jars_in(mods));
    paths.extend(component_libraries(prism, "net.neoforged", neoforge)?);
    paths.extend(component_libraries(prism, "net.minecraft", minecraft)?);
    Ok(paths)
}

/// Classes that scripts load by name.
fn loaded_classes(folder: &Path, found: &mut BTreeSet<String>) {
    for path in list(folder) {
        if path.is_dir() {
            loaded_classes(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "js")
            && let Ok(text) = fs::read_to_string(&path)
        {
            for (at, call) in text.match_indices("loadClass(") {
                let argument = text[at + call.len()..].trim_start();
                if let Some(quote @ ('"' | '\'')) = argument.chars().next()
                    && let Some(name) = argument[1..].split(quote).next()
                {
                    found.insert(internal_name(name));
                }
            }
        }
    }
}

/// Replaces `output`, which must be a folder named `.probe`.
pub fn generate(
    prism: &Path,
    mods: &Path,
    scripts: &Path,
    minecraft: &str,
    neoforge: &str,
    output: &Path,
) -> Result<Report> {
    if output.file_name().is_none_or(|name| name != ".probe") {
        bail!("the output folder is replaced, so it must be named .probe");
    }
    let jars = jars::open_all(&game_jars(prism, mods, minecraft, neoforge)?);
    let runtime = list(&prism.join("java"))
        .iter()
        .find_map(|folder| JavaRuntime::open(&folder.join("lib/modules")).ok())
        .context("Prism Launcher has not downloaded Java yet")?;
    let mut classes = Classes::new(&jars, &runtime);
    let data = data::read(&jars);
    kube::apply_mixins(&mut classes, &jars);
    let plugins = kube::read_plugins(&classes, &jars);
    if plugins.groups.is_empty() {
        bail!("KubeJS is not in this pack");
    }

    let mut seeds = BTreeSet::new();
    loaded_classes(scripts, &mut seeds);
    let mut seeds: Vec<String> = seeds.into_iter().collect();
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
    let emitter = emit::Emitter::new(&classes, &data, &plugins, seeds, DEPTH);

    // Written aside first: a failure must not leave the scripts without types.
    let staging = output.with_file_name(".probe.new");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    emitter.write(&staging)?;
    if output.exists() {
        fs::remove_dir_all(output)?;
    }
    fs::rename(&staging, output)?;
    Ok(Report {
        classes: emitter.count(),
        events: plugins.groups.iter().map(|group| group.events.len()).sum(),
    })
}
