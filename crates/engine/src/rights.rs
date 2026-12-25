//! Whether each file may be distributed with the pack. This helps to prepare a
//! publication, it is not legal advice.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::Arc,
};

use crate::{
    jar::Jar,
    pack::{File, Permission},
    project::{Project, files},
    store::Store,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Modrinth,
    CurseForge,
    /// An archive with every mod, for one's own server.
    Server,
}

impl Target {
    pub const ALL: [Target; 3] = [Target::Modrinth, Target::CurseForge, Target::Server];

    pub fn id(self) -> &'static str {
        match self {
            Target::Modrinth => "modrinth",
            Target::CurseForge => "curseforge",
            Target::Server => "server",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|target| target.id() == text)
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Target::Modrinth => "Modrinth",
            Target::CurseForge => "CurseForge",
            Target::Server => "Server pack",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Compliant,
    Check,
    Blocking,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Compliant => "compliant",
            Verdict::Check => "to be checked",
            Verdict::Blocking => "blocking",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Right {
    /// Key in the pack, or path of a file of the project.
    pub key: String,
    pub name: String,
    pub verdict: Verdict,
    pub reason: String,
    /// Copied in the archive, instead of being downloaded from the platform.
    pub included: bool,
}

/// CurseForge's list of the mods that can be included in a pack.
pub const APPROVED: &str =
    "https://docs.google.com/spreadsheets/d/176Wv-PZUo9hFxy6oC6N8tWdquBLPRtSuLbNK-r0_byM";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum License {
    Open,
    Closed,
    Unknown,
}

/// Licenses that let anyone distribute an unchanged copy.
const OPEN: &[&str] = &[
    "0BSD",
    "AFL",
    "AGPL",
    "APACHE",
    "ARTISTIC",
    "BSD",
    "BSL-1.0",
    "CC-BY-4.0",
    "CC-BY-SA",
    "CC0",
    "CECILL",
    "EPL",
    "EUPL",
    "GENERAL-PUBLIC-LICENSE",
    "GPL",
    "ISC",
    "LESSER-GENERAL-PUBLIC-LICENSE",
    "LGPL",
    "MIT",
    "MPL",
    "NCSA",
    "UNLICENSE",
    "WTFPL",
    "ZLIB",
];

fn classify(license: &str) -> License {
    let text = license.to_uppercase().replace(['_', ' '], "-");
    let has = |word: &str| text.contains(word);
    if has("RIGHTS-RESERVED")
        || has("RIGHT-RESERVED")
        || has("PROPRIETARY")
        || text == "ARR"
        || has("ARR-")
    {
        return License::Closed;
    }
    // Several licenses together, conditions or exceptions have to be read.
    let conditions = ["-NC", "-ND", "EXCEPT", "CUSTOM", "-AND-", "ASSETS"];
    if text.is_empty() || conditions.iter().any(|word| has(word)) {
        return License::Unknown;
    }
    let is_open = |part: &str| {
        let part = part.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let part = part.trim_start_matches("THE-").trim_start_matches("GNU-");
        OPEN.iter().any(|known| {
            let version = |rest: &str| rest.strip_prefix('V').unwrap_or(rest).to_owned();
            part.strip_prefix(known)
                .is_some_and(|rest| !version(rest).starts_with(|c: char| c.is_ascii_alphabetic()))
        })
    };
    if text
        .split("-OR-")
        .all(|part| is_open(part) || part == "LATER")
        && is_open(&text)
    {
        License::Open
    } else {
        License::Unknown
    }
}

/// License of a file: the one checked by the author of the pack, or that of the jar.
pub fn license(permission: &Permission, jar: Option<&Jar>) -> String {
    let own = || {
        let found = jar?.mods.iter().find(|found| !found.license.is_empty())?;
        Some(found.license.clone())
    };
    permission.license.clone().or_else(own).unwrap_or_default()
}

fn included(target: Target, permission: &Permission, license: &str) -> (Verdict, String) {
    let kind = classify(license);
    let shown = match license {
        "" => "It tells no license".to_owned(),
        license => format!("Its license is “{license}”"),
    };
    match target {
        Target::Modrinth => match (&permission.proof, kind) {
            (Some(proof), _) => (
                Verdict::Compliant,
                format!("Its author agreed ({proof}): send this proof to Modrinth's moderators"),
            ),
            (None, License::Open) => (
                Verdict::Compliant,
                format!("{shown}, which allows to include it"),
            ),
            (None, License::Closed) => (
                Verdict::Blocking,
                format!("{shown}: it needs the permission of its author"),
            ),
            (None, License::Unknown) => (
                Verdict::Check,
                format!("{shown}: check that it can be included, or ask its author"),
            ),
        },
        Target::CurseForge if permission.approved => (
            Verdict::Compliant,
            "Marked as being on CurseForge's list of approved mods: credit its author in the \
             description of the pack"
                .into(),
        ),
        Target::CurseForge => match kind {
            License::Closed => (
                Verdict::Blocking,
                format!("{shown}: CurseForge refuses it, even with the permission of its author"),
            ),
            _ => (
                Verdict::Check,
                "Not on CurseForge: only accepted if it is on its list of approved mods".into(),
            ),
        },
        Target::Server => match kind {
            License::Open => (Verdict::Compliant, shown),
            _ => (
                Verdict::Check,
                format!("{shown}: fine on your own server, but do not give this archive to others"),
            ),
        },
    }
}

/// Address in a Modrinth pack. Its format only allows a few hosts.
pub fn modrinth_url(file: &File) -> Option<&str> {
    let (url, host) = match (&file.modrinth, &file.github) {
        (Some(source), _) => (&source.url, "https://cdn.modrinth.com/"),
        (None, Some(source)) => (&source.url, "https://github.com/"),
        (None, None) => return None,
    };
    let is_valid = url.starts_with(host) && url.bytes().all(|byte| byte.is_ascii_graphic());
    is_valid.then_some(url)
}

pub fn is_linked(file: &File, target: Target) -> bool {
    match target {
        Target::Modrinth => modrinth_url(file).is_some(),
        Target::CurseForge => file.curseforge.is_some(),
        Target::Server => false,
    }
}

/// Every file to distribute, the most serious first.
pub fn check(
    project: &Project,
    store: &Store,
    jars: &HashMap<String, Arc<Jar>>,
    target: Target,
) -> Vec<Right> {
    let mut found: Vec<Right> = project
        .enabled()
        .map(|(key, file)| {
            let entry = &project.manifest.mods[key];
            let right = |verdict, reason, included| Right {
                key: key.clone(),
                name: entry.name.clone(),
                verdict,
                reason,
                included,
            };
            if is_linked(file, target) {
                let from_github = target == Target::Modrinth && file.modrinth.is_none();
                let reason = if from_github {
                    "Downloaded from GitHub, which Modrinth accepts".into()
                } else {
                    format!("Downloaded from {target}")
                };
                return right(Verdict::Compliant, reason, false);
            }
            if !store.has(file) {
                let reason = "This file has to be included, but it is not on this computer";
                return right(Verdict::Check, reason.into(), true);
            }
            let license = license(&entry.permission, jars.get(&file.sha512).map(AsRef::as_ref));
            let (verdict, reason) = included(target, &entry.permission, &license);
            right(verdict, reason, true)
        })
        .collect();
    if target != Target::Server {
        let hidden = files(&project.content())
            .into_iter()
            .filter(|path| path.ends_with(".jar"));
        found.extend(hidden.map(|path| {
            Right {
                name: path.clone(),
                key: format!("content/{path}"),
                verdict: Verdict::Check,
                reason:
                    "A jar among the files of the project: add it to the mods for it to be checked"
                        .into(),
                included: true,
            }
        }));
    }
    found.sort_by(|a, b| {
        (b.verdict, a.name.to_lowercase()).cmp(&(a.verdict, b.name.to_lowercase()))
    });
    found
}

pub fn count(rights: &[Right]) -> BTreeMap<Verdict, usize> {
    let mut counts = BTreeMap::new();
    for right in rights {
        *counts.entry(right.verdict).or_default() += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licenses_are_recognized_as_mods_write_them() {
        for open in [
            "MIT",
            "MIT License",
            "The MIT License",
            "GNU LGPL 3.0",
            "LGPL-3.0-or-later",
            "GPLv3",
            "Apache-2.0",
            "CC0-1.0",
            "MPL 2.0",
            "MIT OR Apache-2.0",
            "GPL-3.0-only",
        ] {
            assert_eq!(classify(open), License::Open, "{open}");
        }
        for closed in [
            "All Rights Reserved",
            "All rights reserved",
            "ARR",
            "ARR (code)",
        ] {
            assert_eq!(classify(closed), License::Closed, "{closed}");
        }
        for unknown in [
            "",
            "Custom",
            "CC-BY-NC-SA-4.0",
            "CC-BY-NC 4.0",
            "Polyform Shield",
            "MITIGATED",
            "MIT, assets ARR",
            "Code: MIT, Assets: CC BY-NC",
            "Creative Commons",
        ] {
            assert_ne!(classify(unknown), License::Open, "{unknown}");
        }
    }

    #[test]
    fn a_personal_permission_is_only_worth_something_on_modrinth() {
        let agreed = Permission {
            proof: Some("https://example.com".into()),
            ..Permission::default()
        };
        let verdict = |target| included(target, &agreed, "All Rights Reserved").0;
        assert_eq!(verdict(Target::Modrinth), Verdict::Compliant);
        assert_eq!(verdict(Target::CurseForge), Verdict::Blocking);
    }
}
