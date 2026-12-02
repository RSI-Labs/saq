use saq_common::CompileOptions;
use saq_driver::{compile_units, SourceUnit};
use saq_semantic::interface::ModuleInterface;
use saq_semantic::ty::{Lifetime, Ty, TypePath};

fn module_interface(module: &str, sources: &[(&str, &str)]) -> ModuleInterface {
    let units = sources
        .iter()
        .map(|(path, source)| SourceUnit::new(*path, *source))
        .collect::<Vec<_>>();
    let result = compile_units(units, &CompileOptions::default());
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    ModuleInterface::from_program(&program, module)
}

#[test]
fn drop_symbols_are_module_qualified_and_generic_metadata_is_explicit() {
    let sources = &[
        (
            "a.saq",
            r#"module lib.a;
export struct Holder { text: string; }
export struct Plain { value: i64; }
export struct Bag<T> { item: T; }
export fn consume<T>(value: T) -> i64 effect pure { return 0; }
export fn make() -> Holder effect [alloc] { return Holder { text: "a" }; }
"#,
        ),
        (
            "b.saq",
            r#"module lib.b;
export struct Holder { text: string; }
export fn make() -> Holder effect [alloc] { return Holder { text: "b" }; }
"#,
        ),
        (
            "main.saq",
            r#"module app.main;
import lib.a;
import lib.b;
fn main() -> i64 {
    let first = lib.a.make();
    let second = lib.b.make();
    return 0;
}
"#,
        ),
    ];
    let a = module_interface("lib.a", sources);
    let b = module_interface("lib.b", sources);

    let a_holder = a
        .drops
        .iter()
        .find(|drop| drop.ty == "Holder")
        .expect("lib.a Holder drop");
    let b_holder = b
        .drops
        .iter()
        .find(|drop| drop.ty == "Holder")
        .expect("lib.b Holder drop");
    let a_symbol = a_holder.symbol.as_deref().expect("concrete symbol");
    let b_symbol = b_holder.symbol.as_deref().expect("concrete symbol");
    assert_ne!(
        a_symbol, b_symbol,
        "same-named types from different modules must not share drop glue"
    );
    assert_eq!(
        a_symbol,
        saq_semantic::hir::type_drop_symbol(&Ty::Struct(TypePath {
            module: "lib.a".into(),
            name: "Holder".into(),
            lifetimes: Vec::new(),
            args: Vec::new(),
        }))
    );
    assert!(!a_holder.generic);
    assert!(a.drops.iter().all(|drop| drop.ty != "Plain"));

    let with_a = Ty::Struct(TypePath {
        module: "lib.a".into(),
        name: "Holder".into(),
        lifetimes: vec![Lifetime::named("a")],
        args: Vec::new(),
    });
    let with_b = Ty::Struct(TypePath {
        module: "lib.a".into(),
        name: "Holder".into(),
        lifetimes: vec![Lifetime::named("b")],
        args: Vec::new(),
    });
    assert_eq!(
        saq_semantic::hir::type_drop_symbol(&with_a),
        saq_semantic::hir::type_drop_symbol(&with_b),
        "drop specializations must be lifetime-erased"
    );

    let bag = a
        .drops
        .iter()
        .find(|drop| drop.ty == "Bag<T>")
        .expect("generic drop metadata");
    assert!(bag.generic);
    assert_eq!(bag.params, vec!["T".to_string()]);
    assert!(bag.symbol.is_none());

    let consume = a
        .functions
        .iter()
        .find(|function| function.name == "consume")
        .expect("consume interface");
    assert!(consume.erased_compatible);
    assert!(
        consume
            .dictionary_layout
            .iter()
            .any(|entry| entry == "drop_arg:0"),
        "missing per-argument drop dispatch: {:?}",
        consume.dictionary_layout
    );
    assert!(consume
        .dictionary_layout
        .iter()
        .any(|entry| entry == "roots_arg:0"));
    assert!(consume
        .dictionary_layout
        .iter()
        .any(|entry| entry == "root_count_arg:0"));
    assert_eq!(a.abi_version, 16);
}
