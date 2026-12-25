//! Plugins only do what they were allowed to.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

use grindstone_engine::{
    pack::{Lock, Manifest},
    plugin::{self, FieldKind, Kind, Plugin},
    project::{Project, Rules},
};
use serde_json::json;
use tempfile::TempDir;

struct World {
    _home: TempDir,
    address: String,
    received: Arc<Mutex<Vec<String>>>,
    /// The list of accepted plugins is one file.
    lock: Mutex<()>,
}

static WORLD: LazyLock<World> = LazyLock::new(|| {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let kept = received.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() <= 2 {
                    break;
                }
                if let Some(size) = line.to_lowercase().strip_prefix("content-length:") {
                    length = size.trim().parse().unwrap();
                }
                head += &line;
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let status = if head.contains("/moved") {
                "302 Found\r\nLocation: http://127.0.0.1:1/"
            } else {
                "200 OK"
            };
            kept.lock()
                .unwrap()
                .push(head + &String::from_utf8_lossy(&body));
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            )
            .unwrap();
        }
    });
    unsafe {
        std::env::set_var("GRINDSTONE_HOME", home.path().join("data"));
        std::env::set_var("GRINDSTONE_FILES", &address);
        std::env::set_var("GRINDSTONE_KEYCHAIN", home.path().join("keychain"));
    }
    World {
        _home: home,
        address,
        received,
        lock: Mutex::new(()),
    }
});

struct Pack {
    folder: TempDir,
    project: Project,
}

impl Pack {
    fn new() -> Self {
        LazyLock::force(&WORLD);
        let folder = tempfile::tempdir().unwrap();
        let manifest = Manifest {
            name: "My Pack".into(),
            version: "1.0".into(),
            minecraft: "1.21.1".into(),
            ..Manifest::default()
        };
        let root = folder.path().join("project");
        let project = Project::create(&root, manifest, Lock::default(), Rules::default()).unwrap();
        let pack = Self { folder, project };
        pack.write("config/a.json", "{\"a\": 1}\n");
        pack.write("kubejs/config/web_server.json", "{\"auth\": \"secret\"}\n");
        pack
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.project.content().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.project.content().join(path)).unwrap()
    }

    /// Installs and accepts a plugin made of one command.
    fn plugin(&self, id: &str, permissions: &str, code: &str) -> Plugin {
        let folder = self.folder.path().join(id);
        fs::create_dir_all(&folder).unwrap();
        let manifest = format!("id = \"{id}\"\napi = 1\npermissions = [{permissions}]\n");
        fs::write(folder.join("plugin.toml"), manifest).unwrap();
        let code = format!(
            "grindstone.command({{ id: \"run\", title: \"Run\", async run() {{ {code} }} }});"
        );
        fs::write(folder.join("main.js"), code).unwrap();
        accept(&folder)
    }

    fn run(&self, plugin: &Plugin) -> anyhow::Result<plugin::Outcome> {
        plugin.run(&self.project, Kind::Command, "run")
    }
}

fn accept(folder: &Path) -> Plugin {
    let _guard = WORLD.lock.lock().unwrap();
    let plugin = plugin::install(folder).unwrap();
    plugin.accept().unwrap();
    plugin
}

fn error(result: anyhow::Result<plugin::Outcome>) -> String {
    format!("{:#}", result.unwrap_err())
}

#[test]
fn permissions_are_enforced() {
    let pack = Pack::new();
    let address = &WORLD.address;
    for (id, permissions, code, expected) in [
        (
            "no-read",
            "",
            "grindstone.read(\"config/a.json\")".to_owned(),
            "did not ask for: Read",
        ),
        (
            "no-write",
            "\"project:read\"",
            "grindstone.write(\"config/a.json\", \"\")".into(),
            "did not ask for: Change",
        ),
        (
            "outside",
            "\"project:read\"",
            "grindstone.read(\"../pack.toml\")".into(),
            "unsafe path",
        ),
        (
            "personal",
            "\"project:read\"",
            "grindstone.read(\"kubejs/config/web_server.json\")".into(),
            "cannot be used by plugins",
        ),
        (
            "other-host",
            "\"network:example.com\"",
            "grindstone.fetch(\"https://example.org/\")".into(),
            "did not ask for: Exchange data with example.org",
        ),
        (
            "hidden-host",
            "\"network:example.com\"",
            "grindstone.fetch(\"https://example.com@example.org/\")".into(),
            "Only https",
        ),
        (
            "not-https",
            "\"network:example.com\"",
            "grindstone.fetch(\"http://example.com/\")".into(),
            "Only https",
        ),
        (
            "no-host-function",
            "\"project:read\"",
            "__host(\"read\", \"[]\")".into(),
            "__host",
        ),
        (
            "no-system",
            "",
            "const os = await import(\"os\"); os.exec([\"true\"])".into(),
            "os",
        ),
        (
            "unknown-secret",
            "",
            "grindstone.secret(\"token\")".into(),
            "no secret named token",
        ),
        (
            "eats-memory",
            "",
            "let a = \"x\"; for (;;) a += a;".into(),
            "",
        ),
    ] {
        let plugin = pack.plugin(id, permissions, &code);
        let found = error(pack.run(&plugin));
        assert!(found.contains(expected), "{id}: {found}");
    }

    let link = pack.project.content().join("config/link.txt");
    std::os::unix::fs::symlink("/etc/hostname", link).unwrap();
    let plugin = pack.plugin(
        "link",
        "\"project:read\"",
        "grindstone.read(\"config/link.txt\")",
    );
    assert!(error(pack.run(&plugin)).contains("is a link"));

    // Redirections could lead to another server.
    let code = format!("grindstone.log(grindstone.fetch(\"{address}moved\").status)");
    let plugin = pack.plugin("moved", "", &code);
    assert_eq!(pack.run(&plugin).unwrap().log, ["302"]);
}

