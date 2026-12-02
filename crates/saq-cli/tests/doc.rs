use std::process::Command;

#[test]
fn doc_command_generates_markdown_files() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("demo.saq");
    std::fs::write(
        &source,
        r#"module docs.demo;
/// Adds one to a value.
export fn add_one(value: i64) -> i64 effect pure {
    return value + 1;
}
"#,
    )
    .unwrap();
    let out = dir.path().join("generated");
    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("doc")
        .arg(&source)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let markdown = std::fs::read_to_string(out.join("docs.demo.md")).unwrap();
    assert!(markdown.contains("# `docs.demo`"), "{markdown}");
    assert!(
        markdown.contains("### `fn add_one(value: i64) -> i64 effect pure`"),
        "{markdown}"
    );
    assert!(markdown.contains("> Adds one to a value."), "{markdown}");
}
