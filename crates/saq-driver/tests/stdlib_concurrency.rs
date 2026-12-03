#![cfg(target_os = "macos")]

use saq_common::CompileOptions;
use saq_driver::{build_executable, compile_units, std_sources, SourceUnit};
use std::process::Command;

fn std_units() -> Vec<SourceUnit> {
    std_sources()
        .into_iter()
        .filter(|(module, _)| matches!(module.as_str(), "std.io" | "std.thread" | "std.sync"))
        .map(|(_, unit)| unit)
        .collect()
}

#[test]
fn stdlib_file_thread_channel_and_mutex() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("stdlib");
    let path = format!("/tmp/saq_stdlib_{}.txt", std::process::id());
    let source = format!(
        r#"module test.stdlib;
import std.io;
import std.thread;
import std.sync;

fn worker() -> i64 effect pure {{ return 42; }}

fn main() -> i64 {{
    let task = std.thread.spawn(worker);
    print(std.thread.join(task));
    print("\n");

    let channel = std.sync.channel();
    std.sync.send(&channel, 7);
    print(std.sync.recv(&channel));
    print("\n");

    let mutex = std.sync.mutex();
    std.sync.lock(&mutex);
    std.sync.unlock(&mutex);
    print(1);
    print("\n");

    print(std.io.write_file("{path}", "hello"));
    print("\n");
    print(std.io.file_exists("{path}"));
    print("\n");
    print(std.io.read_file("{path}"));
    print("\n");
    return 0;
}}
"#
    );
    let mut units = std_units();
    units.push(SourceUnit::new("stdlib.saq", source));
    let result = build_executable(
        units,
        &executable,
        &CompileOptions::default(),
        directory.path(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let output = Command::new(&executable).output().expect("run stdlib");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "42\n7\n1\ntrue\ntrue\nhello\n"
    );
    assert!(!std::path::Path::new(&path).exists() || std::fs::remove_file(&path).is_ok());
}

#[test]
fn thread_spawn_rejects_wrong_signature() {
    let source = r#"module test.bad_thread;
import std.thread;
fn worker() -> bool effect pure { return true; }
fn main() -> i64 {
    let task = std.thread.spawn(worker);
    return 0;
}
"#;
    let mut units = std_units();
    units.push(SourceUnit::new("bad_thread.saq", source));
    let result = compile_units(units, &CompileOptions::default());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| matches!(d.code.as_str(), "T001" | "T134")),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn missing_file_is_reported() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("missing");
    let source = r#"module test.missing;
import std.io;
fn main() -> i64 {
    print(std.io.file_exists("/tmp/saq_definitely_missing_file.saq"));
    print("\n");
    print(std.io.read_file("/tmp/saq_definitely_missing_file.saq"));
    print("\n");
    return 0;
}
"#;
    let mut units = std_units();
    units.push(SourceUnit::new("missing.saq", source));
    let result = build_executable(
        units,
        &executable,
        &CompileOptions::default(),
        directory.path(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let output = Command::new(&executable).output().expect("run missing");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "false\n\n");
}
