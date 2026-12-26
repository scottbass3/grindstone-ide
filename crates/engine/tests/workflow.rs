//! From an imported instance to a teammate's copy, without the network.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

use grindstone_engine::{
    git::{self, Repository, Update},
    import::{self, Reason},
    jar::Inspector,
    mods,
    pack::Loader,
    problems,
    project::Project,
    silent,
    store::Store,
    sync::{Kind, Side, Sync},
};
use tempfile::TempDir;

/// Pulls, then pushes unless there is something to choose.
fn share(repository: &Repository) -> Update {
    let update = repository.pull().unwrap();
    if !matches!(update, Update::Conflicts(_)) {
        repository.push().unwrap();
    }
    update
}

/// Settings of the whole process, shared by the tests running in parallel.
static HOME: LazyLock<TempDir> = LazyLock::new(|| {
    let home = tempfile::tempdir().unwrap();
    let gitconfig = home.path().join("gitconfig");
    fs::write(
        &gitconfig,
        "[user]\nname = Test\nemail = test@example.com\n",
    )
    .unwrap();
    unsafe {
        std::env::set_var("GRINDSTONE_HOME", home.path().join("data"));
        std::env::set_var("GRINDSTONE_MODRINTH", "http://127.0.0.1:9");
        std::env::set_var("GIT_CONFIG_GLOBAL", gitconfig);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }
    home
});

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

fn jar(path: &Path, metadata: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("META-INF/neoforge.mods.toml", options)
        .unwrap();
    zip.write_all(metadata.as_bytes()).unwrap();
    zip.finish().unwrap();
}

fn metadata(id: &str, version: &str, dependencies: &[(&str, &str)]) -> String {
    let mut text = format!(
        "[[mods]]\nmodId = \"{id}\"\nversion = \"{version}\"\ndisplayName = \"Mod {id}\"\n"
    );
    for (dependency, range) in dependencies {
        text += &format!(
            "[[dependencies.{id}]]\nmodId = \"{dependency}\"\ntype = \"required\"\nversionRange = \"{range}\"\n"
        );
    }
    text
}

fn instance(root: &Path) -> PathBuf {
    write(
        root,
        "mmc-pack.json",
        r#"{"components": [{"uid": "net.minecraft", "version": "1.21.1"},
            {"uid": "net.neoforged", "version": "21.1.228"}]}"#,
    );
    write(
        root,
        "instance.cfg",
        "[General]\nname=Test pack\nOverrideMemory=true\nMaxMemAlloc=6000\n",
    );
    let game = root.join("minecraft");
    jar(
        &game.join("mods/base-1.0.jar"),
        &metadata("base", "1.0", &[("minecraft", "[1.21,1.22)")]),
    );
    jar(
        &game.join("mods/addon.jar"),
        &metadata("addon", "2.0", &[("base", "[1.0,)")]),
    );
    jar(
        &game.join("mods/off.jar.disabled"),
        &metadata("off", "1.0", &[]),
    );
    write(&game, "config/base.toml", "# Speed\nspeed = 1\nsize = 2\n");
    write(&game, "config/base-1.toml.bak", "speed = 0\n");
    write(&game, "kubejs/server_scripts/a.js", "// one\n");
    write(&game, "logs/latest.log", "log\n");
    write(&game, "options.txt", "fov:1\n");
    game
}

struct Team {
    folder: TempDir,
    store: Store,
    project: Project,
    game: PathBuf,
}

impl Team {
    fn new() -> Self {
        LazyLock::force(&HOME);
        let folder = tempfile::tempdir().unwrap();
        let game = instance(&folder.path().join("instance"));
        let store = Store::open();
        let survey = import::survey(import::detect(&folder.path().join("instance")).unwrap());
        let imported = import::create(
            &survey,
            &folder.path().join("project"),
            &store,
            false,
            &silent,
        )
        .unwrap();
        Self {
            project: imported.project,
            store,
            game,
            folder,
        }
    }

    /// A second copy of the project, through a shared repository.
    fn teammate(&self) -> Project {
        let shared = self.folder.path().join("shared.git");
        let status = Command::new("git")
            // Not the branch of the project, as on servers with other defaults.
            .args(["init", "--quiet", "--bare", "--initial-branch=other"])
            .arg(&shared)
            .status()
            .unwrap();
        assert!(status.success());
        let repository = Repository::new(&self.project.root);
        repository.set_remote(shared.to_str().unwrap()).unwrap();
        let folder = self.folder.path().join("teammate");
        assert!(git::clone(shared.to_str().unwrap(), &folder).is_err());
        assert_eq!(share(&repository), Update::Nothing);
        git::clone(shared.to_str().unwrap(), &folder).unwrap();
        Project::open(&folder).unwrap()
    }
}

