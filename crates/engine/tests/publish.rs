//! Variants, archives and publication, without the network.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, atomic::AtomicBool},
    time::Duration,
};

use grindstone_engine::{
    archive, changelog, compat, deploy,
    export::{self, Review},
    git::Repository,
    github, import,
    jar::{Inspector, Jar},
    mods,
    pack::{CurseForge, Entry, File, Loader, Lock, Manifest, Modrinth, Side},
    project::{Project, Rules},
    publish::{self, Channel, Release},
    rights::{Target, Verdict},
    server,
    side::{self, Confidence, Found},
    silent,
    store::Store,
    summary, variant,
};
use serde_json::Value;
use tempfile::TempDir;

/// What the platforms received: address, headers and body.
type Received = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

struct World {
    _home: TempDir,
    received: Received,
}

static WORLD: LazyLock<World> = LazyLock::new(|| {
    let home = tempfile::tempdir().unwrap();
    let gitconfig = home.path().join("gitconfig");
    fs::write(
        &gitconfig,
        "[user]\nname = Test\nemail = test@example.com\n",
    )
    .unwrap();
    let (address, received) = platforms();
    unsafe {
        std::env::set_var("GRINDSTONE_HOME", home.path().join("data"));
        std::env::set_var("GRINDSTONE_MODRINTH", format!("{address}/v2"));
        std::env::set_var("GRINDSTONE_CURSEFORGE_UPLOAD", &address);
        std::env::set_var("GRINDSTONE_CURSEFORGE", format!("{address}/cf"));
        std::env::set_var("GRINDSTONE_GITHUB", format!("{address}/gh"));
        std::env::set_var("GRINDSTONE_FILES", format!("{address}/files/"));
        std::env::set_var("GRINDSTONE_KEYCHAIN", home.path().join("keychain"));
        std::env::set_var("GRINDSTONE_SSH", fake_ssh(home.path()));
        std::env::set_var("CURSEFORGE_API_KEY", "test-key");
        std::env::set_var("GITHUB_TOKEN", "test-github");
        std::env::set_var("MODRINTH_TOKEN", "test-modrinth");
        std::env::set_var("CURSEFORGE_UPLOAD_TOKEN", "test-curseforge");
        std::env::set_var("GIT_CONFIG_GLOBAL", gitconfig);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }
    World {
        _home: home,
        received,
    }
});

/// Runs the command here, in a folder that stands for the home of the server.
fn fake_ssh(home: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let (script, server) = (home.join("ssh"), home.join("server"));
    fs::create_dir_all(&server).unwrap();
    let text = format!(
        "#!/bin/sh\nfor last; do :; done\ncd {}\nexec sh -c \"$last\"\n",
        server.display()
    );
    fs::write(&script, text).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// Answers like Modrinth and CurseForge would.
fn platforms() -> (String, Received) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let received = Received::default();
    let kept = received.clone();
    let kept_address = address.clone();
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
            let path = head.split(' ').nth(1).unwrap().to_owned();
            let own = kept_address.clone();
            let remote = jar("remote", "MIT", None, None);
            let sha1 = |bytes: &[u8]| -> String {
                let digest = <sha1::Sha1 as sha1::Digest>::digest(bytes);
                digest.iter().map(|byte| format!("{byte:02x}")).collect()
            };
            let text;
            let answer = match path.as_str() {
                "/v2/project/my-pack" => {
                    r#"{"id": "AAAA", "slug": "my-pack", "title": "My pack", "description": "",
                        "project_type": "modpack"}"#
                }
                "/v2/version" => r#"{"id": "BBBB"}"#,
                "/api/game/versions" => {
                    r#"[{"id": 1, "name": "1.21.1"}, {"id": 2, "name": "NeoForge"},
                        {"id": 3, "name": "Fabric"}]"#
                }
                "/api/projects/42/upload-file" => r#"{"id": 77}"#,
                "/cf/mods/files" => {
                    text = format!(
                        r#"{{"data": [
                            {{"id": 20, "modId": 10, "fileName": "remote.jar",
                              "displayName": "", "fileDate": "", "releaseType": 1,
                              "downloadUrl": "{own}/files/remote.jar",
                              "hashes": [{{"value": "{}", "algo": 1}}]}},
                            {{"id": 21, "modId": 11, "fileName": "closed.jar",
                              "displayName": "", "fileDate": "", "releaseType": 1,
                              "downloadUrl": null, "hashes": []}}]}}"#,
                        sha1(&remote)
                    );
                    &text
                }
                "/cf/mods/10/files?gameVersion=1.21.1&modLoaderType=4&pageSize=50" => {
                    text = format!(
                        r#"{{"data": [{{"id": 22, "modId": 10, "fileName": "remote.jar",
                            "displayName": "Remote 2", "fileDate": "", "releaseType": 1,
                            "downloadUrl": "{own}/files/remote.jar",
                            "hashes": [{{"value": "{}", "algo": 1}}]}}]}}"#,
                        sha1(&remote)
                    );
                    &text
                }
                "/cf/mods/11/files?gameVersion=1.21.1&modLoaderType=4&pageSize=50" => {
                    r#"{"data": []}"#
                }
                "/cf/mods" => {
                    r#"{"data": [{"id": 10, "name": "Remote mod", "summary": "", "classId": 6},
                        {"id": 11, "name": "Closed mod", "summary": "", "classId": 6}]}"#
                }
                "/gh/repos/me/mod/releases/latest" => {
                    text = format!(
                        r#"{{"tag_name": "v2", "assets": [
                            {{"name": "remote-neoforge.jar", "size": {},
                              "browser_download_url": "{own}/files/remote.jar"}},
                            {{"name": "remote-fabric.jar", "size": 1,
                              "browser_download_url": "{own}/files/other.jar"}}]}}"#,
                        remote.len()
                    );
                    &text
                }
                "/gh/repos/me/pack/releases?per_page=100" => "[]",
                "/gh/repos/me/pack/releases" => {
                    text = format!(
                        r#"{{"tag_name": "v1.0", "html_url": "https://github.com/me/pack/x",
                            "upload_url": "{own}/gh/upload{{?name,label}}"}}"#
                    );
                    &text
                }
                "/gh/upload?name=my-pack-1.0.mrpack" => "{}",
                "/files/remote.jar" => {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        remote.len()
                    )
                    .unwrap();
                    stream.write_all(&remote).unwrap();
                    continue;
                }
                _ => "",
            };
            let status = if answer.is_empty() {
                "404 Not Found"
            } else {
                "200 OK"
            };
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
            // Kept first: a test may look as soon as it has the answer.
            kept.lock().unwrap().push((path, head, body));
            stream.write_all(answer.as_bytes()).unwrap();
        }
    });
    (address, received)
}

