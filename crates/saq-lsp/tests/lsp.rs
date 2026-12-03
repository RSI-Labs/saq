use saq_lsp::{serve, LspServer};
use serde_json::{json, Value};
use std::io::Cursor;
use std::path::Path;

fn write_project(root: &Path, lib: &str, main: &str) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("saq.toml"),
        "[package]\nname = \"lspdemo\"\nentry = \"src/main.saq\"\n",
    )
    .unwrap();
    std::fs::write(root.join("src/lib.saq"), lib).unwrap();
    std::fs::write(root.join("src/main.saq"), main).unwrap();
}

fn uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn publish_diagnostics(responses: &[Value]) -> Vec<Value> {
    responses
        .iter()
        .filter(|response| response["method"] == "textDocument/publishDiagnostics")
        .cloned()
        .collect()
}

#[test]
fn diagnostics_completion_and_did_change() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lib = r#"module lib.sym;
export fn helper(value: i64) -> i64 effect pure {
    return value;
}
"#;
    let main = r#"module app.main;
import lib.sym;
export fn main() -> i64 {
    let value: i64 = "bad";
    return 0;
}
"#;
    write_project(root, lib, main);
    let main_path = std::fs::canonicalize(root.join("src/main.saq")).unwrap();
    let mut server = LspServer::new(root);

    let initialized = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    }));
    assert_eq!(
        initialized[0]["result"]["capabilities"]["textDocumentSync"],
        1
    );

    let responses = server.handle(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri(&main_path), "text": main}}
    }));
    let diagnostics = publish_diagnostics(&responses);
    assert!(
        diagnostics.iter().any(|notification| {
            notification["params"]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with("main.saq"))
                && notification["params"]["diagnostics"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
        }),
        "{diagnostics:?}"
    );

    let completion = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "textDocument/completion",
        "params": {"textDocument": {"uri": uri(&main_path)}, "position": {"line": 0, "character": 0}}
    }));
    let labels = completion[0]["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["label"].as_str())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"helper"), "{labels:?}");
    assert!(labels.contains(&"module"), "{labels:?}");

    let fixed = r#"module app.main;
import lib.sym;
export fn main() -> i64 {
    let value: i64 = 7;
    return value;
}
"#;
    let responses = server.handle(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "contentChanges": [{"text": fixed}]
        }
    }));
    let diagnostics = publish_diagnostics(&responses);
    assert!(
        diagnostics.iter().any(|notification| {
            notification["params"]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with("main.saq"))
                && notification["params"]["diagnostics"]
                    .as_array()
                    .is_some_and(|items| items.is_empty())
        }),
        "{diagnostics:?}"
    );
}

#[test]
fn cross_module_diagnostics_are_published() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lib = r#"module lib.sym;
export fn broken(value: i64) -> i64 effect pure {
    return "bad";
}
"#;
    let main = r#"module app.main;
import lib.sym;
export fn main() -> i64 {
    return 0;
}
"#;
    write_project(root, lib, main);
    let main_path = std::fs::canonicalize(root.join("src/main.saq")).unwrap();
    let mut server = LspServer::new(root);
    let responses = server.handle(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri(&main_path), "text": main}}
    }));
    let diagnostics = publish_diagnostics(&responses);
    assert!(
        diagnostics.iter().any(|notification| {
            notification["params"]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with("lib.saq"))
                && notification["params"]["diagnostics"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
        }),
        "{diagnostics:?}"
    );
}

#[test]
fn json_rpc_framing_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_project(
        root,
        "module lib.sym;\nexport fn helper(value: i64) -> i64 { return value; }\n",
        "module app.main;\nexport fn main() -> i64 { return 0; }\n",
    );
    let messages = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
        json!({"jsonrpc": "2.0", "method": "exit"}),
    ];
    let mut input = Vec::new();
    for message in &messages {
        let body = serde_json::to_vec(message).unwrap();
        input.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        input.extend_from_slice(&body);
    }
    let mut output = Vec::new();
    let mut server = LspServer::new(root);
    serve(&mut server, Cursor::new(input), &mut output).unwrap();
    let text = String::from_utf8(output).unwrap();
    assert_eq!(text.matches("Content-Length:").count(), 2, "{text}");
    assert!(text.contains("\"id\":1"), "{text}");
    assert!(text.contains("\"id\":2"), "{text}");
}

