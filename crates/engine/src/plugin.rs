//! Extensions written in JavaScript. They run in an interpreter that can only do what the
//! functions given here allow, after the user has seen what a plugin asks for.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail};
use rquickjs::{CatchResultExt as _, Function, Object, Promise, Value as Js};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::{
    export, http,
    jar::Inspector,
    mods, paths,
    problems::{Problem, Severity},
    project::{Project, files, is_personal},
    rights::Target,
    secrets, side,
    store::Store,
};

const PRELUDE: &str = include_str!("plugin.js");
const MANIFEST: &str = "plugin.toml";
const MAIN: &str = "main.js";
/// Changes when plugins written for the previous one would stop working.
pub const API: u32 = 1;

const MEMORY: usize = 256 << 20;
const MAX_FILE: u64 = 16 << 20;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Permission {
    /// Files of the pack, except for the personal ones.
    Read,
    Write,
    /// Requests to one server.
    Network(String),
}

impl Permission {
    fn parse(text: &str) -> Result<Self> {
        match text {
            "project:read" => Ok(Self::Read),
            "project:write" => Ok(Self::Write),
            _ => {
                let host = text.strip_prefix("network:").unwrap_or_default();
                let is_plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
                let is_host = host.contains('.')
                    && host.chars().all(|c| is_plain(c) || ".-".contains(c))
                    && host.starts_with(is_plain)
                    && host.ends_with(is_plain);
                if !is_host {
                    bail!("{text:?} is not a permission");
                }
                Ok(Self::Network(host.to_owned()))
            }
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Read => "Read the files of the pack".into(),
            Self::Write => "Change the files of the pack".into(),
            Self::Network(host) => format!("Exchange data with {host}"),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Manifest {
    id: String,
    name: String,
    version: String,
    description: String,
    license: String,
    api: u32,
    permissions: Vec<String>,
    secrets: BTreeMap<String, String>,
}

/// What a plugin adds to the IDE.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Extension {
    pub kind: Kind,
    pub id: String,
    pub title: String,
    /// File that a view shows.
    #[serde(default)]
    pub file: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Started by the user.
    Command,
    /// Finds problems each time the files change.
    Check,
    /// Shows a file as a form.
    View,
    /// Sends the pack somewhere, when the user asks for it.
    Deployment,
}

impl Kind {
    fn id(self) -> &'static str {
        match self {
            Kind::Command => "command",
            Kind::Check => "check",
            Kind::View => "view",
            Kind::Deployment => "deployment",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub license: String,
    pub permissions: BTreeSet<Permission>,
    /// Names of the secrets it asks for, with what to show the user.
    pub secrets: BTreeMap<String, String>,
    folder: PathBuf,
    code: String,
    hash: String,
}

/// The versions of the plugins that the user accepted, by hash.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Accepted {
    plugins: BTreeMap<String, String>,
}

impl Accepted {
    fn path() -> PathBuf {
        paths::data().join("plugins.toml")
    }

    fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<()> {
        paths::write(&Self::path(), toml::to_string(self)?)
    }
}

pub fn folder() -> PathBuf {
    paths::data().join("plugins")
}

fn is_name(text: &str) -> bool {
    let is_plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    !text.is_empty() && text.len() <= 60 && text.chars().all(is_plain)
}

/// Reads a plugin. What runs later is what was read here, whatever happens to the files.
pub fn read(folder: &Path) -> Result<Plugin> {
    let text = |name: &str| {
        let path = folder.join(name);
        fs::read_to_string(&path).with_context(|| format!("{} cannot be read", path.display()))
    };
    let (manifest_text, code) = (text(MANIFEST)?, text(MAIN)?);
    let manifest: Manifest =
        toml::from_str(&manifest_text).with_context(|| format!("{MANIFEST} is not valid"))?;
    if !is_name(&manifest.id) {
        bail!("The id of a plugin only has small letters, digits and dashes");
    }
    if manifest.api != API {
        bail!(
            "{} is made for version {} of the plugins, and this IDE has version {API}",
            manifest.id,
            manifest.api
        );
    }
    if let Some(name) = manifest.secrets.keys().find(|name| !is_name(name)) {
        bail!("{name:?} is not a name for a secret");
    }
    let mut hash = Sha256::new();
    for text in [&manifest_text, &code] {
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text);
    }
    let permissions = manifest.permissions.iter();
    Ok(Plugin {
        name: match manifest.name.trim() {
            "" => manifest.id.clone(),
            name => name.to_owned(),
        },
        id: manifest.id,
        version: manifest.version,
        description: manifest.description,
        license: manifest.license,
        permissions: permissions
            .map(|text| Permission::parse(text))
            .collect::<Result<_>>()?,
        secrets: manifest.secrets,
        folder: folder.to_owned(),
        code,
        hash: hash.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    })
}

/// Every installed plugin, or why it cannot be used, by folder name.
pub fn installed() -> Vec<(String, Result<Plugin>)> {
    let entries = fs::read_dir(folder()).into_iter().flatten().flatten();
    let mut found: Vec<(String, Result<Plugin>)> = entries
        .filter(|entry| entry.path().is_dir())
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let plugin = read(&entry.path()).and_then(|plugin| {
                if plugin.id != name {
                    bail!("This folder must be named {}", plugin.id);
                }
                Ok(plugin)
            });
            (name, plugin)
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// Plugins that the user accepted as they are now.
pub fn active() -> Vec<Plugin> {
    let accepted = Accepted::load();
    installed()
        .into_iter()
        .filter_map(|(_, plugin)| plugin.ok())
        .filter(|plugin| accepted.plugins.get(&plugin.id) == Some(&plugin.hash))
        .collect()
}

/// Even one that is not accepted, which cannot run.
pub fn find(id: &str) -> Result<Plugin> {
    read(&folder().join(paths::safe(id)?)).with_context(|| format!("no plugin named {id}"))
}

/// Copies a plugin, which still has to be accepted.
pub fn install(from: &Path) -> Result<Plugin> {
    let plugin = read(from)?;
    let target = folder().join(&plugin.id);
    for name in [MANIFEST, MAIN] {
        paths::write(&target.join(name), fs::read(from.join(name))?)?;
    }
    read(&target)
}

impl Plugin {
    pub fn is_accepted(&self) -> bool {
        Accepted::load().plugins.get(&self.id) == Some(&self.hash)
    }

    /// Another version of the plugin was accepted.
    pub fn has_changed(&self) -> bool {
        let accepted = Accepted::load();
        let known = accepted.plugins.get(&self.id);
        known.is_some_and(|hash| *hash != self.hash)
    }

    pub fn accept(&self) -> Result<()> {
        let mut accepted = Accepted::load();
        accepted.plugins.insert(self.id.clone(), self.hash.clone());
        accepted.save()
    }

    pub fn refuse(&self) -> Result<()> {
        let mut accepted = Accepted::load();
        accepted.plugins.remove(&self.id);
        accepted.save()
    }

    pub fn uninstall(&self) -> Result<()> {
        self.refuse()?;
        for name in self.secrets.keys() {
            let _ = self.set_secret(name, "");
        }
        for name in [MANIFEST, MAIN] {
            fs::remove_file(self.folder.join(name))?;
        }
        // Anything else in there was not put by the IDE.
        let _ = fs::remove_dir(&self.folder);
        Ok(())
    }

    fn entry(&self, name: &str) -> String {
        format!("plugin/{}/{name}", self.id)
    }

    /// `MY_PLUGIN_TOKEN` for the secret `token` of `my-plugin`, where there is no keychain.
    fn variable(&self, name: &str) -> String {
        format!("{}_{name}", self.id)
            .to_uppercase()
            .replace('-', "_")
    }

    pub fn secret(&self, name: &str) -> Option<String> {
        self.secrets.get(name)?;
        std::env::var(self.variable(name))
            .ok()
            .or_else(|| secrets::load(&self.entry(name)))
    }

    /// An empty text forgets the current one.
    pub fn set_secret(&self, name: &str, text: &str) -> Result<()> {
        if !self.secrets.contains_key(name) {
            bail!("no secret named {name}");
        }
        secrets::store(&self.entry(name), text)
    }

    fn may(&self, permission: &Permission) -> Result<()> {
        if !self.permissions.contains(permission) {
            bail!("This plugin did not ask for: {}", permission.describe());
        }
        Ok(())
    }
}

/// What a run changed and said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub changed: Vec<String>,
    pub log: Vec<String>,
}

/// A field of the form that a view shows.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Field {
    pub key: String,
    pub label: String,
    #[serde(rename = "type", default)]
    pub kind: FieldKind,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    #[default]
    Text,
    Number,
    Boolean,
    Choice,
}

