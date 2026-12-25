//! Version numbers and ranges, as each loader understands them.

use std::cmp::Ordering;

use crate::pack::Loader;

/// NeoForge compares versions like Maven's `ComparableVersion`.
mod maven {
    use std::cmp::Ordering;

    #[derive(Debug)]
    enum Item {
        Number(u64),
        Word(String),
        List(Vec<Item>),
    }

    const QUALIFIERS: [&str; 7] = ["alpha", "beta", "milestone", "rc", "snapshot", "", "sp"];

    impl Item {
        fn parse(text: &str, before_digit: bool) -> Self {
            if text.starts_with(|c: char| c.is_ascii_digit()) {
                return Item::Number(text.parse().unwrap_or(u64::MAX));
            }
            let word = match text {
                "a" if before_digit => "alpha",
                "b" if before_digit => "beta",
                "m" if before_digit => "milestone",
                "ga" | "final" | "release" => "",
                "cr" => "rc",
                text => text,
            };
            Item::Word(word.to_owned())
        }

        fn is_nothing(&self) -> bool {
            match self {
                Item::Number(number) => *number == 0,
                Item::Word(word) => word.is_empty(),
                Item::List(items) => items.is_empty(),
            }
        }
    }

    /// Unknown words come after every known one.
    fn rank(word: &str) -> (usize, &str) {
        match QUALIFIERS.iter().position(|known| *known == word) {
            Some(at) => (at, ""),
            None => (QUALIFIERS.len(), word),
        }
    }

    fn close(list: &mut Vec<Item>) {
        let mut at = list.len();
        while at > 0 {
            at -= 1;
            if list[at].is_nothing() {
                list.remove(at);
            } else if !matches!(list[at], Item::List(_)) {
                break;
            }
        }
    }

    fn parse(version: &str) -> Vec<Item> {
        // Each list is the last item of the one before.
        let mut stack = vec![Vec::new()];
        let mut current = String::new();
        let mut was_digit = false;
        for c in version.to_lowercase().chars() {
            let list = stack.last_mut().unwrap();
            if c == '.' || c == '-' {
                list.push(if current.is_empty() {
                    Item::Number(0)
                } else {
                    Item::parse(&current, false)
                });
                current.clear();
                if c == '-' {
                    stack.push(Vec::new());
                }
                continue;
            }
            let digit = c.is_ascii_digit();
            if !current.is_empty() && digit != was_digit {
                list.push(Item::parse(&current, digit));
                current.clear();
                stack.push(Vec::new());
            }
            was_digit = digit;
            current.push(c);
        }
        if !current.is_empty() {
            stack.last_mut().unwrap().push(Item::parse(&current, false));
        }
        while let Some(mut list) = stack.pop() {
            close(&mut list);
            match stack.last_mut() {
                Some(parent) => parent.push(Item::List(list)),
                None => return list,
            }
        }
        unreachable!()
    }

    fn compare_items(a: Option<&Item>, b: Option<&Item>) -> Ordering {
        use Item::{List, Number, Word};
        match (a, b) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => compare_items(b, a).reverse(),
            (Some(Number(number)), None) => number.cmp(&0),
            (Some(Word(word)), None) => rank(word).cmp(&rank("")),
            (Some(List(items)), None) => items
                .iter()
                .map(|item| compare_items(Some(item), None))
                .find(|order| order.is_ne())
                .unwrap_or(Ordering::Equal),
            (Some(Number(a)), Some(Number(b))) => a.cmp(b),
            (Some(Number(_)), Some(_)) => Ordering::Greater,
            (Some(_), Some(Number(_))) => Ordering::Less,
            (Some(Word(a)), Some(Word(b))) => rank(a).cmp(&rank(b)),
            (Some(List(_)), Some(Word(_))) => Ordering::Greater,
            (Some(Word(_)), Some(List(_))) => Ordering::Less,
            (Some(List(a)), Some(List(b))) => compare_lists(a, b),
        }
    }

    fn compare_lists(a: &[Item], b: &[Item]) -> Ordering {
        (0..a.len().max(b.len()))
            .map(|at| compare_items(a.get(at), b.get(at)))
            .find(|order| order.is_ne())
            .unwrap_or(Ordering::Equal)
    }

    pub fn compare(a: &str, b: &str) -> Ordering {
        compare_lists(&parse(a), &parse(b))
    }
}

