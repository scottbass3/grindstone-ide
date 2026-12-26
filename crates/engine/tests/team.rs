//! Several people on the same pack, each with their own copy.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

use grindstone_engine::{
    git::{self, Repository, Staged, Update},
    jar::Inspector,
    mods,
    pack::{Entry, File, Loader, Lock, Manifest},
    project::{Project, Rules},
    store::Store,
    summary::{self, Topic},
    sync::{Side, Sync},
    trial,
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
        std::env::set_var("GIT_CONFIG_GLOBAL", gitconfig);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }
    home
});

struct Team {
    folder: TempDir,
}

fn file(name: &str) -> File {
    // Any hash of the right shape.
    let hash = name.bytes().fold(7_u128, |hash, byte| {
        hash.wrapping_mul(1_000_003) ^ u128::from(byte)
    });
    File {
        path: format!("mods/{name}.jar"),
        size: 1,
        sha1: format!("{hash:040x}"),
        sha512: format!("{hash:0128x}"),
        ..File::default()
    }
}

fn write(project: &Project, path: &str, text: &str) {
    let path = project.content().join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

impl Team {
    /// Ann creates the pack and shares it, then Bob copies it.
    fn new() -> (Self, Project, Project) {
        LazyLock::force(&HOME);
        let team = Self {
            folder: tempfile::tempdir().unwrap(),
        };
        let mut manifest = Manifest {
            name: "Pack".into(),
            version: "1.0".into(),
            minecraft: "1.21.1".into(),
            loader: Loader::NeoForge,
            loader_version: "21.1.228".into(),
            memory: 4000,
            ..Manifest::default()
        };
        let mut lock = Lock::default();
        for name in ["alpha", "beta", "gamma"] {
            manifest.mods.insert(
                name.into(),
                Entry {
                    name: name.to_uppercase(),
                    ..Entry::default()
                },
            );
            lock.files.insert(name.into(), file(&format!("{name}-1")));
        }
        let ann = Project::create(&team.path("ann"), manifest, lock, Rules::default()).unwrap();
        write(&ann, "config/a.toml", "speed = 1\nsize = 2\n");
        write(&ann, "kubejs/server_scripts/main.js", "// one\n");
        let shared = team.path("shared.git");
        let status = Command::new("git")
            .args(["init", "--quiet", "--bare", "--initial-branch=main"])
            .arg(&shared)
            .status()
            .unwrap();
        assert!(status.success());
        let repository = Repository::new(&ann.root);
        repository.init().unwrap();
        repository.commit_all("Start").unwrap();
        repository.set_remote(&shared.to_string_lossy()).unwrap();
        share(&repository);
        git::clone(&shared.to_string_lossy(), &team.path("bob")).unwrap();
        let bob = Project::open(&team.path("bob")).unwrap();
        (team, ann, bob)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }
}

fn update(project: &mut Project, key: &str, name: &str) {
    project.lock.files.insert(key.into(), file(name));
    project.save().unwrap();
}

fn save(project: &Project, message: &str) -> Repository {
    let repository = Repository::new(&project.root);
    repository.commit_all(message).unwrap();
    repository
}

fn tree(repository: &Repository, version: &str) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository.main_folder().unwrap())
        .args(["rev-parse", &format!("{version}^{{tree}}")])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn reopen(project: &Project) -> Project {
    Project::open(&project.root).unwrap()
}

#[test]
fn a_mod_changed_on_both_sides_is_one_choice() {
    let (_team, mut ann, mut bob) = Team::new();
    update(&mut ann, "alpha", "alpha-2");
    mods::set_note(&mut ann, "gamma", "Keep this version").unwrap();
    share(&save(&ann, "Update alpha"));

    mods::remove(&mut bob, "alpha").unwrap();
    update(&mut bob, "beta", "beta-2");
    bob.manifest.version = "1.1".into();
    bob.save().unwrap();
    let repository = save(&bob, "Remove alpha");
    let Update::Conflicts(paths) = repository.pull().unwrap() else {
        panic!("a conflict was expected");
    };
    assert!(paths.contains(&"pack.lock".to_owned()), "{paths:?}");
    assert!(repository.has_pack_conflict().unwrap());

    let mut choices = BTreeMap::new();
    let conflicts = repository.pack_conflicts(&choices).unwrap();
    let [conflict] = conflicts.as_slice() else {
        panic!("{conflicts:?}");
    };
    assert_eq!(conflict.name, "ALPHA");
    assert_eq!(conflict.mine, "removed it");
    assert_eq!(conflict.theirs, "changed it to alpha-2.jar");
    assert!(repository.settle_pack(&choices).is_err());

    choices.insert(conflict.key.clone(), false);
    repository.settle_pack(&choices).unwrap();
    repository.finish_merge().unwrap();
    let bob = reopen(&bob);
    // The entry comes back with the file, and the other changes are all there.
    assert_eq!(bob.lock.files["alpha"].path, "mods/alpha-2.jar");
    assert!(bob.manifest.mods.contains_key("alpha"));
    assert_eq!(bob.lock.files["beta"].path, "mods/beta-2.jar");
    assert_eq!(bob.manifest.version, "1.1");
    assert_eq!(
        bob.manifest.mods["gamma"].note.as_deref(),
        Some("Keep this version")
    );
}

