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

#[test]
fn os_sandbox_profile_enforces_file_writes() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let allowed_dir = root.join("allowed");
    std::fs::create_dir_all(&allowed_dir).unwrap();
    let allowed = allowed_dir.join("ok.txt");
    let denied = root.join("denied.txt");
    let executable = directory.path().join("sandbox");
    let source = format!(
        r#"module test.sandbox;
import std.sandbox;
import std.io;
fn worker() -> i64 {{
    print(std.io.write_file("{}", "ok")); print("\n");
    print(std.io.write_file("{}", "no")); print("\n");
    return 7;
}}
fn main() -> i64 {{
    let profile = "(version 1)(allow default)(deny file-write*)(allow file-write* (subpath \"{}\"))";
    print(std.sandbox.run(profile, worker)); print("\n");
    return 0;
}}
"#,
        allowed.display(),
        denied.display(),
        allowed_dir.display()
    );
    let result = build_executable(
        vec![SourceUnit::new("sandbox.saq", source)],
        &executable,
        &CompileOptions::default(),
        &root,
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let output = Command::new(&executable).output().expect("run sandbox");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "true\nfalse\n7\n");
    assert_eq!(std::fs::read_to_string(&allowed).unwrap(), "ok");
    assert!(!denied.exists(), "sandbox allowed a denied write");
}