/// Order of two versions, as Maven sees it.
pub fn compare(a: &str, b: &str) -> Ordering {
    maven::compare(a, b)
}

/// Fabric compares versions like semantic versioning, with any count of numbers.
fn semantic(a: &str, b: &str) -> Ordering {
    let split = |version: &str| -> (Vec<u64>, Option<Vec<Result<u64, String>>>) {
        // What follows "+" is build information.
        let version = version.split('+').next().unwrap_or(version);
        let (numbers, before_release) = match version.split_once('-') {
            Some((numbers, rest)) => (numbers, Some(rest)),
            None => (version, None),
        };
        let mut numbers: Vec<u64> = numbers.split('.').map(|n| n.parse().unwrap_or(0)).collect();
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        let part = |part: &str| part.parse().map_err(|_| part.to_owned());
        (
            numbers,
            before_release.map(|rest| rest.split('.').map(part).collect()),
        )
    };
    let ((a, a_before), (b, b_before)) = (split(a), split(b));
    a.cmp(&b).then_with(|| match (a_before, b_before) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        // Numbers come before words, like `Ok` before `Err`.
        (Some(a), Some(b)) => a.cmp(&b),
    })
}

/// Java that a version of Minecraft runs with.
pub fn java_major(minecraft: &str) -> u32 {
    let mut numbers = minecraft
        .split(['.', '-'])
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let mut next = || numbers.next().unwrap_or(0);
    match (next(), next(), next()) {
        (26.., _, _) => 25,
        (1, 21.., _) | (1, 20, 5..) => 21,
        (1, 18.., _) => 17,
        (1, 17, _) => 16,
        (1, _, _) => 8,
        _ => 21,
    }
}

/// Whether a version is accepted. Ranges that cannot be read accept everything.
pub fn accepts(loader: Loader, range: &str, version: &str) -> bool {
    match loader {
        Loader::NeoForge | Loader::Forge => maven_range(range, version),
        Loader::Fabric | Loader::Quilt => range.split("||").any(|range| {
            range
                .split_whitespace()
                .all(|part| predicate(part, version))
        }),
    }
}

/// `[1.0,2.0)`, or several of them separated by commas.
fn maven_range(range: &str, version: &str) -> bool {
    let mut rest = range.trim();
    if !rest.starts_with(['[', '(']) {
        // A bare version is a recommendation.
        return true;
    }
    while let Some(start) = rest.find(['[', '(']) {
        let Some(length) = rest[start..].find([']', ')']) else {
            return true;
        };
        let end = start + length;
        let inner = &rest[start + 1..end];
        let (low, high) = inner.split_once(',').unwrap_or((inner, inner));
        let (low, high) = (low.trim(), high.trim());
        let above = low.is_empty()
            || match maven::compare(version, low) {
                Ordering::Greater => true,
                Ordering::Equal => rest[start..].starts_with('['),
                Ordering::Less => false,
            };
        let below = high.is_empty()
            || match maven::compare(version, high) {
                Ordering::Less => true,
                Ordering::Equal => rest[end..].starts_with(']'),
                Ordering::Greater => false,
            };
        if above && below {
            return true;
        }
        rest = &rest[end + 1..];
    }
    false
}