#[test]
fn keeping_mine_removes_the_mod_from_both_files() {
    let (_team, mut ann, mut bob) = Team::new();
    update(&mut ann, "alpha", "alpha-2");
    ann.manifest.memory = 5000;
    ann.save().unwrap();
    share(&save(&ann, "Update alpha"));
    mods::remove(&mut bob, "alpha").unwrap();
    bob.manifest.memory = 6000;
    bob.save().unwrap();
    let repository = save(&bob, "Remove alpha");
    repository.pull().unwrap();
    let conflicts = repository.pack_conflicts(&BTreeMap::new()).unwrap();
    assert_eq!(conflicts.len(), 2, "{conflicts:?}");
    let choices = conflicts.iter().map(|c| (c.key.clone(), true)).collect();
    repository.settle_pack(&choices).unwrap();
    repository.finish_merge().unwrap();
    let bob = reopen(&bob);
    assert!(!bob.manifest.mods.contains_key("alpha"));
    assert!(!bob.lock.files.contains_key("alpha"));
    assert_eq!(bob.manifest.memory, 6000);
    assert_eq!(
        repository.history(1).unwrap()[0].message,
        "Merge remote-tracking branch 'origin/main'"
    );
}

#[test]
fn the_team_is_seen_before_getting_its_changes() {
    let (_team, ann, bob) = Team::new();
    write(&ann, "config/a.toml", "speed = 5\nsize = 2\n");
    share(&save(&ann, "Faster"));
    let repository = Repository::new(&bob.root);
    repository.fetch().unwrap();
    assert_eq!(repository.distance().unwrap(), (0, 1));
    let incoming = repository.incoming().unwrap();
    assert_eq!(
        incoming.get("content/config/a.toml").map(String::as_str),
        Some("Test")
    );
    assert_eq!(incoming.len(), 1, "{incoming:?}");
    assert!(repository.changes().unwrap().is_empty());
}

#[test]
fn changes_are_told_in_words() {
    let (_team, mut ann, _bob) = Team::new();
    update(&mut ann, "alpha", "alpha-2");
    mods::remove(&mut ann, "beta").unwrap();
    mods::set_disabled(&mut ann, "gamma", true).unwrap();
    mods::set_note(&mut ann, "config/a.toml", "Speed is for quests").unwrap();
    write(&ann, "config/a.toml", "speed = 5\nsize = 2\n");
    write(&ann, "kubejs/server_scripts/new.js", "// two\n");
    for number in 0..20 {
        write(&ann, &format!("kubejs/assets/x/{number}.txt"), "x");
    }
    let repository = Repository::new(&ann.root);
    let (store, inspector) = (Store::open(), Inspector::default());
    let compare =
        |after| summary::compare(&ann, &repository, "HEAD", after, &store, &inspector).unwrap();
    let lines = compare(None);
    let texts: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "Note about config/a.toml: \"Speed is for quests\"",
            "ALPHA changed from alpha-1.jar to alpha-2.jar",
            "BETA removed",
            "GAMMA disabled",
            "kubejs/server_scripts/new.js added",
            "config/a.toml: speed from 1 to 5",
            "20 files added in kubejs/assets/x",
        ]
    );
    assert_eq!(lines[1].topic, Topic::Mods);
    assert!(compare(Some("HEAD")).is_empty());
    let before = repository.history(1).unwrap()[0].id.clone();
    save(&ann, &summary::message(&lines));
    let later = summary::compare(&ann, &repository, &before, Some("HEAD"), &store, &inspector);
    assert_eq!(later.unwrap(), lines);
}

