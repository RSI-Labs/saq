use saq_common::CompileOptions;
use saq_driver::{compile_units, SourceUnit};

fn compile(units: Vec<SourceUnit>) -> saq_driver::CompileResult {
    compile_units(units, &CompileOptions::default())
}

#[test]
fn module_effect_policy_allows_and_denies_effects() {
    let positive = r#"module app.main;
effect_policy {
    allow [io];
    deny [process];
}
fn main() -> i64 {
    print(1);
    print("\n");
    return 0;
}
"#;
    let result = compile(vec![SourceUnit::new("main.saq", positive)]);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let denied = r#"module app.main;
effect_policy {
    allow [io];
    deny [process];
}
fn main() -> i64 {
    exit(1);
}
"#;
    let result = compile(vec![SourceUnit::new("main.saq", denied)]);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "E006"),
        "{:?}",
        result.diagnostics
    );

    let not_allowed = r#"module app.main;
effect_policy {
    allow [io];
}
fn main() -> i64 {
    let pointer = alloc<i64>();
    free(pointer);
    return 0;
}
"#;
    let result = compile(vec![SourceUnit::new("main.saq", not_allowed)]);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "E007"),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn module_effect_policy_is_module_local() {
    let library = r#"module lib.policy;
effect_policy {
    allow [io];
    deny [process];
}
export fn emit() -> void effect [io] { print("lib\n"); }
"#;
    let main = r#"module app.main;
import lib.policy;
fn main() -> i64 {
    lib.policy.emit();
    exit(0);
}
"#;
    let result = compile(vec![
        SourceUnit::new("lib.saq", library),
        SourceUnit::new("main.saq", main),
    ]);
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == "E006" || d.code == "E007"),
        "module-local policy leaked: {:?}",
        result.diagnostics
    );
}

#[test]
fn unknown_effect_in_policy_is_rejected() {
    let source = r#"module app.main;
effect_policy {
    allow [not_an_effect];
}
fn main() -> i64 { return 0; }
"#;
    let result = compile(vec![SourceUnit::new("main.saq", source)]);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "S033"),
        "{:?}",
        result.diagnostics
    );
}