#[test]
fn an_instance_becomes_a_project() {
    let team = Team::new();
    let manifest = &team.project.manifest;
    assert_eq!(
        (
            manifest.name.as_str(),
            manifest.minecraft.as_str(),
            manifest.loader,
            manifest.memory
        ),
        ("Test pack", "1.21.1", Loader::NeoForge, 6000)
    );
    assert_eq!(
        manifest.mods.keys().collect::<Vec<_>>(),
        ["addon", "base", "off"]
    );
    assert_eq!(manifest.mods["base"].name, "Mod base");
    assert!(manifest.mods["off"].disabled);
    assert_eq!(team.project.lock.files["off"].path, "mods/off.jar");

    let content = team.project.content();
    assert!(content.join("config/base.toml").exists());
    for left_out in ["config/base-1.toml.bak", "logs", "options.txt", "mods"] {
        assert!(!content.join(left_out).exists(), "{left_out}");
    }
    let repository = Repository::new(&team.project.root);
    assert!(repository.changes().unwrap().is_empty());
    assert_eq!(repository.history(5).unwrap().len(), 1);
    assert!(team.game.join("mods/base-1.0.jar").exists());
}

#[test]
fn the_choice_of_files_is_followed() {
    LazyLock::force(&HOME);
    let folder = tempfile::tempdir().unwrap();
    instance(folder.path());
    let mut survey = import::survey(import::detect(folder.path()).unwrap());
    let group = |survey: &import::Survey, path: &str| {
        let groups = survey.groups("");
        let group = groups.iter().find(|group| group.path == path).unwrap();
        (group.included, group.reason)
    };
    assert_eq!(group(&survey, "options.txt"), (0, Reason::Personal));
    survey.include("options.txt", true);
    survey.include("kubejs", false);
    assert_eq!(group(&survey, "options.txt"), (1, Reason::Personal));
    assert_eq!(group(&survey, "kubejs"), (0, Reason::Content));
    survey.include("config", false);
    survey.include("config", true);
    assert_eq!(group(&survey, "config").0, 1);
}

#[test]
fn a_teammate_rebuilds_the_same_instance() {
    let team = Team::new();
    let copy = team.teammate();
    let game = team.folder.path().join("rebuilt");
    let pushed = Sync::new(&copy, &game)
        .push(&team.store, false, &silent)
        .unwrap();
    assert_eq!((pushed.written, pushed.conflicts.len()), (4, 0));
    for path in [
        "mods/base-1.0.jar",
        "mods/addon.jar",
        "config/base.toml",
        "kubejs/server_scripts/a.js",
    ] {
        assert_eq!(
            fs::read(game.join(path)).unwrap(),
            fs::read(team.game.join(path)).unwrap()
        );
    }
    assert!(!game.join("mods/off.jar").exists());
}

