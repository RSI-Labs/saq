#![cfg(target_os = "macos")]

use saq_common::CompileOptions;
use saq_driver::{build_executable, compile_source, SourceUnit};
use std::process::Command;

#[test]
fn filesystem_capability_restricts_paths() {
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("capability");
    let root_path = root.path().to_string_lossy().to_string();
    let source = format!(
        r#"module test.capability;
import std.fs;
fn main() -> i64 {{
    let fs = std.fs.open("{root_path}");
    print(std.fs.is_allowed(&fs, "data.txt")); print("\n");
    print(std.fs.write_file(&fs, "data.txt", "hello")); print("\n");
    print(std.fs.read_file(&fs, "data.txt")); print("\n");
    print(std.fs.is_allowed(&fs, "../escape")); print("\n");
    print(len(std.fs.read_file(&fs, "/etc/passwd")) == 0); print("\n");
    std.fs.close(fs);
    return 0;
}}
"#
    );
    let result = build_executable(
        vec![SourceUnit::new("capability.saq", source)],
        &executable,
        &CompileOptions::default(),
        root.path(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let output = Command::new(&executable).output().expect("run capability");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "true\ntrue\nhello\nfalse\ntrue\n"
    );
}

#[test]
fn filesystem_capability_is_required_by_api() {
    let source = r#"module test.no_capability;
import std.fs;
fn main() -> i64 {
    print(std.fs.read_file("data.txt"));
    return 0;
}
"#;
    let result = compile_source("no_capability.saq", source, &CompileOptions::default());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| matches!(d.code.as_str(), "T103" | "T001" | "T140")),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn capability_effect_is_denied_by_policy() {
    let source = r#"module test.deny_capability;
import std.fs;
effect_policy { deny [io]; }
fn main() -> i64 {
    let fs = std.fs.open("/tmp");
    std.fs.close(fs);
    return 0;
}
"#;
    let result = compile_source("deny_capability.saq", source, &CompileOptions::default());
    assert!(
        result.diagnostics.iter().any(|d| d.code == "E006"),
        "{:?}",
        result.diagnostics
    );
}
