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
fn static_precondition_verification() {
    let library = r#"module lib.contracts;
export fn divide(a: i64, b: i64) -> i64 effect pure
    contract { requires b != 0; }
{
    return a / b;
}
"#;
    let positive = r#"module app.main;
import lib.contracts;
fn run(b: i64) -> i64 {
    let a = lib.contracts.divide(10, 2);
    if b != 0 {
        return lib.contracts.divide(a, b);
    }
    return 0;
}
fn main() -> i64 { return run(5); }
"#;
    let result = compile(library, positive);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let constant_false = r#"module app.main;
import lib.contracts;
fn main() -> i64 { return lib.contracts.divide(10, 0); }
"#;
    let result = compile(library, constant_false);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T124"),
        "constant false precondition was accepted: {:?}",
        result.diagnostics
    );

    let unguarded = r#"module app.main;
import lib.contracts;
fn run(b: i64) -> i64 { return lib.contracts.divide(10, b); }
fn main() -> i64 { return run(5); }
"#;
    let result = compile(library, unguarded);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T124"),
        "unguarded non-constant precondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn static_postcondition_verification() {
    let library = r#"module lib.contracts;
export fn abs(value: i64) -> i64 effect pure
    contract { ensures result >= 0; }
{
    if value >= 0 {
        return value;
    }
    return -value;
}
"#;
    let positive = r#"module app.main;
import lib.contracts;
fn main() -> i64 { return lib.contracts.abs(-7); }
"#;
    let result = compile(library, positive);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let strict = library.replace("result >= 0", "result > 0");
    let result = compile(&strict, positive);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "strict postcondition was accepted for zero input: {:?}",
        result.diagnostics
    );
}

#[test]
fn static_loop_invariant_contract_verification() {
    let library = r#"module lib.contracts;
export fn count_to(n: i64) -> i64 effect pure
    contract { requires n >= 0; ensures result == n; }
{
    let mut i: i64 = 0;
    if i <= n {
        while i < n {
            i = i + 1;
        }
    }
    return i;
}
"#;
    let positive = r#"module app.main;
import lib.contracts;
fn main() -> i64 { return lib.contracts.count_to(4); }
"#;
    let result = compile(library, positive);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad_post = library.replace("ensures result == n", "ensures result == n + 1");
    let result = compile(&bad_post, positive);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "loop postcondition was accepted: {:?}",
        result.diagnostics
    );

    let bad_call = r#"module app.main;
import lib.contracts;
fn main() -> i64 { return lib.contracts.count_to(-1); }
"#;
    let result = compile(library, bad_call);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T124"),
        "negative loop precondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn static_heap_postcondition_verification() {
    let library = r#"module lib.heap;
export fn increment(value: &mut i64) -> i64 effect pure
    contract { ensures *value == old(*value) + 1; }
{
    *value = *value + 1;
    return *value;
}
"#;
    let main = r#"module app.heap;
import lib.heap;
fn main() -> i64 {
    let mut value: i64 = 1;
    return lib.heap.increment(&mut value);
}
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad_library = library.replace("old(*value) + 1", "old(*value) + 2");
    let result = compile(&bad_library, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "incorrect heap postcondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn static_linear_implication_contract_verification() {
    let library = r#"module lib.linear;
export fn project(a: i64, b: i64, c: i64) -> i64 effect pure
    contract {
        requires a <= b;
        requires b + 1 <= c;
        ensures result + 1 <= c;
        ensures result <= c;
    }
{
    return a;
}
"#;
    let main = r#"module app.linear;
import lib.linear;
fn main() -> i64 { return lib.linear.project(1, 2, 3); }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad_post = library.replace("ensures result + 1 <= c", "ensures result + 2 <= c");
    let result = compile(&bad_post, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "unsatisfiable linear postcondition was accepted: {:?}",
        result.diagnostics
    );

    let call_site = r#"module lib.linear;
export fn needs(a: i64, c: i64) -> i64 effect pure
    contract { requires a + 1 <= c; }
{
    return c;
}
"#;
    let guarded = r#"module app.linear;
import lib.linear;
fn run(a: i64, b: i64, c: i64) -> i64 {
    if a <= b && b + 1 <= c {
        return lib.linear.needs(a, c);
    }
    return 0;
}
fn main() -> i64 { return run(1, 2, 3); }
"#;
    let result = compile(call_site, guarded);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let unguarded = r#"module app.linear;
import lib.linear;
fn run(a: i64, c: i64) -> i64 {
    return lib.linear.needs(a, c);
}
fn main() -> i64 { return run(1, 3); }
"#;
    let result = compile(call_site, unguarded);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T124"),
        "unproved linear call-site precondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn static_heap_swap_with_old_snapshots() {
    let library = r#"module lib.swapex;
export fn exchange(a: &mut i64, b: &mut i64) -> void effect pure
    contract {
        ensures *a == old(*b);
        ensures *b == old(*a);
    }
{
    let tmp: i64 = *a;
    *a = *b;
    *b = tmp;
}
"#;
    let main = r#"module app.swap;
import lib.swapex;
fn main() -> i64 {
    let mut left: i64 = 7;
    let mut right: i64 = 11;
    lib.swapex.exchange(&mut left, &mut right);
    return left + right;
}
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = library.replace("ensures *b == old(*a)", "ensures *b == old(*b)");
    let result = compile(&bad, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "incorrect heap swap postcondition was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn static_interval_product_contract_verification() {
    let library = r#"module lib.intervals;
export fn scaled(x: i64, k: i64) -> i64 effect pure
    contract {
        requires x >= 0;
        requires x <= 10;
        requires k >= 2;
        requires k <= 4;
        ensures result >= 0;
        ensures result <= 40;
    }
{
    return k * x;
}
"#;
    let main = r#"module app.intervals;
import lib.intervals;
fn main() -> i64 { return lib.intervals.scaled(3, 2); }
"#;
    let result = compile(library, main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = library.replace("ensures result <= 40", "ensures result <= 39");
    let result = compile(&bad, main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "out-of-range interval product was accepted: {:?}",
        result.diagnostics
    );

    let negative = r#"module lib.intervals;
export fn scaled(x: i64, k: i64) -> i64 effect pure
    contract {
        requires x >= 0;
        requires x <= 10;
        requires k >= -4;
        requires k <= -2;
        ensures result <= 0;
        ensures result >= -40;
    }
{
    return k * x;
}
"#;
    let negative_main = r#"module app.intervals;
import lib.intervals;
fn main() -> i64 { return lib.intervals.scaled(3, -3); }
"#;
    let result = compile(negative, negative_main);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad_negative = negative.replace("ensures result >= -40", "ensures result >= -39");
    let result = compile(&bad_negative, negative_main);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T125"),
        "mixed-sign interval product was accepted: {:?}",
        result.diagnostics
    );
}