#[test]
fn nothing_is_written_when_a_command_fails() {
    let pack = Pack::new();
    let permissions = "\"project:read\", \"project:write\"";
    let write = "grindstone.write(\"config/a.json\", \"new\"); \
                 grindstone.write(\"config/b/c.txt\", grindstone.read(\"config/a.json\"));";
    let plugin = pack.plugin(
        "fails",
        permissions,
        &format!("{write} throw new Error(\"no\")"),
    );
    assert!(error(pack.run(&plugin)).contains("no"));
    assert_eq!(pack.read("config/a.json"), "{\"a\": 1}\n");

    let plugin = pack.plugin("works", permissions, write);
    let outcome = pack.run(&plugin).unwrap();
    assert_eq!(outcome.changed, ["config/a.json", "config/b/c.txt"]);
    assert_eq!(pack.read("config/b/c.txt"), "new");
}

#[test]
fn a_changed_plugin_has_to_be_accepted_again() {
    let pack = Pack::new();
    let plugin = pack.plugin("changes", "", "grindstone.log(\"one\")");
    assert_eq!(pack.run(&plugin).unwrap().log, ["one"]);

    let installed = plugin::folder().join("changes/main.js");
    let code = fs::read_to_string(&installed).unwrap();
    fs::write(&installed, code.replace("\"one\"", "\"two\"")).unwrap();
    // What was read before the change still runs as it was.
    assert_eq!(pack.run(&plugin).unwrap().log, ["one"]);
    let changed = plugin::find("changes").unwrap();
    assert!(changed.has_changed() && !changed.is_accepted());
    assert!(error(pack.run(&changed)).contains("has to be accepted"));
    assert!(changed.extensions(&pack.project).unwrap().is_empty());

    let _guard = WORLD.lock.lock().unwrap();
    changed.accept().unwrap();
    assert_eq!(pack.run(&changed).unwrap().log, ["two"]);
    changed.uninstall().unwrap();
    assert!(!plugin::folder().join("changes").exists());
}

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/plugins")
        .join(name)
}

#[test]
fn the_examples_work() {
    let pack = Pack::new();
    pack.write("kubejs/server_scripts/a.js", "let a\n// TODO: remove a\n");
    pack.write(
        "kubejs/assets/a/lang/en_us.json",
        "{\"b\": \"B\", \"a\": \"A\"}",
    );
    let config = "{\"tracingDistance\": 128, \"tickCulling\": true, \"other\": [1]}";
    let plugin = accept(&example("script-tools"));
    let extensions = plugin.extensions(&pack.project).unwrap();
    let kinds: Vec<Kind> = extensions.iter().map(|known| known.kind).collect();
    assert_eq!(kinds, [Kind::Command, Kind::Check, Kind::View]);
    let view = extensions.last().unwrap();
    assert_eq!(view.file.as_deref(), Some("config/entityculling.json"));

    let problems = plugin.check(&pack.project, "todo").unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(
        (problems[0].path.as_str(), problems[0].line),
        ("content/kubejs/server_scripts/a.js", 1)
    );

    let outcome = plugin
        .run(&pack.project, Kind::Command, "sort-lang")
        .unwrap();
    assert_eq!(outcome.changed, ["kubejs/assets/a/lang/en_us.json"]);

    let fields = plugin.open(&pack.project, &view.id, config).unwrap();
    assert_eq!(
        (fields[0].kind, &fields[0].value),
        (FieldKind::Number, &json!(128))
    );
    let values = BTreeMap::from([("tracingDistance".to_owned(), json!(64))]);
    let text = plugin
        .save(&pack.project, &view.id, config, &values)
        .unwrap();
    let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        (&saved["tracingDistance"], &saved["other"]),
        (&json!(64), &json!([1]))
    );

    let plugin = accept(&example("discord-news"));
    assert!(plugin.secret("webhook").is_none());
    unsafe {
        std::env::set_var("DISCORD_NEWS_WEBHOOK", format!("{}webhook", WORLD.address));
    }
    let outcome = plugin
        .run(&pack.project, Kind::Command, "announce")
        .unwrap();
    assert_eq!(outcome.log, ["The message was sent"]);
    let received = WORLD.received.lock().unwrap();
    let sent = received
        .iter()
        .find(|text| text.contains("/webhook"))
        .unwrap();
    assert!(sent.contains("**My Pack 1.0** is available"), "{sent}");
}
