//! Everything wrong that can be told without starting the game.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    sync::Arc,
};

use rayon::prelude::*;

use crate::{
    edit,
    jar::{Jar, Kind, Mod},
    pack::{Loader, Side},
    project::{MANIFEST, Project, files},
    store::Store,
    version,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub severity: Severity,
    pub message: String,
    /// Inside the project.
    pub path: String,
    /// Zero-based, like `column`.
    pub line: usize,
    pub column: usize,
}

/// Lets NeoForge run Fabric mods.
pub(crate) const CONNECTOR: &str = "connector";

pub fn find(project: &Project, store: &Store, jars: &HashMap<String, Arc<Jar>>) -> Vec<Problem> {
    find_on(project, store, jars, Side::Client)
}

/// The same for a server, whose mods can need other things.
pub fn find_on(
    project: &Project,
    store: &Store,
    jars: &HashMap<String, Arc<Jar>>,
    side: Side,
) -> Vec<Problem> {
    let mut problems = files_of_the_lock(project, store);
    problems.extend(mods(project, jars, side));
    problems.extend(syntax(project));
    problems.sort_by(|a, b| (a.severity, &a.path, a.line).cmp(&(b.severity, &b.path, b.line)));
    problems
}

const MISSING: &str = "files of the pack are not on this computer yet";

impl Problem {
    /// About this computer rather than about the pack.
    pub fn is_local(&self) -> bool {
        self.message.contains(MISSING)
    }
}

struct Reporter<'a> {
    manifest: String,
    project: &'a Project,
    problems: Vec<Problem>,
}

impl<'a> Reporter<'a> {
    fn new(project: &'a Project) -> Self {
        Self {
            manifest: fs::read_to_string(project.root.join(MANIFEST)).unwrap_or_default(),
            project,
            problems: Vec::new(),
        }
    }

    /// Points to the entry of a mod in `pack.toml`.
    fn report(&mut self, severity: Severity, key: &str, message: String) {
        let header = format!("[mods.{key}]");
        let line = self
            .manifest
            .lines()
            .position(|line| line.trim() == header)
            .unwrap_or(0);
        self.problems.push(Problem {
            severity,
            message,
            path: MANIFEST.into(),
            line,
            column: 0,
        });
    }

    fn name(&self, key: &str) -> String {
        self.project
            .manifest
            .mods
            .get(key)
            .map_or_else(|| key.to_owned(), |entry| entry.name.clone())
    }
}

fn files_of_the_lock(project: &Project, store: &Store) -> Vec<Problem> {
    let mut reporter = Reporter::new(project);
    let missing = project.missing(store).len();
    if missing > 0 {
        reporter.problems.push(Problem {
            severity: Severity::Error,
            message: format!("{missing} {MISSING}: get them from the Mods view"),
            path: MANIFEST.into(),
            line: 0,
            column: 0,
        });
    }
    for key in project.manifest.mods.keys() {
        if !project.lock.files.contains_key(key) {
            let message = format!(
                "{} has no file in pack.lock: remove it, then add it again",
                reporter.name(key)
            );
            reporter.report(Severity::Error, key, message);
        }
    }
    for (key, file) in project.enabled() {
        if file.page().is_none() {
            let message = format!(
                "{} is only a local file: teammates have to get it from you",
                reporter.name(key)
            );
            reporter.report(Severity::Info, key, message);
        }
    }
    reporter.problems
}

/// Names differ between Fabric mods and their ports.
pub(crate) fn plain(id: &str) -> String {
    id.replace('-', "_")
}