/// A class annotated with `@Mod(dist = …)`.
fn mod_class(side: &str) -> Vec<u8> {
    let texts = [
        "a/Main",
        "java/lang/Object",
        "RuntimeVisibleAnnotations",
        "Lnet/neoforged/fml/common/Mod;",
        "dist",
        "Lnet/neoforged/api/distmarker/Dist;",
        side,
    ];
    let mut class = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 65];
    let short = |number: usize| (number as u16).to_be_bytes();
    class.extend(short(texts.len() + 3));
    for text in texts {
        class.push(1);
        class.extend(short(text.len()));
        class.extend(text.as_bytes());
    }
    // Classes 8 and 9 are named by the first two texts.
    class.extend([7, 0, 1, 7, 0, 2]);
    // Flags, this class, its parent, no interface, field nor method, one attribute.
    class.extend([0, 0x21, 0, 8, 0, 9, 0, 0, 0, 0, 0, 0, 0, 1]);
    let annotation = [0, 1, 0, 4, 0, 1, 0, 5, b'[', 0, 1, b'e', 0, 6, 0, 7];
    class.extend([0, 3, 0, 0, 0, annotation.len() as u8]);
    class.extend(annotation);
    class
}

fn jar(id: &str, license: &str, needs: Option<&str>, side: Option<&str>) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    let mut text = format!(
        "license = \"{license}\"\n[[mods]]\nmodId = \"{id}\"\nversion = \"1.0\"\n\
         displayName = \"{id}\"\n"
    );
    if let Some(needed) = needs {
        text += &format!(
            "[[dependencies.{id}]]\nmodId = \"{needed}\"\ntype = \"required\"\n\
             versionRange = \"[1.0,)\"\n"
        );
    }
    zip.start_file("META-INF/neoforge.mods.toml", options)
        .unwrap();
    zip.write_all(text.as_bytes()).unwrap();
    if let Some(side) = side {
        zip.start_file("a/Main.class", options).unwrap();
        zip.write_all(&mod_class(side)).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

struct Pack {
    folder: TempDir,
    store: Store,
    inspector: Inspector,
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
            loader: Loader::NeoForge,
            loader_version: "21.1.228".into(),
            memory: 4096,
            ..Manifest::default()
        };
        let root = folder.path().join("project");
        let project = Project::create(&root, manifest, Lock::default(), Rules::default()).unwrap();
        let mut pack = Self {
            folder,
            store: Store::open(),
            inspector: Inspector::default(),
            project,
        };
        pack.add("base", &jar("base", "MIT", None, None));
        pack.add(
            "map",
            &jar("map", "All Rights Reserved", None, Some("CLIENT")),
        );
        pack.add("maptweaks", &jar("maptweaks", "MIT", Some("map"), None));
        pack.write(
            "config/base.toml",
            "# Speed\nspeed = 1\n\n# Size\nsize = 2\n",
        );
        pack.write("config/other.txt", "text\n");
        pack.write("kubejs/client_scripts/a.js", "// client\n");
        pack.write("kubejs/config/web_server.json", "{\"auth\": \"secret\"}\n");
        let repository = Repository::new(&root);
        repository.init().unwrap();
        repository.commit_all("Start").unwrap();
        pack
    }

    fn write(&self, path: &str, text: &str) {
        write(&self.project.content().join(path), text);
    }

    fn add(&mut self, key: &str, bytes: &[u8]) {
        let source = self.folder.path().join(format!("{key}.jar"));
        fs::write(&source, bytes).unwrap();
        let hashes = self.store.add(&source).unwrap();
        self.project.manifest.mods.insert(
            key.into(),
            Entry {
                name: key.into(),
                ..Entry::default()
            },
        );
        self.project.lock.files.insert(
            key.into(),
            File {
                path: format!("mods/{key}.jar"),
                size: hashes.size,
                sha1: hashes.sha1,
                sha512: hashes.sha512,
                ..File::default()
            },
        );
        self.project.save().unwrap();
    }

    fn sources(&mut self) {
        let base = self.project.lock.files.get_mut("base").unwrap();
        base.modrinth = Some(Modrinth {
            project: "P".into(),
            version: "V".into(),
            url: "https://cdn.modrinth.com/data/P/versions/V/base.jar".into(),
            side: None,
        });
        base.curseforge = Some(CurseForge {
            project: 10,
            file: 20,
        });
        self.project.save().unwrap();
    }

    fn jars(&self) -> HashMap<String, Arc<Jar>> {
        mods::inspect(&self.project, &self.store, &self.inspector)
    }

    fn sides(&self) -> BTreeMap<String, Found> {
        side::detect(&self.project, &self.store, &self.inspector, &self.jars())
    }

    fn build(&self, target: Target, folder: &str) -> PathBuf {
        let folder = self.folder.path().join(folder);
        export::build(
            &self.project,
            &self.store,
            &self.sides(),
            target,
            &folder,
            &silent,
        )
        .unwrap()
        .path
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn entries(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|at| {
            let mut file = archive.by_index(at).unwrap();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            (file.name().to_owned(), bytes)
        })
        .collect()
}

