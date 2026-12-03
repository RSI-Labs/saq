#![cfg(target_os = "macos")]

use saq_common::CompileOptions;
use saq_driver::{build_executable, compile_source, SourceUnit};
use std::process::Command;

#[test]
fn stdlib_atomic_and_process_operations() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("atomic");
    let source = r#"module test.atomic;
import std.atomic;
import std.process;
fn main() -> i64 {
    let value = std.atomic.new(1);
    print(std.atomic.load(&value)); print("\n");
    print(std.atomic.add(&value, 4)); print("\n");
    print(std.atomic.swap(&value, 9)); print("\n");
    print(std.atomic.load(&value)); print("\n");
    print(std.atomic.compare_exchange(&value, 9, 12)); print("\n");
    print(std.atomic.compare_exchange(&value, 9, 15)); print("\n");
    print(std.atomic.load(&value)); print("\n");
    print(std.process.id() > 0); print("\n");
    print(std.process.run("/usr/bin/true")); print("\n");
    print(std.process.run("/usr/bin/false")); print("\n");
    return 0;
}
"#;
    let result = build_executable(
        vec![SourceUnit::new("atomic.saq", source)],
        &executable,
        &CompileOptions::default(),
        directory.path(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let output = Command::new(&executable).output().expect("run atomic");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "1\n1\n5\n9\ntrue\nfalse\n12\ntrue\n0\n1\n"
    );
}

#[test]
fn process_effect_is_denied_by_policy() {
    let source = r#"module test.deny_process;
import std.process;
effect_policy { deny [process]; }
fn main() -> i64 {
    return std.process.run("/usr/bin/true");
}
"#;
    let result = compile_source("deny_process.saq", source, &CompileOptions::default());
    assert!(
        result.diagnostics.iter().any(|d| d.code == "E006"),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn atomic_operations_are_type_checked() {
    let source = r#"module test.bad_atomic;
import std.atomic;
fn main() -> i64 {
    let value = std.atomic.new(1);
    return std.atomic.add(&value, true);
}
"#;
    let result = compile_source("bad_atomic.saq", source, &CompileOptions::default());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| matches!(d.code.as_str(), "T001" | "T139")),
        "{:?}",
        result.diagnostics
    );
}
