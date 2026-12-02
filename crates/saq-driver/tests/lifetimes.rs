use saq_common::CompileOptions;
use saq_driver::compile_source;
use saq_semantic::hir::GenericKind;
use saq_semantic::interface::ModuleInterface;
use saq_semantic::ty::{Lifetime, Ty};

#[test]
fn explicit_lifetimes_survive_hir_and_interface() {
    let source = r#"module test.lifetimeapi;
export fn identity<'a>(value: &'a mut i64) -> &'a mut i64 effect pure {
    return value;
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_source("lifetimes.saq", source, &CompileOptions::default());
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let function = program
        .functions
        .values()
        .find(|function| function.name == "identity")
        .expect("identity function");
    assert!(function
        .generics
        .iter()
        .any(|generic| { matches!(generic.kind, GenericKind::Lifetime) && generic.name == "a" }));
    match &function.params[0].ty {
        Ty::Ref { lifetime, .. } => assert_eq!(lifetime.name(), Some("a")),
        other => panic!("expected lifetime reference, got {other:?}"),
    }
    match &function.ret {
        Ty::Ref { lifetime, .. } => assert_eq!(lifetime.name(), Some("a")),
        other => panic!("expected lifetime return, got {other:?}"),
    }

    let interface = ModuleInterface::from_program(&program, "test.lifetimeapi");
    let interface_function = interface
        .functions
        .iter()
        .find(|function| function.name == "identity")
        .expect("identity interface");
    assert_eq!(interface_function.params, vec!["&'a mut i64"]);
    assert_eq!(interface_function.ret, "&'a mut i64");
    assert_eq!(interface_function.generics, vec!["'a"]);

    let first = Ty::Ref {
        mutable: false,
        lifetime: Lifetime::named("a"),
        inner: Box::new(Ty::I64),
    };
    let second = Ty::Ref {
        mutable: false,
        lifetime: Lifetime::named("b"),
        inner: Box::new(Ty::I64),
    };
    assert_eq!(first, second, "type equality erases lifetimes");
    assert_eq!(first.to_string(), "&'a i64");
}