#[test]
fn a_branch_is_tried_next_to_the_current_work() {
    let (_team, ann, bob) = Team::new();
    let repository = Repository::new(&ann.root);
    assert_eq!(
        repository.create_branch("New Quests!").unwrap(),
        "new-quests"
    );
    assert!(repository.create_branch("new quests").is_err());
    write(&ann, "config/quests.json", "{}");
    share(&save(&ann, "Quests"));

    write(&bob, "config/unsaved.toml", "x = 1\n");
    let repository = Repository::new(&bob.root);
    repository.fetch().unwrap();
    let names: Vec<_> = repository
        .branches()
        .unwrap()
        .into_iter()
        .map(|branch| (branch.name, branch.is_current, branch.is_local))
        .collect();
    assert_eq!(
        names,
        [
            ("main".to_owned(), true, true),
            ("new-quests".to_owned(), false, false)
        ]
    );
    assert!(repository.switch("new-quests").is_err(), "unsaved changes");

    let folder = trial::open(&bob, "new-quests").unwrap();
    assert_eq!(trial::open(&bob, "new-quests").unwrap(), folder);
    let copy = Project::open(&folder).unwrap();
    assert!(copy.content().join("config/quests.json").exists());
    assert_eq!(copy.local.trial.as_deref(), Some("new-quests"));
    assert!(Repository::new(&folder).changes().unwrap().is_empty());
    assert!(!bob.content().join("config/quests.json").exists());
    assert!(trial::close(&bob, None).is_err(), "not a copy");

    // What is corrected in the copy goes to the branch.
    write(&copy, "config/quests.json", "{\"a\": 1}");
    assert!(trial::close(&copy, None).is_err(), "unsaved changes");
    share(&save(&copy, "Fix the quests"));
    trial::close(&copy, None).unwrap();
    assert!(!folder.exists());

    save(&bob, "Mine");
    assert_eq!(
        repository.merge_branch("new-quests").unwrap(),
        Update::Received(2)
    );
    assert!(read(&bob, "config/quests.json").contains('1'));
    assert!(bob.content().join("config/unsaved.toml").exists());
    assert_eq!(
        repository.merge_branch("new-quests").unwrap(),
        Update::Nothing
    );
    repository.switch("new-quests").unwrap();
    assert!(!bob.content().join("config/unsaved.toml").exists());
}

fn read(project: &Project, path: &str) -> String {
    fs::read_to_string(project.content().join(path)).unwrap()
}

#[test]
fn ignored_values_stay_on_their_side() {
    let (team, mut ann, _bob) = Team::new();
    let game = team.path("game");
    let store = Store::open();
    let config = |root: &Path| fs::read_to_string(root.join("config/a.toml")).unwrap();
    for key in ["alpha", "beta", "gamma"] {
        ann.manifest.mods.remove(key);
        ann.lock.files.remove(key);
    }
    write(&ann, "config/a.toml", "speed = 1 # ours\ntime = 0\n");
    assert!(ann.rules.ignore_key("config/a.toml", "time"));
    assert!(!ann.rules.ignore_key("config/a.toml", "time"));
    ann.save().unwrap();
    ann.save_rules().unwrap();
    let ann = reopen(&ann);
    let sync = Sync::new(&ann, &game);
    let push = || {
        sync.push(&store, false, &grindstone_engine::silent)
            .unwrap()
    };
    push();

    // The game changes the ignored value: nothing to bring back.
    fs::write(game.join("config/a.toml"), "speed = 1\ntime = 99\n").unwrap();
    assert!(sync.differences().unwrap().is_empty());

    // The project changes another one: the game keeps its own value.
    write(&ann, "config/a.toml", "speed = 2 # ours\ntime = 0\n");
    let [difference] = &sync.differences().unwrap()[..] else {
        panic!("one difference was expected");
    };
    assert_eq!(difference.side, Side::Project);
    push();
    assert_eq!(config(&game), "speed = 2 # ours\ntime = 99\n");
    assert!(sync.differences().unwrap().is_empty());

    // The game changes both: only the other value comes back.
    fs::write(game.join("config/a.toml"), "speed = 3\ntime = 500\n").unwrap();
    assert_eq!(sync.changed_keys("config/a.toml").unwrap(), ["speed"]);
    assert!(!sync.patch("config/a.toml").unwrap().contains("500"));
    sync.pull(&["config/a.toml".into()]).unwrap();
    assert!(read(&ann, "config/a.toml").contains("speed = 3"));
    assert!(read(&ann, "config/a.toml").contains("time = 0"));
    assert!(sync.differences().unwrap().is_empty());
}

