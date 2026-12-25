//! Differences applied to the pack for one platform or one public, without a copy of it.
//!
//! The result of a variant is written in `.ide/variants`, as a project like any other:
//! it can be opened, launched, checked and exported. What is changed there is brought
//! back as differences.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    edit::{self, Content, Document, join_key, split_key},
    jar::Inspector,
    launcher::Launcher,
    mods,
    pack::{Lock, Manifest, Side, slug},
    paths,
    problems::{self, Problem, Severity},
    project::{LOCK, MANIFEST, Project, RULES, files},
    run::{self, Instance},
    store::Store,
};

pub const FOLDER: &str = "variants";
const FILE: &str = "variant.toml";
/// State of the result when it was last written, to recognize what was changed since.
const LAST: &str = ".ide/last";

/// Paths are inside the project: `pack.toml` or `content/config/a.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Variant {
    /// Files left out.
    pub removed: BTreeSet<String>,
    /// Keys left out, by file.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub without: BTreeMap<String, BTreeSet<String>>,
    /// Values replaced or added, by file.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, BTreeMap<String, toml::Value>>,
}

fn folder(project: &Project, name: &str) -> Result<PathBuf> {
    if name.is_empty() || slug(name) != name {
        bail!("Variant names only have lowercase letters, digits and dashes");
    }
    Ok(project.root.join(FOLDER).join(name))
}

pub fn list(project: &Project) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(project.root.join(FOLDER))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join(FILE).is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| slug(name) == *name)
        .collect();
    names.sort();
    names
}

/// Returns the name given to the variant.
pub fn create(project: &Project, wanted: &str) -> Result<String> {
    let name = slug(wanted);
    let folder = folder(project, &name)?;
    if folder.join(FILE).exists() {
        bail!("The variant {name} already exists");
    }
    Variant::default().save(&folder)?;
    Ok(name)
}

/// Deletes the differences, with the folder of the result and its instance.
pub fn delete(project: &Project, name: &str, launcher: Option<&Launcher>) -> Result<()> {
    let result = result_folder(project, name);
    let instance = Project::open(&result)
        .ok()
        .and_then(|result| Instance::find(&result, launcher?));
    if let Some(instance) = &instance {
        if run::running(&instance.folder).is_some() {
            bail!("Close the game first");
        }
        fs::remove_dir_all(&instance.folder).context("The instance cannot be deleted")?;
    }
    fs::remove_dir_all(folder(project, name)?)?;
    if result.exists() {
        fs::remove_dir_all(result)?;
    }
    Ok(())
}

fn result_folder(project: &Project, name: &str) -> PathBuf {
    project.state().join(FOLDER).join(name)
}

fn to_toml(value: &Value) -> Option<toml::Value> {
    toml::Value::try_from(value).ok()
}

fn to_json(value: &toml::Value) -> Value {
    match value {
        // `serde` would describe a date as a table.
        toml::Value::Datetime(date) => Value::String(date.to_string()),
        value => serde_json::to_value(value).unwrap_or_default(),
    }
}

impl Variant {
    pub fn load(project: &Project, name: &str) -> Result<Self> {
        let path = folder(project, name)?.join(FILE);
        let text = fs::read_to_string(&path)
            .with_context(|| format!("There is no variant named {name}"))?;
        let variant: Self =
            toml::from_str(&text).with_context(|| format!("{FOLDER}/{name}/{FILE}"))?;
        for path in variant.removed.iter().chain(variant.keys.keys()) {
            paths::safe(path)?;
        }
        Ok(variant)
    }

    fn save(&self, folder: &Path) -> Result<()> {
        let header = "# What this variant changes in the pack.\n";
        let path = folder.join(FILE);
        let fresh = toml::to_string_pretty(self)?;
        let text = fs::read_to_string(&path)
            .ok()
            .and_then(|old| crate::pack::updated(&old, &fresh))
            .filter(|text| toml::from_str::<Self>(text).is_ok_and(|read| read == *self))
            .unwrap_or_else(|| format!("{header}{fresh}"));
        paths::write(&path, text)
    }

