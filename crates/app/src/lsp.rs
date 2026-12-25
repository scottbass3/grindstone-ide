//! LSP counts columns in UTF-16 units, gpui-kit in characters. Every position
//! goes through [`to_lsp`] or [`from_lsp`].

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context as _, Result, anyhow};
use gpui_kit::component::input::{CompletionProvider, HoverProvider, Position, Rope, RopeExt as _};
use gpui_kit::{App, AppContext as _, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Hover, Range, TextEdit,
};
use serde_json::{Value, json};

type Response = Result<Value, String>;
/// First line of every script sent to the server. The `jsconfig.json` files written by ProbeJS turn
/// type errors off. A `@ts-nocheck` comment in the script still wins.
const CHECK: &str = "// @ts-check\n";

type Pending = Arc<Mutex<HashMap<i64, smol::channel::Sender<Response>>>>;

pub struct Client {
    process: Mutex<Child>,
    outgoing: mpsc::Sender<Value>,
    pending: Pending,
    next_id: AtomicI64,
    /// Last version and text sent, by document URI.
    documents: Mutex<HashMap<String, (i64, String)>>,
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Ok(mut process) = self.process.lock() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

impl Client {
    pub fn start(server: &Path, root: &Path) -> Result<Arc<Self>> {
        let mut process = Command::new(server)
            .args(["--lsp", "--stdio"])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("the TypeScript server cannot start")?;
        let mut stdin = process.stdin.take().context("no stdin")?;
        let stdout = process.stdout.take().context("no stdout")?;
        let (outgoing, queue) = mpsc::channel::<Value>();
        let pending = Pending::default();

        std::thread::spawn(move || {
            for message in queue {
                let body = message.to_string();
                let frame = format!("Content-Length: {}\r\n\r\n{body}", body.len());
                if stdin
                    .write_all(frame.as_bytes())
                    .and_then(|_| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        std::thread::spawn({
            let (pending, outgoing) = (pending.clone(), outgoing.clone());
            move || {
                let mut stdout = BufReader::new(stdout);
                while let Some(message) = read_message(&mut stdout) {
                    receive(message, &pending, &outgoing);
                }
                // Dropping the senders fails the requests still waiting.
                pending.lock().unwrap().clear();
            }
        });

        let client = Arc::new(Self {
            process: Mutex::new(process),
            outgoing,
            pending,
            next_id: AtomicI64::new(1),
            documents: Mutex::default(),
        });
        smol::block_on(client.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": uri(root),
                "capabilities": { "textDocument": {
                    "completion": { "completionItem": { "snippetSupport": false } },
                    "hover": { "contentFormat": ["markdown"] },
                    "diagnostic": {}
                }}
            }),
        ))?;
        client.notify("initialized", json!({}));
        Ok(client)
    }

    fn notify(&self, method: &str, params: Value) {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _ = self.outgoing.send(message);
    }

    fn request(&self, method: &str, params: Value) -> impl Future<Output = Result<Value>> + use<> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = smol::channel::bounded(1);
        self.pending.lock().unwrap().insert(id, tx);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let sent = self.outgoing.send(message).is_ok();
        async move {
            if !sent {
                return Err(anyhow!("the TypeScript server stopped"));
            }
            rx.recv()
                .await
                .context("the TypeScript server stopped")?
                .map_err(|error| anyhow!(error))
        }
    }

    fn sync(&self, uri: &str, text: &Rope) {
        let text = format!("{CHECK}{text}");
        let mut documents = self.documents.lock().unwrap();
        match documents.get_mut(uri) {
            None => {
                let document =
                    json!({ "uri": uri, "languageId": "javascript", "version": 1, "text": text });
                self.notify("textDocument/didOpen", json!({ "textDocument": document }));
                documents.insert(uri.to_owned(), (1, text));
            }
            Some((version, previous)) if *previous != text => {
                *version += 1;
                let params = json!({
                    "textDocument": { "uri": uri, "version": *version },
                    "contentChanges": [{ "text": text }]
                });
                self.notify("textDocument/didChange", params);
                *previous = text;
            }
            Some(_) => {}
        }
    }

    pub fn close(&self, uri: &str) {
        if self.documents.lock().unwrap().remove(uri).is_some() {
            self.notify(
                "textDocument/didClose",
                json!({ "textDocument": { "uri": uri } }),
            );
        }
    }