fn position_of(source: &str, needle: &str) -> (usize, usize) {
    let offset = source.find(needle).expect("needle");
    let before = &source[..offset];
    let line = before.matches('\n').count();
    let character = before.rsplit('\n').next().unwrap_or("").chars().count();
    (line, character)
}

#[test]
fn definition_and_hover_for_local_and_cross_module_symbols() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lib = r#"module lib.sym;
export fn helper(value: i64) -> i64 effect pure {
    return value;
}
"#;
    let main = r#"module app.main;
import lib.sym;
fn local_helper(value: i64) -> i64 effect pure {
    return value + 1;
}
export fn main() -> i64 {
    let a = lib.sym.helper(7i64);
    let b = local_helper(1i64);
    let c: i64 = missing;
    return a + b;
}
"#;
    write_project(root, lib, main);
    let main_path = std::fs::canonicalize(root.join("src/main.saq")).unwrap();
    let lib_path = std::fs::canonicalize(root.join("src/lib.saq")).unwrap();
    let mut server = LspServer::new(root);
    server.handle(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri(&main_path), "text": main}}
    }));

    let (helper_line, helper_character) = position_of(main, "helper(7i64)");
    let definition = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "textDocument/definition",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": helper_line, "character": helper_character}
        }
    }));
    assert_eq!(definition[0]["result"]["uri"], uri(&lib_path));
    let (lib_line, lib_character) = position_of(lib, "helper(value");
    assert_eq!(
        definition[0]["result"]["range"]["start"],
        json!({"line": lib_line, "character": lib_character})
    );

    let hover = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "textDocument/hover",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": helper_line, "character": helper_character}
        }
    }));
    assert!(
        hover[0]["result"]["contents"]["value"]
            .as_str()
            .is_some_and(|value| value.contains("fn helper(value: i64) -> i64")),
        "{hover:?}"
    );

    let (local_line, local_character) = position_of(main, "local_helper(1i64)");
    let definition = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "textDocument/definition",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": local_line, "character": local_character}
        }
    }));
    assert_eq!(definition[0]["result"]["uri"], uri(&main_path));
    let hover = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "textDocument/hover",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": local_line, "character": local_character}
        }
    }));
    assert!(
        hover[0]["result"]["contents"]["value"]
            .as_str()
            .is_some_and(|value| value.contains("fn local_helper(value: i64) -> i64")),
        "{hover:?}"
    );

    let (missing_line, missing_character) = position_of(main, "missing");
    let definition = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "textDocument/definition",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": missing_line, "character": missing_character}
        }
    }));
    assert_eq!(definition[0]["result"], Value::Null);
    let hover = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "textDocument/hover",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": missing_line, "character": missing_character}
        }
    }));
    assert_eq!(hover[0]["result"], Value::Null);
}

#[test]
fn definition_over_json_rpc_framing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lib = "module lib.sym;\nexport fn helper(value: i64) -> i64 { return value; }\n";
    let main = "module app.main;\nimport lib.sym;\nexport fn main() -> i64 {\n    return lib.sym.helper(7i64);\n}\n";
    write_project(root, lib, main);
    let main_path = std::fs::canonicalize(root.join("src/main.saq")).unwrap();
    let (line, character) = position_of(main, "helper");
    let messages = [
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri(&main_path),"text":main}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"textDocument/definition","params":{"textDocument":{"uri":uri(&main_path)},"position":{"line":line,"character":character}}}),
        json!({"jsonrpc":"2.0","id":10,"method":"textDocument/rename","params":{"textDocument":{"uri":uri(&main_path)},"position":{"line":line,"character":character},"newName":"renamed"}}),
        json!({"jsonrpc":"2.0","id":11,"method":"shutdown"}),
        json!({"jsonrpc":"2.0","method":"exit"}),
    ];
    let mut input = Vec::new();
    for message in &messages {
        let body = serde_json::to_vec(message).unwrap();
        input.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        input.extend_from_slice(&body);
    }
    let mut output = Vec::new();
    let mut server = LspServer::new(root);
    serve(&mut server, Cursor::new(input), &mut output).unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains("lib.saq"), "{text}");
    assert!(text.contains("\"id\":9"), "{text}");
    assert!(text.contains("\"newText\":\"renamed\""), "{text}");
}

