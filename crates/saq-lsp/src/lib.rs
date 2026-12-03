//! Minimal LSP server for Saq diagnostics and completion.

use saq_build::Project;
use saq_common::{Diagnostic, Severity};
use saq_driver::{compile_units, SourceUnit};
use saq_lexer::{lex, Token, TokenKind};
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
                        "definitionProvider": true,
                        "hoverProvider": true,
                        "renameProvider": true,
                        "workspaceSymbolProvider": true,
                        "documentSymbolProvider": true,
                        "documentFormattingProvider": true,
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
            "textDocument/definition" => {
                let result = self
                    .definition_target(message)
                    .map(|target| {
                        json!({
                            "uri": path_to_uri(&target.path),
                            "range": {"start": position(&target.source, target.span.start), "end": position(&target.source, target.span.end)}
                        })
                    })
                    .unwrap_or(Value::Null);
                vec![json!({"jsonrpc": "2.0", "id": id, "result": result})]
            }
            "textDocument/hover" => {
                let result = self
                    .definition_target(message)
                    .map(|target| {
                        let signature = normalize_signature(&target.signature);
                        let module = target.module;
                        json!({
                            "contents": {
                                "kind": "markdown",
                                "value": format!("```saq\n{signature}\n```\n\n`{}` in module `{module}`", target.kind)
                            },
                            "range": {"start": position(&target.source, target.span.start), "end": position(&target.source, target.span.end)}
                        })
                    })
                    .unwrap_or(Value::Null);
                vec![json!({"jsonrpc": "2.0", "id": id, "result": result})]
            }
            "textDocument/rename" => {
                if let Some(new_name) = message
                    .pointer("/params/newName")
                    .and_then(Value::as_str)
                    .filter(|new_name| is_valid_identifier(new_name))
                {
                    let result = self
                        .rename_edits(message, new_name)
                        .map(|changes| {
                            let changes = changes
                                .into_iter()
                                .map(|(path, edits)| (path_to_uri(&path), Value::Array(edits)))
                                .collect::<serde_json::Map<String, Value>>();
                            json!({"changes": changes})
                        })
                        .unwrap_or(Value::Null);
                    vec![json!({"jsonrpc": "2.0", "id": id, "result": result})]
                } else {
                    let new_name = message
                        .pointer("/params/newName")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    vec![json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32602, "message": format!("invalid identifier `{new_name}`")}
                    })]
                }
            }
            "workspace/symbol" => {
                let query = message
                    .pointer("/params/query")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let symbols = self
                    .workspace_symbols()
                    .into_iter()
                    .filter(|symbol| symbol.name.to_ascii_lowercase().contains(&query))
                    .map(|symbol| {
                        json!({
                            "name": symbol.name,
                            "kind": symbol_kind(&symbol.kind),
                            "containerName": symbol.module,
                            "location": {
                                "uri": path_to_uri(&symbol.path),
                                "range": {
                                    "start": position(&symbol.source, symbol.span.start),
                                    "end": position(&symbol.source, symbol.span.end)
                                }
                            }
                        })
                    })
                    .collect::<Vec<_>>();
                vec![json!({"jsonrpc": "2.0", "id": id, "result": symbols})]
            }
            "textDocument/documentSymbol" => {
                let result = self.document_symbols(message);
                vec![json!({"jsonrpc": "2.0", "id": id, "result": result})]
            }
            "textDocument/formatting" => {
                let result = self.formatting_edits(message).unwrap_or(Value::Null);
                vec![json!({"jsonrpc": "2.0", "id": id, "result": result})]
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

    fn definition_target(&self, message: &Value) -> Option<SymbolTarget> {
        let params = message.get("params")?;
        let uri = params.pointer("/textDocument/uri")?.as_str()?;
        let source_path = uri_to_path(uri)?;
        let line = params.pointer("/position/line")?.as_u64()? as usize;
        let character = params.pointer("/position/character")?.as_u64()? as usize;
        let sources = self.symbol_sources();
        let source = sources.iter().find(|source| source.path == source_path)?;
        let offset = offset_from_position(&source.source, line, character);
        let tokens = lex(&source.source).tokens;
        let index = tokens
            .iter()
            .position(|token| token.span.start <= offset && offset < token.span.end)
            .or_else(|| tokens.iter().position(|token| token.span.start == offset))?;
        let token = &tokens[index];
        let TokenKind::Ident(name) = &token.kind else {
            return None;
        };
        let mut segments = vec![(name.clone(), index)];
        let mut cursor = index;
        while cursor >= 2
            && matches!(tokens[cursor - 1].kind, TokenKind::Dot)
            && matches!(tokens[cursor - 2].kind, TokenKind::Ident(_))
        {
            if let TokenKind::Ident(segment) = &tokens[cursor - 2].kind {
                segments.insert(0, (segment.clone(), cursor - 2));
            }
            cursor -= 2;
        }
        let (module, symbol_name) = if segments.len() > 1 {
            let module = segments[..segments.len() - 1]
                .iter()
                .map(|(segment, _)| segment.as_str())
                .collect::<Vec<_>>()
                .join(".");
            (Some(module), segments.last()?.0.clone())
        } else {
            (None, name.clone())
        };

        let target = if let Some(module) = module {
            sources
                .iter()
                .find(|source| source.module == module)
                .and_then(|found| {
                    found
                        .symbols
                        .iter()
                        .find(|symbol| symbol.name == symbol_name)
                        .map(|symbol| (found, symbol))
                })
        } else {
            source
                .symbols
                .iter()
                .find(|symbol| symbol.name == symbol_name)
                .map(|symbol| (source, symbol))
                .or_else(|| {
                    source.imports.iter().find_map(|module| {
                        sources
                            .iter()
                            .find(|source| &source.module == module)
                            .and_then(|source| {
                                source
                                    .symbols
                                    .iter()
                                    .find(|symbol| symbol.name == symbol_name && symbol.exported)
                            })
                            .map(|symbol| (source, symbol))
                    })
                })
        }?;
        Some(SymbolTarget {
            path: target.0.path.clone(),
            source: target.0.source.clone(),
            module: target.0.module.clone(),
            name: target.1.name.clone(),
            exported: target.1.exported,
            span: target.1.span,
            signature: target.1.signature.clone(),
            kind: target.1.kind.clone(),
        })
    }

    fn document_symbols(&self, message: &Value) -> Value {
        let Some(params) = message.get("params") else {
            return Value::Null;
        };
        let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) else {
            return Value::Null;
        };
        let Some(path) = uri_to_path(uri) else {
            return Value::Null;
        };
        let sources = self.symbol_sources();
        let Some(source) = sources.iter().find(|source| source.path == path) else {
            return Value::Null;
        };
        let symbols = source
            .symbols
            .iter()
            .map(|symbol| {
                json!({
                    "name": symbol.name,
                    "kind": symbol_kind(&symbol.kind),
                    "detail": normalize_signature(&symbol.signature),
                    "containerName": source.module,
                    "location": {
                        "uri": path_to_uri(&path),
                        "range": {
                            "start": position(&source.source, symbol.span.start),
                            "end": position(&source.source, symbol.span.end)
                        }
                    }
                })
            })
            .collect::<Vec<_>>();
        Value::Array(symbols)
    }

    fn workspace_symbols(&self) -> Vec<WorkspaceSymbol> {
        self.symbol_sources()
            .into_iter()
            .flat_map(|source| {
                source
                    .symbols
                    .into_iter()
                    .map(move |symbol| WorkspaceSymbol {
                        name: symbol.name,
                        kind: symbol.kind,
                        span: symbol.span,
                        path: source.path.clone(),
                        source: source.source.clone(),
                        module: source.module.clone(),
                    })
            })
            .collect()
    }

    fn formatting_edits(&self, message: &Value) -> Option<Value> {
        let uri = message
            .pointer("/params/textDocument/uri")
            .and_then(Value::as_str)?;
        let path = uri_to_path(uri)?;
        let source = self
            .documents
            .get(&path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&path).ok())?;
        let indent_width = message
            .pointer("/params/options/tabSize")
            .and_then(Value::as_u64)
            .unwrap_or(4)
            .clamp(1, 8) as usize;
        let insert_spaces = message
            .pointer("/params/options/insertSpaces")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let options = saq_fmt::FormatOptions {
            indent_width,
            use_tabs: !insert_spaces,
            line_ending: saq_fmt::LineEnding::Lf,
            final_newline: true,
            max_width: 100,
        };
        let formatted = saq_fmt::format_source_with_options(&source, &options).ok()?;
        if formatted == source {
            return Some(json!([]));
        }
        Some(json!([{
            "range": {
                "start": position(&source, 0),
                "end": position(&source, source.len())
            },
            "newText": formatted
        }]))
    }

    fn rename_edits(
        &self,
        message: &Value,
        new_name: &str,
    ) -> Option<BTreeMap<PathBuf, Vec<Value>>> {
        let target = self.definition_target(message)?;
        let old_name = target.name;
        let mut changes: BTreeMap<PathBuf, Vec<Value>> = BTreeMap::new();
        for source in self.symbol_sources() {
            let affected = source.module == target.module
                || (target.exported
                    && source.imports.iter().any(|module| module == &target.module));
            if !affected {
                continue;
            }
            let mut edits = Vec::new();
            for token in lex(&source.source).tokens {
                if let TokenKind::Ident(name) = &token.kind {
                    if name == &old_name {
                        edits.push(json!({
                            "range": {
                                "start": position(&source.source, token.span.start),
                                "end": position(&source.source, token.span.end)
                            },
                            "newText": new_name
                        }));
                    }
                }
            }
            if !edits.is_empty() {
                changes.insert(source.path, edits);
            }
        }
        (!changes.is_empty()).then_some(changes)
    }

    fn symbol_sources(&self) -> Vec<SourceSymbols> {
        let mut sources = Vec::new();
        if let Ok(project) = Project::load(&self.root) {
            for (module, source) in &project.sources {
                let path = project
                    .module_files
                    .get(module)
                    .cloned()
                    .unwrap_or_default();
                let source = self
                    .documents
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| source.clone());
                sources.push(scan_symbols(module, path, source));
            }
        }
        for (path, source) in &self.documents {
            if sources.iter().any(|source| &source.path == path) {
                continue;
            }
            let module = scan_module_name(source).unwrap_or_else(|| {
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("")
                    .to_string()
            });
            sources.push(scan_symbols(&module, path.clone(), source.clone()));
        }
        sources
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