fn index(entries: &BTreeMap<String, Vec<u8>>, name: &str) -> Value {
    serde_json::from_slice(&entries[name]).unwrap()
}

#[test]
fn sides_come_from_the_code_and_from_what_is_required() {
    let mut pack = Pack::new();
    let sides = pack.sides();
    assert_eq!(
        (sides["map"].side, sides["map"].confidence),
        (Side::Client, Confidence::Likely)
    );
    assert_eq!(sides["maptweaks"].side, Side::Client);
    assert!(sides["maptweaks"].clues[0].contains("Requires map"));
    assert_eq!(
        (sides["base"].side, sides["base"].confidence),
        (Side::Both, Confidence::Unsure)
    );

    mods::decide(&mut pack.project, "map", |entry| {
        entry.side = Some(Side::Both)
    })
    .unwrap();
    let sides = pack.sides();
    assert_eq!(
        (sides["map"].side, sides["map"].confidence),
        (Side::Both, Confidence::Certain)
    );
    assert_eq!(sides["maptweaks"].side, Side::Both);
}

#[test]
fn archives_follow_the_format_of_each_platform() {
    let mut pack = Pack::new();
    pack.sources();
    let path = pack.build(Target::Modrinth, "a");
    assert_eq!(path.file_name().unwrap(), "my-pack-1.0.mrpack");
    let found = entries(&path);
    assert_eq!(
        found.keys().collect::<Vec<_>>(),
        [
            "client-overrides/mods/map.jar",
            "client-overrides/mods/maptweaks.jar",
            "modrinth.index.json",
            "overrides/config/base.toml",
            "overrides/config/other.txt",
            "overrides/kubejs/client_scripts/a.js",
        ]
    );
    let json = index(&found, "modrinth.index.json");
    assert_eq!(json["dependencies"]["neoforge"], "21.1.228");
    assert_eq!(json["files"][0]["path"], "mods/base.jar");
    assert_eq!(json["files"][0]["env"]["server"], "required");
    assert_eq!(json["files"].as_array().unwrap().len(), 1);

    let again = pack.build(Target::Modrinth, "b");
    assert_eq!(fs::read(&path).unwrap(), fs::read(again).unwrap());

    let found = entries(&pack.build(Target::CurseForge, "a"));
    let json = index(&found, "manifest.json");
    assert_eq!(
        json["minecraft"]["modLoaders"][0]["id"],
        "neoforge-21.1.228"
    );
    assert_eq!(json["files"][0]["projectID"], 10);
    assert!(found.contains_key("overrides/mods/map.jar"));
    assert!(!found.contains_key("overrides/mods/base.jar"));

    let found = entries(&pack.build(Target::Server, "a"));
    assert_eq!(
        found.keys().collect::<Vec<_>>(),
        [
            "README.txt",
            "config/base.toml",
            "config/other.txt",
            "mods/base.jar",
            "start.bat",
            "start.sh",
            "user_jvm_args.txt",
        ]
    );
}

