use saq_common::CompileOptions;
use saq_driver::compile_source;
use saq_semantic::interface::ModuleInterface;
use saq_semantic::ty::Ty;

#[test]
fn smart_pointer_types_survive_hir_and_interface() {
    let source = r#"module test.smartapi;
export fn make_rc() -> Rc<i64> effect [alloc] { return rc_new(1i64); }
export fn make_gc() -> Gc<string> effect [alloc] { return gc_new("gc"); }
fn main() -> i64 { return 0; }
"#;
    let result = compile_source("smart.saq", source, &CompileOptions::default());
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let make_rc = program
        .functions
        .values()
        .find(|function| function.name == "make_rc")
        .expect("make_rc function");
    match &make_rc.ret {
        Ty::Rc(inner) => assert_eq!(inner.as_ref(), &Ty::I64),
        other => panic!("expected Rc return, found {other:?}"),
    }
    let make_gc = program
        .functions
        .values()
        .find(|function| function.name == "make_gc")
        .expect("make_gc function");
    match &make_gc.ret {
        Ty::Gc(inner) => assert_eq!(inner.as_ref(), &Ty::String),
        other => panic!("expected Gc return, found {other:?}"),
    }

    let interface = ModuleInterface::from_program(&program, "test.smartapi");
    let rc = interface
        .functions
        .iter()
        .find(|function| function.name == "make_rc")
        .expect("make_rc interface");
    let gc = interface
        .functions
        .iter()
        .find(|function| function.name == "make_gc")
        .expect("make_gc interface");
    assert_eq!(rc.ret, "Rc<i64>");
    assert_eq!(gc.ret, "Gc<string>");
    assert!(rc.effects.iter().any(|effect| effect == "alloc"));
    assert!(gc.effects.iter().any(|effect| effect == "alloc"));
}
