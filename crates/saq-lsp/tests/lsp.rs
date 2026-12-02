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