#[test]
fn both_sides_are_kept_in_step() {
    let mut team = Team::new();
    let game = team.folder.path().join("game");
    let content = team.project.content();
    let differences = |project: &Project| -> Vec<(String, Side, Kind)> {
        let found = Sync::new(project, &game).differences().unwrap();
        found
            .into_iter()
            .map(|d| (d.path, d.side, d.kind))
            .collect()
    };
    Sync::new(&team.project, &game)
        .push(&team.store, false, &silent)
        .unwrap();
    assert_eq!(differences(&team.project), []);

    // The mod only rewrites its file: nothing to report.
    write(&game, "config/base.toml", "size = 2\nspeed = 1\n");
    assert_eq!(differences(&team.project), []);

    // The game changes a value, the project another one.
    write(&game, "config/base.toml", "# Speed\nspeed = 1\nsize = 9\n");
    assert_eq!(
        differences(&team.project),
        [("config/base.toml".into(), Side::Instance, Kind::Modified)]
    );
    write(
        &content,
        "config/base.toml",
        "# Speed\nspeed = 5\nsize = 2\n",
    );
    let pushed = Sync::new(&team.project, &game)
        .push(&team.store, false, &silent)
        .unwrap();
    assert_eq!((pushed.written, pushed.conflicts.len()), (1, 0));
    assert_eq!(
        read(&game, "config/base.toml"),
        "# Speed\nspeed = 5\nsize = 9\n"
    );
    assert_eq!(
        read(&content, "config/base.toml"),
        "# Speed\nspeed = 5\nsize = 2\n"
    );
    assert_eq!(
        differences(&team.project),
        [("config/base.toml".into(), Side::Instance, Kind::Modified)]
    );
    Sync::new(&team.project, &game)
        .pull(&["config/base.toml".into()])
        .unwrap();
    assert_eq!(
        read(&content, "config/base.toml"),
        "# Speed\nspeed = 5\nsize = 9\n"
    );
    assert_eq!(differences(&team.project), []);

    // The same value on both sides: nothing is overwritten.
    write(&game, "config/base.toml", "speed = 7\nsize = 9\n");
    write(&content, "config/base.toml", "speed = 8\nsize = 9\n");
    let pushed = Sync::new(&team.project, &game)
        .push(&team.store, false, &silent)
        .unwrap();
    assert_eq!(pushed.conflicts, ["config/base.toml"]);
    assert_eq!(read(&game, "config/base.toml"), "speed = 7\nsize = 9\n");
    Sync::new(&team.project, &game)
        .discard(&["config/base.toml".into()])
        .unwrap();
    assert_eq!(read(&game, "config/base.toml"), "speed = 8\nsize = 9\n");

    // While the game runs, only scripts are pushed.
    write(&content, "config/base.toml", "speed = 1\nsize = 9\n");
    write(&content, "kubejs/server_scripts/a.js", "// two\n");
    mods::set_disabled(&mut team.project, "addon", true).unwrap();
    let pushed = Sync::new(&team.project, &game)
        .push(&team.store, true, &silent)
        .unwrap();
    assert_eq!((pushed.written, pushed.waiting), (1, 2));
    assert_eq!(read(&game, "kubejs/server_scripts/a.js"), "// two\n");
    assert!(game.join("mods/addon.jar").exists());
    let pushed = Sync::new(&team.project, &game)
        .push(&team.store, false, &silent)
        .unwrap();
    assert_eq!((pushed.written, pushed.removed), (1, 1));
    assert!(!game.join("mods/addon.jar").exists());

    // Deleted from the project, then from the instance.
    fs::remove_file(content.join("kubejs/server_scripts/a.js")).unwrap();
    Sync::new(&team.project, &game)
        .push(&team.store, false, &silent)
        .unwrap();
    assert!(!game.join("kubejs/server_scripts/a.js").exists());
    fs::remove_file(game.join("config/base.toml")).unwrap();
    assert_eq!(
        differences(&team.project),
        [("config/base.toml".into(), Side::Instance, Kind::Deleted)]
    );
}

#[test]
fn files_added_in_the_instance_can_be_taken() {
    let mut team = Team::new();
    let game = team.folder.path().join("game");
    Sync::new(&team.project, &game)
        .push(&team.store, false, &silent)
        .unwrap();
    write(&game, "config/new.toml", "a = 1\n");
    write(&game, "logs/latest.log", "log\n");
    jar(&game.join("mods/new.jar"), &metadata("new", "1.0", &[]));
    let sync = Sync::new(&team.project, &game);
    assert_eq!(sync.unknown(), ["config/new.toml"]);
    assert_eq!(sync.unknown_mods(), ["mods/new.jar"]);
    sync.pull(&["config/new.toml".into()]).unwrap();
    let file = sync.take_mod(&team.store, "mods/new.jar").unwrap();
    let key = mods::add_known(&mut team.project, &team.store, file).unwrap();
    assert_eq!(key, "new");
    let sync = Sync::new(&team.project, &game);
    assert_eq!((sync.unknown().len(), sync.unknown_mods().len()), (0, 0));
    assert_eq!(sync.push(&team.store, false, &silent).unwrap().written, 0);
}

#[test]
fn a_changed_store_is_not_trusted() {
    let team = Team::new();
    let game = team.folder.path().join("game");
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("unique.jar");
    jar(&path, &metadata("unique", "9.9", &[]));
    let mut project = team.project.clone();
    mods::add_file(&mut project, &team.store, &path).unwrap();
    let file = project.lock.files["unique"].clone();
    let stored = team.store.path(&file.sha512);
    let mut bytes = fs::read(&stored).unwrap();
    bytes[0] ^= 1;
    fs::write(&stored, bytes).unwrap();
    let error = Sync::new(&project, &game)
        .push(&team.store, false, &silent)
        .unwrap_err();
    assert!(error.to_string().contains("damaged"), "{error}");
    assert!(!team.store.has(&file));
    assert_eq!(
        mods::provide(&project, &team.store, folder.path()).unwrap(),
        ["unique"]
    );
}