    fn forget(&mut self, path: &str) {
        self.removed.remove(path);
        self.without.remove(path);
        self.keys.remove(path);
    }

    /// Applies the keys to a config, whose comments are kept.
    fn apply(&self, path: &str, bytes: Vec<u8>) -> Result<Vec<u8>> {
        let (set, without) = (self.keys.get(path), self.without.get(path));
        if set.is_none() && without.is_none() {
            return Ok(bytes);
        }
        let failure = || format!("{path} cannot be changed key by key");
        let text = String::from_utf8(bytes).with_context(failure)?;
        let mut document = Document::parse(path, &text).with_context(failure)?;
        for key in without.into_iter().flatten() {
            // Already gone from the base.
            let _ = document.remove(&split_key(key));
        }
        for (key, value) in set.into_iter().flatten() {
            document
                .set(&split_key(key), &to_json(value))
                .with_context(|| format!("{path}: {key} cannot be set"))?;
        }
        Ok(document.text().as_bytes().to_vec())
    }

    fn apply_manifest(&self, base: &Manifest) -> Result<Manifest> {
        let mut table = toml::Table::try_from(base)?;
        for key in self.without.get(MANIFEST).into_iter().flatten() {
            let path = split_key(key);
            let Some((last, parents)) = path.split_last() else {
                continue;
            };
            let parent = parents.iter().try_fold(&mut table, |table, name| {
                table.get_mut(name).and_then(toml::Value::as_table_mut)
            });
            if let Some(parent) = parent {
                parent.remove(last);
            }
        }
        for (key, value) in self.keys.get(MANIFEST).into_iter().flatten() {
            let path = split_key(key);
            let Some((last, parents)) = path.split_last() else {
                continue;
            };
            // A mod that left the base must not come back without its name.
            if let [mods, key] = parents
                && mods == "mods"
                && last != "name"
                && !base.mods.contains_key(key)
                && !self.adds_mod(key)
            {
                continue;
            }
            let mut parent = &mut table;
            for name in parents {
                parent = parent
                    .entry(name.clone())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                    .as_table_mut()
                    .with_context(|| format!("{MANIFEST}: {key} cannot be set"))?;
            }
            parent.insert(last.clone(), value.clone());
        }
        table
            .try_into()
            .context("The differences of the variant do not fit pack.toml")
    }

    fn adds_mod(&self, key: &str) -> bool {
        let name = join_key(&["mods".into(), key.to_owned(), "name".into()]);
        self.keys
            .get(MANIFEST)
            .is_some_and(|keys| keys.contains_key(&name))
    }
}

/// Everything that makes the result of a variant, by path inside the project.
struct Built {
    manifest: Manifest,
    lock: Lock,
    content: BTreeMap<String, Vec<u8>>,
}

fn build(project: &Project, name: &str, variant: &Variant) -> Result<Built> {
    let folder = folder(project, name)?;
    let manifest = variant.apply_manifest(&project.manifest)?;
    let mut lock = project.lock.clone();
    lock.files.extend(Lock::load(&folder.join(LOCK))?.files);
    lock.files.retain(|key, _| manifest.mods.contains_key(key));

    let mut content = BTreeMap::new();
    let replaced = folder.join("content");
    for path in files(&replaced) {
        content.insert(format!("content/{path}"), fs::read(replaced.join(&path))?);
    }
    for path in files(&project.content()) {
        let full = format!("content/{path}");
        if variant.removed.contains(&full) || content.contains_key(&full) {
            continue;
        }
        let bytes = fs::read(project.content().join(&path))?;
        let bytes = variant.apply(&full, bytes)?;
        content.insert(full, bytes);
    }
    Ok(Built {
        manifest,
        lock,
        content,
    })
}