struct SymbolTarget {
    path: PathBuf,
    source: String,
    module: String,
    name: String,
    exported: bool,
    span: saq_common::Span,
    signature: String,
    kind: String,
}

struct WorkspaceSymbol {
    name: String,
    kind: String,
    span: saq_common::Span,
    path: PathBuf,
    source: String,
    module: String,
}

struct SourceSymbols {
    module: String,
    path: PathBuf,
    source: String,
    imports: Vec<String>,
    symbols: Vec<Symbol>,
}

struct Symbol {
    name: String,
    span: saq_common::Span,
    signature: String,
    kind: String,
    exported: bool,
}

fn scan_symbols(module: &str, path: PathBuf, source: String) -> SourceSymbols {
    let tokens = lex(&source).tokens;
    let imports = scan_imports(&tokens);
    let mut symbols = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let exported = index > 0 && matches!(tokens[index - 1].kind, TokenKind::Export);
        let (kind, name_position) = match tokens[index].kind {
            TokenKind::Fn => ("function", index + 1),
            TokenKind::Struct => ("struct", index + 1),
            TokenKind::Enum => ("enum", index + 1),
            TokenKind::Trait => ("trait", index + 1),
            TokenKind::Type => ("type", index + 1),
            TokenKind::Const => ("const", index + 1),
            TokenKind::Let => ("variable", index + 1),
            _ => {
                index += 1;
                continue;
            }
        };
        let Some(Token {
            kind: TokenKind::Ident(name),
            span,
        }) = tokens.get(name_position)
        else {
            index += 1;
            continue;
        };
        let signature_start = tokens[index].span.start;
        let signature_end = tokens
            .iter()
            .skip(name_position + 1)
            .find(|token| matches!(token.kind, TokenKind::LBrace | TokenKind::Semicolon))
            .map(|token| token.span.start)
            .unwrap_or(tokens[name_position].span.end);
        symbols.push(Symbol {
            name: name.clone(),
            span: *span,
            signature: source[signature_start..signature_end].to_string(),
            kind: kind.to_string(),
            exported,
        });
        index += 1;
    }
    SourceSymbols {
        module: module.to_string(),
        path,
        source,
        imports,
        symbols,
    }
}