fn import(archive: &Path, into: &Path) -> (Project, Vec<String>) {
    LazyLock::force(&WORLD);
    let store = Store::open();
    let source = archive::open(archive, &store, &silent).unwrap();
    let notes = source.notes.clone();
    let survey = import::survey(source);
    let created = import::create(&survey, into, &store, true, &silent).unwrap();
    (created.project, notes)
}

#[test]
fn an_archive_becomes_the_same_pack() {
    let mut pack = Pack::new();
    pack.sources();
    let sides = pack.sides();
    let path = pack.build(Target::Modrinth, "a");
    let (project, notes) = import(&path, &pack.folder.path().join("imported"));
    assert!(notes.is_empty(), "{notes:?}");
    let manifest = &project.manifest;
    assert_eq!(
        (manifest.name.as_str(), manifest.loader_version.as_str()),
        ("My Pack", "21.1.228")
    );
    let mut files = pack.project.lock.files.clone();
    // This format does not know the other platform.
    files.get_mut("base").unwrap().curseforge = None;
    assert_eq!(project.lock.files, files);
    assert_eq!(manifest.mods["map"].side, Some(Side::Client));
    assert_eq!(manifest.mods["base"].side, None);
    let again = side::detect(
        &project,
        &pack.store,
        &pack.inspector,
        &mods::inspect(&project, &pack.store, &pack.inspector),
    );
    for (key, found) in &sides {
        assert_eq!(again[key].side, found.side, "{key}");
    }
    let content = |project: &Project| grindstone_engine::project::files(&project.content());
    let mut expected = content(&pack.project);
    expected.retain(|path| path != "kubejs/config/web_server.json");
    assert_eq!(content(&project), expected);
    let imports = std::env::var_os("GRINDSTONE_HOME").unwrap();
    let left = fs::read_dir(Path::new(&imports).join("imports")).unwrap();
    // Other tests import at the same time.
    assert!(left.count() <= 1);
}

#[test]
fn a_curseforge_archive_is_completed_by_the_platform() {
    let mut pack = Pack::new();
    pack.sources();
    let base = pack.project.lock.files.get_mut("base").unwrap();
    base.modrinth = None;
    let closed = pack.project.lock.files.get_mut("map").unwrap();
    closed.curseforge = Some(CurseForge {
        project: 11,
        file: 21,
    });
    let path = pack.build(Target::CurseForge, "a");
    let (project, notes) = import(&path, &pack.folder.path().join("imported"));
    assert_eq!(project.manifest.mods["remote-mod"].name, "Remote mod");
    assert_eq!(project.lock.files["remote-mod"].path, "mods/remote.jar");
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].contains("Closed mod: only on the website"),
        "{notes:?}"
    );
}

#[test]
fn a_pack_moves_to_another_loader() {
    let mut pack = Pack::new();
    pack.sources();
    let files = &mut pack.project.lock.files;
    files.get_mut("base").unwrap().modrinth = None;
    files.get_mut("map").unwrap().curseforge = Some(CurseForge {
        project: 11,
        file: 21,
    });
    let cell = compat::check(&pack.project, Loader::Fabric, "1.21.1", true).unwrap();
    assert_eq!(cell.found.keys().collect::<Vec<_>>(), ["base"]);
    assert_eq!(
        (&cell.absent[..], &cell.unknown[..]),
        (&["map".to_owned()][..], &["maptweaks".to_owned()][..])
    );
    let mut change = |version: &str| {
        compat::change(
            &mut pack.project,
            &pack.store,
            &cell,
            version,
            true,
            &silent,
        )
    };
    assert!(change("1.0; rm").is_err());
    change("0.20.1").unwrap();
    let project = Project::open(&pack.project.root).unwrap();
    assert_eq!(project.manifest.loader, Loader::Fabric);
    assert_eq!(project.manifest.loader_version, "0.20.1");
    let base = &project.lock.files["base"];
    assert_eq!(base.curseforge.as_ref().unwrap().file, 22);
    assert!(pack.store.has(base));
    assert!(project.manifest.mods["map"].disabled);
    assert!(!project.manifest.mods["maptweaks"].disabled);
}