struct Host {
    plugin: Plugin,
    project: Project,
    /// Applied once everything succeeded.
    writes: BTreeMap<String, String>,
    log: Vec<String>,
    may_send: bool,
}

type Shared = Arc<Mutex<Host>>;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Request {
    method: Option<String>,
    headers: BTreeMap<String, String>,
    body: Option<Value>,
    /// Archive to send instead of a body.
    archive: Option<String>,
}

fn argument<T: DeserializeOwned>(values: &[Value], at: usize) -> Result<T> {
    let value = values.get(at).cloned().unwrap_or(Value::Null);
    serde_json::from_value(value).with_context(|| format!("wrong argument {}", at + 1))
}

impl Host {
    /// A file of the pack, by its path in the game folder.
    fn path(&self, path: &str) -> Result<PathBuf> {
        let safe = paths::safe(path)?;
        let is_hidden = path.split('/').any(|part| part.starts_with(".git"));
        if is_personal(path) || is_hidden {
            bail!("{path} cannot be used by plugins");
        }
        let root = self.project.content();
        // A link could lead anywhere.
        let mut current = root.clone();
        for part in safe.components() {
            current.push(part);
            if current.is_symlink() {
                bail!("{path} is a link");
            }
        }
        Ok(root.join(safe))
    }

    fn call(&mut self, name: &str, values: &[Value]) -> Result<Value> {
        match name {
            "log" => {
                if self.log.len() < 1_000 {
                    let line: String = argument(values, 0)?;
                    self.log.push(line.chars().take(2_000).collect());
                }
                Ok(Value::Null)
            }
            "pack" => {
                self.plugin.may(&Permission::Read)?;
                Ok(describe(&self.project))
            }
            "files" => {
                self.plugin.may(&Permission::Read)?;
                let start: String = argument(values, 0)?;
                let mut found: BTreeSet<String> = files(&self.project.content())
                    .into_iter()
                    .filter(|path| !is_personal(path))
                    .collect();
                found.extend(self.writes.keys().cloned());
                found.retain(|path| path.starts_with(&start));
                Ok(json!(found))
            }
            "read" => {
                self.plugin.may(&Permission::Read)?;
                let path: String = argument(values, 0)?;
                if let Some(text) = self.writes.get(&path) {
                    return Ok(json!(text));
                }
                let file = self.path(&path)?;
                if file.metadata().is_ok_and(|data| data.len() > MAX_FILE) {
                    bail!("{path} is too large");
                }
                match fs::read_to_string(file) {
                    Ok(text) => Ok(json!(text)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
                    Err(error) => Err(error).with_context(|| format!("{path} cannot be read")),
                }
            }
            "write" => {
                self.plugin.may(&Permission::Write)?;
                let (path, text): (String, String) = (argument(values, 0)?, argument(values, 1)?);
                self.path(&path)?;
                if text.len() as u64 > MAX_FILE {
                    bail!("{path} is too large");
                }
                self.writes.insert(path, text);
                Ok(Value::Null)
            }
            "secret" => {
                let name: String = argument(values, 0)?;
                let label = self.plugin.secrets.get(&name);
                let label = label.with_context(|| format!("no secret named {name}"))?;
                let secret = self.plugin.secret(&name);
                Ok(json!(secret.with_context(|| {
                    format!("“{label}” is missing: give it in the page of the plugins")
                })?))
            }
            "fetch" | "upload" => {
                let (url, request): (String, Request) =
                    (argument(values, 0)?, argument(values, 1)?);
                self.request(&url, request)
            }
            _ => bail!("no function named {name}"),
        }
    }

    fn request(&self, url: &str, request: Request) -> Result<Value> {
        let host = http::host(url).context("Only https addresses can be used")?;
        // Tests answer from this computer.
        let is_test = std::env::var("GRINDSTONE_FILES").is_ok_and(|base| url.starts_with(&base));
        if !is_test {
            self.plugin.may(&Permission::Network(host.to_owned()))?;
        }
        if !self.may_send {
            bail!("A check or a view cannot use the network");
        }
        let archive = match request.archive.as_deref() {
            Some(name) => {
                self.plugin.may(&Permission::Read)?;
                let target = Target::parse(name)
                    .with_context(|| format!("{name:?} is not a kind of archive"))?;
                Some(self.archive(target)?)
            }
            None => None,
        };
        let body = match (archive, request.body) {
            (Some(path), _) => http::Body::File(path),
            (None, Some(Value::String(text))) => http::Body::Text(text),
            (None, Some(value)) => http::Body::Text(value.to_string()),
            (None, None) => http::Body::Empty,
        };
        let method = request.method.unwrap_or_else(|| {
            let is_empty = matches!(body, http::Body::Empty);
            if is_empty { "GET" } else { "POST" }.into()
        });
        let headers: Vec<(&str, &str)> = request
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let (status, text) = http::exchange(&method, url, &headers, body)?;
        Ok(json!({ "status": status, "ok": (200..300).contains(&status), "text": text }))
    }

    fn archive(&self, target: Target) -> Result<PathBuf> {
        let (project, store, inspector) = (&self.project, Store::open(), Inspector::default());
        let jars = mods::inspect(project, &store, &inspector);
        let sides = side::detect(project, &store, &inspector, &jars);
        let review = export::Review::new(project, &store, &jars, &sides, target);
        if review.blocking() > 0 {
            bail!("Some mods may not be distributed this way: look at the page Publish");
        }
        let folder = export::folder(project);
        let built = export::build(project, &store, &sides, target, &folder, &crate::silent)?;
        Ok(built.path)
    }
}

/// What a plugin sees of the pack.
fn describe(project: &Project) -> Value {
    let manifest = &project.manifest;
    let mods: Vec<Value> = manifest
        .mods
        .iter()
        .filter_map(|(key, entry)| {
            let file = project.lock.files.get(key)?;
            Some(json!({
                "key": key,
                "name": entry.name,
                "file": file.path,
                "sha512": file.sha512,
                "disabled": entry.disabled,
                "optional": entry.optional,
                "note": entry.note,
                "page": file.page(),
            }))
        })
        .collect();
    json!({
        "name": manifest.name,
        "version": manifest.version,
        "minecraft": manifest.minecraft,
        "loader": manifest.loader.id(),
        "loaderVersion": manifest.loader_version,
        "mods": mods,
    })
}

/// Loads the plugin and calls one of its functions, or lists its extensions.
fn execute(
    host: &Shared,
    call: Option<(Kind, &str, &str, Value)>,
    limit: Duration,
) -> Result<Value> {
    let runtime = rquickjs::Runtime::new()?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(1 << 20);
    let end = Instant::now() + limit;
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > end)));
    let context = rquickjs::Context::full(&runtime)?;
    let code = host.lock().unwrap().plugin.code.clone();
    let shared = host.clone();
    context.with(|ctx| -> Result<Value> {
        let explain = |error: rquickjs::CaughtError| {
            if Instant::now() > end {
                return anyhow!("stopped after {} seconds", limit.as_secs());
            }
            anyhow!("{}", error.to_string().trim())
        };
        let native = move |name: String, values: String| -> String {
            let values: Vec<Value> = serde_json::from_str(&values).unwrap_or_default();
            let answer = match shared.lock().unwrap().call(&name, &values) {
                Ok(value) => json!({ "value": value }),
                Err(error) => json!({ "error": format!("{error:#}") }),
            };
            answer.to_string()
        };
        let native = Function::new(ctx.clone(), native)?;
        ctx.globals().set("__host", native)?;
        let own: Object = ctx.eval(PRELUDE).catch(&ctx).map_err(explain)?;
        ctx.eval::<Js, _>(code).catch(&ctx).map_err(explain)?;
        let answer: String = match call {
            None => {
                let list: Function = own.get("list")?;
                list.call(()).catch(&ctx).map_err(explain)?
            }
            Some((kind, id, step, values)) => {
                let run: Function = own.get("run")?;
                let promise: Promise = run
                    .call((kind.id(), id, step, values.to_string()))
                    .catch(&ctx)
                    .map_err(explain)?;
                promise.finish().catch(&ctx).map_err(explain)?
            }
        };
        Ok(serde_json::from_str(&answer)?)
    })
}