/// The result of a variant, brought up to date, as a project. What was changed in it
/// is first brought back.
pub fn open(project: &Project, name: &str) -> Result<Project> {
    capture(project, name)?;
    let variant = Variant::load(project, name)?;
    let built = build(project, name, &variant)?;
    let root = result_folder(project, name);
    let last = root.join(LAST);
    fs::create_dir_all(root.join("content"))?;

    for (path, bytes) in &built.content {
        let target = root.join(paths::safe(path)?);
        let is_same = |bytes: &[u8]| fs::read(&target).is_ok_and(|now| now == bytes);
        // A file changed there keeps its comments when only its values were brought back.
        let is_equivalent = || {
            edit::is_structured(path)
                && fs::read(&target).is_ok_and(|now| edit::same(path, &now, bytes))
        };
        if !is_same(bytes) && !is_equivalent() {
            paths::write(&target, bytes)?;
        }
    }
    for path in files(&root.join("content")) {
        if !built.content.contains_key(&format!("content/{path}")) {
            fs::remove_file(root.join("content").join(path))?;
        }
    }
    let rules = fs::read(project.root.join(RULES)).unwrap_or_default();
    if fs::read(root.join(RULES)).ok().as_deref() != Some(&rules) {
        paths::write(&root.join(RULES), rules)?;
    }

    let mut result = Project {
        manifest: built.manifest,
        lock: built.lock,
        rules: project.rules.clone(),
        local: toml::from_str(
            &fs::read_to_string(root.join(".ide/local.toml")).unwrap_or_default(),
        )
        .unwrap_or_default(),
        root: root.canonicalize()?,
    };
    result.save()?;
    result.local.prism.clone_from(&project.local.prism);
    result.local.variant = Some(name.to_owned());
    result.save_local()?;
    remember(&root, &last)?;
    Ok(result)
}

fn shared_files(root: &Path) -> Vec<String> {
    let content = files(&root.join("content"));
    let content = content.into_iter().map(|path| format!("content/{path}"));
    [MANIFEST, LOCK, RULES]
        .into_iter()
        .map(str::to_owned)
        .chain(content)
        .collect()
}

fn remember(root: &Path, last: &Path) -> Result<()> {
    let wanted = shared_files(root);
    for path in &wanted {
        let bytes = fs::read(root.join(path)).unwrap_or_default();
        if fs::read(last.join(path)).ok().as_ref() != Some(&bytes) {
            paths::write(&last.join(path), bytes)?;
        }
    }
    for path in files(last) {
        if !wanted.contains(&path) {
            fs::remove_file(last.join(path))?;
        }
    }
    Ok(())
}

/// The project that a result was made from.
pub fn base(result: &Project) -> Result<Project> {
    let name = result.local.variant.as_ref();
    name.context("This project is not the result of a variant")?;
    let root = result.root.ancestors().nth(3).context("no base project")?;
    Project::open(root)
}

/// Turns what was changed in the result into differences. Returns whether there were any.
pub fn capture(project: &Project, name: &str) -> Result<bool> {
    let root = result_folder(project, name);
    let last = root.join(LAST);
    if !last.is_dir() {
        return Ok(false);
    }
    let folder = folder(project, name)?;
    let mut variant = Variant::load(project, name)?;
    let mut lock = Lock::load(&folder.join(LOCK))?;
    let before = (variant.clone(), lock.clone());
    let mut changed = false;

    let paths: BTreeSet<String> = shared_files(&root)
        .into_iter()
        .chain(files(&last))
        .collect();
    for path in &paths {
        let (old, new) = (
            fs::read(last.join(path)).ok(),
            fs::read(root.join(path)).ok(),
        );
        if old == new {
            continue;
        }
        match path.as_str() {
            // Shared with the base: what a game writes by itself is the same everywhere.
            RULES => {
                if let Some(rules) = new {
                    paths::write(&project.root.join(RULES), rules)?;
                }
            }
            MANIFEST | LOCK => {}
            _ => capture_file(project, &folder, &mut variant, path, old, new)?,
        }
        changed = true;
    }
    if changed {
        capture_pack(project, &mut variant, &mut lock, &root, &last)?;
        if (&variant, &lock) != (&before.0, &before.1) {
            variant.save(&folder)?;
            if lock.files.is_empty() {
                let _ = fs::remove_file(folder.join(LOCK));
            } else {
                lock.save(&folder.join(LOCK))?;
            }
        }
        remember(&root, &last)?;
    }
    Ok(changed)
}

