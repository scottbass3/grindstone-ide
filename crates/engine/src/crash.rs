//! Reading crash reports: what happened, and which mods are involved.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub description: String,
    /// The exception, then its causes.
    pub causes: Vec<String>,
    /// Code where the last cause happened.
    pub place: String,
    /// Most likely first.
    pub suspects: Vec<Suspect>,
    pub file: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Suspect {
    pub id: String,
    pub clues: Vec<String>,
}

/// Their frames are in every report.
const PLATFORM: &[&str] = &[
    "minecraft",
    "neoforge",
    "java",
    "fml",
    "fabricloader",
    "fabric-loader",
    "mixinextras",
];

/// First report written since the game started: broken mods often cause a
/// second crash that points to another mod.
pub fn find(game: &Path, errors: &Path, since: SystemTime) -> Report {
    let first = |folder: &Path, prefix: &str| {
        fs::read_dir(folder)
            .ok()?
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
            .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
            .filter(|(time, _)| *time >= since)
            .min()
            .map(|(_, path)| path)
    };
    if let Some(path) = first(&game.join("crash-reports"), "crash-")
        && let Ok(text) = fs::read_to_string(&path)
    {
        return Report {
            file: Some(path),
            ..read(&text)
        };
    }
    if let Some(path) = first(game, "hs_err_pid") {
        return Report {
            description: "Java itself crashed. A graphics driver or a native library is often \
                          the cause"
                .into(),
            file: Some(path),
            ..Report::default()
        };
    }
    let text = fs::read_to_string(errors).unwrap_or_default();
    let mut report = read(&text);
    if report.description.is_empty() {
        report.description = if report.causes.is_empty() {
            "The game stopped without a crash report"
        } else {
            "The game stopped while starting"
        }
        .into();
    }
    report
}

pub fn read(text: &str) -> Report {
    let mut report = Report::default();
    let mut clues: BTreeMap<String, (u32, Vec<String>)> = BTreeMap::new();
    let mut blame = |id: &str, weight: u32, clue: String| {
        let valid = |c: char| c.is_ascii_alphanumeric() || "_-".contains(c);
        if id.is_empty() || !id.chars().all(valid) || PLATFORM.contains(&id) {
            return;
        }
        let entry = clues.entry(id.to_owned()).or_default();
        entry.0 += weight;
        if entry.1.len() < 4 && !entry.1.contains(&clue) {
            entry.1.push(clue);
        }
    };

    // The list of mods at the end mentions all of them.
    let end = text.find("-- System Details --").unwrap_or(text.len());
    let mut in_stack = false;
    // The closer to the error, the more a frame counts.
    let mut depth = 0;
    let mut waiting_exception = false;
    let mut waiting_place = false;
    for line in text[..end].lines() {
        let trimmed = line.trim();
        if let Some(description) = trimmed.strip_prefix("Description:") {
            report.description = description.trim().to_owned();
            waiting_exception = true;
            continue;
        }
        if let Some(id) = trimmed
            .strip_prefix("-- Mod loading issue for: ")
            .and_then(|rest| rest.strip_suffix(" --"))
        {
            blame(id, 100, "Named by the loader as the mod that failed".into());
        }
        if let Some(message) = trimmed.strip_prefix("Failure message:") {
            report.causes.push(message.trim().to_owned());
        }
        for (marker, clue) in [
            (
                "provided by '",
                "Its code failed while the game was starting",
            ),
            ("from mod ", "One of its changes to the game's code failed"),
        ] {
            if let Some((_, rest)) = trimmed.split_once(marker) {
                let id = rest
                    .split(|c: char| !c.is_ascii_alphanumeric() && !"_-".contains(c))
                    .next()
                    .unwrap_or_default();
                blame(id, 60, clue.into());
            }
        }
        if let Some(frame) = trimmed.strip_prefix("at ") {
            in_stack = true;
            depth += 1;
            let weight = 12u32.saturating_sub(depth).max(1);
            let place = frame.split('(').next().unwrap_or(frame);
            if std::mem::take(&mut waiting_place) {
                report.place = place.rsplit('/').next().unwrap_or(place).to_owned();
            }
            if let Some(module) = place.split("TRANSFORMER/").nth(1)
                && let Some((id, _)) = module.split_once('@')
            {
                let code = place.rsplit('/').next().unwrap_or(place);
                blame(id, weight, format!("In the error's path: {code}"));
            }
            // Code added by a mixin is named after its mod: `handler$abc000$sodium$render`.
            let method = place.rsplit('.').next().unwrap_or_default();
            let mut parts = method.split('$');
            if parts.next().is_some_and(|kind| {
                matches!(
                    kind,
                    "handler" | "redirect" | "wrapOperation" | "modify" | "constant"
                )
            }) {
                let id = parts.nth(1).unwrap_or_default();
                blame(
                    id,
                    weight,
                    format!("Changes the code that failed: {method}"),
                );
            }
            continue;
        }
        let is_cause = trimmed.starts_with("Caused by");
        if is_cause {
            depth = 0;
        }
        let is_exception = !trimmed.is_empty() && waiting_exception;
        if (is_exception || is_cause) && report.causes.len() < 8 {
            let cause = trimmed
                .trim_start_matches("Caused by")
                .trim_start_matches([' ', ':', '0', '1', '2', '3']);
            if !report.causes.iter().any(|known| known == cause) {
                report.causes.push(cause.to_owned());
                waiting_place = true;
            }
            waiting_exception = false;
        } else if in_stack && !trimmed.starts_with("...") {
            in_stack = false;
        }
    }
    let mut suspects: Vec<_> = clues.into_iter().collect();
    suspects.sort_by_key(|(_, (weight, _))| std::cmp::Reverse(*weight));
    report.suspects = suspects
        .into_iter()
        .take(5)
        .map(|(id, (_, clues))| Suspect { id, clues })
        .collect();
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mod_named_by_the_loader_comes_first() {
        let report = read(
            "---- Minecraft Crash Report ----
Description: Mod loading failures have occurred
net.neoforged.ModLoadingCrashException: Mod loading has failed

-- Mod loading issue for: supplementaries --
Details:
	Caused by 0: java.lang.ArrayIndexOutOfBoundsException: Index 2048
		at TRANSFORMER/zeta@1.1-40/org.violetmoon.Remapper.create(Remapper.java:133) ~[x]
	Failure message: Supplementaries encountered an error

-- System Details --
	Mod List: sodium
",
        );
        assert_eq!(report.description, "Mod loading failures have occurred");
        assert_eq!(report.suspects[0].id, "supplementaries");
        assert_eq!(report.suspects[1].id, "zeta");
        assert!(
            report
                .causes
                .contains(&"java.lang.ArrayIndexOutOfBoundsException: Index 2048".into())
        );
    }

    #[test]
    fn mixins_reveal_their_mod() {
        let report = read(
            "Description: Rendering
java.lang.NullPointerException: x
	at TRANSFORMER/minecraft@1.21.1/net.minecraft.client.Minecraft.handler$cin000$sodium$postInit(M.java:1) ~[c]
",
        );
        assert_eq!(report.causes, ["java.lang.NullPointerException: x"]);
        assert_eq!(
            report.place,
            "net.minecraft.client.Minecraft.handler$cin000$sodium$postInit"
        );
        assert_eq!(report.suspects[0].id, "sodium");
    }
}
