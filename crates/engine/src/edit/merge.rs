//! Three-way merge of a config, key by key.

use std::collections::BTreeSet;

use super::{Content, Document, Values, read};

/// Applies to `ours` what changed between `base` and `theirs`. Fails when both
/// sides changed the same key, or when the format is not supported.
pub fn merge(name: &str, base: &[u8], ours: &[u8], theirs: &[u8]) -> Option<String> {
    let (Content::Values(base), Content::Values(before), Content::Values(theirs)) =
        (read(name, base), read(name, ours), read(name, theirs))
    else {
        return None;
    };
    let mine = changed(&base, &before);
    let other = changed(&base, &theirs);
    let overlaps = |a: &[String], b: &[String]| a.starts_with(b) || b.starts_with(a);
    if other.iter().any(|key| {
        mine.iter().any(|own| overlaps(own, key)) && before.get(*key) != theirs.get(*key)
    }) {
        return None;
    }

    let mut document = Document::parse(name, std::str::from_utf8(ours).ok()?).ok()?;
    let mut expected = before.clone();
    for key in other {
        match theirs.get(key) {
            Some(value) => {
                if before.get(key) != Some(value) {
                    document.set(key, value).ok()?;
                }
                expected.insert(key.clone(), value.clone());
            }
            None => {
                if before.contains_key(key) {
                    document.remove(key).ok()?;
                }
                expected.remove(key);
            }
        }
    }
    let text = document.text().to_owned();
    // A table whose last key was removed stays, empty: not worth guessing.
    match read(name, text.as_bytes()) {
        Content::Values(values) if values == expected => Some(text),
        _ => None,
    }
}

fn changed<'a>(base: &'a Values, other: &'a Values) -> BTreeSet<&'a Vec<String>> {
    base.keys()
        .chain(other.keys())
        .filter(|key| base.get(*key) != other.get(*key))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "# Note\n[a]\nx = 1\ny = 2\n";

    #[test]
    fn different_keys_are_merged_and_comments_kept() {
        let ours = "# Note\n[a]\nx = 5 # mine\ny = 2\n";
        let theirs = "[a]\n\tx = 1\n\ty = 3\n\tz = true\n";
        let merged = merge(
            "a.toml",
            BASE.as_bytes(),
            ours.as_bytes(),
            theirs.as_bytes(),
        );
        assert_eq!(
            merged.as_deref(),
            Some("# Note\n[a]\nx = 5 # mine\ny = 3\nz = true\n")
        );
    }

    #[test]
    fn the_same_key_is_a_conflict() {
        let ours = b"[a]\nx = 5\ny = 2\n";
        assert_eq!(
            merge("a.toml", BASE.as_bytes(), ours, b"[a]\nx = 6\ny = 2\n"),
            None
        );
        assert!(merge("a.toml", BASE.as_bytes(), ours, b"[a]\nx = 5\ny = 2\n").is_some());
    }
}