fn capture_file(
    project: &Project,
    folder: &Path,
    variant: &mut Variant,
    path: &str,
    old: Option<Vec<u8>>,
    new: Option<Vec<u8>>,
) -> Result<()> {
    let base = fs::read(project.root.join(paths::safe(path)?)).ok();
    let replacement = folder.join(paths::safe(path)?);
    let Some(new) = new else {
        variant.forget(path);
        let _ = fs::remove_file(&replacement);
        if base.is_some() {
            variant.removed.insert(path.to_owned());
        }
        return Ok(());
    };
    if base.as_ref() == Some(&new) {
        variant.forget(path);
        let _ = fs::remove_file(&replacement);
        return Ok(());
    }
    if let (Some(base), Some(old)) = (&base, &old)
        && !replacement.exists()
        && let Some(keys) = by_key(variant, path, base, old, &new)
    {
        *variant = keys;
        return Ok(());
    }
    variant.forget(path);
    paths::write(&replacement, new)
}

/// The variant with the changed values of one file, when they are enough to tell it.
fn by_key(variant: &Variant, path: &str, base: &[u8], old: &[u8], new: &[u8]) -> Option<Variant> {
    let changed = edit::changed_keys(path, old, new)?;
    let (Content::Values(base_values), Content::Values(values)) =
        (edit::read(path, base), edit::read(path, new))
    else {
        return None;
    };
    let mut variant = variant.clone();
    set_keys(&mut variant, path, &changed, &base_values, &values)?;
    let result = variant.apply(path, base.to_vec()).ok()?;
    edit::same(path, &result, new).then_some(variant)
}

fn set_keys(
    variant: &mut Variant,
    path: &str,
    changed: &BTreeSet<Vec<String>>,
    base: &edit::Values,
    new: &edit::Values,
) -> Option<()> {
    let mut set = variant.keys.remove(path).unwrap_or_default();
    let mut without = variant.without.remove(path).unwrap_or_default();
    for key in changed {
        let name = join_key(key);
        set.remove(&name);
        without.remove(&name);
        match (base.get(key), new.get(key)) {
            (base, new) if base == new => {}
            (_, Some(value)) => {
                set.insert(name, to_toml(value)?);
            }
            (_, None) => {
                without.insert(name);
            }
        }
    }
    if !set.is_empty() {
        variant.keys.insert(path.to_owned(), set);
    }
    if !without.is_empty() {
        variant.without.insert(path.to_owned(), without);
    }
    Some(())
}