impl Plugin {
    fn host(&self, project: &Project, may_send: bool) -> Shared {
        Arc::new(Mutex::new(Host {
            plugin: self.clone(),
            project: project.clone(),
            writes: BTreeMap::new(),
            log: Vec::new(),
            may_send,
        }))
    }

    fn call<T: DeserializeOwned>(
        &self,
        host: &Shared,
        (kind, id, step): (Kind, &str, &str),
        values: Value,
        limit: Duration,
    ) -> Result<T> {
        if !self.is_accepted() {
            bail!("{} has to be accepted before it can run", self.name);
        }
        let answer = execute(host, Some((kind, id, step, values)), limit)
            .with_context(|| format!("The plugin {} failed", self.name))?;
        serde_json::from_value(answer)
            .with_context(|| format!("The plugin {} gave an unexpected answer", self.name))
    }

    /// Its code runs to know them, so that it must be accepted.
    pub fn extensions(&self, project: &Project) -> Result<Vec<Extension>> {
        if !self.is_accepted() {
            return Ok(Vec::new());
        }
        let list = execute(&self.host(project, false), None, Duration::from_secs(5))
            .with_context(|| format!("The plugin {} failed", self.name))?;
        Ok(serde_json::from_value(list)?)
    }

    /// Runs a command or a deployment, which can take a while.
    pub fn run(&self, project: &Project, kind: Kind, id: &str) -> Result<Outcome> {
        let host = self.host(project, true);
        let limit = Duration::from_secs(10 * 60);
        let _: Value = self.call(&host, (kind, id, "run"), json!([]), limit)?;
        finish(&host)
    }

