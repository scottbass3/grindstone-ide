//! Finds which mod causes a problem, by launching the pack with fewer and fewer mods.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    Progress,
    jar::{self, Jar, Kind, Mod},
    lab::{self, End, Goal, Lab},
    launcher::Launcher,
    pack::Loader,
    paths,
    problems::{CONNECTOR, plain},
    project::Project,
    run::Outcome,
    store::Store,
};

/// How the problem shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Symptom {
    /// The game crashes before its main menu.
    Startup,
    /// The game crashes when a world opens.
    World,
    /// The user looks, and tells after each launch.
    Seen,
}

impl Symptom {
    pub const ALL: [Self; 3] = [Self::Startup, Self::World, Self::Seen];

    pub fn label(self) -> &'static str {
        match self {
            Symptom::Startup => "The game crashes while it starts",
            Symptom::World => "The game crashes when a world opens",
            Symptom::Seen => "Something is wrong in the game: I will look myself",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Trial {
    mods: BTreeSet<String>,
    /// Nothing when it did not tell, such as when the game crashed for another reason.
    happens: Option<bool>,
}

/// The next launch only depends on what the previous ones showed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Search {
    pub symptom: Symptom,
    /// With the scripts and configs of the pack.
    pub content: bool,
    /// Every mod comes after those it needs.
    order: Vec<String>,
    needs: BTreeMap<String, Vec<String>>,
    trials: Vec<Trial>,
    /// What the problem looked like the first time, to not mistake another one for it.
    #[serde(default)]
    signature: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Launch with these mods only.
    Try(BTreeSet<String>),
    /// The problem needs all of these mods together.
    Found(Vec<String>),
    /// At least one of these mods, which cannot be told apart.
    Among(Vec<String>),
    /// It happens without any mod.
    NotAMod,
    /// It does not happen in the throwaway instance.
    NotReproduced,
}

#[derive(Clone, Debug)]
pub enum Verdict {
    /// The search can go on.
    Told,
    /// To be told by the user, with the reason.
    Ask(String),
}

/// How one launch ended.
enum Seen {
    Told(Option<bool>),
    /// A class that no mod of the trial has, written `a/b/C`.
    Missing(String),
    Ask(String),
}

/// Undeclared needs found in a row before giving up on a launch.
const LEARNED: usize = 8;

/// What each mod needs.
fn needs(project: &Project, jars: &HashMap<String, Arc<Jar>>) -> BTreeMap<String, Vec<String>> {
    let loader = project.manifest.loader;
    let enabled: Vec<(&String, &Arc<Jar>)> = project
        .enabled()
        .filter(|(_, file)| file.is_mod())
        .filter_map(|(key, file)| Some((key, jars.get(&file.sha512)?)))
        .collect();
    let mut owners: HashMap<String, &String> = HashMap::new();
    // A mod included in another only counts when it is not there by itself.
    for nested in [false, true] {
        for (key, jar) in &enabled {
            for found in if nested { &jar.nested } else { &jar.mods } {
                for id in std::iter::once(&found.id).chain(&found.also_known_as) {
                    owners.entry(plain(id)).or_insert(key);
                }
            }
        }
    }
    let read_by_the_game = |jar: &Jar| -> Vec<Mod> {
        let native: Vec<Mod> = jar.mods_for(loader).cloned().collect();
        if native.is_empty() {
            jar.for_connector().cloned().collect()
        } else {
            native
        }
    };
    let mut needs = BTreeMap::new();
    for (key, jar) in &enabled {
        let mut wanted = BTreeSet::new();
        for found in read_by_the_game(jar) {
            if found.loader != loader && loader == Loader::NeoForge {
                wanted.extend(owners.get(CONNECTOR).copied());
                wanted.extend(owners.get("fabric_api").copied());
            }
            wanted.extend(
                found
                    .dependencies
                    .iter()
                    .filter(|dependency| dependency.kind == Kind::Required)
                    .filter_map(|dependency| owners.get(&plain(&dependency.id)).copied()),
            );
        }
        wanted.remove(key);
        needs.insert(
            (*key).clone(),
            wanted.into_iter().cloned().collect::<Vec<_>>(),
        );
    }

    needs
}

/// Mods in an order where each comes after those it needs.
fn sorted(needs: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    fn visit(
        key: &String,
        needs: &BTreeMap<String, Vec<String>>,
        seen: &mut BTreeSet<String>,
        order: &mut Vec<String>,
    ) {
        if seen.insert(key.clone()) {
            for needed in &needs[key] {
                visit(needed, needs, seen, order);
            }
            order.push(key.clone());
        }
    }
    let (mut seen, mut order) = (BTreeSet::new(), Vec::new());
    for key in needs.keys() {
        visit(key, needs, &mut seen, &mut order);
    }
    order
}

/// Places where to cut between two sizes, the best first.
fn middles(works: usize, fails: usize) -> Vec<usize> {
    let width = fails - works;
    if width <= 9 {
        let mut all: Vec<usize> = (works + 1..fails).collect();
        all.sort_by_key(|at| at.abs_diff(works.midpoint(fails)));
        return all;
    }
    // More mods first: fewer of them miss another one.
    [4, 6, 2, 7, 5, 3, 1]
        .map(|eighths| works + width * eighths / 8)
        .to_vec()
}

impl Search {
    pub fn new(
        project: &Project,
        jars: &HashMap<String, Arc<Jar>>,
        symptom: Symptom,
        content: bool,
    ) -> Result<Self> {
        let needs = needs(project, jars);
        let order = sorted(&needs);
        if order.is_empty() {
            bail!("This pack has no enabled mod");
        }
        Ok(Self {
            symptom,
            content,
            order,
            needs,
            trials: Vec::new(),
            signature: None,
        })
    }