fn capture_pack(
    project: &Project,
    variant: &mut Variant,
    lock: &mut Lock,
    root: &Path,
    last: &Path,
) -> Result<()> {
    let load = |folder: &Path| {
        anyhow::Ok((
            Manifest::load(&folder.join(MANIFEST))?,
            Lock::load(&folder.join(LOCK))?,
        ))
    };
    let ((old, old_lock), (new, new_lock)) = (load(last)?, load(root)?);
    let values = |manifest: &Manifest| -> Result<edit::Values> {
        match edit::read(MANIFEST, toml::to_string(manifest)?.as_bytes()) {
            Content::Values(values) => Ok(values),
            _ => bail!("pack.toml cannot be read"),
        }
    };
    let (old_values, new_values) = (values(&old)?, values(&new)?);
    let removed: Vec<&String> = old
        .mods
        .keys()
        .filter(|key| !new.mods.contains_key(*key))
        .collect();
    let in_removed = |path: &[String]| matches!(path, [mods, key, ..] if mods == "mods" && removed.contains(&key));
    let changed: BTreeSet<Vec<String>> = old_values
        .keys()
        .chain(new_values.keys())
        .filter(|key| old_values.get(*key) != new_values.get(*key) && !in_removed(key))
        .cloned()
        .collect();
    let base = values(&project.manifest)?;
    set_keys(variant, MANIFEST, &changed, &base, &new_values)
        .context("pack.toml holds a value that a variant cannot change")?;
    for key in &removed {
        let name = join_key(&["mods".into(), (*key).clone()]);
        if let Some(set) = variant.keys.get_mut(MANIFEST) {
            set.retain(|path, _| !in_removed(&split_key(path)));
        }
        if project.manifest.mods.contains_key(*key) {
            variant
                .without
                .entry(MANIFEST.into())
                .or_default()
                .insert(name);
        }
    }
    // Back in the list after having been left out.
    if let Some(without) = variant.without.get_mut(MANIFEST) {
        let is_back = |name: &String| {
            let path = split_key(name);
            matches!(path.as_slice(), [mods, key] if mods == "mods" && new.mods.contains_key(key))
        };
        without.retain(|name| !is_back(name));
    }
    variant.keys.retain(|_, set| !set.is_empty());
    variant.without.retain(|_, set| !set.is_empty());

    for (key, file) in &new_lock.files {
        if old_lock.files.get(key) == Some(file) {
            continue;
        }
        if project.lock.files.get(key) == Some(file) {
            lock.files.remove(key);
        } else {
            lock.files.insert(key.clone(), file.clone());
        }
    }
    lock.files.retain(|key, _| new_lock.files.contains_key(key));
    Ok(())
}

/// Leaves mods of the pack out of the variant, or takes them back.
pub fn leave_out(project: &Project, name: &str, keys: &[String], out: bool) -> Result<()> {
    if let Some(unknown) = keys
        .iter()
        .find(|key| !project.manifest.mods.contains_key(*key))
    {
        bail!("no mod named {unknown}");
    }
    let mut result = open(project, name)?;
    for key in keys {
        if let Some(entry) = result.manifest.mods.get_mut(key) {
            entry.disabled = out;
        }
    }
    result.save()?;
    capture(project, name)?;
    Ok(())
}

/// The differences, in words.
pub fn describe(project: &Project, name: &str) -> Result<Vec<String>> {
    let variant = Variant::load(project, name)?;
    let folder = folder(project, name)?;
    let result = variant.apply_manifest(&project.manifest)?;
    let lock = Lock::load(&folder.join(LOCK))?;
    let short = |path: &str| path.trim_start_matches("content/").to_owned();
    let mut lines = Vec::new();
    let keys: BTreeSet<&String> = project
        .manifest
        .mods
        .keys()
        .chain(result.mods.keys())
        .collect();
    for key in keys {
        match (project.manifest.mods.get(key), result.mods.get(key)) {
            (Some(entry), None) => lines.push(format!("{} left out", entry.name)),
            (None, Some(entry)) => lines.push(format!("{} added", entry.name)),
            (Some(old), Some(new)) => {
                match (old.disabled, new.disabled) {
                    (false, true) => lines.push(format!("{} left out", new.name)),
                    (true, false) => lines.push(format!("{} added", new.name)),
                    _ => {}
                }
                if let Some(file) = lock.files.get(key) {
                    lines.push(format!("{} replaced by {}", new.name, file.file_name()));
                }
            }
            (None, None) => {}
        }
    }
    for (key, value) in variant.keys.get(MANIFEST).into_iter().flatten() {
        if !key.starts_with("mods.") {
            lines.push(format!("{key} set to {value}"));
        }
    }
    for (path, keys) in variant.keys.iter().filter(|(path, _)| *path != MANIFEST) {
        let path = short(path);
        lines.extend(
            keys.iter()
                .map(|(key, value)| format!("{path}: {key} set to {value}")),
        );
    }
    for (path, keys) in variant.without.iter().filter(|(path, _)| *path != MANIFEST) {
        let path = short(path);
        lines.extend(keys.iter().map(|key| format!("{path}: {key} left out")));
    }
    for path in files(&folder.join("content")) {
        let is_new = !project.content().join(&path).exists();
        lines.push(format!(
            "{path} {}",
            if is_new { "added" } else { "replaced" }
        ));
    }
    lines.extend(
        variant
            .removed
            .iter()
            .map(|path| format!("{} left out", short(path))),
    );
    Ok(lines)
}