    pub fn check(&self, project: &Project, id: &str) -> Result<Vec<Problem>> {
        #[derive(Deserialize)]
        struct Found {
            message: String,
            #[serde(default)]
            path: String,
            /// From 1.
            #[serde(default)]
            line: usize,
            #[serde(default)]
            severity: String,
        }
        let host = self.host(project, false);
        let limit = Duration::from_secs(10);
        let found: Option<Vec<Found>> =
            self.call(&host, (Kind::Check, id, "run"), json!([]), limit)?;
        let found = found.unwrap_or_default().into_iter().take(500);
        Ok(found
            .map(|found| Problem {
                severity: match found.severity.as_str() {
                    "error" => Severity::Error,
                    "info" => Severity::Info,
                    _ => Severity::Warning,
                },
                message: format!("{}: {}", self.name, found.message),
                path: match found.path.as_str() {
                    "" => "pack.toml".into(),
                    path => format!("content/{path}"),
                },
                line: found.line.saturating_sub(1),
                column: 0,
            })
            .collect())
    }

    /// Where a file that a view shows is on the disk.
    pub fn file(&self, project: &Project, path: &str) -> Result<PathBuf> {
        self.may(&Permission::Read)?;
        self.host(project, false).lock().unwrap().path(path)
    }

    /// Fields that a view shows for the text of its file.
    pub fn open(&self, project: &Project, id: &str, text: &str) -> Result<Vec<Field>> {
        let host = self.host(project, false);
        let limit = Duration::from_secs(10);
        self.call(&host, (Kind::View, id, "open"), json!([text]), limit)
    }

