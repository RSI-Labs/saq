use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn lsp_command_serves_initialize_and_shutdown() {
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("lsp")
        .arg(".")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(&input).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"name\":\"saq-lsp\""), "{text}");
    assert!(text.contains("\"id\":1"), "{text}");
    assert!(text.contains("\"id\":2"), "{text}");
}