    pub fn load(project: &Project) -> Option<Self> {
        let text = fs::read_to_string(project.state().join("bisect.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self, project: &Project) -> Result<()> {
        paths::write(
            &project.state().join("bisect.json"),
            serde_json::to_string_pretty(self)?,
        )
    }

    pub fn forget(project: &Project) -> Result<()> {
        match fs::remove_file(project.state().join("bisect.json")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    fn with_needs(&self, keys: impl IntoIterator<Item = String>) -> BTreeSet<String> {
        let mut wanted: Vec<String> = keys.into_iter().collect();
        let mut all = BTreeSet::new();
        while let Some(key) = wanted.pop() {
            if all.insert(key.clone()) {
                wanted.extend(self.needs.get(&key).into_iter().flatten().cloned());
            }
        }
        all
    }

    pub fn next(&self) -> Next {
        self.follow().0
    }

    /// What the launches so far tell about a set of mods: nothing if it has to be tried,
    /// `Some(None)` if that was in vain.
    fn known(&self, mods: &BTreeSet<String>) -> Option<Option<bool>> {
        let found = |wanted, test: &dyn Fn(&BTreeSet<String>) -> bool| {
            self.trials
                .iter()
                .any(|trial| trial.happens == wanted && test(&trial.mods))
        };
        // More mods do not make a problem go away, and fewer do not bring one.
        if found(Some(true), &|tried| tried.is_subset(mods)) {
            Some(Some(true))
        } else if found(Some(false), &|tried| tried.is_superset(mods)) {
            Some(Some(false))
        } else if found(None, &|tried| tried == mods) {
            Some(None)
        } else {
            None
        }
    }

    /// Also gives the number of launches left, at most.
    fn follow(&self) -> (Next, usize) {
        let launches = |size: usize| (usize::BITS - size.leading_zeros()) as usize;
        let everything: BTreeSet<String> = self.order.iter().cloned().collect();
        let smallest = self
            .trials
            .iter()
            .filter(|trial| trial.happens == Some(true))
            .min_by_key(|trial| trial.mods.len());
        let Some(smallest) = smallest else {
            return match self.known(&everything) {
                None => (Next::Try(everything), launches(self.order.len()) + 2),
                Some(_) => (Next::NotReproduced, 0),
            };
        };
        let left: Vec<&String> = self
            .order
            .iter()
            .filter(|key| smallest.mods.contains(*key))
            .collect();
        let mut found: Vec<String> = Vec::new();
        // The problem happens with the first `size` mods, and those already found.
        let mut size = left.len();
        loop {
            let tried = |count: usize| {
                let first = left[..count].iter().map(|key| (*key).clone());
                self.with_needs(first.chain(found.iter().cloned()))
            };
            match self.known(&tried(0)) {
                None => return (Next::Try(tried(0)), launches(size) + 1),
                Some(Some(true)) if found.is_empty() => return (Next::NotAMod, 0),
                Some(Some(true)) => return (Next::Found(found), 0),
                Some(None) if !found.is_empty() => return (Next::Found(found), 0),
                Some(_) => {}
            }
            let (mut works, mut fails) = (0, size);
            'narrow: while fails - works > 1 {
                for middle in middles(works, fails) {
                    let mods = tried(middle);
                    match self.known(&mods) {
                        None => return (Next::Try(mods), launches(fails - works - 1) + 1),
                        Some(Some(true)) => {
                            fails = middle;
                            continue 'narrow;
                        }
                        Some(Some(false)) => {
                            works = middle;
                            continue 'narrow;
                        }
                        Some(None) => {}
                    }
                }
                let among = left[works..fails].iter().map(|key| (*key).clone());
                return (Next::Among(among.chain(found).collect()), 0);
            }
            if fails == 0 {
                return (Next::Found(found), 0);
            }
            found.push(left[fails - 1].clone());
            size = fails - 1;
            if size == 0 {
                return (Next::Found(found), 0);
            }
        }
    }

    /// Launches still needed, if a single mod is the cause.
    pub fn launches_left(&self) -> usize {
        self.follow().1
    }

    pub fn launches_done(&self) -> usize {
        self.trials.len()
    }

    /// Nothing when the last launch did not tell.
    pub fn answer(&mut self, happens: Option<bool>) {
        if let Next::Try(mods) = self.next() {
            self.trials.push(Trial { mods, happens });
        }
    }

    pub fn undo(&mut self) {
        self.trials.pop();
        if self.trials.is_empty() {
            self.signature = None;
        }
    }

    /// Finds which mod has a missing class and which ones use it, to keep them together.
    fn learn(
        &mut self,
        project: &Project,
        store: &Store,
        mods: &BTreeSet<String>,
        class: &str,
    ) -> bool {
        let path = |key: &str| {
            let file = project.lock.files.get(key)?;
            Some(store.path(&file.sha512))
        };
        let owner = self.order.iter().find(|key| {
            !mods.contains(*key) && path(key).is_some_and(|path| jar::has_class(&path, class))
        });
        let Some(owner) = owner.cloned() else {
            return false;
        };
        let users: Vec<&String> = mods
            .par_iter()
            .filter(|key| path(key).is_some_and(|path| jar::names_class(&path, class)))
            .collect();
        for user in &users {
            if let Some(needs) = self.needs.get_mut(*user) {
                needs.push(owner.clone());
            }
        }
        self.order = sorted(&self.needs);
        !users.is_empty()
    }

    /// Launches the game with the next mods to try.
    pub fn launch(
        &mut self,
        project: &Project,
        store: &Store,
        launcher: Launcher,
        extra: &[String],
        cancel: &AtomicBool,
        progress: Progress,
    ) -> Result<Verdict> {
        if !matches!(self.next(), Next::Try(_)) {
            bail!("This search is over");
        }
        if let Some(key) = self
            .order
            .iter()
            .find(|key| !project.lock.files.contains_key(*key))
        {
            bail!("{key} was removed from the pack: start the search again");
        }
        if !project.missing(store).is_empty() {
            bail!("Get the missing files of the pack first");
        }
        let lab = Lab::create(project, launcher)?;
        let verdict = self.try_in(&lab, project, store, extra, cancel, progress);
        let removed = lab.remove();
        let verdict = verdict?;
        removed?;
        Ok(verdict)
    }

    fn try_in(
        &mut self,
        lab: &Lab,
        project: &Project,
        store: &Store,
        extra: &[String],
        cancel: &AtomicBool,
        progress: Progress,
    ) -> Result<Verdict> {
        let options = lab::Options {
            goal: match self.symptom {
                Symptom::Startup => Goal::Menu,
                Symptom::World => Goal::World,
                Symptom::Seen => Goal::Closed,
            },
            extra,
            limit: Duration::from_secs(15 * 60),
            settle: Duration::from_secs(8),
        };
        let mut was_retried = false;
        for _ in 0..LEARNED {
            let Next::Try(mods) = self.next() else {
                return Ok(Verdict::Told);
            };
            lab.fill(project, store, &mods, self.content, progress)?;
            lab.disable_early_window()?;
            let end = lab.run(&options, cancel, progress)?;
            match self.judge(end, &mods)? {
                Seen::Missing(class) if self.learn(project, store, &mods, &class) => {
                    self.save(project)?;
                }
                // Some mods crash at random.
                Seen::Told(None) | Seen::Missing(_) if !was_retried => was_retried = true,
                Seen::Told(None) | Seen::Missing(_) => break,
                Seen::Told(happens) => {
                    self.answer(happens);
                    return Ok(Verdict::Told);
                }
                Seen::Ask(question) => return Ok(Verdict::Ask(question)),
            }
        }
        self.answer(None);
        Ok(Verdict::Told)
    }

    fn judge(&mut self, end: End, mods: &BTreeSet<String>) -> Result<Seen> {
        let mut missing = None;
        let signature = match end {
            End::Reached => return Ok(Seen::Told(Some(false))),
            End::Closed(_) if self.symptom == Symptom::Seen => {
                return Ok(Seen::Ask("Did the problem happen this time?".into()));
            }
            End::Closed(_) => bail!("The game was closed before the end of the trial"),
            End::TimedOut => {
                return Ok(Seen::Ask(
                    "The game was still not ready after 15 minutes. Did the problem happen?".into(),
                ));
            }
            End::Crashed(outcome) => {
                missing = outcome
                    .crash
                    .iter()
                    .flat_map(|crash| crash.causes.iter().rev())
                    .find_map(|cause| missing_class(cause));
                crash_signature(&outcome)
            }
            End::Broken(errors) => broken_signature(&errors),
        };
        let is_partial = mods.len() < self.order.len();
        let is_known = self.signature.as_ref() == Some(&signature);
        if let Some(class) = missing
            && is_partial
            && !is_known
        {
            return Ok(Seen::Missing(class));
        }
        if self.symptom == Symptom::Seen {
            return Ok(Seen::Ask(format!(
                "The game crashed: {signature}. Is it the problem you are looking for?"
            )));
        }
        let happens = *self.signature.get_or_insert_with(|| signature.clone()) == signature;
        Ok(Seen::Told(happens.then_some(true)))
    }

    pub fn signature(&self) -> Option<&str> {
        self.signature.as_deref()
    }
}

fn crash_signature(outcome: &Outcome) -> String {
    let Some(crash) = &outcome.crash else {
        return outcome.summary.clone();
    };
    // The deepest cause: the first ones only say where the game was.
    let cause = crash.causes.last().unwrap_or(&crash.description);
    let cause = cause.trim_end_matches([' ', ':']);
    // Many errors have no message: where they happened tells them apart.
    if crash.place.is_empty() {
        without_numbers(cause)
    } else {
        without_numbers(&format!("{cause} at {}", crash.place))
    }
}

/// The class that an error could not find, written `a/b/C`.
fn missing_class(cause: &str) -> Option<String> {
    let (_, rest) = cause
        .split_once("ClassNotFoundException: ")
        .or_else(|| cause.split_once("NoClassDefFoundError: "))?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || "_$./".contains(*c))
        .collect();
    let name = name.trim_end_matches('.').replace('.', "/");
    name.contains('/').then_some(name)
}

fn broken_signature(errors: &[String]) -> String {
    errors
        .first()
        .map_or_else(|| "some mods could not load".into(), |e| without_numbers(e))
}

/// Addresses, counters and times change at every launch.
fn without_numbers(text: &str) -> String {
    let mut result = String::new();
    for c in text.lines().next().unwrap_or_default().chars().take(300) {
        let c = if c.is_ascii_digit() { '#' } else { c };
        if c != '#' || !result.ends_with('#') {
            result.push(c);
        }
    }
    result
}

/// Names shown to the user.
pub fn names(project: &Project, keys: &[String]) -> Result<Vec<String>> {
    keys.iter()
        .map(|key| {
            let entry = project.manifest.mods.get(key);
            Ok(entry.context("no such mod")?.name.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(count: usize, needs: &[(usize, usize)]) -> Search {
        let key = |at: usize| format!("m{at:03}");
        let mut all: BTreeMap<String, Vec<String>> =
            (0..count).map(|at| (key(at), Vec::new())).collect();
        for (from, to) in needs {
            all.get_mut(&key(*from)).unwrap().push(key(*to));
        }
        Search {
            symptom: Symptom::Startup,
            content: true,
            order: sorted(&all),
            needs: all,
            trials: Vec::new(),
            signature: None,
        }
    }

    fn solve(mut search: Search, culprits: &[&str]) -> (Next, usize) {
        loop {
            let Next::Try(mods) = search.next() else {
                return (search.next(), search.launches_done());
            };
            // No mod is ever launched without those it needs.
            for key in &mods {
                assert!(search.needs[key].iter().all(|needed| mods.contains(needed)));
            }
            assert!(search.launches_done() < 60);
            search.answer(Some(culprits.iter().all(|key| mods.contains(*key))));
        }
    }

    #[test]
    fn one_mod_is_found_among_many() {
        for culprit in ["m000", "m001", "m123", "m349"] {
            let (next, launches) = solve(search(350, &[(123, 5), (200, 123)]), &[culprit]);
            assert_eq!(next, Next::Found(vec![culprit.to_owned()]), "{culprit}");
            assert!(launches <= 12, "{launches}");
        }
    }

    #[test]
    fn two_mods_that_do_not_work_together_are_found() {
        let (next, _) = solve(search(100, &[]), &["m017", "m080"]);
        assert_eq!(next, Next::Found(vec!["m080".into(), "m017".into()]));
    }

    #[test]
    fn launches_that_tell_nothing_are_worked_around() {
        // m040 breaks without m060, which nothing says.
        let mut search = search(100, &[]);
        while let Next::Try(mods) = search.next() {
            let is_broken = mods.contains("m040") && !mods.contains("m060");
            let happens = (!is_broken).then(|| mods.contains("m030"));
            assert!(search.launches_done() < 40);
            search.answer(happens);
        }
        let Next::Found(found) = search.next() else {
            panic!("{:?}", search.next());
        };
        assert_eq!(found, ["m030"]);
    }

    #[test]
    fn mods_that_cannot_be_told_apart_are_given_together() {
        let mut search = search(8, &[]);
        while let Next::Try(mods) = search.next() {
            let is_told = mods.len() < 3 || mods.len() > 5;
            search.answer(is_told.then(|| mods.contains("m003")));
        }
        let Next::Among(among) = search.next() else {
            panic!("{:?}", search.next());
        };
        assert!(
            among.contains(&"m003".to_owned()) && among.len() < 5,
            "{among:?}"
        );
    }

    #[test]
    fn a_learned_need_keeps_what_is_known() {
        let mut search = search(100, &[]);
        search.answer(Some(true));
        search.answer(Some(false));
        search.answer(Some(true));
        search.needs.get_mut("m010").unwrap().push("m090".into());
        search.order = sorted(&search.needs);
        let (next, launches) = solve(search, &["m030"]);
        assert_eq!(next, Next::Found(vec!["m030".into()]));
        assert!(launches <= 11, "{launches}");
    }

    #[test]
    fn the_missing_class_is_read_from_the_crash() {
        for (cause, class) in [
            ("java.lang.ClassNotFoundException: a.b.C", Some("a/b/C")),
            ("java.lang.NoClassDefFoundError: a/b/C$D", Some("a/b/C$D")),
            ("java.lang.NullPointerException: a.b.C", None),
        ] {
            assert_eq!(missing_class(cause).as_deref(), class);
        }
    }

    #[test]
    fn problems_that_are_not_mods_are_told() {
        assert_eq!(solve(search(10, &[]), &[]).0, Next::NotAMod);
        assert_eq!(
            solve(search(10, &[]), &["absent"]),
            (Next::NotReproduced, 1)
        );
    }

    #[test]
    fn an_answer_can_be_undone() {
        let mut search = search(10, &[]);
        search.answer(Some(true));
        let before = search.next();
        search.answer(Some(false));
        search.undo();
        assert_eq!(search.next(), before);
    }

    #[test]
    fn numbers_do_not_make_another_crash() {
        assert_eq!(
            without_numbers("Failed at 0x7f12 after 32 ms"),
            without_numbers("Failed at 0x8f1 after 5 ms")
        );
    }
}
