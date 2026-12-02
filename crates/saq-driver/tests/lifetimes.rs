use saq_common::CompileOptions;
use saq_driver::compile_source;
use saq_semantic::hir::{GenericKind, HirExprKind, HirStmtKind};
use saq_semantic::interface::ModuleInterface;
use saq_semantic::ty::{Lifetime, Ty};

#[test]
fn explicit_lifetimes_survive_hir_and_interface() {
    let source = r#"module test.lifetimeapi;
export struct Borrowed<'a> { value: &'a i64; }
export struct Holder<'a> { value: &'a i64; }
export fn identity<'a>(value: &'a mut i64) -> &'a mut i64 effect pure {
    return value;
}
export fn outlives<'a, 'b: 'a>(value: &'b i64) -> &'a i64 effect pure {
    return value;
}
export fn make<'a>(value: &'a i64) -> Borrowed<'a> effect pure {
    return Borrowed { value: value };
}
export fn bounded<'a, T: 'a>(value: &'a T) -> &'a T effect pure {
    return value;
}
fn field_get<'b>(holder: Holder<'b>) -> &'b i64 effect pure {
    return holder.value;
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

    let outlives = program
        .functions
        .values()
        .find(|function| function.name == "outlives")
        .expect("outlives function");
    let bound = outlives
        .generics
        .iter()
        .find(|generic| generic.name == "b")
        .expect("'b generic");
    assert_eq!(bound.lifetime_bounds, vec!["a"]);

    let make = program
        .functions
        .values()
        .find(|function| function.name == "make")
        .expect("make function");
    match &make.ret {
        Ty::Struct(path) => assert_eq!(path.lifetimes[0].name(), Some("a")),
        other => panic!("expected struct return, got {other:?}"),
    }

    let bounded = program
        .functions
        .values()
        .find(|function| function.name == "bounded")
        .expect("bounded function");
    let type_bound = bounded
        .generics
        .iter()
        .find(|generic| generic.name == "T")
        .expect("T generic");
    assert_eq!(type_bound.lifetime_bounds, vec!["a"]);

    let field_get = program
        .functions
        .values()
        .find(|function| function.name == "field_get")
        .expect("field_get function");
    let mut field_types = Vec::new();
    if let Some(body) = &field_get.body {
        for statement in &body.statements {
            if let HirStmtKind::Return(Some(expression)) = &statement.kind {
                if let HirExprKind::Field { name, .. } = &expression.kind {
                    field_types.push((name.clone(), expression.ty.to_string()));
                }
            }
        }
    }
    assert_eq!(
        field_types,
        vec![("value".to_string(), "&'b i64".to_string())]
    );

    let outlives_interface = interface
        .functions
        .iter()
        .find(|function| function.name == "outlives")
        .expect("outlives interface");
    assert_eq!(
        outlives_interface.lifetime_bounds,
        vec![("'b".to_string(), "'a".to_string())]
    );
    let make_interface = interface
        .functions
        .iter()
        .find(|function| function.name == "make")
        .expect("make interface");
    assert_eq!(make_interface.ret, "Borrowed<'a>");
    let borrowed_interface = interface
        .structs
        .iter()
        .find(|structure| structure.name == "Borrowed")
        .expect("Borrowed interface");
    assert_eq!(borrowed_interface.generics, vec!["'a"]);
    assert_eq!(
        borrowed_interface.fields,
        vec![("value".to_string(), "&'a i64".to_string())]
    );
    let bounded_interface = interface
        .functions
        .iter()
        .find(|function| function.name == "bounded")
        .expect("bounded interface");
    assert_eq!(
        bounded_interface.lifetime_bounds,
        vec![("T".to_string(), "'a".to_string())]
    );
    let holder_interface = interface
        .structs
        .iter()
        .find(|structure| structure.name == "Holder")
        .expect("Holder interface");
    assert_eq!(holder_interface.generics, vec!["'a"]);
    assert_eq!(
        holder_interface.fields,
        vec![("value".to_string(), "&'a i64".to_string())]
    );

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
