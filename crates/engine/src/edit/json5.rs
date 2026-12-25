//! JSON and JSON5 editing. The text is the only source of truth: the tree just
//! says where each value is, and a change replaces a range of the text.

use std::ops::Range;

use anyhow::{Context as _, Result, bail};
use serde_json::Value;

use super::comments;

#[derive(Debug)]
pub struct Node {
    pub span: Range<usize>,
    pub kind: Kind,
}

#[derive(Debug)]
pub enum Kind {
    Object(Vec<Member>),
    Array(Vec<Node>),
    String,
    Other,
}

#[derive(Debug)]
pub struct Member {
    pub key: String,
    /// Position of the key.
    pub start: usize,
    pub value: Node,
}

/// Position and description of what the parser could not read.
#[derive(Debug)]
pub struct SyntaxError {
    pub at: usize,
    message: &'static str,
}

impl std::fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for SyntaxError {}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

impl Parser<'_> {
    fn error(&self, message: &'static str) -> SyntaxError {
        SyntaxError {
            at: self.at,
            message,
        }
    }

    fn rest(&self) -> &str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// Skips spaces and comments.
    fn skip(&mut self) -> Result<()> {
        loop {
            let rest = self.rest();
            let length = if rest.starts_with("//") {
                rest.find(['\n', '\r']).unwrap_or(rest.len())
            } else if rest.starts_with("/*") {
                rest.find("*/")
                    .ok_or_else(|| self.error("unfinished comment"))?
                    + 2
            } else {
                rest.find(|c: char| !c.is_whitespace() && c != '\u{feff}')
                    .unwrap_or(rest.len())
            };
            if length == 0 {
                return Ok(());
            }
            self.at += length;
        }
    }

    fn eat(&mut self, expected: char) -> bool {
        let found = self.peek() == Some(expected);
        if found {
            self.at += expected.len_utf8();
        }
        found
    }

    fn string(&mut self) -> Result<Range<usize>> {
        let start = self.at;
        let quote = self.peek().ok_or_else(|| self.error("unexpected end"))?;
        self.at += 1;
        loop {
            let c = self.peek().ok_or_else(|| self.error("unfinished string"))?;
            self.at += c.len_utf8();
            if c == quote {
                return Ok(start..self.at);
            }
            if c == '\\' {
                self.at += self
                    .peek()
                    .ok_or_else(|| self.error("unfinished string"))?
                    .len_utf8();
            }
        }
    }

    fn word(&mut self) -> Result<Range<usize>> {
        let start = self.at;
        let rest = self.rest();
        let length = rest
            .find(|c: char| c.is_whitespace() || ",:{}[]\"'/".contains(c))
            .unwrap_or(rest.len());
        if length == 0 {
            return Err(self.error("unexpected character").into());
        }
        self.at += length;
        Ok(start..self.at)
    }

    fn value(&mut self) -> Result<Node> {
        let start = self.at;
        let kind = match self.peek().ok_or_else(|| self.error("unexpected end"))? {
            '{' => {
                self.at += 1;
                let mut members = Vec::new();
                loop {
                    self.skip()?;
                    if self.eat('}') {
                        break;
                    }
                    let start = self.at;
                    let key = match self.peek() {
                        Some('"' | '\'') => self.string()?,
                        _ => self.word()?,
                    };
                    let key = decode_key(&self.text[key])?;
                    self.skip()?;
                    if !self.eat(':') {
                        return Err(self.error("missing \":\"").into());
                    }
                    self.skip()?;
                    let value = self.value()?;
                    members.push(Member { key, start, value });
                    self.skip()?;
                    if !self.eat(',') && self.peek() != Some('}') {
                        return Err(self.error("missing \",\"").into());
                    }
                }
                Kind::Object(members)
            }
            '[' => {
                self.at += 1;
                let mut items = Vec::new();
                loop {
                    self.skip()?;
                    if self.eat(']') {
                        break;
                    }
                    items.push(self.value()?);
                    self.skip()?;
                    if !self.eat(',') && self.peek() != Some(']') {
                        return Err(self.error("missing \",\"").into());
                    }
                }
                Kind::Array(items)
            }
            '"' | '\'' => {
                self.string()?;
                Kind::String
            }
            _ => {
                self.word()?;
                Kind::Other
            }
        };
        Ok(Node {
            span: start..self.at,
            kind,
        })
    }
}

fn decode_key(text: &str) -> Result<String> {
    if text.starts_with(['"', '\'']) {
        Ok(::json5::from_str(text)?)
    } else {
        Ok(text.to_owned())
    }
}

pub struct Document {
    text: String,
    root: Node,
}