/// One condition of a Fabric range, such as `>=1.0`, `~1.2` or `1.21.x`.
fn predicate(range: &str, version: &str) -> bool {
    let start = range
        .find(|c: char| !"<>=~^".contains(c))
        .unwrap_or(range.len());
    let (operator, wanted) = range.split_at(start);
    if wanted.is_empty() || wanted == "*" {
        return true;
    }
    let numbers =
        |text: &str| -> Vec<String> { text.split(['.', '-', '+']).map(str::to_owned).collect() };
    let same_start = |count: usize| {
        let (wanted, version) = (numbers(wanted), numbers(version));
        (0..count).all(|at| {
            wanted
                .get(at)
                .is_none_or(|part| version.get(at).map_or("0", String::as_str) == part)
        })
    };
    if operator.is_empty() || operator == "=" {
        if let Some(at) = numbers(wanted)
            .iter()
            .position(|part| matches!(part.as_str(), "x" | "X" | "*"))
        {
            return same_start(at);
        }
        return semantic(version, wanted) == Ordering::Equal;
    }
    // `<2.0-` also refuses the betas of 2.0.
    let order = semantic(version, wanted.trim_end_matches('-'));
    match operator {
        ">=" => order != Ordering::Less,
        "<=" => order != Ordering::Greater,
        ">" => order == Ordering::Greater,
        "<" => order == Ordering::Less,
        "~" => order != Ordering::Less && same_start(2),
        "^" => order != Ordering::Less && same_start(1),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_version_of_the_game_has_its_java() {
        let found = [
            "1.12.2", "1.17.1", "1.18.2", "1.20.1", "1.20.6", "1.21.1", "26.1.2",
        ];
        assert_eq!(found.map(java_major), [8, 16, 17, 17, 21, 21, 25]);
    }

    #[test]
    fn versions_are_ordered() {
        for (compare, sorted) in [
            (
                maven::compare as fn(&str, &str) -> Ordering,
                &[
                    "1.0-alpha",
                    "1.0-beta.2",
                    "1.0-beta.10",
                    "1.0-rc1",
                    "1.0",
                    "1.0-1",
                    "1.0.1",
                    "1.10",
                ][..],
            ),
            (
                maven::compare,
                &["1.21-2.3.0", "1.21-3.1.0c", "1.21.1-2.6.20", "1.21.1-3.1.1"],
            ),
            (
                semantic,
                &[
                    "1.0-alpha",
                    "1.0-beta.2",
                    "1.0-beta.10",
                    "1.0-pre",
                    "1.0",
                    "1.0.1",
                    "1.10",
                ],
            ),
        ] {
            for pair in sorted.windows(2) {
                assert_eq!(compare(pair[0], pair[1]), Ordering::Less, "{pair:?}");
                assert_eq!(compare(pair[1], pair[0]), Ordering::Greater, "{pair:?}");
            }
            assert_eq!(compare("1.0", "1.0.0"), Ordering::Equal);
        }
        assert_eq!(semantic("6.0.10+mc1.21.1", "6.0.10"), Ordering::Equal);
    }

    #[test]
    fn neoforge_ranges() {
        let accepts = |range, version| super::accepts(Loader::NeoForge, range, version);
        assert!(accepts("[2101.2.7-build.81,)", "2101.2.7-build.85"));
        assert!(!accepts("[2101.2.7-build.81,)", "2101.2.6"));
        assert!(accepts("[1.21,1.21.2)", "1.21.1"));
        assert!(!accepts("[1.21,1.21.1)", "1.21.1"));
        assert!(accepts("[1.0],[2.0,)", "2.5"));
        assert!(!accepts("[1.0]", "1.1"));
        assert!(accepts("*", "1.1"));
        assert!(accepts("[1.21-3.1.0c,]", "1.21.1-3.1.1"));
    }

    #[test]
    fn fabric_ranges() {
        let accepts = |range, version| super::accepts(Loader::Fabric, range, version);
        assert!(accepts(">=1.0 <2", "1.5"));
        assert!(!accepts(">=1.0 <2", "2.0"));
        assert!(accepts("~1.21", "1.21.1"));
        assert!(!accepts("~1.21", "1.22"));
        assert!(accepts("^1.2", "1.9"));
        assert!(accepts("1.21.x", "1.21.4"));
        assert!(accepts("1.0 || 2.0", "2.0"));
    }
}