#[test]
fn an_archive_cannot_write_elsewhere() {
    LazyLock::force(&WORLD);
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.mrpack");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("modrinth.index.json", options).unwrap();
    zip.write_all(br#"{"files": [], "dependencies": {"minecraft": "1.21.1"}}"#)
        .unwrap();
    zip.start_file("overrides/../../evil.txt", options).unwrap();
    zip.write_all(b"evil").unwrap();
    zip.finish().unwrap();
    let error = archive::open(&path, &Store::open(), &silent).unwrap_err();
    assert!(error.to_string().contains("unsafe path"), "{error:#}");
}

#[test]
fn a_mod_comes_from_a_release_of_github() {
    let mut pack = Pack::new();
    let found = mods::search(&pack.project, "https://github.com/me/mod").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "remote-neoforge.jar");
    let added = mods::add(&mut pack.project, &pack.store, &found[0].source, &silent).unwrap();
    let file = &pack.project.lock.files[&added[0]];
    let source = file.github.as_ref().unwrap();
    assert_eq!(
        (source.repository.as_str(), source.release.as_str()),
        ("me/mod", "v2")
    );
    assert!(pack.store.has(file));
    assert!(mods::add(&mut pack.project, &pack.store, &found[0].source, &silent).is_err());
}

#[test]
fn a_release_of_github_waits_for_its_author() {
    let mut pack = Pack::new();
    let archive = pack.build(Target::Modrinth, "a");
    let release = Release {
        archive: &archive,
        server: None,
        changelog: "- New",
        channel: Channel::Beta,
        visible: false,
    };
    let send = |pack: &Pack| github::publish(&pack.project, &[&archive], &release, &silent);
    assert!(send(&pack).is_err());
    pack.project.manifest.publish.github = Some("me/pack".into());
    assert_eq!(send(&pack).unwrap(), "https://github.com/me/pack/x");
    let received = WORLD.received.lock().unwrap();
    let find = |wanted: &str| received.iter().find(|(path, ..)| path == wanted).unwrap();
    let (_, head, body) = find("/gh/repos/me/pack/releases");
    assert!(head.contains("Bearer test-github"));
    let body: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(
        (&body["draft"], &body["prerelease"], &body["tag_name"]),
        (&true.into(), &true.into(), &"v1.0".into())
    );
    let (.., sent) = find("/gh/upload?name=my-pack-1.0.mrpack");
    assert_eq!(*sent, fs::read(&archive).unwrap());
}

#[test]
fn a_deployment_only_moves_what_changed() {
    let mut pack = Pack::new();
    let home = PathBuf::from(std::env::var_os("GRINDSTONE_SSH").unwrap());
    let remote = home.parent().unwrap().join("server/packs/it's here");
    let local = pack.folder.path().join("server");
    let destinations = [
        (local.display().to_string(), local.clone()),
        ("me@host:packs/it's here".to_owned(), remote),
    ];
    let plan = |pack: &Pack, to: &str| {
        let to = deploy::Destination::parse(to).unwrap();
        deploy::plan(&pack.project, &pack.store, &pack.sides(), to).unwrap()
    };
    for (to, folder) in &destinations {
        let first = plan(&pack, to);
        assert_eq!(first.sent.len(), 7, "{:?}", first.sent);
        deploy::run(&first, &silent).unwrap();
        assert!(folder.join("mods/base.jar").is_file());
        assert!(!folder.join("mods/map.jar").exists());
        write(&folder.join("world/level.dat"), "world");
        write(&folder.join("mods/theirs.jar"), "jar");
        write(&folder.join("config/base.toml"), "changed there");
        write(&folder.join("user_jvm_args.txt"), "-Xmx9G");
    }
    let same = plan(&pack, &destinations[1].0);
    assert!(same.sent.is_empty() && same.removed.is_empty());
    assert_eq!(same.foreign, ["theirs.jar"]);

    pack.write("config/base.toml", "speed = 2\n");
    pack.project.manifest.memory = 8192;
    mods::remove(&mut pack.project, "base").unwrap();
    for (to, folder) in &destinations {
        let next = plan(&pack, to);
        assert_eq!(next.sent, ["config/base.toml"], "{to}");
        assert_eq!(next.removed, ["mods/base.jar"]);
        deploy::run(&next, &silent).unwrap();
        let read = |path: &str| fs::read_to_string(folder.join(path)).unwrap();
        assert_eq!(read("config/base.toml"), "speed = 2\n");
        assert_eq!(read("user_jvm_args.txt"), "-Xmx9G");
        assert_eq!(read("world/level.dat"), "world");
        assert_eq!(read("mods/theirs.jar"), "jar");
        assert!(!folder.join("mods/base.jar").exists());
        assert!(!folder.join(".grindstone-new").exists());
        let backups = fs::read_dir(folder.join(".grindstone-backup")).unwrap();
        let backup = backups.flatten().next().unwrap().path();
        assert_eq!(
            fs::read_to_string(backup.join("config/base.toml")).unwrap(),
            "changed there"
        );
        assert!(plan(&pack, to).sent.is_empty());
    }
}

