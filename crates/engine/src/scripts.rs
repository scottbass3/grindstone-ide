//! Types for KubeJS scripts.

use std::{fs, path::Path};

use anyhow::{Result, bail};
use serde_json::json;

use crate::{
    log::{Level, Record},
    pack::Loader,
    paths,
    problems::{Problem, Severity},
    project::Project,
};

pub use grindstone_kube_types::Report;

const FOLDERS: [(&str, &str); 3] = [
    ("server_scripts", "server"),
    ("client_scripts", "client"),
    ("startup_scripts", "startup"),
];

/// What the console says about a script.
#[derive(Debug, PartialEq)]
pub enum Said {
    /// The game read this file again: what it said about it before is outdated.
    Loaded(String),
    Failed(Problem),
    /// The recipes were changed, the last thing done by a reload.
    Finished,
}

pub fn said(record: &Record) -> Option<Said> {
    let side = record.logger.strip_prefix("KubeJS ")?.to_lowercase();
    let (folder, _) = FOLDERS.iter().find(|(_, name)| *name == side)?;
    let path = |file: &str| {
        let file = file.trim_start_matches(folder).trim_start_matches(':');
        format!("content/kubejs/{folder}/{file}")
    };
    if let Some(rest) = record.message.strip_prefix("Loaded script ") {
        return Some(Said::Loaded(path(rest.rsplit_once(" in ")?.0)));
    }
    if record.message.starts_with("Added ") && record.message.contains(" recipes, removed ") {
        return Some(Said::Finished);
    }
    if record.level != Level::Error {
        return None;
    }
    let (place, message) = record.message.split_once(": ")?;
    let (file, line) = place.rsplit_once('#')?;
    let line: usize = line.parse().ok()?;
    Some(Said::Failed(Problem {
        severity: Severity::Error,
        message: format!(
            "In the game: {}",
            message.replace("dev.latvian.mods.rhino.EcmaError: ", "")
        ),
        path: path(file),
        line: line.saturating_sub(1),
        column: 0,
    }))
}

/// Generates the types from the jars of the instance.
pub fn generate_types(project: &Project, prism: &Path, game: &Path) -> Result<Report> {
    if project.manifest.loader != Loader::NeoForge {
        bail!("Types can only be generated for NeoForge for now");
    }
    let report = grindstone_kube_types::generate(
        prism,
        &game.join("mods"),
        &project.content().join("kubejs"),
        &project.manifest.minecraft,
        &project.manifest.loader_version,
        &project.content().join(".probe"),
    )?;
    crate::release_memory();
    configure(project)?;
    Ok(report)
}

/// Tells the script checker where the types are, like ProbeJS does.
fn configure(project: &Project) -> Result<()> {
    for (folder, side) in FOLDERS {
        let folder = project.content().join("kubejs").join(folder);
        let path = folder.join("jsconfig.json");
        if !folder.is_dir() || path.exists() {
            continue;
        }
        let types = "../../.probe";
        let mut aliases = serde_json::Map::new();
        for name in ["@package", &format!("@side-only/{side}"), "@special"] {
            aliases.insert(name.to_owned(), json!([format!("{types}/{name}")]));
            aliases.insert(format!("{name}/*"), json!([format!("{types}/{name}/*")]));
        }
        let config = json!({
            "compilerOptions": {
                "checkJs": false,
                "skipLibCheck": true,
                "target": "ES2022",
                "lib": ["ES2022"],
                "module": "nodenext",
                "moduleResolution": "nodenext",
                "paths": aliases,
            },
            "typeAcquisition": { "enable": false },
            "include": [
                "./**/*.js",
                "./**/*.d.ts",
                format!("{types}/@package/**/*.d.ts"),
                format!("{types}/@side-only/{side}/**/*.d.ts"),
                format!("{types}/@special/**/*.d.ts"),
            ],
        });
        paths::write(&path, serde_json::to_string_pretty(&config)? + "\n")?;
    }
    Ok(())
}

pub fn has_scripts(project: &Project) -> bool {
    fs::read_dir(project.content().join("kubejs")).is_ok_and(|mut files| files.next().is_some())
}

pub fn has_types(project: &Project) -> bool {
    project.content().join(".probe").is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_console_points_to_scripts() {
        let record = |level, message: &str| Record {
            level,
            logger: "KubeJS Server".into(),
            message: message.into(),
            details: Vec::new(),
        };
        let path = "content/kubejs/server_scripts/a/hot.js".to_owned();
        assert_eq!(
            said(&record(
                Level::Info,
                "Loaded script server_scripts:a/hot.js in 0.001 s"
            )),
            Some(Said::Loaded(path.clone()))
        );
        let failure = "a/hot.js#3: Error in 'ServerEvents.recipes': TypeError: x";
        let Some(Said::Failed(problem)) = said(&record(Level::Error, failure)) else {
            panic!("the error is not recognized");
        };
        assert_eq!((problem.path, problem.line), (path, 2));
        let end = "Added 11 recipes, removed 14 recipes, modified 2 recipes, with 0 failed";
        assert_eq!(said(&record(Level::Info, end)), Some(Said::Finished));
        assert_eq!(said(&record(Level::Info, failure)), None);
        assert_eq!(said(&record(Level::Error, "Something else: 3")), None);
    }
}
