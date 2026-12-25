//! Edits every config of a folder in memory, and checks the result with other parsers.

mod comments;
mod json5;
mod toml;

use std::{collections::BTreeMap, fs, path::Path, time::Instant};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use walkdir::WalkDir;

const KEYS_PER_FILE: usize = 25;

enum Document {
    Json(json5::Document),
    Toml(toml::Document),
}

impl Document {
    fn parse(is_toml: bool, text: &str) -> Result<Self> {
        Ok(if is_toml {
            Self::Toml(toml::Document::parse(text)?)
        } else {
            Self::Json(json5::Document::parse(text)?)
        })
    }

    fn text(&self) -> String {
        match self {
            Self::Json(document) => document.text().to_owned(),
            Self::Toml(document) => document.text().to_owned(),
        }
    }

    fn set(&mut self, path: &[String], value: &Value) -> Result<()> {
        match self {
            Self::Json(document) => document.set(path, value),
            Self::Toml(document) => document.set(path, value),
        }
    }

    fn remove(&mut self, path: &[String]) -> Result<()> {
        match self {
            Self::Json(document) => document.remove(path),
            Self::Toml(document) => document.remove(path),
        }
    }
}

/// Reads with a parser that the editor does not use.
fn read(is_toml: bool, text: &str) -> Result<Value> {
    let text = text.trim_start_matches('\u{feff}');
    Ok(if is_toml {
        serde_json::to_value(text.parse::<::toml::Table>()?)?
    } else {
        ::json5::from_str(text)?
    })
}

fn keys(value: &Value, path: &mut Vec<String>, found: &mut Vec<Vec<String>>) {
    let children: Vec<(String, &Value)> = match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| (key.clone(), value))
            .collect(),
        Value::Array(items) => (0..)
            .map(|i: usize| i.to_string())
            .zip(items)
            .filter(|(_, item)| item.is_object())
            .collect(),
        _ => return,
    };
    for (key, value) in children {
        path.push(key);
        match value {
            Value::Object(map) if !map.is_empty() => keys(value, path, found),
            Value::Array(items) if items.iter().any(Value::is_object) => keys(value, path, found),
            _ => found.push(path.clone()),
        }
        path.pop();
    }
}

fn at<'a>(value: &'a mut Value, path: &[String]) -> &'a mut Value {
    path.iter().fold(value, |value, key| match value {
        Value::Array(items) => &mut items[key.parse::<usize>().unwrap_or(0)],
        value => &mut value[key],
    })
}

fn other(value: &Value) -> Value {
    match value {
        Value::Bool(value) => json!(!value),
        Value::Number(number) => match number.as_i64() {
            Some(number) => json!(number / 2 + 1),
            None => json!(number.as_f64().unwrap_or(0.0) / 2.0 + 0.25),
        },
        Value::String(text) => json!(format!("{text} it's \"new\" \\ é")),
        Value::Array(items) => {
            let mut items = items.clone();
            items.extend(items.first().cloned());
            json!(items)
        }
        _ => json!("new"),
    }
}

fn check_key(is_toml: bool, text: &str, values: &Value, path: &[String]) -> Result<()> {
    let mut expected = values.clone();
    let target = at(&mut expected, path);
    let old = target.clone();
    *target = other(&old);
    let new = target.clone();

    let mut document = Document::parse(is_toml, text)?;
    document.set(path, &new).context("change")?;
    let changed = document.text();
    if read(is_toml, &changed).context("reading the change")? != expected {
        bail!("change: wrong values");
    }
    if !old.is_array() && !old.is_object() {
        let count = text.split('\n').count();
        let same = text
            .split('\n')
            .zip(changed.split('\n'))
            .filter(|(a, b)| a == b)
            .count();
        if changed.split('\n').count() != count || same + 1 < count {
            bail!("change: other lines were modified");
        }
    }

    let (key, parent) = path.split_last().context("empty path")?;
    if let Value::Object(map) = at(&mut expected, parent) {
        map.shift_remove(key);
    }
    document.remove(path).context("removal")?;
    if read(is_toml, &document.text()).context("reading the removal")? != expected {
        bail!("removal: wrong values");
    }
    document.set(path, &old).context("addition")?;
    if read(is_toml, &document.text()).context("reading the addition")? != *values {
        bail!("addition: wrong values");
    }
    Ok(())
}

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (folder, crlf) = match arguments.as_slice() {
        [folder] => (folder, false),
        [folder, option] if option == "--crlf" => (folder, true),
        _ => bail!("usage: lossless-editing-prototype <folder> [--crlf]"),
    };
    let mut counts = BTreeMap::<(&str, &str), usize>::new();
    let start = Instant::now();
    for entry in WalkDir::new(Path::new(folder)).sort_by_file_name() {
        let entry = entry?;
        let extension = entry.path().extension().unwrap_or_default();
        let kind = match extension.to_str() {
            Some("toml") => "toml",
            Some("json") => "json",
            Some("json5") => "json5",
            _ => continue,
        };
        let is_toml = kind == "toml";
        let name = entry.path().strip_prefix(folder)?.display().to_string();
        let mut count = |what| *counts.entry((kind, what)).or_default() += 1;
        count("files");
        let Ok(mut text) = String::from_utf8(fs::read(entry.path())?) else {
            count("not UTF-8");
            println!("{name}: not UTF-8");
            continue;
        };
        if crlf && !text.contains('\r') {
            text = text.replace('\n', "\r\n");
        }
        let (document, values) = match (Document::parse(is_toml, &text), read(is_toml, &text)) {
            (Ok(document), Ok(values)) => (document, values),
            (document, values) => {
                count("not read by one of the parsers");
                let show = |error: Option<String>| error.unwrap_or("fine".into());
                println!(
                    "{name}: editor {}, other parser {}",
                    show(document.err().map(|e| e.to_string().replace('\n', " "))),
                    show(values.err().map(|e| e.to_string().replace('\n', " "))),
                );
                continue;
            }
        };
        if document.text() != text {
            count("not written back identically");
            println!("{name}: not written back identically");
        }
        let mut paths = Vec::new();
        keys(&values, &mut Vec::new(), &mut paths);
        let step = paths.len().div_ceil(KEYS_PER_FILE).max(1);
        for path in paths.iter().step_by(step) {
            count("keys tried");
            if let Err(error) = check_key(is_toml, &text, &values, path) {
                count("keys failed");
                println!("{name}: {}: {error:#}", path.join(" > ").escape_debug());
            }
        }
    }
    println!();
    for ((kind, what), count) in counts {
        println!("{kind:6}{count:7} {what}");
    }
    println!("{:.1} s", start.elapsed().as_secs_f32());
    Ok(())
}