#[test]
fn a_commit_takes_what_is_staged() {
    let (_team, mut ann, _bob) = Team::new();
    let repository = Repository::new(&ann.root);
    let staged = || -> Vec<(String, Staged)> {
        let changes = repository.changes().unwrap().into_iter();
        changes.map(|c| (c.path, c.staged)).collect()
    };
    let paths = |change: &str| vec![change.to_owned()];

    write(&ann, "config/new.toml", "x = 1\n");
    assert!(repository.commit("Only new files").is_err());
    assert_eq!(repository.next().unwrap(), tree(&repository, "HEAD"));

    write(&ann, "config/a.toml", "speed = 5\nsize = 2\n");
    let next = repository.next().unwrap();
    let paths_of = |version: &str| -> Vec<String> {
        let changes = repository.changed_between("HEAD", Some(version)).unwrap();
        changes.into_iter().map(|c| c.path).collect()
    };
    assert_eq!(paths_of(&next), ["content/config/a.toml"]);
    assert!(staged().iter().all(|(_, staged)| *staged == Staged::No));

    repository.commit("Tracked").unwrap();
    assert_eq!(staged(), [("content/config/new.toml".into(), Staged::No)]);

    repository.stage(&paths("content/config/new.toml")).unwrap();
    write(&ann, "config/new.toml", "x = 2\n");
    assert_eq!(
        staged(),
        [("content/config/new.toml".into(), Staged::Partly)]
    );
    repository.commit("New file").unwrap();
    assert_eq!(staged(), [("content/config/new.toml".into(), Staged::No)]);
    let kept = repository.show("HEAD", "content/config/new.toml").unwrap();
    assert_eq!(kept, b"x = 1\n");

    // A mod is never committed with only one of its two files.
    mods::set_note(&mut ann, "gamma", "Keep").unwrap();
    update(&mut ann, "gamma", "gamma-2");
    repository.stage(&paths("pack.lock")).unwrap();
    let pack = |staged: Staged| [("pack.lock".into(), staged), ("pack.toml".into(), staged)];
    assert_eq!(staged()[1..], pack(Staged::Yes));
    repository.unstage(&paths("pack.toml")).unwrap();
    assert_eq!(staged()[1..], pack(Staged::No));

    let is_added = Command::new("git")
        .args(["add", "pack.lock"])
        .current_dir(&ann.root)
        .status()
        .unwrap()
        .success();
    assert!(is_added);
    assert_eq!(
        paths_of(&repository.next().unwrap()),
        ["pack.lock", "pack.toml"]
    );
    repository.commit("Update gamma").unwrap();
    assert_eq!(staged(), [("content/config/new.toml".into(), Staged::No)]);
}

#[test]
fn the_last_commit_is_undone_until_it_is_pushed() {
    let (_team, ann, bob) = Team::new();
    let repository = Repository::new(&ann.root);
    assert!(repository.uncommit().is_err(), "the first commit");
    write(&ann, "config/a.toml", "speed = 5\nsize = 2\n");
    repository.commit("Faster\n\nMuch faster").unwrap();
    assert!(repository.can_uncommit());
    assert_eq!(repository.uncommit().unwrap(), "Faster\n\nMuch faster");
    assert_eq!(repository.changes().unwrap()[0].staged, Staged::Yes);

    repository.commit("Faster").unwrap();
    assert_eq!(repository.distance().unwrap(), (1, 0));
    repository.push().unwrap();
    assert!(!repository.can_uncommit());
    assert!(repository.uncommit().is_err());

    write(&bob, "config/b.toml", "x = 1\n");
    let theirs = save(&bob, "Other");
    let error = theirs.push().unwrap_err().to_string();
    assert!(error.contains("pull them first"), "{error}");
    assert_eq!(theirs.distance().unwrap(), (1, 1));
    theirs.pull().unwrap();
    assert!(!theirs.can_uncommit(), "a merge");
    theirs.push().unwrap();
    repository.create_branch("quests").unwrap();
    assert!(!repository.is_published());
    // Uncommitted changes do not prevent a push.
    write(&ann, "config/a.toml", "speed = 6\nsize = 2\n");
    repository.push().unwrap();
    assert!(repository.is_published());
}
