use saq_common::CompileOptions;
use saq_driver::{compile_units, SourceUnit};
use saq_semantic::interface::{check_cross_module_lifetimes, ModuleInterface};
use saq_semantic::ty::Ty;
use std::collections::BTreeMap;

#[test]
fn cross_module_lifetime_contracts_are_consumed_and_checked() {
    let units = vec![
        SourceUnit::new(
            "lib.saq",
            r#"module lib.lifetime;
export fn borrow<'a>(value: &'a i64) -> &'a i64 effect pure { return value; }
"#,
        ),
        SourceUnit::new(
            "main.saq",
            r#"module app.main;
import lib.lifetime;
fn use_it<'a>(value: &'a i64) -> i64 {
    let reference = lib.lifetime.borrow(value);
    return *reference;
}
fn main() -> i64 {
    let value: i64 = 7;
    return use_it(&value);
}
"#,
        ),
    ];
    let result = compile_units(units, &CompileOptions::default());
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    assert!(check_cross_module_lifetimes(&program, &interfaces).is_empty());

    let library = interfaces
        .get_mut("lib.lifetime")
        .expect("library interface");
    let borrow_index = library
        .functions
        .iter()
        .position(|function| function.name == "borrow")
        .expect("borrow interface");
    let borrow = library.functions[borrow_index].clone();
    assert!(library
        .check_call_lifetimes(&borrow, &[vec!["'a".into()]], &["'a".into()])
        .is_ok());
    assert!(library
        .check_call_lifetimes(&borrow, &[vec!["'a".into()]], &["'b".into()])
        .is_err());
    assert!(library
        .check_call_lifetimes_with_types(&borrow, &[Ty::I64], &Ty::I64)
        .is_err());
    library.functions[borrow_index].return_from_params.clear();
    assert!(!library.verify_lifetime_contracts().is_empty());
    let diagnostics = check_cross_module_lifetimes(&program, &interfaces);
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "B126"),
        "missing cross-module lifetime diagnostic: {diagnostics:?}"
    );
}
