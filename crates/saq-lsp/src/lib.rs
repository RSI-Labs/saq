//! Minimal LSP server for Saq diagnostics and completion.

use saq_build::Project;
use saq_common::{Diagnostic, Severity};
use saq_driver::{compile_units, SourceUnit};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

pub struct LspServer {
    root: PathBuf,
    documents: BTreeMap<PathBuf, String>,
    shutdown: bool,
    exited: bool,
}

impl LspServer {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            documents: BTreeMap::new(),
            shutdown: false,
            exited: false,
        }
    }

    pub fn handle(&mut self, message: &Value) -> Vec<Value> {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        match method {
            "initialize" => vec![json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "serverInfo": {"name": "saq-lsp", "version": env!("CARGO_PKG_VERSION")},
                    "capabilities": {
                        "textDocumentSync": 1,
                        "completionProvider": {"triggerCharacters": [".", ":" ]}
                    }
                }
            })],
            "initialized" => Vec::new(),
            "shutdown" => {
                self.shutdown = true;
                vec![json!({"jsonrpc": "2.0", "id": id, "result": Value::Null})]
            }
            "exit" => {
                self.exited = true;
                Vec::new()
            }
            "textDocument/didOpen" => {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = params
                    .pointer("/textDocument/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(path) = uri_to_path(uri) {
                    self.documents.insert(path, text.to_string());
                }
                self.diagnostics_notifications()
            }
            "textDocument/didChange" => {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(path) = uri_to_path(uri) {
                    let text = params
                        .pointer("/contentChanges")
                        .and_then(Value::as_array)
                        .and_then(|changes| changes.last())
                        .and_then(|change| change.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    self.documents.insert(path, text.to_string());
                }
                self.diagnostics_notifications()
            }
            "textDocument/completion" => {
                let items = self
                    .completion_labels()
                    .into_iter()
                    .map(|label| {
                        let kind = if KEYWORDS.contains(&label.as_str()) {
                            14
                        } else {
                            6
                        };
                        json!({"label": label, "kind": kind})
                    })
                    .collect::<Vec<_>>();
                vec![json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"isIncomplete": false, "items": items}
                })]
            }
            _ => {
                if let Some(id) = id {
                    vec![json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32601, "message": format!("method not found: {method}")}
                    })]
                } else {
                    Vec::new()
                }
            }
        }
    }

    pub fn documents(&self) -> &BTreeMap<PathBuf, String> {
        &self.documents
    }

    fn diagnostics_notifications(&self) -> Vec<Value> {
        let diagnostics = self.compile_diagnostics();
        let mut sources = BTreeMap::new();
        if let Ok(project) = Project::load(&self.root) {
            for unit in project.units() {
                sources.insert(unit.path.clone(), unit.source);
            }
        }
        for (path, source) in &self.documents {
            sources.insert(path.clone(), source.clone());
        }
        let mut grouped: BTreeMap<PathBuf, Vec<Value>> = BTreeMap::new();
        for diagnostic in diagnostics {
            let path = diagnostic
                .path
                .clone()
                .or_else(|| self.documents.keys().next().cloned());
            let Some(path) = path else {
                continue;
            };
            let source = sources
                .get(&path)
                .or_else(|| sources.values().next())
                .map(String::as_str)
                .unwrap_or("");
            grouped
                .entry(path)
                .or_default()
                .push(diagnostic_json(&diagnostic, source));
        }
        let mut notifications = Vec::new();
        for (path, diagnostics) in grouped {
            notifications.push(json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {"uri": path_to_uri(&path), "diagnostics": diagnostics}
            }));
        }
        for path in self.documents.keys() {
            if !grouped_contains(&notifications, path) {
                notifications.push(json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": path_to_uri(path), "diagnostics": []}
                }));
            }
        }
        notifications
    }

    fn compile_diagnostics(&self) -> Vec<Diagnostic> {
        let mut units = if let Ok(project) = Project::load(&self.root) {
            let options = project.options();
            let mut units = project.units();
            for unit in &mut units {
                if let Some(source) = self.documents.get(&unit.path) {
                    unit.source = source.clone();
                }
            }
            return compile_units(units, &options).diagnostics;
        } else {
            self.documents
                .iter()
                .map(|(path, source)| SourceUnit::new(path.clone(), source.clone()))
                .collect::<Vec<_>>()
        };
        for (path, source) in &self.documents {
            if !units.iter().any(|unit| &unit.path == path) {
                units.push(SourceUnit::new(path.clone(), source.clone()));
            }
        }
        compile_units(units, &saq_common::CompileOptions::default()).diagnostics
    }

    fn completion_labels(&self) -> Vec<String> {
        let mut labels = KEYWORDS
            .iter()
            .map(|keyword| keyword.to_string())
            .collect::<BTreeSet<_>>();
        if let Ok(project) = Project::load(&self.root) {
            for source in project.sources.values() {
                collect_identifiers(source, &mut labels);
            }
        }
        for source in self.documents.values() {
            collect_identifiers(source, &mut labels);
        }
        labels.into_iter().collect()
    }
}