#[test]
fn rights_depend_on_the_platform() {
    let mut pack = Pack::new();
    pack.sources();
    let review = |pack: &Pack, target| {
        Review::new(
            &pack.project,
            &pack.store,
            &pack.jars(),
            &pack.sides(),
            target,
        )
    };
    let verdicts = |pack: &Pack, target| -> BTreeMap<String, Verdict> {
        let rights = review(pack, target).rights;
        rights
            .into_iter()
            .map(|right| (right.key, right.verdict))
            .collect()
    };
    let found = verdicts(&pack, Target::Modrinth);
    assert_eq!(found["base"], Verdict::Compliant);
    assert_eq!(found["map"], Verdict::Blocking);
    assert_eq!(found["maptweaks"], Verdict::Compliant);
    let found = verdicts(&pack, Target::CurseForge);
    assert_eq!(
        (found["map"], found["maptweaks"]),
        (Verdict::Blocking, Verdict::Check)
    );
    assert!(!verdicts(&pack, Target::Server).contains_key("map"));

    mods::decide(&mut pack.project, "map", |entry| {
        entry.permission.approved = true
    })
    .unwrap();
    assert_eq!(
        verdicts(&pack, Target::CurseForge)["map"],
        Verdict::Compliant
    );
    assert_eq!(review(&pack, Target::Modrinth).blocking(), 1);

    // The server lacks a mod that another one requires there.
    for (key, side) in [("map", Side::Client), ("maptweaks", Side::Both)] {
        mods::decide(&mut pack.project, key, |entry| entry.side = Some(side)).unwrap();
    }
    assert_eq!(review(&pack, Target::Server).errors(), 1);
    assert_eq!(review(&pack, Target::Modrinth).errors(), 0);
}

#[test]
fn a_variant_only_keeps_differences() {
    let mut pack = Pack::new();
    assert_eq!(
        variant::create(&pack.project, "Light Version").unwrap(),
        "light-version"
    );
    let name = "light-version";
    let mut result = variant::open(&pack.project, name).unwrap();
    assert_eq!(result.manifest, pack.project.manifest);

    // Changed as in any other project.
    let content = result.content();
    write(
        &content.join("config/base.toml"),
        "# Speed\nspeed = 5\n\n# Size\nsize = 2\n",
    );
    write(&content.join("config/new.txt"), "new\n");
    fs::remove_file(content.join("config/other.txt")).unwrap();
    mods::set_disabled(&mut result, "map", true).unwrap();
    mods::remove(&mut result, "maptweaks").unwrap();
    assert!(variant::capture(&pack.project, name).unwrap());

    let folder = pack.project.root.join("variants").join(name);
    let text = fs::read_to_string(folder.join("variant.toml")).unwrap();
    assert!(
        text.contains("speed = 5") && !text.contains("size"),
        "{text}"
    );
    assert_eq!(
        grindstone_engine::project::files(&folder),
        ["content/config/new.txt", "variant.toml"]
    );
    let described = variant::describe(&pack.project, name).unwrap();
    assert_eq!(
        described,
        [
            "map left out",
            "maptweaks left out",
            "config/base.toml: speed set to 5",
            "config/new.txt added",
            "config/other.txt left out",
        ]
    );

    // The rest follows the pack.
    pack.write(
        "config/base.toml",
        "# How fast\nspeed = 1\n\n# Size\nsize = 3\n",
    );
    pack.project.manifest.version = "1.1".into();
    pack.project.save().unwrap();
    let result = variant::open(&pack.project, name).unwrap();
    assert_eq!(result.manifest.version, "1.1");
    assert!(result.manifest.mods["map"].disabled);
    assert!(!result.manifest.mods.contains_key("maptweaks"));
    assert!(!result.lock.files.contains_key("maptweaks"));
    assert_eq!(
        fs::read_to_string(content.join("config/base.toml")).unwrap(),
        "# How fast\nspeed = 5\n\n# Size\nsize = 3\n"
    );
    assert!(!content.join("config/other.txt").exists());
    assert!(!variant::capture(&pack.project, name).unwrap());

    // Back to the value of the pack: the difference disappears.
    write(
        &content.join("config/base.toml"),
        "# How fast\nspeed = 1\n\n# Size\nsize = 3\n",
    );
    write(&content.join("config/other.txt"), "text\n");
    variant::capture(&pack.project, name).unwrap();
    let described = variant::describe(&pack.project, name).unwrap();
    assert_eq!(described.len(), 3, "{described:?}");

    // The result does not end up in the versions of the pack.
    let changes = Repository::new(&pack.project.root).changes().unwrap();
    assert!(
        changes
            .iter()
            .all(|change| !change.path.starts_with(".ide"))
    );
}