fn scan_imports(tokens: &[Token]) -> Vec<String> {
    let mut imports = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        if matches!(tokens[index].kind, TokenKind::Import) {
            let mut module = String::new();
            index += 1;
            while index < tokens.len() {
                match &tokens[index].kind {
                    TokenKind::Ident(segment) if module.is_empty() => {
                        module.push_str(segment);
                    }
                    TokenKind::Ident(segment) => {
                        module.push('.');
                        module.push_str(segment);
                    }
                    TokenKind::Dot => {}
                    _ => break,
                }
                index += 1;
            }
            if !module.is_empty() {
                imports.push(module);
            }
        } else {
            index += 1;
        }
    }
    imports
}

fn scan_module_name(source: &str) -> Option<String> {
    let tokens = lex(source).tokens;
    let start = tokens
        .iter()
        .position(|token| matches!(token.kind, TokenKind::Module))?;
    let mut module = String::new();
    let mut index = start + 1;
    while index < tokens.len() {
        match &tokens[index].kind {
            TokenKind::Ident(segment) => {
                if !module.is_empty() {
                    module.push('.');
                }
                module.push_str(segment);
            }
            TokenKind::Dot => {}
            TokenKind::Semicolon => break,
            _ => break,
        }
        index += 1;
    }
    (!module.is_empty()).then_some(module)
}

fn offset_from_position(source: &str, line: usize, character: usize) -> usize {
    let mut offset = 0;
    for (index, current) in source.split_inclusive('\n').enumerate() {
        if index == line {
            return offset
                + current
                    .chars()
                    .take(character)
                    .map(char::len_utf8)
                    .sum::<usize>();
        }
        offset += current.len();
    }
    source.len()
}

fn symbol_kind(kind: &str) -> u8 {
    match kind {
        "function" => 12,
        "struct" => 23,
        "enum" => 10,
        "trait" => 11,
        "type" => 26,
        "const" => 14,
        _ => 13,
    }
}

fn is_valid_identifier(name: &str) -> bool {
    let output = lex(name);
    output.errors.is_empty()
        && output.tokens.len() == 2
        && matches!(&output.tokens[0].kind, TokenKind::Ident(ident) if ident == name)
        && matches!(output.tokens[1].kind, TokenKind::Eof)
}

fn normalize_signature(signature: &str) -> String {
    signature.split_whitespace().collect::<Vec<_>>().join(" ")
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