/// The pack with the mods of a variant. Its content is the one of the pack.
fn with_mods(project: &Project, name: &str) -> Result<Project> {
    let mut lock = project.lock.clone();
    let own = Lock::load(&folder(project, name)?.join(LOCK))?;
    lock.files.extend(own.files);
    Ok(Project {
        manifest: Variant::load(project, name)?.apply_manifest(&project.manifest)?,
        lock,
        ..project.clone()
    })
}

/// Problems that the variants add to those of the pack.
pub fn check(project: &Project, store: &Store, inspector: &Inspector) -> Vec<Problem> {
    let mut found = stale(project);
    let names = list(project);
    if names.is_empty() {
        return found;
    }
    let key = |problem: &Problem| (problem.severity, problem.message.clone());
    let jars = mods::inspect(project, store, inspector);
    let known: BTreeSet<_> = problems::mods(project, &jars, Side::Client)
        .iter()
        .map(key)
        .collect();
    for name in names {
        let Ok(variant) = with_mods(project, &name) else {
            continue;
        };
        let jars = mods::inspect(&variant, store, inspector);
        let own = problems::mods(&variant, &jars, Side::Client);
        found.extend(
            own.into_iter()
                .filter(|p| !known.contains(&key(p)))
                .map(|p| Problem {
                    message: format!("In the variant {name}: {}", p.message),
                    path: format!("{FOLDER}/{name}/{FILE}"),
                    line: 0,
                    column: 0,
                    ..p
                }),
        );
    }
    found
}

/// Differences that no longer have anything to change in the pack.
fn stale(project: &Project) -> Vec<Problem> {
    let mut found = Vec::new();
    for name in list(project) {
        let mut report = |severity, message| {
            found.push(Problem {
                severity,
                message,
                path: format!("{FOLDER}/{name}/{FILE}"),
                line: 0,
                column: 0,
            });
        };
        let variant = match Variant::load(project, &name) {
            Ok(variant) => variant,
            Err(error) => {
                report(Severity::Error, format!("{error:#}"));
                continue;
            }
        };
        for path in &variant.removed {
            if !project.root.join(path).exists() {
                let message = format!("{path} is left out, but the pack no longer has it");
                report(Severity::Info, message);
            }
        }
        for (path, keys) in &variant.keys {
            if path == MANIFEST {
                let mut gone = BTreeSet::new();
                for key in keys.keys() {
                    if let [mods, key, ..] = split_key(key).as_slice()
                        && mods == "mods"
                        && !project.manifest.mods.contains_key(key)
                        && !variant.adds_mod(key)
                    {
                        gone.insert(key.clone());
                    }
                }
                for key in gone {
                    let message = format!("Changes the mod {key}, which the pack no longer has");
                    report(Severity::Warning, message);
                }
                continue;
            }
            let Ok(bytes) = fs::read(project.root.join(path)) else {
                let message = format!("Changes {path}, which the pack no longer has");
                report(Severity::Warning, message);
                continue;
            };
            if let Content::Values(values) = edit::read(path, &bytes) {
                for key in keys
                    .keys()
                    .filter(|key| !values.contains_key(&split_key(key)))
                {
                    let message = format!("Sets {key} in {path}, where the pack does not have it");
                    report(Severity::Info, message);
                }
            }
        }
    }
    found
}