#[test]
fn rename_local_and_cross_module_symbols() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lib = r#"module lib.sym;
export fn helper(value: i64) -> i64 effect pure {
    return value;
}
"#;
    let main = r#"module app.main;
import lib.sym;
fn local_helper(value: i64) -> i64 effect pure {
    return value + 1;
}
export fn main() -> i64 {
    let a = lib.sym.helper(7i64);
    let b = local_helper(1i64);
    return a + b;
}
"#;
    write_project(root, lib, main);
    let main_path = std::fs::canonicalize(root.join("src/main.saq")).unwrap();
    let lib_path = std::fs::canonicalize(root.join("src/lib.saq")).unwrap();
    let mut server = LspServer::new(root);
    server.handle(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri(&main_path), "text": main}}
    }));

    let (helper_line, helper_character) = position_of(main, "helper(7i64)");
    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "textDocument/rename",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": helper_line, "character": helper_character},
            "newName": "renamed_helper"
        }
    }));
    let changes = response[0]["result"]["changes"].as_object().unwrap();
    assert_eq!(changes.len(), 2, "{changes:?}");
    for path in [&main_path, &lib_path] {
        let edits = changes[&uri(path)].as_array().unwrap();
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert_eq!(edits[0]["newText"], "renamed_helper");
    }
    assert_eq!(
        changes[&uri(&lib_path)][0]["range"]["start"],
        json!({"line": 1, "character": position_of(lib, "helper(value").1})
    );

    let (local_line, local_character) = position_of(main, "local_helper(1i64)");
    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 12,
        "method": "textDocument/rename",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": local_line, "character": local_character},
            "newName": "renamed_local"
        }
    }));
    let changes = response[0]["result"]["changes"].as_object().unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[&uri(&main_path)].as_array().unwrap().len(), 2);

    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 13,
        "method": "textDocument/rename",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "position": {"line": helper_line, "character": helper_character},
            "newName": "fn"
        }
    }));
    assert_eq!(response[0]["error"]["code"], -32602, "{response:?}");
}

#[test]
fn workspace_symbols_include_local_and_cross_module_items() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lib = r#"module lib.sym;
/// A helper exported to other modules.
export fn helper(value: i64) -> i64 effect pure {
    return value;
}
export struct Widget { value: i64; }
"#;
    let main = r#"module app.main;
import lib.sym;
fn local_helper(value: i64) -> i64 effect pure {
    return value + 1;
}
export fn main() -> i64 {
    let a = lib.sym.helper(7i64);
    let b = local_helper(1i64);
    return a + b;
}
"#;
    write_project(root, lib, main);
    let main_path = std::fs::canonicalize(root.join("src/main.saq")).unwrap();
    let lib_path = std::fs::canonicalize(root.join("src/lib.saq")).unwrap();
    let mut server = LspServer::new(root);

    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 14,
        "method": "workspace/symbol",
        "params": {"query": "helper"}
    }));
    let symbols = response[0]["result"].as_array().unwrap();
    assert_eq!(symbols.len(), 2, "{symbols:?}");
    let helper = symbols
        .iter()
        .find(|symbol| symbol["name"] == "helper")
        .unwrap();
    assert_eq!(helper["kind"], 12);
    assert_eq!(helper["location"]["uri"], uri(&lib_path));
    assert_eq!(helper["containerName"], "lib.sym");
    let local = symbols
        .iter()
        .find(|symbol| symbol["name"] == "local_helper")
        .unwrap();
    assert_eq!(local["location"]["uri"], uri(&main_path));

    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 15,
        "method": "workspace/symbol",
        "params": {"query": "widget"}
    }));
    let symbols = response[0]["result"].as_array().unwrap();
    assert_eq!(symbols.len(), 1, "{symbols:?}");
    assert_eq!(symbols[0]["kind"], 23);
    assert_eq!(symbols[0]["containerName"], "lib.sym");

    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 16,
        "method": "workspace/symbol",
        "params": {"query": "does_not_exist"}
    }));
    assert_eq!(response[0]["result"].as_array().unwrap().len(), 0);
}

