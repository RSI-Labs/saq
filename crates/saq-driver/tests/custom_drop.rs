use saq_common::CompileOptions;
use saq_driver::{build_executable, compile_source, SourceUnit};
use std::process::Command;

fn run_source(name: &str, source: &str) -> String {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("drop-test");
    let result = build_executable(
        vec![SourceUnit::new(name, source)],
        &executable,
        &CompileOptions::default(),
        directory.path(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let output = Command::new(&executable).output().expect("run drop test");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn custom_drop_runs_before_fields_and_locals_drop_in_reverse_order() {
    let source = r#"module test.drop;
trait Drop { fn drop(self: &mut Self) -> void effect [io]; }

struct Inner { value: i64; }
impl Drop for Inner {
    fn drop(self: &mut Inner) -> void effect [io] {
        print("inner "); print(self.value); print("\n");
    }
}

struct Outer { first: Inner; second: Inner; }
impl Drop for Outer {
    fn drop(self: &mut Outer) -> void effect [io] { print("outer\n"); }
}

struct Late { value: i64; }
impl Drop for Late {
    fn drop(self: &mut Late) -> void effect [io] {
        print("late "); print(self.value); print("\n");
    }
}

fn main() -> i64 {
    let outer = Outer { first: Inner { value: 1 }, second: Inner { value: 2 } };
    let late = Late { value: 3 };
    return 0;
}
"#;
    assert_eq!(
        run_source("drop.saq", source),
        "late 3\nouter\ninner 1\ninner 2\n"
    );
}

#[test]
fn invalid_drop_interface_is_rejected() {
    let source = r#"module test.bad_drop;
trait Drop { fn drop(self: &Self) -> void effect [io]; }
struct Resource { value: i64; }
impl Drop for Resource {
    fn drop(self: &Self) -> void effect [io] { print("bad\n"); }
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_source("bad_drop.saq", source, &CompileOptions::default());
    assert!(
        result.diagnostics.iter().any(|d| d.code == "S060"),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn missing_drop_implementation_is_rejected() {
    let source = r#"module test.missing_drop;
trait Drop { fn drop(self: &mut Self) -> void effect [io]; }
struct Resource { value: i64; }
impl Drop for Resource { }
fn main() -> i64 { return 0; }
"#;
    let result = compile_source("missing_drop.saq", source, &CompileOptions::default());
    assert!(
        result.diagnostics.iter().any(|d| d.code == "S061"),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn drop_for_enum_is_rejected() {
    let source = r#"module test.enum_drop;
trait Drop { fn drop(self: &mut Self) -> void effect [io]; }
enum Resource { A, B }
impl Drop for Resource {
    fn drop(self: &mut Self) -> void effect [io] { print("bad\n"); }
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_source("enum_drop.saq", source, &CompileOptions::default());
    assert!(
        result.diagnostics.iter().any(|d| d.code == "S061"),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn drop_effects_propagate_to_explicit_effect_signatures() {
    let source = r#"module test.drop_effects;
trait Drop { fn drop(self: &mut Self) -> void effect [io]; }
struct Resource { value: i64; }
impl Drop for Resource {
    fn drop(self: &mut Resource) -> void effect [io] { print("drop\n"); }
}
export fn good() -> void effect [io] {
    let resource = Resource { value: 1 };
}
export fn bad() -> void effect pure {
    let resource = Resource { value: 2 };
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_source("drop_effects.saq", source, &CompileOptions::default());
    assert!(
        result.diagnostics.iter().any(|d| d.code == "E008"),
        "{:?}",
        result.diagnostics
    );
}
