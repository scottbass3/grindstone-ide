//! TOML editing. As for JSON5, a change replaces a range of the text; `toml_edit`
//! says where each key and value is.

use std::ops::Range;

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use toml_edit::{Array, InlineTable, Item, Key, Table, TableLike, Value as Toml};

use crate::comments;

pub struct Document {
    text: String,
    inner: toml_edit::Document<String>,
}

enum Parent<'a> {
    Table(&'a Table),
    Inline(&'a InlineTable),
}

impl<'a> Parent<'a> {
    fn get(&self, key: &str) -> Option<(&'a Key, &'a Item)> {
        match self {
            Self::Table(table) => table.get_key_value(key),
            Self::Inline(table) => TableLike::get_key_value(*table, key),
        }
    }
}

impl Document {
    pub fn parse(text: &str) -> Result<Self> {
        Ok(Self {
            text: text.to_owned(),
            inner: toml_edit::Document::parse(text.to_owned())?,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    fn parent(&self, path: &[String]) -> Option<Parent<'_>> {
        enum Step<'a> {
            Item(&'a Item),
            Table(&'a Table),
            Value(&'a Toml),
        }
        let index = |key: &String| key.parse::<usize>().ok();
        let mut step = Step::Table(self.inner.as_table());
        for key in path {
            step = match step {
                Step::Table(table) | Step::Item(Item::Table(table)) => Step::Item(table.get(key)?),
                Step::Item(Item::ArrayOfTables(tables)) => Step::Table(tables.get(index(key)?)?),
                Step::Value(value) | Step::Item(Item::Value(value)) => match value {
                    Toml::InlineTable(table) => Step::Value(table.get(key)?),
                    Toml::Array(items) => Step::Value(items.get(index(key)?)?),
                    _ => return None,
                },
                Step::Item(Item::None) => return None,
            };
        }
        match step {
            Step::Table(table) | Step::Item(Item::Table(table)) => Some(Parent::Table(table)),
            Step::Value(Toml::InlineTable(table))
            | Step::Item(Item::Value(Toml::InlineTable(table))) => Some(Parent::Inline(table)),
            _ => None,
        }
    }

    fn replace(&mut self, range: Range<usize>, new: &str) -> Result<()> {
        let mut text = self.text.clone();
        text.replace_range(range, new);
        *self = Self::parse(&text)?;
        Ok(())
    }

    fn line_start(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |end| end + 1)
    }

    fn line_end(&self, at: usize) -> usize {
        at + comments::line(&self.text[at..])
    }

    fn indent(&self, at: usize) -> &str {
        let line = &self.text[self.line_start(at)..];
        &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
    }

    pub fn set(&mut self, path: &[String], value: &Value) -> Result<()> {
        let (key, parent) = path.split_last().context("empty path")?;
        let table = self.parent(parent).context("no table to hold the key")?;
        let new = convert(value)?;
        match (table.get(key), table) {
            (Some((_, Item::Value(old))), _) => {
                let span = old.span().context("no position")?;
                self.replace(span, &new.to_string())
            }
            (Some(_), _) => bail!("{key} is a table"),
            (None, Parent::Inline(table)) => {
                let mut table = table.clone();
                table.insert(key, new);
                self.rewrite(table)
            }
            (None, Parent::Table(table)) => {
                let line = format!("{} = {new}", Key::new(key).display_repr());
                self.insert(table.clone(), &line)
            }
        }
    }

    fn rewrite(&mut self, table: InlineTable) -> Result<()> {
        let span = table.span().context("no position")?;
        let new = Toml::InlineTable(table).to_string();
        self.replace(span, new.trim())
    }

    fn insert(&mut self, table: Table, line: &str) -> Result<()> {
        if table.is_dotted() || table.is_implicit() {
            bail!("this table has no section of its own");
        }
        let newline = if self.text.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let last = table
            .get_values()
            .into_iter()
            .filter_map(|(_, value)| value.span())
            .max_by_key(|span| span.end);
        let header = table
            .span()
            .filter(|_| !std::ptr::eq(&table, self.inner.as_table()));
        let (at, indent) = match (last, header) {
            (Some(value), _) => (
                self.line_end(value.end),
                self.indent(value.start).to_owned(),
            ),
            (None, Some(header)) if self.text[header.start..].starts_with('[') => (
                self.line_end(header.start),
                self.indent(header.start).to_owned(),
            ),
            _ => return self.replace(0..0, &format!("{line}{newline}")),
        };
        self.replace(at..at, &format!("{newline}{indent}{line}"))
    }

    /// Also removes the comments just above the key and at the end of its line.
    pub fn remove(&mut self, path: &[String]) -> Result<()> {
        let (key, parent) = path.split_last().context("empty path")?;
        let table = self.parent(parent).context("no table holds the key")?;
        if let Parent::Inline(table) = table {
            let mut table = table.clone();
            table.remove(key).context("no such key")?;
            return self.rewrite(table);
        }
        let Some((name, Item::Value(value))) = table.get(key) else {
            bail!("no such key");
        };
        let start = self.line_start(name.span().context("no position")?.start);
        let end = self.line_end(value.span().context("no position")?.end);

        // Lines above that hold nothing but comments.
        let mut above = start;
        while above > 0 {
            let previous = self.line_start(above - 1);
            let line = self.text[previous..above].trim();
            if !line.is_empty() && !line.starts_with('#') {
                break;
            }
            above = previous;
        }
        let mut from = above + comments::own(&self.text[above..start], comments::line);
        let mut to = end;
        // Takes one line break along, on either side.
        if self.text[from..].starts_with(['\r', '\n']) {
            from += self.text[from..].find('\n').map_or(0, |at| at + 1);
        }
        to += self.text[to..].find('\n').map_or(0, |at| at + 1);
        if to == end && from > 0 {
            from -= if self.text[..from].ends_with("\r\n") {
                2
            } else {
                1
            };
        }
        self.replace(from..to, "")
    }
}

fn convert(value: &Value) -> Result<Toml> {
    Ok(match value {
        Value::Null => bail!("TOML has no null"),
        Value::Bool(value) => (*value).into(),
        Value::Number(number) => match number.as_i64() {
            Some(number) => number.into(),
            None => number.as_f64().context("number out of range")?.into(),
        },
        Value::String(text) => text.as_str().into(),
        Value::Array(items) => {
            let items: Result<Array> = items.iter().map(convert).collect();
            items?.into()
        }
        Value::Object(map) => {
            let mut table = InlineTable::new();
            for (key, value) in map {
                table.insert(key, convert(value)?);
            }
            table.into()
        }
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SAMPLE: &str = "# About this file

# First
first = 1
[general]
\t# Range: 0 ~ 10
\tsize = 5 # end of line
\tname = 'it'

[[list]]
a = { b = 1, c = 2 }";

    fn edit(path: &str, value: Option<Value>) -> String {
        let mut document = Document::parse(SAMPLE).unwrap();
        let path: Vec<String> = path.split('.').map(str::to_owned).collect();
        match value {
            Some(value) => document.set(&path, &value).unwrap(),
            None => document.remove(&path).unwrap(),
        }
        document.text().to_owned()
    }

    #[test]
    fn replaces_only_the_value() {
        assert_eq!(
            edit("general.size", Some(json!(7))),
            SAMPLE.replace("5 #", "7 #")
        );
        assert_eq!(
            edit("list.0.a.b", Some(json!(3))),
            SAMPLE.replace("b = 1", "b = 3")
        );
    }

    #[test]
    fn adds_a_key_in_the_style_of_its_neighbours() {
        assert_eq!(
            edit("general.new key", Some(json!(true))),
            SAMPLE.replace("'it'", "'it'\n\t\"new key\" = true")
        );
    }

    #[test]
    fn removes_a_key_with_its_comments() {
        assert_eq!(
            edit("general.size", None),
            SAMPLE.replace("\t# Range: 0 ~ 10\n\tsize = 5 # end of line\n", "")
        );
        assert_eq!(
            edit("first", None),
            SAMPLE.replace("# First\nfirst = 1\n", "")
        );
    }
}