#[test]
fn document_symbols_list_file_items() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = r#"module docs.symbols;
struct Point { x: i64; }
enum State { Ready, Waiting }
fn helper(value: i64) -> i64 effect pure { return value; }
"#;
    write_project(
        root,
        "module lib.other;\nexport fn other() -> i64 { return 1; }\n",
        source,
    );
    let path = std::fs::canonicalize(root.join("src/main.saq")).unwrap();
    let mut server = LspServer::new(root);
    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 31,
        "method": "textDocument/documentSymbol",
        "params": {"textDocument": {"uri": uri(&path)}}
    }));
    let symbols = response[0]["result"].as_array().unwrap();
    let names = symbols
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"Point"), "{symbols:?}");
    assert!(names.contains(&"State"), "{symbols:?}");
    assert!(names.contains(&"helper"), "{symbols:?}");
    let point = symbols
        .iter()
        .find(|symbol| symbol["name"] == "Point")
        .unwrap();
    assert_eq!(point["kind"], 23);
    assert_eq!(point["containerName"], "docs.symbols");
    assert_eq!(point["location"]["uri"], uri(&path));
}

#[test]
fn document_symbols_unknown_uri_is_null() {
    let dir = tempfile::tempdir().unwrap();
    write_project(
        dir.path(),
        "module lib.other;\nexport fn other() -> i64 { return 1; }\n",
        "module docs.symbols;\nfn main() -> i64 { return 0; }\n",
    );
    let mut server = LspServer::new(dir.path());
    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 32,
        "method": "textDocument/documentSymbol",
        "params": {"textDocument": {"uri": "file:///definitely/missing.saq"}}
    }));
    assert_eq!(response[0]["result"], Value::Null);
}

#[test]
fn formatting_returns_workspace_edits_and_noop_for_formatted_documents() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let main = "module app.main;\nexport fn main()->i64{let x=1;return x;}\n";
    let lib = "module lib.other;\nexport fn other() -> i64 { return 1; }\n";
    write_project(root, lib, main);
    let main_path = std::fs::canonicalize(root.join("src/main.saq")).unwrap();
    let mut server = LspServer::new(root);
    server.handle(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri(&main_path), "text": main}}
    }));

    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 50,
        "method": "textDocument/formatting",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "options": {"tabSize": 4, "insertSpaces": true}
        }
    }));
    let edits = response[0]["result"].as_array().expect("formatting edits");
    assert_eq!(edits.len(), 1, "{edits:?}");
    let formatted = edits[0]["newText"].as_str().unwrap();
    assert!(
        formatted.contains("export fn main() -> i64 {\n    let x = 1;\n    return x;\n}"),
        "{formatted}"
    );
    assert_eq!(
        edits[0]["range"]["start"],
        json!({"line": 0, "character": 0})
    );
    let expected_end_line = main.matches('\n').count();
    assert_eq!(
        edits[0]["range"]["end"],
        json!({"line": expected_end_line, "character": 0})
    );

    let tabbed = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 51,
        "method": "textDocument/formatting",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "options": {"tabSize": 2, "insertSpaces": false}
        }
    }));
    let tabbed = tabbed[0]["result"][0]["newText"].as_str().unwrap();
    assert!(tabbed.contains("\tlet x = 1;"), "{tabbed:?}");

    server.handle(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "contentChanges": [{"text": formatted}]
        }
    }));
    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 52,
        "method": "textDocument/formatting",
        "params": {
            "textDocument": {"uri": uri(&main_path)},
            "options": {"tabSize": 4, "insertSpaces": true}
        }
    }));
    assert_eq!(response[0]["result"], json!([]), "{response:?}");

    let missing = std::path::Path::new("/tmp/saq-lsp-missing-format.saq");
    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 53,
        "method": "textDocument/formatting",
        "params": {
            "textDocument": {"uri": uri(missing)},
            "options": {"tabSize": 4, "insertSpaces": true}
        }
    }));
    assert!(response[0]["result"].is_null(), "{response:?}");
}