impl Document {
    pub fn parse(text: &str) -> Result<Self> {
        let mut parser = Parser { text, at: 0 };
        parser.skip()?;
        let root = parser.value()?;
        parser.skip()?;
        if parser.at != text.len() {
            return Err(parser.error("unexpected text after the end").into());
        }
        Ok(Self {
            text: text.to_owned(),
            root,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The last one wins when a key is repeated, as in the parsers used by mods.
    fn find(&self, path: &[String]) -> Option<&Node> {
        path.iter()
            .try_fold(&self.root, |node, key| match &node.kind {
                Kind::Object(members) => {
                    Some(&members.iter().rfind(|member| member.key == *key)?.value)
                }
                Kind::Array(items) => items.get(key.parse::<usize>().ok()?),
                _ => None,
            })
    }

    fn replace(&mut self, range: Range<usize>, new: &str) -> Result<()> {
        let mut text = self.text.clone();
        text.replace_range(range, new);
        *self = Self::parse(&text)?;
        Ok(())
    }

    fn newline(&self) -> &'static str {
        if self.text.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        }
    }

    /// Spaces at the start of the line, if only spaces come before this position.
    fn indent(&self, at: usize) -> Option<&str> {
        let start = self.text[..at].rfind(['\n', '\r']).map_or(0, |end| end + 1);
        let before = &self.text[start..at];
        (start > 0 && before.trim().is_empty()).then_some(before)
    }

    fn line_indent(&self, at: usize) -> &str {
        let start = self.text[..at].rfind(['\n', '\r']).map_or(0, |end| end + 1);
        let line = &self.text[start..];
        &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
    }

    /// Indentation of the first nested line of the file.
    fn unit(&self) -> &str {
        match &self.root.kind {
            Kind::Object(members) => members.first().and_then(|m| self.indent(m.start)),
            Kind::Array(items) => items.first().and_then(|i| self.indent(i.span.start)),
            _ => None,
        }
        .unwrap_or("  ")
    }

    fn format(&self, value: &Value, indent: &str, quote: char) -> String {
        match value {
            Value::Object(map) if !map.is_empty() => {
                let inner = format!("{indent}{}", self.unit());
                let members: Vec<String> = map
                    .iter()
                    .map(|(key, value)| {
                        let value = self.format(value, &inner, quote);
                        format!("{inner}{}: {value}", quoted(key, quote))
                    })
                    .collect();
                let newline = self.newline();
                let members = members.join(&format!(",{newline}"));
                format!("{{{newline}{members}{newline}{indent}}}")
            }
            Value::Array(items) => {
                let items: Vec<String> = items
                    .iter()
                    .map(|item| self.format(item, indent, quote))
                    .collect();
                format!("[{}]", items.join(", "))
            }
            Value::String(text) => quoted(text, quote),
            value => value.to_string(),
        }
    }

    pub fn set(&mut self, path: &[String], value: &Value) -> Result<()> {
        if let Some(node) = self.find(path) {
            let quote = match self.text[node.span.clone()].chars().next() {
                Some('\'') => '\'',
                _ => '"',
            };
            let new = self.format(value, self.line_indent(node.span.start), quote);
            return self.replace(node.span.clone(), &new);
        }
        let (key, parent) = path.split_last().context("empty path")?;
        let Some(node) = self.find(parent) else {
            bail!("no object to hold {key}");
        };
        let Kind::Object(members) = &node.kind else {
            bail!("no object to hold {key}");
        };
        let newline = self.newline();
        let close = node.span.end - 1;
        let Some(last) = members.last() else {
            let outer = self.line_indent(node.span.start).to_owned();
            let inner = format!("{outer}{}", self.unit());
            let value = self.format(value, &inner, '"');
            let member = format!("{newline}{inner}{}: {value}", quoted(key, '"'));
            // Keeps the comments of an empty object.
            let end = node.span.start + 1 + self.text[node.span.start + 1..close].trim_end().len();
            return self.replace(end..close, &format!("{member}{newline}{outer}"));
        };

        let raw_key = &self.text[last.start..];
        let quote = raw_key.chars().next().filter(|c| "'\"".contains(*c));
        let name = match quote {
            Some(quote) => quoted(key, quote),
            None if is_identifier(key) => key.clone(),
            None => quoted(key, '"'),
        };
        let after = &self.text[last.value.span.end..close];
        let comma = comma(after);
        // After the comments that follow the last member.
        let end = last.value.span.end + after.trim_end().len();
        let indent = self.indent(last.start);
        let separator = match indent {
            Some(indent) => format!("{newline}{indent}"),
            None => " ".to_owned(),
        };
        let value = self.format(value, indent.unwrap_or(""), quote.unwrap_or('"'));
        let mut new = String::new();
        match comma {
            Some(_) => new.push_str(after.trim_end()),
            None => {
                new.push(',');
                new.push_str(after.trim_end());
            }
        }
        new.push_str(&format!("{separator}{name}: {value}"));
        if comma.is_some() {
            new.push(',');
        }
        self.replace(last.value.span.end..end, &new)
    }

    /// Also removes the comments just above the key and at the end of its line.
    pub fn remove(&mut self, path: &[String]) -> Result<()> {
        let (key, parent) = path.split_last().context("empty path")?;
        let Some(Kind::Object(members)) = self.find(parent).map(|node| &node.kind) else {
            bail!("no object holds {key}");
        };
        let index = members
            .iter()
            .rposition(|member| member.key == *key)
            .with_context(|| format!("no key {key}"))?;
        let member = &members[index];
        let parent = self.find(parent).unwrap();
        let close = parent.span.end - 1;
        let next = members.get(index + 1).map_or(close, |next| next.start);

        let after = &self.text[member.value.span.end..next];
        let comma = comma(after);
        let mut end = member.value.span.end + comma.map_or(0, |at| at + 1);
        end += line_end(&self.text[end..next]);

        let previous = match index.checked_sub(1) {
            Some(previous) => members[previous].value.span.end,
            None => parent.span.start + 1,
        };
        let before = &self.text[previous..member.start];
        // What ends the line of the previous member belongs to it.
        let own = match self::comma(before) {
            Some(at) => at + 1 + line_end(&before[at + 1..]),
            None => line_end(before),
        };
        let start = previous + own + comments::own(&before[own..], comment);

        let dangling = index > 0 && index + 1 == members.len() && comma.is_none();
        let mut text = self.text.clone();
        text.replace_range(start..end, "");
        if dangling && let Some(at) = self::comma(before) {
            text.replace_range(previous + at..previous + at + 1, "");
        }
        *self = Self::parse(&text)?;
        Ok(())
    }
}

/// Position of the first comma that is not in a comment.
fn comma(text: &str) -> Option<usize> {
    let mut parser = Parser { text, at: 0 };
    parser.skip().ok()?;
    (parser.peek() == Some(',')).then_some(parser.at)
}

/// Length of the spaces and comments up to the end of the line, without the line break.
fn line_end(text: &str) -> usize {
    let line = text.find(['\n', '\r']).unwrap_or(text.len());
    let trimmed = text[..line].trim_start();
    let blank = line - trimmed.len();
    if trimmed.is_empty() || trimmed.starts_with("//") {
        line
    } else if trimmed.starts_with("/*") {
        // A comment continuing on the next lines describes the next key.
        match trimmed.find("*/") {
            Some(end) if trimmed[end + 2..].trim().is_empty() => blank + end + 2,
            _ => 0,
        }
    } else {
        0
    }
}

fn comment(text: &str) -> usize {
    if text.starts_with("//") {
        comments::line(text)
    } else {
        text.find("*/").map_or(text.len(), |end| end + 2)
    }
}

fn is_identifier(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(|c: char| c.is_ascii_digit())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn quoted(text: &str, quote: char) -> String {
    let json = Value::from(text).to_string();
    if quote == '"' {
        return json;
    }
    let inner = json[1..json.len() - 1].replace("\\\"", "\"");
    format!("'{}'", inner.replace('\'', "\\'"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SAMPLE: &str = "{
\t// Kept
\tname: 'it', // end of line

\t/* Several
\t   lines */
\tsize: 0x10,
\tnested: { a: 1, b: 2 },
\tlast: [1, 2] // no comma
}
";

    fn path(text: &str) -> Vec<String> {
        text.split('.').map(str::to_owned).collect()
    }

    fn edit(change: impl FnOnce(&mut Document)) -> String {
        let mut document = Document::parse(SAMPLE).unwrap();
        change(&mut document);
        document.text().to_owned()
    }

    #[test]
    fn replaces_only_the_value() {
        let text = edit(|d| d.set(&path("name"), &json!("l'autre")).unwrap());
        assert_eq!(text, SAMPLE.replace("'it'", "'l\\'autre'"));
        let text = edit(|d| d.set(&path("nested.b"), &json!(3)).unwrap());
        assert_eq!(text, SAMPLE.replace("b: 2", "b: 3"));
    }

    #[test]
    fn adds_a_key_in_the_style_of_its_neighbours() {
        let text = edit(|d| d.set(&path("extra"), &json!(true)).unwrap());
        let expected = "last: [1, 2], // no comma\n\textra: true\n}";
        assert_eq!(
            text,
            SAMPLE.replace("last: [1, 2] // no comma\n}", expected)
        );
        let text = edit(|d| d.set(&path("nested.c"), &json!(3)).unwrap());
        assert_eq!(text, SAMPLE.replace("b: 2 }", "b: 2, c: 3 }"));
    }

    #[test]
    fn removes_a_key_with_its_comments() {
        let text = edit(|d| d.remove(&path("size")).unwrap());
        let removed = "\n\t/* Several\n\t   lines */\n\tsize: 0x10,";
        assert_eq!(text, SAMPLE.replace(removed, ""));
        let text = edit(|d| d.remove(&path("last")).unwrap());
        let removed = ",\n\tlast: [1, 2] // no comma";
        assert_eq!(text, SAMPLE.replace(removed, ""));
    }
}