#[test]
fn changes_of_the_team_are_merged() {
    let mut team = Team::new();
    let mut copy = team.teammate();
    let (mine, theirs) = (
        Repository::new(&team.project.root),
        Repository::new(&copy.root),
    );

    // Different mods and different keys merge on their own.
    write(
        &copy.content(),
        "config/base.toml",
        "# Speed\nspeed = 1\nsize = 3\n",
    );
    mods::set_disabled(&mut copy, "off", false).unwrap();
    theirs.commit_all("Bigger").unwrap();
    share(&theirs);
    write(
        &team.project.content(),
        "config/base.toml",
        "# Speed\nspeed = 4\nsize = 2\n",
    );
    mods::remove(&mut team.project, "addon").unwrap();
    assert!(mine.pull().is_err());
    mine.commit_all("Faster").unwrap();
    assert_eq!(share(&mine), Update::Received(1));
    let project = Project::open(&team.project.root).unwrap();
    assert_eq!(
        read(&project.content(), "config/base.toml"),
        "# Speed\nspeed = 4\nsize = 3\n"
    );
    assert_eq!(
        project.manifest.mods.keys().collect::<Vec<_>>(),
        ["base", "off"]
    );
    assert!(!project.manifest.mods["off"].disabled);

    // The same line of a script needs a choice.
    assert_eq!(theirs.pull().unwrap(), Update::Received(2));
    let script = "content/kubejs/server_scripts/a.js";
    write(&copy.root, script, "// theirs\n");
    theirs.commit_all("Theirs").unwrap();
    share(&theirs);
    write(&team.project.root, script, "// mine\n");
    mine.commit_all("Mine").unwrap();
    assert_eq!(share(&mine), Update::Conflicts(vec![script.into()]));
    assert!(mine.finish_merge().is_err());
    let versions = mine.versions(script).unwrap();
    assert_eq!(
        (versions.ours.as_str(), versions.theirs.as_str()),
        ("// mine\n", "// theirs\n")
    );
    assert!(!versions.windows_lines);
    assert_eq!(mine.merged_name().as_deref(), Some("origin/main"));
    assert!(mine.versions("pack.toml").is_err());
    mine.choose(script, false).unwrap();
    assert!(mine.choose("pack.toml", true).is_err());
    assert!(mine.choose(script, true).is_err());
    mine.finish_merge().unwrap();
    assert_eq!(read(&team.project.root, script), "// theirs\n");
    share(&mine);
    assert_eq!(mine.distance().unwrap(), (0, 0));
}

#[test]
fn problems_of_the_mods_are_found() {
    let mut team = Team::new();
    let find = |project: &Project| -> Vec<String> {
        let jars = mods::inspect(project, &team.store, &Inspector::default());
        problems::find(project, &team.store, &jars)
            .into_iter()
            .filter(|problem| problem.severity != problems::Severity::Info)
            .map(|problem| format!("{}:{}: {}", problem.path, problem.line + 1, problem.message))
            .collect()
    };
    assert!(find(&team.project).is_empty());

    let jars = mods::inspect(&team.project, &team.store, &Inspector::default());
    assert_eq!(
        mods::dependents(&team.project, &jars, "base"),
        ["Mod addon"]
    );
    mods::set_disabled(&mut team.project, "base", true).unwrap();
    let found = find(&team.project);
    assert_eq!(found.len(), 1);
    assert!(
        found[0].contains("Mod addon requires base [1.0,), which is disabled"),
        "{found:?}"
    );
    mods::set_disabled(&mut team.project, "base", false).unwrap();

    let path = team.folder.path().join("base-2.jar");
    jar(
        &path,
        &metadata("base", "2.0", &[("minecraft", "[1.20,1.21)")]),
    );
    mods::add_file(&mut team.project, &team.store, &path).unwrap();
    write(&team.project.content(), "config/base.toml", "speed = \n");
    let found = find(&team.project);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(
        found[0].starts_with("content/config/base.toml:1: Invalid TOML"),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|problem| problem.contains("there twice: base-1.0.jar, base-2.jar"))
    );
    assert!(
        found
            .iter()
            .any(|problem| problem.contains("requires minecraft [1.20,1.21)"))
    );
}
