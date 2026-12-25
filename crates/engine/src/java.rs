//! Finding the Java that a version of the game needs.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Result, bail};

use crate::paths;

pub fn program() -> &'static str {
    if cfg!(windows) { "java.exe" } else { "java" }
}

/// `1.8.0_402` is Java 8.
fn major(version: &str) -> Option<u32> {
    let version = version.strip_prefix("1.").unwrap_or(version);
    let end = version.find(|c: char| !c.is_ascii_digit());
    version[..end.unwrap_or(version.len())].parse().ok()
}

/// Java of a folder that has `bin/java`.
fn major_of(home: &Path) -> Option<u32> {
    let text = fs::read_to_string(home.join("release")).ok()?;
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("JAVA_VERSION="))?;
    major(line.trim().trim_matches('"'))
}

/// Where the IDE installs its own.
pub fn folder() -> PathBuf {
    paths::data().join("game/java")
}

pub fn find(wanted: u32, prism: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("GRINDSTONE_JAVA") {
        return Ok(path.into());
    }
    let mut parents = vec![folder()];
    parents.extend(prism.map(|prism| prism.join("java")));
    parents.push("/usr/lib/jvm".into());
    let homes = parents
        .iter()
        .filter_map(|parent| fs::read_dir(parent).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .chain(std::env::var_os("JAVA_HOME").map(PathBuf::from));
    for home in homes {
        // On macOS, the home is inside the bundle.
        for home in [home.join("jre.bundle/Contents/Home"), home] {
            let bin = home.join("bin").join(program());
            if bin.exists() && major_of(&home) == Some(wanted) {
                return Ok(bin);
            }
        }
    }
    if let Ok(answer) = Command::new(program()).arg("-version").output() {
        let text = String::from_utf8_lossy(&answer.stderr).into_owned();
        if text.split('"').nth(1).and_then(major) == Some(wanted) {
            return Ok(program().into());
        }
    }
    bail!("Java {wanted} was not found on this computer")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_of_java_are_read() {
        let found = ["1.8.0_402", "17.0.9", "25", "21-ea"].map(major);
        assert_eq!(found, [Some(8), Some(17), Some(25), Some(21)]);
    }
}