#[test]
fn a_variant_tells_what_the_pack_no_longer_has() {
    let mut pack = Pack::new();
    variant::create(&pack.project, "server").unwrap();
    let mut result = variant::open(&pack.project, "server").unwrap();
    write(
        &result.content().join("config/base.toml"),
        "speed = 5\nsize = 2\n",
    );
    mods::set_disabled(&mut result, "map", true).unwrap();
    variant::capture(&pack.project, "server").unwrap();
    let check = |pack: &Pack| -> Vec<String> {
        let found = variant::check(&pack.project, &pack.store, &pack.inspector);
        found.into_iter().map(|problem| problem.message).collect()
    };
    let found = check(&pack);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("In the variant server: "), "{found:?}");

    pack.write("config/base.toml", "size = 2\n");
    mods::remove(&mut pack.project, "map").unwrap();
    let found = check(&pack);
    assert!(
        found.iter().any(|text| text.contains("Sets speed")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|text| text.contains("Changes the mod map")),
        "{found:?}"
    );
    assert!(variant::open(&pack.project, "server").is_ok());
}

#[test]
fn a_changelog_starts_from_the_previous_version() {
    let mut pack = Pack::new();
    let repository = Repository::new(&pack.project.root);
    assert_eq!(changelog::since(&pack.project, &repository), None);
    pack.write("config/other.txt", "still 1.0\n");
    repository.commit_all("Late change of 1.0").unwrap();
    let published = repository.head().unwrap();
    pack.project.manifest.version = "1.1".into();
    pack.project.save().unwrap();
    assert_eq!(
        changelog::since(&pack.project, &repository).unwrap(),
        "HEAD"
    );
    repository.commit_all("Start 1.1").unwrap();
    pack.add("extra", &jar("extra", "MIT", None, None));
    pack.write("config/base.toml", "speed = 9\nsize = 2\n");
    repository.commit_all("More").unwrap();
    let since = changelog::since(&pack.project, &repository).unwrap();
    assert_eq!(repository.tip(&since).unwrap_or(since.clone()), published);

    let write = |since: &str| {
        let lines = summary::compare(
            &pack.project,
            &repository,
            since,
            None,
            &pack.store,
            &pack.inspector,
        );
        changelog::write(&pack.project, &lines.unwrap())
    };
    let text = write(&since);
    assert!(
        text.starts_with("# My Pack 1.1\n\n## Added\n\n- extra\n"),
        "{text}"
    );
    assert!(
        text.contains("speed from 1 to 9") && !text.contains("still"),
        "{text}"
    );
    changelog::save(&pack.project, &text).unwrap();
    assert_eq!(changelog::read(&pack.project).unwrap(), text);
    assert_eq!(write(&since), text);

    assert!(repository.mark("v1.0").unwrap());
    assert_eq!(
        changelog::since(&pack.project, &repository).unwrap(),
        "v1.0"
    );
}