    pub fn diagnostics(
        &self,
        uri: &str,
        text: &Rope,
    ) -> impl Future<Output = Result<Vec<lsp_types::Diagnostic>>> + use<> {
        self.sync(uri, text);
        let request = self.request(
            "textDocument/diagnostic",
            json!({ "textDocument": { "uri": uri } }),
        );
        let text = text.clone();
        async move {
            let mut response = request.await?;
            let mut diagnostics: Vec<lsp_types::Diagnostic> =
                serde_json::from_value(response["items"].take())?;
            diagnostics.retain(|diagnostic| !is_about_missing_types(diagnostic));
            for diagnostic in &mut diagnostics {
                diagnostic.range = range_from_lsp(&text, diagnostic.range);
            }
            Ok(diagnostics)
        }
    }
}

/// Codes 7000 to 7999 ask for types that JavaScript cannot even express.
fn is_about_missing_types(diagnostic: &lsp_types::Diagnostic) -> bool {
    matches!(
        &diagnostic.code,
        Some(lsp_types::NumberOrString::Number(7000..=7999))
    )
}

fn read_message(stdout: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if stdout.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok();
        }
    }
    let mut body = vec![0; length?];
    stdout.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn receive(message: Value, pending: &Pending, outgoing: &mpsc::Sender<Value>) {
    let Some(id) = message.get("id") else { return };
    if let Some(method) = message.get("method").and_then(Value::as_str) {
        // The server blocks until its own requests are answered.
        let result = match method {
            "workspace/configuration" => {
                let count = message["params"]["items"].as_array().map_or(0, Vec::len);
                Value::Array(vec![Value::Null; count])
            }
            _ => Value::Null,
        };
        let _ = outgoing.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        return;
    }
    let sender = id
        .as_i64()
        .and_then(|id| pending.lock().unwrap().remove(&id));
    if let Some(sender) = sender {
        let response = match message.get("error") {
            Some(error) => Err(error["message"].as_str().unwrap_or("LSP error").to_owned()),
            None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
        };
        let _ = sender.try_send(response);
    }
}

pub fn uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                uri.push(byte as char)
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

fn to_lsp(text: &Rope, offset: usize) -> Position {
    let row = text.offset_to_point(offset).row;
    let start = text.line_start_offset(row);
    let column: usize = text.slice(start..offset).chars().map(char::len_utf16).sum();
    Position::new(row as u32 + 1, column as u32)
}

fn from_lsp(text: &Rope, position: Position) -> Position {
    let line = position.line.saturating_sub(1);
    let mut units = 0;
    let characters = text
        .slice_line(line as usize)
        .chars()
        .take_while(|c| {
            units += c.len_utf16() as u32;
            units <= position.character
        })
        .count();
    Position::new(line, characters as u32)
}

fn range_from_lsp(text: &Rope, range: Range) -> Range {
    Range::new(from_lsp(text, range.start), from_lsp(text, range.end))
}

pub struct ScriptProvider {
    client: Arc<Client>,
    uri: String,
}

impl ScriptProvider {
    pub fn new(client: Arc<Client>, path: PathBuf) -> Self {
        Self {
            client,
            uri: uri(&path),
        }
    }

    fn request_at(
        &self,
        method: &str,
        text: &Rope,
        offset: usize,
    ) -> impl Future<Output = Result<Value>> + use<> {
        self.client.sync(&self.uri, text);
        let position = to_lsp(text, offset);
        let params = json!({ "textDocument": { "uri": self.uri }, "position": position });
        self.client.request(method, params)
    }
}

impl CompletionProvider for ScriptProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let request = self.request_at("textDocument/completion", text, offset);
        let text = text.clone();
        cx.background_spawn(async move {
            let mut response = request.await?;
            let items = if response.is_array() {
                response
            } else {
                response["items"].take()
            };
            let items: Vec<CompletionItem> = serde_json::from_value(items).unwrap_or_default();
            Ok(CompletionResponse::Array(prepare_items(
                items, &text, offset,
            )))
        })
    }

    fn is_completion_trigger(&self, _: usize, inserted: &str, _: &mut App) -> bool {
        let mut characters = inserted.chars();
        match (characters.next(), characters.next()) {
            (Some(c), None) => c.is_alphanumeric() || "_$.'\"#:/".contains(c),
            _ => false,
        }
    }
}