pub(crate) fn mods(
    project: &Project,
    jars: &HashMap<String, Arc<Jar>>,
    side: Side,
) -> Vec<Problem> {
    let mut reporter = Reporter::new(project);
    let manifest = &project.manifest;
    let loader = manifest.loader;
    let enabled: Vec<(&String, &Arc<Jar>)> = project
        .enabled()
        .filter(|(_, file)| file.is_mod())
        .filter_map(|(key, file)| Some((key, jars.get(&file.sha512)?)))
        .collect();
    let is_complete = enabled.len() == project.enabled().filter(|(_, f)| f.is_mod()).count();
    let has_connector = loader == Loader::NeoForge
        && enabled.iter().any(|(_, jar)| {
            jar.mods
                .iter()
                .chain(&jar.nested)
                .any(|found| found.id == CONNECTOR)
        });

    // Mods with the metadata that the game will read.
    let mut running: Vec<(&String, &Mod)> = Vec::new();
    for (key, jar) in &enabled {
        let native: Vec<&Mod> = jar.mods_for(loader).collect();
        if !native.is_empty() {
            running.extend(native.into_iter().map(|found| (*key, found)));
        } else if has_connector && jar.for_connector().next().is_some() {
            running.extend(jar.for_connector().map(|found| (*key, found)));
        } else if !jar.loaders.is_empty() {
            let message = format!(
                "{} is made for another loader than {loader}",
                reporter.name(key)
            );
            reporter.report(Severity::Error, key, message);
        }
    }

    let mut owners: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
    for (key, found) in &running {
        owners.entry(&found.id).or_default().push(key);
    }
    for (id, keys) in &owners {
        if let [_, others @ ..] = keys.as_slice()
            && let Some(other) = others.first()
        {
            let names: Vec<String> = keys
                .iter()
                .map(|key| project.lock.files[*key].file_name().to_owned())
                .collect();
            reporter.report(
                Severity::Error,
                other,
                format!("The mod {id} is there twice: {}", names.join(", ")),
            );
        }
    }

    let mut present: HashMap<String, Vec<&str>> = HashMap::new();
    let nested = enabled.iter().flat_map(|(_, jar)| {
        jar.nested.iter().filter(|found| {
            loader.runs().contains(&found.loader) || has_connector && found.loader == Loader::Fabric
        })
    });
    for found in running.iter().map(|(_, found)| *found).chain(nested) {
        for id in std::iter::once(&found.id).chain(&found.also_known_as) {
            present.entry(plain(id)).or_default().push(&found.version);
        }
    }
    present.insert("minecraft".into(), vec![&manifest.minecraft]);
    match loader {
        // NeoForge for 1.21.1 also runs what was made for 1.21.
        Loader::NeoForge if manifest.minecraft == "1.21.1" => {
            present.insert("minecraft".into(), vec!["1.21.1", "1.21"]);
            present.insert(
                "neoforge".into(),
                vec![&manifest.loader_version, "21.0.166"],
            )
        }
        Loader::NeoForge => present.insert("neoforge".into(), vec![&manifest.loader_version]),
        Loader::Fabric => present.insert("fabricloader".into(), vec![&manifest.loader_version]),
        Loader::Forge => present.insert("forge".into(), vec![&manifest.loader_version]),
        Loader::Quilt => {
            // Quilt says which version of Fabric's loader it stands for, but only once started.
            present.insert("fabricloader".into(), vec!["any"]);
            present.insert("quilt_loader".into(), vec![&manifest.loader_version])
        }
    };

    let disabled: HashSet<String> = project
        .lock
        .files
        .iter()
        .filter(|(key, _)| !project.is_enabled(key))
        .filter_map(|(_, file)| jars.get(&file.sha512))
        .flat_map(|jar| jar.mods.iter().map(|found| plain(&found.id)))
        .collect();

    for (key, found) in &running {
        // Fabric mods run by Connector: versions and names are only indicative.
        let foreign = !loader.runs().contains(&found.loader);
        for dependency in &found.dependencies {
            let id = plain(&dependency.id);
            if matches!(id.as_str(), "java" | "fabricloader" if loader == Loader::NeoForge)
                || id == "java"
                || foreign && (id.starts_with("fabric") || id == "minecraft")
                || dependency.side != Side::Both && dependency.side != side
            {
                continue;
            }
            let versions = present.get(&id);
            let accepted = |versions: &[&str]| {
                versions.iter().any(|installed| {
                    // Some mods forget to fill in their version.
                    !installed.starts_with(|c: char| c.is_ascii_digit())
                        || version::accepts(found.loader, &dependency.range, installed)
                })
            };
            let name = &found.name;
            let wanted = match dependency.range.trim() {
                "" | "*" => String::new(),
                range => format!(" {range}"),
            };
            match (dependency.kind, versions) {
                (Kind::Required, None) => {
                    let (severity, state) = if disabled.contains(&id) {
                        (Severity::Error, "disabled")
                    } else if is_complete {
                        (Severity::Error, "missing")
                    } else {
                        // It may be inside one of the files to get.
                        (Severity::Warning, "missing or not on this computer yet")
                    };
                    reporter.report(
                        severity,
                        key,
                        format!(
                            "{name} requires {}{wanted}, which is {state}",
                            dependency.id
                        ),
                    );
                }
                (Kind::Required | Kind::Optional, Some(versions)) if !accepted(versions) => {
                    let severity = if foreign {
                        Severity::Warning
                    } else {
                        Severity::Error
                    };
                    reporter.report(
                        severity,
                        key,
                        format!(
                            "{name} requires {}{wanted}, but the pack has {}",
                            dependency.id, versions[0]
                        ),
                    );
                }
                (Kind::Incompatible, Some(versions)) if accepted(versions) => {
                    reporter.report(
                        Severity::Error,
                        key,
                        format!("{name} does not work with {}{wanted}", dependency.id),
                    );
                }
                _ => {}
            }
        }
    }
    reporter.problems
}

fn syntax(project: &Project) -> Vec<Problem> {
    let content = project.content();
    files(&content)
        .par_iter()
        // Shaders only look like the format of their extension.
        .filter(|path| !path.ends_with("jsconfig.json") && !path.starts_with("shaderpacks/"))
        .filter_map(|path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            let error = edit::invalid(name, &fs::read(content.join(path)).ok()?)?;
            // The game itself only accepts strict JSON in data and resource packs.
            let strict = path.starts_with("kubejs/data/") || path.starts_with("kubejs/assets/");
            Some(Problem {
                severity: match (error.harmless, strict) {
                    (true, false) => Severity::Info,
                    (true, true) => Severity::Warning,
                    (false, _) => Severity::Error,
                },
                message: error.message,
                path: format!("content/{path}"),
                line: error.line,
                column: error.column,
            })
        })
        .collect()
}