    /// The text of the file with what the user typed in the form.
    pub fn save(
        &self,
        project: &Project,
        id: &str,
        text: &str,
        values: &BTreeMap<String, Value>,
    ) -> Result<String> {
        self.may(&Permission::Write)?;
        let host = self.host(project, false);
        let limit = Duration::from_secs(10);
        let values = json!([text, values]);
        self.call(&host, (Kind::View, id, "save"), values, limit)
    }
}

fn finish(host: &Shared) -> Result<Outcome> {
    let host = host.lock().unwrap();
    let mut changed = Vec::new();
    for (path, text) in &host.writes {
        let target = host.path(path)?;
        if fs::read_to_string(&target).ok().as_deref() != Some(text) {
            paths::write(&target, text)?;
            changed.push(path.clone());
        }
    }
    Ok(Outcome {
        changed,
        log: host.log.clone(),
    })
}

/// Problems found by the plugins. One that fails is a problem by itself.
pub fn problems(project: &Project, plugins: &[(Plugin, Vec<Extension>)]) -> Vec<Problem> {
    let checks = plugins.iter().flat_map(|(plugin, extensions)| {
        let checks = extensions.iter().filter(|known| known.kind == Kind::Check);
        checks.map(move |check| (plugin, check))
    });
    checks
        .flat_map(|(plugin, check)| {
            plugin
                .check(project, &check.id)
                .unwrap_or_else(|error| vec![failure(&error)])
        })
        .collect()
}

pub fn failure(error: &anyhow::Error) -> Problem {
    Problem {
        severity: Severity::Warning,
        message: format!("{error:#}"),
        path: "pack.toml".into(),
        line: 0,
        column: 0,
    }
}
