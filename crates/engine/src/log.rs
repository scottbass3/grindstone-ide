//! Game output, turned into records.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.to_ascii_uppercase().as_str() {
            "TRACE" | "DEBUG" => Level::Debug,
            "INFO" => Level::Info,
            "WARN" => Level::Warn,
            "ERROR" | "FATAL" => Level::Error,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub level: Level,
    pub logger: String,
    pub message: String,
    /// Following lines, usually a stack trace.
    pub details: Vec<String>,
}

/// Follows a file that another process is writing.
pub struct Tail {
    path: PathBuf,
    position: u64,
    partial: Vec<u8>,
}

impl Tail {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            position: 0,
            partial: Vec::new(),
        }
    }

    pub fn lines(&mut self) -> Vec<String> {
        let mut new = Vec::new();
        if let Ok(mut file) = File::open(&self.path) {
            let _ = file.seek(SeekFrom::Start(self.position));
            let _ = file.read_to_end(&mut new);
        }
        self.position += new.len() as u64;
        self.partial.extend(new);
        let Some(end) = self.partial.iter().rposition(|byte| *byte == b'\n') else {
            return Vec::new();
        };
        let rest = self.partial.split_off(end + 1);
        let complete = std::mem::replace(&mut self.partial, rest);
        String::from_utf8_lossy(&complete)
            .lines()
            .map(without_colors)
            .collect()
    }
}

fn without_colors(line: &str) -> String {
    let mut result = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.by_ref().find(char::is_ascii_alphabetic);
        } else {
            result.push(c);
        }
    }
    result.trim_end().to_owned()
}

fn bracket(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix('[')?.split_once(']')
}

/// `[time] [thread/LEVEL] [logger/marker]: message`, where the logger is optional.
fn header(line: &str) -> Option<Record> {
    let (time, rest) = bracket(line)?;
    if !time.contains(':') {
        return None;
    }
    let (thread, rest) = bracket(rest.strip_prefix(' ')?)?;
    let level = Level::parse(thread.rsplit_once('/')?.1)?;
    let (logger, message) = match rest.strip_prefix(' ').and_then(bracket) {
        Some((logger, rest)) => (logger, rest.strip_prefix(':')?),
        None => ("", rest.strip_prefix(':')?),
    };
    Some(Record {
        level,
        logger: logger.trim_end_matches('/').to_owned(),
        message: message.trim().to_owned(),
        details: Vec::new(),
    })
}

/// Lines from Prism's own launcher look like `!![Fatal]!message`.
fn launcher_line(line: &str) -> Option<Record> {
    let (level, message) = line.strip_prefix("!![")?.split_once("]!")?;
    Some(Record {
        level: Level::parse(level).unwrap_or(Level::Info),
        logger: "Prism".into(),
        message: message.to_owned(),
        details: Vec::new(),
    })
}

#[derive(Default)]
pub struct Parser {
    current: Option<Record>,
}

impl Parser {
    /// Returns the previous record once a new one begins.
    pub fn feed(&mut self, line: &str) -> Option<Record> {
        if let Some(record) = header(line).or_else(|| launcher_line(line)) {
            return self.current.replace(record);
        }
        match &mut self.current {
            Some(record) => record.details.push(line.to_owned()),
            None if line.is_empty() => {}
            None => {
                return Some(Record {
                    level: Level::Info,
                    logger: String::new(),
                    message: line.to_owned(),
                    details: Vec::new(),
                });
            }
        }
        None
    }

    pub fn flush(&mut self) -> Option<Record> {
        self.current.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_neoforge_lines_with_their_stack_trace() {
        let mut parser = Parser::default();
        let lines = [
            "\u{1b}[32m[16:24:34] [IO-Worker-1/ERROR] [mojang/RealmsAvailability]: Couldn't connect \u{1b}[m",
            "com.mojang.Some: error",
            "\tat a.b.C",
        ];
        for line in lines {
            assert_eq!(parser.feed(&without_colors(line)), None);
        }
        let next = parser.feed("[16:24:35.120] [main/INFO]: [create] done");
        let record = next.unwrap();
        assert_eq!(record.level, Level::Error);
        assert_eq!(record.logger, "mojang/RealmsAvailability");
        assert_eq!(record.message, "Couldn't connect");
        assert_eq!(record.details.len(), 2);
        assert_eq!(parser.flush().unwrap().message, "[create] done");
    }

    #[test]
    fn keeps_lines_that_are_not_log_records() {
        let mut parser = Parser::default();
        let record = parser.feed("Building Processors").unwrap();
        assert_eq!(record.message, "Building Processors");
        parser.feed("!![Fatal]!Exiting with ERROR");
        assert_eq!(parser.flush().unwrap().level, Level::Error);
    }
}
