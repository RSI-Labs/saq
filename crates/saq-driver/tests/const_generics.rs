use saq_common::CompileOptions;
use saq_driver::{compile_units, SourceUnit};

fn compile(library: &str, main: &str) -> saq_driver::CompileResult {
    compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    )
}

#[test]
fn explicit_const_generic_call_and_where_constraint() {
    let library = r#"module lib.consts;
export fn first<const N: usize>(values: [i64; N]) -> i64 where N > 0 {
    return values[0];
}
"#;
    let explicit = r#"module app.main;
import lib.consts;
fn main() -> i64 {
    let values: [i64; 4] = [7, 8, 9, 10];
    return lib.consts.first<4>(values);
}
"#;
    let result = compile(library, explicit);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let inferred = explicit.replace("lib.consts.first<4>", "lib.consts.first");
    let result = compile(library, &inferred);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let zero = explicit.replace("first<4>", "first<0>");
    let result = compile(library, &zero);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T130"),
        "where N > 0 was not enforced for first<0>: {:?}",
        result.diagnostics
    );

    let too_many = explicit.replace("first<4>", "first<4, 5>");
    let result = compile(library, &too_many);
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T102"),
        "extra const argument was accepted: {:?}",
        result.diagnostics
    );
}