fn grouped_contains(notifications: &[Value], path: &Path) -> bool {
    let uri = path_to_uri(path);
    notifications.iter().any(|notification| {
        notification.pointer("/params/uri").and_then(Value::as_str) == Some(uri.as_str())
    })
}

fn diagnostic_json(diagnostic: &Diagnostic, source: &str) -> Value {
    let (start, end) = diagnostic
        .span
        .map(|span| (span.start, span.end))
        .unwrap_or((0, 0));
    let start_position = position(source, start);
    let end_position = position(source, end.max(start));
    let start = start_position;
    let end = end_position;
    json!({
        "range": {"start": start, "end": end},
        "severity": match diagnostic.severity {
            Severity::Error => 1,
            Severity::Warning => 2,
            Severity::Note => 3,
        },
        "code": diagnostic.code,
        "source": "saq",
        "message": diagnostic.message
    })
}

fn position(source: &str, offset: usize) -> Value {
    let offset = offset.min(source.len());
    let mut line = 0;
    let mut character = 0;
    for ch in source[..offset].chars() {
        if ch == '\n' {
            line += 1;
            character = 0;
        } else {
            character += 1;
        }
    }
    json!({"line": line, "character": character})
}

fn collect_identifiers(source: &str, labels: &mut BTreeSet<String>) {
    let mut current = String::new();
    for ch in source.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            if !current.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
                labels.insert(current.clone());
            }
            current.clear();
        }
    }
    if !current.is_empty() {
        labels.insert(current);
    }
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    Some(PathBuf::from(percent_decode(path)))
}

fn path_to_uri(path: &Path) -> String {
    format!("file://{}", path.to_string_lossy())
}

fn percent_decode(value: &str) -> String {
    let mut out = String::new();
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16) {
                out.push(byte as char);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index] as char);
        index += 1;
    }
    out
}

pub fn serve<R: BufRead, W: Write>(
    server: &mut LspServer,
    mut input: R,
    output: &mut W,
) -> std::io::Result<()> {
    loop {
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            if input.read_line(&mut header)? == 0 {
                return Ok(());
            }
            if header == "\r\n" || header == "\n" {
                break;
            }
            if let Some(value) = header
                .to_ascii_lowercase()
                .strip_prefix("content-length:")
                .and_then(|value| value.trim().parse::<usize>().ok())
            {
                content_length = value;
            }
        }
        if content_length == 0 {
            continue;
        }
        let mut body = vec![0u8; content_length];
        input.read_exact(&mut body)?;
        let Ok(message) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        let responses = server.handle(&message);
        for response in responses {
            write_message(output, &response)?;
        }
        if server.exited {
            return Ok(());
        }
    }
}

fn write_message<W: Write>(output: &mut W, value: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(value).unwrap_or_default();
    write!(output, "Content-Length: {}\r\n\r\n", body.len())?;
    output.write_all(&body)?;
    output.flush()
}

const KEYWORDS: &[&str] = &[
    "module",
    "import",
    "export",
    "pub",
    "let",
    "mut",
    "const",
    "struct",
    "enum",
    "trait",
    "impl",
    "fn",
    "if",
    "else",
    "while",
    "for",
    "in",
    "loop",
    "match",
    "return",
    "break",
    "continue",
    "true",
    "false",
    "async",
    "await",
    "effect",
    "contract",
    "requires",
    "ensures",
    "old",
    "result",
    "invariant",
    "unsafe",
    "extern",
    "type",
    "where",
    "dyn",
    "Self",
    "pure",
    "move",
    "print",
    "println",
    "alloc",
    "free",
    "panic",
    "exit",
];