#[test]
fn archives_are_sent_with_their_changelog() {
    let mut pack = Pack::new();
    pack.project.manifest.publish.modrinth = Some("my-pack".into());
    pack.project.manifest.publish.curseforge = Some(42);
    pack.project.manifest.origin = Some("curseforge:43".into());
    assert!(publish::origin_warning(&pack.project).is_some());
    pack.project.manifest.origin = Some("curseforge:42".into());
    assert_eq!(publish::origin_warning(&pack.project), None);

    let archive = pack.build(Target::Modrinth, "a");
    let server = pack.build(Target::Server, "a");
    let mut release = Release {
        archive: &archive,
        server: None,
        changelog: "",
        channel: Channel::Beta,
        visible: false,
    };
    assert!(publish::send(&pack.project, Target::Modrinth, &release, &silent).is_err());
    release.changelog = "New";
    let address = publish::send(&pack.project, Target::Modrinth, &release, &silent).unwrap();
    assert_eq!(address, "https://modrinth.com/modpack/my-pack/version/BBBB");

    let find = |wanted: &str| {
        let received = WORLD.received.lock().unwrap();
        let found = received.iter().filter(|(path, ..)| path == wanted);
        found.cloned().collect::<Vec<_>>()
    };
    let (_, head, body) = find("/v2/version").pop().unwrap();
    assert!(head.to_lowercase().contains("authorization: test-modrinth"));
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains(r#""status":"draft""#) && text.contains(r#""version_type":"beta""#));
    let bytes = fs::read(&archive).unwrap();
    assert!(body.windows(bytes.len()).any(|window| window == bytes));

    let archive = pack.build(Target::CurseForge, "a");
    release = Release {
        archive: &archive,
        server: Some(&server),
        visible: true,
        ..release
    };
    publish::send(&pack.project, Target::CurseForge, &release, &silent).unwrap();
    let sent = find("/api/projects/42/upload-file");
    assert_eq!(sent.len(), 2);
    let first = String::from_utf8_lossy(&sent[0].2);
    assert!(first.contains(r#""gameVersions":[1,2]"#) && !first.contains("parentFileID"));
    let second = String::from_utf8_lossy(&sent[1].2);
    assert!(second.contains(r#""parentFileID":77"#) && !second.contains("gameVersions"));

    pack.project.manifest.publish.modrinth = Some("unknown".into());
    assert!(publish::send(&pack.project, Target::Modrinth, &release, &silent).is_err());
}

#[cfg(unix)]
#[test]
fn a_server_is_tried_on_this_computer() {
    use std::os::unix::fs::PermissionsExt as _;

    let pack = Pack::new();
    let prism = pack.folder.path().join("prism");
    let known = "libraries/net/neoforged/neoforge/21.1.228";
    write(
        &prism.join(known).join("neoforge-21.1.228-installer.jar"),
        "",
    );
    write(&prism.join("java/21/release"), "JAVA_VERSION=\"21.0.7\"\n");
    // Installs, then fails when a mod for the client is there.
    let java = prism.join("java/21/bin/java");
    write(
        &java,
        r#"#!/bin/sh
if [ "$1" = "-jar" ]; then
    mkdir -p libraries/net/neoforged/neoforge/21.1.228
    echo > libraries/net/neoforged/neoforge/21.1.228/unix_args.txt
    exit 0
fi
if [ -e mods/map.jar ]; then
    echo "Attempted to load class net/minecraft/client/A for invalid dist DEDICATED_SERVER"
    exit 1
fi
echo '[12:00:00] [Server thread/INFO] [minecraft/DedicatedServer]: Done (1.2s)! For help, type "help"'
read answer
[ "$answer" = stop ]
"#,
    );
    fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
    let test = |sides: &BTreeMap<String, Found>, accepts_eula| {
        let options = server::Trial {
            prism: Some(&prism),
            accepts_eula,
            limit: Duration::from_secs(20),
        };
        let cancel = AtomicBool::new(false);
        server::test(
            &pack.project,
            &pack.store,
            sides,
            &options,
            &cancel,
            &silent,
        )
    };
    assert!(test(&pack.sides(), false).is_err());
    assert!(matches!(
        test(&pack.sides(), true).unwrap(),
        server::Outcome::Started(_)
    ));
    let server::Outcome::Failed(report) = test(&BTreeMap::new(), true).unwrap() else {
        panic!("the server should have failed");
    };
    assert!(report.causes[0].contains("net/minecraft/client/A"));
}

#[test]
fn what_a_common_mod_requires_is_on_the_server_too() {
    let mut pack = Pack::new();
    let source = Modrinth {
        project: "P".into(),
        version: "V".into(),
        url: "https://cdn.modrinth.com/a.jar".into(),
        side: Some(Side::Both),
    };
    pack.project
        .lock
        .files
        .get_mut("maptweaks")
        .unwrap()
        .modrinth = Some(source);
    let sides = pack.sides();
    assert_eq!(
        (sides["map"].side, sides["maptweaks"].side),
        (Side::Both, Side::Both)
    );
    assert!(sides["map"].clues[1].contains("maptweaks requires it"));
}
