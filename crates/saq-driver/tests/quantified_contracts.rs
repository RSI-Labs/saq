use saq_common::{CompileOptions, ContractMode};
use saq_driver::{compile_units, SourceUnit};

fn options() -> CompileOptions {
    let mut options = CompileOptions::default();
    options.contracts = ContractMode::Static;
    options
}

fn compile(library: &str, main: &str) -> saq_driver::CompileResult {
    compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &options(),
    )
}

#[test]
fn forall_proves_cross_module_postcondition() {
    let library = r#"module lib.q;
export fn bounded(value: i64) -> i64 effect pure
    contract {
        requires value >= 2;
        ensures forall i in 0..3: value >= i;
    }
{
    return value;
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return lib.q.bounded(2); }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = library.replace(
        "forall i in 0..3: value >= i",
        "forall i in 0..3: value >= i + 1",
    );
    let result = compile(&bad, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "false quantified postcondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn forall_supports_heap_cell_predicates() {
    let library = r#"module lib.q;
export fn heap(value: &mut i64) -> void effect pure
    contract {
        requires *value >= 2;
        ensures forall i in 0..3: *value >= i;
    }
{
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return 0; }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = library.replace(
        "forall i in 0..3: *value >= i",
        "forall i in 0..3: *value >= i + 1",
    );
    let result = compile(&bad, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "false quantified heap predicate was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn forall_bounds_must_be_static() {
    let library = r#"module lib.q;
export fn bounded(value: i64, n: i64) -> i64 effect pure
    contract { ensures forall i in 0..n: value >= i; }
{
    return value;
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return lib.q.bounded(2, 3); }
"#;
    let result = compile(library, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T141"),
        "non-static quantifier bounds were accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn nested_forall_proves_cross_module_postcondition() {
    let library = r#"module lib.q;
export fn bounded(value: i64) -> i64 effect pure
    contract {
        requires value >= 3;
        ensures forall i in 0..2: forall j in 0..2: value >= i + j;
    }
{
    return value;
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return lib.q.bounded(3); }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = library.replace(
        "forall i in 0..2: forall j in 0..2: value >= i + j",
        "forall i in 0..2: forall j in 0..2: value >= i + j + 2",
    );
    let result = compile(&bad, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "false nested quantified postcondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn forall_supports_array_element_predicates() {
    let library = r#"module lib.q;
export fn array(values: &[i64; 3]) -> void effect pure
    contract {
        requires forall i in 0..3: values[i] >= 2;
        ensures forall i in 0..3: values[i] >= i;
    }
{
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return 0; }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = library.replace(
        "ensures forall i in 0..3: values[i] >= i",
        "ensures forall i in 0..3: values[i] >= i + 2",
    );
    let result = compile(&bad, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "false array quantified postcondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn forall_supports_aggregate_field_predicates() {
    let library = r#"module lib.q;
struct Pair { value: i64; }
export fn pairs(items: &[Pair; 2]) -> void effect pure
    contract {
        requires forall i in 0..2: items[i].value >= i + 1;
        ensures forall i in 0..2: items[i].value >= i;
    }
{
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return 0; }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = library.replace(
        "ensures forall i in 0..2: items[i].value >= i",
        "ensures forall i in 0..2: items[i].value >= i + 2",
    );
    let result = compile(&bad, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "false aggregate quantified postcondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn exists_proves_cross_module_postcondition() {
    let library = r#"module lib.q;
export fn bounded(value: i64) -> i64 effect pure
    contract {
        requires value >= 2;
        ensures exists i in 0..3: value >= i;
    }
{
    return value;
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return lib.q.bounded(2); }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = library.replace(
        "exists i in 0..3: value >= i",
        "exists i in 0..3: value > i + 2",
    );
    let result = compile(&bad, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "false existential postcondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn exists_over_array_elements() {
    let library = r#"module lib.q;
export fn array(values: &[i64; 3]) -> void effect pure
    contract {
        requires values[0] >= 7;
        ensures exists i in 0..3: values[i] >= 7;
    }
{
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return 0; }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
}

#[test]
fn empty_exists_range_is_false() {
    let library = r#"module lib.q;
export fn empty(value: i64) -> i64 effect pure
    contract { ensures exists i in 2..2: value >= i; }
{
    return value;
}
"#;
    let main = r#"module app.main;
import lib.q;
export fn main() -> i64 { return lib.q.empty(0); }
"#;
    let result = compile(library, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "empty existential postcondition was accepted: {:?}",
        result.diagnostics
    );
}
