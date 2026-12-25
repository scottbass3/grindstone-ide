//! Config files reduced to a flat list of values.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde_json::Value;

pub type Values = BTreeMap<String, Value>;

pub enum Content {
    Values(Values),
    /// Unsupported format or invalid file, with the reason in the second case.
    Text(Option<String>),
}

pub fn read(name: &str, bytes: &[u8]) -> Content {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    if !matches!(extension, "toml" | "json" | "json5" | "jsonc") {
        return Content::Text(None);
    }
    match parse(extension, bytes) {
        Ok(value) => {
            let mut values = Values::new();
            flatten(String::new(), value, &mut values);
            Content::Values(values)
        }
        Err(error) => Content::Text(Some(error.to_string())),
    }
}

fn parse(extension: &str, bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
    if extension == "toml" {
        return Ok(from_toml(toml::Value::Table(text.parse()?)));
    }
    if text.trim().is_empty() {
        bail!("empty file");
    }
    match serde_json::from_str(text) {
        Ok(value) => Ok(value),
        Err(_) => Ok(json5::from_str(text)?),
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
fn flatten(path: String, value: Value, values: &mut Values) {
    match value {
        Value::Object(object) if !object.is_empty() => {
            for (key, value) in object {
                let path = if path.is_empty() {
                    key
                } else {
                    format!("{path} > {key}")
                };
                flatten(path, value, values);
            }
        }
        value => {
            values.insert(path, value);
        }
    }
}

/// Java writes the date in a comment each time it saves a `.properties` file.
pub fn same_lines(name: &str, a: &[u8], b: &[u8]) -> bool {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    if !matches!(extension, "properties" | "cfg" | "yaml" | "yml") {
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

pub fn same_items(a: &Value, b: &Value) -> bool {
    let (Value::Array(a), Value::Array(b)) = (a, b) else {
        return false;
    };
    let sorted = |list: &[Value]| {
        let mut items: Vec<String> = list.iter().map(Value::to_string).collect();
        items.sort();
        items
    };
    sorted(a) == sorted(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(name: &str, text: &str) -> Values {
        match read(name, text.as_bytes()) {
            Content::Values(values) => values,
            Content::Text(reason) => panic!("{reason:?}"),
        }
    }

    #[test]
    fn formatting_does_not_change_values() {
        assert_eq!(
            values("a.toml", "# note\n[a]\nb = 1\nc = [1, 2]\n"),
            values("a.toml", "a = { c = [1,2], b = 1 }"),
        );
        assert_eq!(
            values("a.json", "{\"a\": {\"b\": 1}}"),
            values("a.json5", "{ a: { b: 1, }, /* note */ }"),
        );
    }

    #[test]
    fn dates_in_comments_are_ignored() {
        assert!(same_lines(
            "a.properties",
            b"#Fri\na=1\n",
            b"#Sat\r\na=1\r\n"
        ));
        assert!(!same_lines("a.properties", b"a=1", b"a=2"));
        assert!(!same_lines("a.txt", b"#Fri", b"#Sat"));
    }

    #[test]
    fn list_order_is_told_apart_from_content() {
        let list = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        assert!(same_items(&list("[1, 2]"), &list("[2, 1]")));
        assert!(!same_items(&list("[1, 2]"), &list("[2, 2]")));
    }
}