/// gpui-kit shows the list as is: filtering and choosing the range to replace
/// are up to the provider.
fn prepare_items(items: Vec<CompletionItem>, text: &Rope, offset: usize) -> Vec<CompletionItem> {
    let cursor = text.offset_to_position(offset);
    let line = text.slice_line(cursor.line as usize).to_string();
    let before: Vec<char> = line.chars().take(cursor.character as usize).collect();
    let word = before
        .iter()
        .rev()
        .take_while(|c| c.is_alphanumeric() || "_$".contains(**c))
        .count();
    let word_start = Position::new(cursor.line, cursor.character - word as u32);

    let mut kept: Vec<(u8, CompletionItem)> = items
        .into_iter()
        // In JavaScript, TypeScript adds every word of the file as plain text.
        .filter(|item| item.kind != Some(CompletionItemKind::TEXT))
        .filter_map(|mut item| {
            let (range, new_text) = match item.text_edit.take() {
                Some(CompletionTextEdit::Edit(edit)) => {
                    (range_from_lsp(text, edit.range), edit.new_text)
                }
                Some(CompletionTextEdit::InsertAndReplace(edit)) => {
                    (range_from_lsp(text, edit.replace), edit.new_text)
                }
                None => {
                    let new_text = item
                        .insert_text
                        .take()
                        .unwrap_or_else(|| item.label.trim_end_matches('?').to_owned());
                    (Range::new(word_start, cursor), new_text)
                }
            };
            let typed: String = before.iter().skip(range.start.character as usize).collect();
            let rank = rank(item.filter_text.as_deref().unwrap_or(&item.label), &typed)?;
            item.text_edit = Some(CompletionTextEdit::Edit(TextEdit::new(range, new_text)));
            Some((rank, item))
        })
        .collect();
    kept.sort_by(|(rank_a, a), (rank_b, b)| {
        rank_a
            .cmp(rank_b)
            .then_with(|| a.sort_text.cmp(&b.sort_text))
            .then_with(|| a.label.cmp(&b.label))
    });
    kept.truncate(200);
    kept.into_iter().map(|(_, item)| item).collect()
}

/// Prefix matches first, then matches anywhere in the label.
fn rank(label: &str, typed: &str) -> Option<u8> {
    match label.to_lowercase().find(&typed.to_lowercase())? {
        0 => Some(0),
        _ => Some(1),
    }
}

impl HoverProvider for ScriptProvider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        let request = self.request_at("textDocument/hover", text, offset);
        let text = text.clone();
        cx.background_spawn(async move {
            let mut hover: Option<Hover> = serde_json::from_value(request.await?)?;
            if let Some(range) = hover.as_mut().and_then(|hover| hover.range.as_mut()) {
                *range = range_from_lsp(&text, *range);
            }
            Ok(hover)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_between_utf16_units_and_characters() {
        let text = Rope::from("é🔥x = 1\nabc");
        // "x": byte 6, character 2, UTF-16 unit 3.
        assert_eq!(to_lsp(&text, 6), Position::new(1, 3));
        assert_eq!(from_lsp(&text, Position::new(1, 3)), Position::new(0, 2));
        assert_eq!(to_lsp(&text, text.len()), Position::new(2, 3));
    }

    #[test]
    fn completion_filters_and_replaces_the_word() {
        let text = Rope::from("event.sha");
        let item = |label: &str, kind| CompletionItem {
            label: label.into(),
            kind: Some(kind),
            ..Default::default()
        };
        let items = vec![
            item("remove", CompletionItemKind::METHOD),
            item("shapeless", CompletionItemKind::METHOD),
            item("shadow", CompletionItemKind::TEXT),
        ];
        let prepared = prepare_items(items, &text, text.len());
        assert_eq!(prepared.len(), 1);
        let Some(CompletionTextEdit::Edit(edit)) = &prepared[0].text_edit else {
            panic!()
        };
        assert_eq!(edit.new_text, "shapeless");
        assert_eq!(
            edit.range,
            Range::new(Position::new(0, 6), Position::new(0, 9))
        );
    }
}
