//! Config files reduced to a flat list of values, to compare what they mean.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde_json::Value;

use super::{extension, is_structured, json5};

pub type Values = BTreeMap<Vec<String>, Value>;

pub enum Content {
    Values(Values),
    /// Unsupported format or invalid file.
    Text,
}

/// Where and why a file cannot be read.
#[derive(Clone, Debug, PartialEq)]
pub struct Invalid {
    pub line: usize,
    pub column: usize,
    pub message: String,
    /// The game reads this file anyway.
    pub harmless: bool,
}

pub fn read(name: &str, bytes: &[u8]) -> Content {
    if !is_structured(name) {
        return Content::Text;
    }
    match parse(name, bytes) {
        Ok(value) => {
            let mut values = Values::new();
            flatten(&mut Vec::new(), value, &mut values);
            Content::Values(values)
        }
        Err(_) => Content::Text,
    }
}

fn parse(name: &str, bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
    if extension(name) == "toml" {
        return Ok(from_toml(toml::Value::Table(text.parse()?)));
    }
    if text.trim().is_empty() {
        bail!("empty file");
    }
    match serde_json::from_str(text) {
        Ok(value) => Ok(value),
        Err(_) => Ok(::json5::from_str(text)?),
    }
}

/// Keeps `inf` and `nan`, which JSON cannot hold.
fn from_toml(value: toml::Value) -> Value {
    match value {
        toml::Value::String(text) => text.into(),
        toml::Value::Integer(number) => number.into(),
        toml::Value::Float(number) if number.is_finite() => number.into(),
        toml::Value::Float(number) => number.to_string().into(),
        toml::Value::Boolean(value) => value.into(),
        toml::Value::Datetime(date) => date.to_string().into(),
        toml::Value::Array(list) => list.into_iter().map(from_toml).collect(),
        toml::Value::Table(table) => Value::Object(
            table
                .into_iter()
                .map(|(key, value)| (key, from_toml(value)))
                .collect(),
        ),
    }
}

/// Lists are kept whole: their items have no name to follow from one file to the other.
fn flatten(path: &mut Vec<String>, value: Value, values: &mut Values) {
    match value {
        Value::Object(object) if !object.is_empty() => {
            for (key, value) in object {
                path.push(key);
                flatten(path, value, values);
                path.pop();
            }
        }
        value => {
            values.insert(path.clone(), value);
        }
    }
}

/// Whether two versions of a file mean the same thing.
pub fn same(name: &str, a: &[u8], b: &[u8]) -> bool {
    a == b
        || match (read(name, a), read(name, b)) {
            (Content::Values(a), Content::Values(b)) => a == b,
            _ => same_lines(name, a, b),
        }
}

/// Java writes the date in a comment each time it saves a `.properties` file.
fn same_lines(name: &str, a: &[u8], b: &[u8]) -> bool {
    if !matches!(extension(name), "properties" | "cfg" | "yaml" | "yml") {
        return false;
    }
    let lines = |bytes| -> Vec<String> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|line| line.trim_end().to_owned())
            .filter(|line| !line.trim_start().starts_with('#') && !line.is_empty())
            .collect()
    };
    lines(a) == lines(b)
}

/// Zero-based line and column.
fn position(text: &str, at: usize) -> (usize, usize) {
    let before = &text[..text.floor_char_boundary(at)];
    let start = before.rfind('\n').map_or(0, |end| end + 1);
    (
        before.matches('\n').count(),
        before[start..].chars().count(),
    )
}

pub fn invalid(name: &str, bytes: &[u8]) -> Option<Invalid> {
    if !is_structured(name) {
        return None;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Some(Invalid {
            line: 0,
            column: 0,
            message: "This file is not UTF-8 text".into(),
            harmless: false,
        });
    };
    let at = |at: usize, message: String, harmless| {
        let (line, column) = position(text, at);
        Some(Invalid {
            line,
            column,
            message,
            harmless,
        })
    };
    if extension(name) == "toml" {
        let error = text.parse::<toml::Table>().err()?;
        let start = error.span().map_or(0, |span| span.start);
        let without_returns: String = text.replace('\r', "");
        return if without_returns.parse::<toml::Table>().is_ok() {
            at(
                start,
                "Stray carriage return: strict TOML readers refuse this file".into(),
                true,
            )
        } else {
            at(start, format!("Invalid TOML: {}", error.message()), false)
        };
    }
    if text.trim().is_empty() {
        return at(0, "Empty file".into(), true);
    }
    match json5::Document::parse(text) {
        Err(error) => at(
            error
                .downcast_ref::<json5::SyntaxError>()
                .map_or(0, |e| e.at),
            format!("Invalid JSON: {error}"),
            false,
        ),
        // Comments and trailing commas are fine for many mods, not for all of them.
        Ok(_) if extension(name) == "json" => {
            let error =
                serde_json::from_str::<serde::de::IgnoredAny>(text.trim_start_matches('\u{feff}'))
                    .err()?;
            Some(Invalid {
                line: error.line().saturating_sub(1),
                column: error.column().saturating_sub(1),
                message: "Not strict JSON (comment, trailing comma...): some mods refuse it".into(),
                harmless: true,
            })
        }
        Ok(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_does_not_change_the_meaning() {
        assert!(same(
            "a.toml",
            b"# note\n[a]\nb = 1\nc = [1, 2]\n",
            b"a = { c = [1,2], b = 1 }"
        ));
        assert!(same(
            "a.json",
            b"{\"a\": {\"b\": 1}}",
            b"{ a: { b: 1, }, /* note */ }"
        ));
        assert!(same("a.properties", b"#Fri\na=1\n", b"#Sat\r\na=1\r\n"));
        assert!(!same("a.properties", b"a=1", b"a=2"));
        assert!(!same("a.txt", b"#Fri", b"#Sat"));
    }

    #[test]
    fn invalid_files_say_where() {
        let error = invalid("a.toml", b"a = 1\nb = \n").unwrap();
        assert_eq!((error.line, error.harmless), (1, false));
        assert!(invalid("a.toml", b"a = 1\r\r\nb = 2\r\n").unwrap().harmless);
        let error = invalid("a.json", b"{\n  \"a\": 1\n  \"b\": 2\n}").unwrap();
        assert_eq!((error.line, error.column, error.harmless), (2, 2, false));
        assert!(invalid("a.json", b"{ \"a\": 1, }").unwrap().harmless);
        assert_eq!(invalid("a.json5", b"{ a: 1, }"), None);
        assert_eq!(invalid("a.txt", b"{"), None);
    }
}
