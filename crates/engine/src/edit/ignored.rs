//! Keys that change on their own, left out of comparisons and never exchanged.

use std::collections::BTreeSet;

use super::{Content, Document, read, same};

/// What to leave out of one file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ignored {
    /// The whole file.
    pub whole: bool,
    keys: Vec<Vec<String>>,
}

/// Splits `a."b.c".d`, as in TOML. A plain text is a single key.
pub fn split_key(text: &str) -> Vec<String> {
    toml_edit::Key::parse(text)
        // `*` alone is easier to write by hand than the quotes TOML asks for.
        .or_else(|_| toml_edit::Key::parse(&text.replace('*', "\"*\"")))
        .map_or_else(
            |_| vec![text.to_owned()],
            |keys| keys.iter().map(|key| key.get().to_owned()).collect(),
        )
}

pub fn join_key(path: &[String]) -> String {
    let parts: Vec<String> = path
        .iter()
        .map(|key| toml_edit::Key::new(key).display_repr().into_owned())
        .collect();
    parts.join(".")
}

impl Ignored {
    pub fn new<'a>(whole: bool, keys: impl IntoIterator<Item = &'a String>) -> Self {
        Self {
            whole,
            keys: keys.into_iter().map(|key| split_key(key)).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.whole && self.keys.is_empty()
    }

    /// A section covers everything inside it, and `*` stands for any name.
    pub fn covers(&self, path: &[String]) -> bool {
        self.whole
            || self.keys.iter().any(|key| {
                key.len() <= path.len()
                    && key
                        .iter()
                        .zip(path)
                        .all(|(wanted, name)| wanted == "*" || wanted == name)
            })
    }

    pub fn same(&self, name: &str, a: &[u8], b: &[u8]) -> bool {
        if self.whole || same(name, a, b) {
            return true;
        }
        !self.keys.is_empty()
            && changed_keys(name, a, b)
                .is_some_and(|changed| changed.iter().all(|path| self.covers(path)))
    }

    /// `into`, with the ignored values of `from`. Unchanged if the format is not supported.
    pub fn carry(&self, name: &str, into: &[u8], from: &[u8]) -> Vec<u8> {
        if self.whole {
            return from.to_vec();
        }
        self.try_carry(name, into, from)
            .unwrap_or_else(|| into.to_vec())
    }

    fn try_carry(&self, name: &str, into: &[u8], from: &[u8]) -> Option<Vec<u8>> {
        if self.keys.is_empty() {
            return None;
        }
        let (Content::Values(old), Content::Values(new)) = (read(name, into), read(name, from))
        else {
            return None;
        };
        let mut document = Document::parse(name, std::str::from_utf8(into).ok()?).ok()?;
        for (path, value) in &new {
            if self.covers(path) && old.get(path) != Some(value) {
                document.set(path, value).ok()?;
            }
        }
        Some(document.text().as_bytes().to_vec())
    }
}

/// Keys whose value differs, or `None` when the format cannot tell.
pub fn changed_keys(name: &str, a: &[u8], b: &[u8]) -> Option<BTreeSet<Vec<String>>> {
    let (Content::Values(a), Content::Values(b)) = (read(name, a), read(name, b)) else {
        return None;
    };
    Some(
        a.keys()
            .chain(b.keys())
            .filter(|key| a.get(*key) != b.get(*key))
            .cloned()
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ignored(keys: &[&str]) -> Ignored {
        let keys: Vec<String> = keys.iter().map(|key| (*key).to_owned()).collect();
        Ignored::new(false, &keys)
    }

    #[test]
    fn keys_are_written_like_in_toml() {
        for path in [vec!["a", "b.c", "d"], vec!["*", "x y"], vec!["Été"]] {
            let path: Vec<String> = path.into_iter().map(str::to_owned).collect();
            assert_eq!(split_key(&join_key(&path)), path);
        }
        assert_eq!(split_key("a.*.b"), ["a", "*", "b"]);
    }

    #[test]
    fn ignored_values_are_not_differences() {
        let rules = ignored(&["stats", "players.\"*\".seen"]);
        let (a, b) = (
            br#"{"x": 1, "stats": {"time": 1}, "players": {"bob": {"seen": 1, "op": true}}}"#,
            br#"{"x": 1, "stats": {"time": 9, "n": 2}, "players": {"bob": {"seen": 5, "op": true}}}"#,
        );
        assert!(rules.same("a.json", a, b));
        assert!(!rules.same("a.json", a, br#"{"x": 2}"#));
        assert!(!ignored(&[]).same("a.json", a, b));
    }

    #[test]
    fn the_other_values_travel_alone() {
        let project = b"# Ours\n[a]\nx = 5 # chosen\ntime = 1\n";
        let instance = b"[a]\nx = 1\ntime = 99\n";
        let sent = ignored(&["a.time"]).carry("a.toml", project, instance);
        assert_eq!(
            String::from_utf8(sent).unwrap(),
            "# Ours\n[a]\nx = 5 # chosen\ntime = 99\n"
        );
    }
}
