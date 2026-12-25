//! Where each file of the pack has to be: on the client, on the server, or on both.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::{
    jar::{Inspector, Jar, Kind},
    pack::{File, Loader, Side},
    problems::plain,
    project::Project,
    store::Store,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Unsure,
    Likely,
    Certain,
}

impl Confidence {
    pub fn label(self) -> &'static str {
        match self {
            Confidence::Unsure => "unsure",
            Confidence::Likely => "likely",
            Confidence::Certain => "certain",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub side: Side,
    pub confidence: Confidence,
    pub clues: Vec<String>,
}

impl Found {
    fn new(side: Side, confidence: Confidence, clue: impl Into<String>) -> Self {
        Self {
            side,
            confidence,
            clues: vec![clue.into()],
        }
    }

    pub fn is_on(&self, side: Side) -> bool {
        self.side == Side::Both || self.side == side
    }
}

/// Side of every enabled file, by key.
pub fn detect(
    project: &Project,
    store: &Store,
    inspector: &Inspector,
    jars: &HashMap<String, Arc<Jar>>,
) -> BTreeMap<String, Found> {
    let code = inspector.clues(
        project
            .enabled()
            .filter(|(_, file)| file.is_mod() && store.has(file))
            .map(|(_, file)| (file.sha512.clone(), store.path(&file.sha512)))
            .collect(),
    );
    let loader = project.manifest.loader;
    let mut found: BTreeMap<String, Found> = project
        .enabled()
        .map(|(key, file)| {
            let jar = jars.get(&file.sha512).map(AsRef::as_ref);
            let clues = code.get(&file.sha512).copied().unwrap_or_default();
            let decided = project.manifest.mods[key].side;
            (key.clone(), one(loader, file, jar, clues, decided))
        })
        .collect();
    propagate(project, jars, &mut found);
    found
}

fn one(
    loader: Loader,
    file: &File,
    jar: Option<&Jar>,
    code: crate::jar::Clues,
    decided: Option<Side>,
) -> Found {
    use Confidence::*;

    if let Some(side) = decided {
        return Found::new(side, Certain, "Chosen in pack.toml");
    }
    if !file.is_mod() {
        return Found::new(Side::Client, Certain, "Only changes what players see");
    }
    let Some(jar) = jar else {
        return Found::new(Side::Both, Unsure, "This file is not on this computer");
    };
    // On NeoForge, Connector runs mods that only know Fabric.
    let main = jar.main(loader).or(jar.mods.first());
    if let Some(side) = main.and_then(|found| found.side) {
        return Found::new(
            side,
            Certain,
            "Declared by the mod, and enforced by its loader",
        );
    }
    let declared = file.modrinth.as_ref().and_then(|source| source.side);
    let starts_on_client = main.is_some_and(|found| found.starts_on_client);
    let entry = code.entry.or(starts_on_client.then_some(Side::Client));
    let mut found = match (entry, declared) {
        (Some(side), _) => {
            let clue = format!("Its code only starts on the {}", name(side));
            Found::new(side, Likely, clue)
        }
        (None, Some(side)) => Found::new(side, Likely, "Declared on its Modrinth page"),
        (None, None) => Found::new(Side::Both, Unsure, "Nothing tells where it runs"),
    };
    if let (Some(code), Some(declared)) = (entry, declared)
        && code != declared
    {
        let page = declared.label().to_lowercase();
        // Its code does nothing where it does not start: being there does not hurt.
        found.side = Side::Both;
        found.confidence = Unsure;
        found.clues.push(format!("Its Modrinth page says: {page}"));
    }
    if found.side == Side::Both && code.looks_client {
        let clue = "It only changes the code of the client: it may be useless on a server";
        found.clues.push(clue.into());
    }
    found
}

fn name(side: Side) -> &'static str {
    match side {
        Side::Both => "client and the server",
        Side::Client => "client",
        Side::Server => "server",
    }
}

/// A mod cannot start where something it requires is absent: either what it requires is
/// needed there too, or the mod is not.
fn propagate(
    project: &Project,
    jars: &HashMap<String, Arc<Jar>>,
    found: &mut BTreeMap<String, Found>,
) {
    let mut owners: HashMap<String, Vec<&String>> = HashMap::new();
    for (key, file) in project.enabled() {
        let Some(jar) = jars.get(&file.sha512) else {
            continue;
        };
        for known in jar.mods.iter().chain(&jar.nested) {
            for id in std::iter::once(&known.id).chain(&known.also_known_as) {
                owners.entry(plain(id)).or_default().push(key);
            }
        }
    }
    // Only one file has it, and that file can be moved.
    let needs: Vec<(&String, &String)> = project
        .enabled()
        .filter_map(|(key, file)| {
            Some((key, jars.get(&file.sha512)?.main(project.manifest.loader)?))
        })
        .flat_map(|(key, main)| main.dependencies.iter().map(move |need| (key, need)))
        .filter(|(_, need)| need.kind == Kind::Required && need.side == Side::Both)
        .filter_map(
            |(key, need)| match owners.get(&plain(&need.id))?.as_slice() {
                [owner] if *owner != key => Some((key, *owner)),
                _ => None,
            },
        )
        .collect();
    let title = |key: &String| project.manifest.mods[key].name.clone();

    loop {
        let mut has_changed = false;
        for (key, needed) in &needs {
            let sure =
                found[*key].side == Side::Both && found[*key].confidence > Confidence::Unsure;
            let other = &found[*needed];
            if sure && other.side != Side::Both && other.confidence < Confidence::Certain {
                let mut changed = other.clone();
                changed.side = Side::Both;
                changed
                    .clues
                    .push(format!("But {} requires it on both sides", title(key)));
                found.insert((*needed).clone(), changed);
                has_changed = true;
            }
        }
        if !has_changed {
            break;
        }
    }
    loop {
        let mut has_changed = false;
        for (key, needed) in &needs {
            let side = found[*needed].side;
            let own = &found[*key];
            if side != Side::Both && own.side == Side::Both && own.confidence == Confidence::Unsure
            {
                let clue = format!(
                    "Requires {}, which is only on the {}",
                    title(needed),
                    name(side)
                );
                found.insert((*key).clone(), Found::new(side, Confidence::Unsure, clue));
                has_changed = true;
            }
        }
        if !has_changed {
            return;
        }
    }
}
