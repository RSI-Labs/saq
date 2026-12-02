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
export trait Borrow<'a> {
    fn borrow(self: &'a Self) -> &'a i64;
}
export struct Sample { value: i64; }
impl<'a> Borrow<'a> for Sample {
    fn borrow(self: &'a Sample) -> &'a i64 effect pure { return &self.value; }
}
export fn borrow_value<T: for<'a> Borrow<'a>>(value: T) -> i64 effect pure {
    let reference = value.borrow();
    return *reference;
}
export fn get_bound<'x, T: Borrow<'x>>(value: &'x T) -> &'x i64 effect pure {
    return value.borrow();
}
export fn read_dyn<'a>(value: &'a Sample) -> &'a i64 effect pure {
    let object: dyn Borrow<'a> = cast<dyn Borrow<'a>>(value);
    return object.borrow();
}
export fn dyn_value<'a>(object: dyn Borrow<'a>) -> i64 effect pure {
    let reference = object.borrow();
    return *reference;
}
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
export fn apply_hr(callback: for<'a> fn(&'a i64) -> &'a i64, value: &i64) -> &i64 effect pure {
    return callback(value);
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

    let borrow_value = program
        .functions
        .values()
        .find(|function| function.name == "borrow_value")
        .expect("borrow_value function");
    let higher_ranked = borrow_value
        .generics
        .iter()
        .find(|generic| generic.name == "T")
        .expect("T generic");
    assert_eq!(higher_ranked.higher_ranked_bounds.len(), 1);
    assert_eq!(higher_ranked.higher_ranked_bounds[0].0, vec!["a"]);
    let get_bound = program
        .functions
        .values()
        .find(|function| function.name == "get_bound")
        .expect("get_bound function");
    let get_bound_generic = get_bound
        .generics
        .iter()
        .find(|generic| generic.name == "T")
        .expect("get_bound T generic");
    assert_eq!(get_bound_generic.bound_lifetimes[0][0].name(), Some("x"));
    let borrow_impl = program
        .impls
        .iter()
        .find(|implementation| {
            implementation
                .trait_id
                .as_deref()
                .map(|trait_id| trait_id.ends_with("::Borrow"))
                .unwrap_or(false)
        })
        .expect("Borrow impl");
    assert_eq!(borrow_impl.trait_lifetimes[0].name(), Some("a"));
    let dyn_value = program
        .functions
        .values()
        .find(|function| function.name == "dyn_value")
        .expect("dyn_value function");
    match &dyn_value.params[0].ty {
        Ty::Dyn(traits) => {
            assert_eq!(traits[0].lifetimes[0].name(), Some("a"));
        }
        other => panic!("expected dyn trait object, got {other:?}"),
    }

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
    let apply_hr = program
        .functions
        .values()
        .find(|function| function.name == "apply_hr")
        .expect("apply_hr function");
    match &apply_hr.params[0].ty {
        Ty::Fn {
            binders,
            params,
            ret,
        } => {
            assert_eq!(binders[0].name(), Some("a"));
            match &params[0] {
                Ty::Ref { lifetime, .. } => assert_eq!(lifetime.name(), Some("a")),
                other => panic!("expected higher-ranked parameter ref, got {other:?}"),
            }
            match ret.as_ref() {
                Ty::Ref { lifetime, .. } => assert_eq!(lifetime.name(), Some("a")),
                other => panic!("expected higher-ranked return ref, got {other:?}"),
            }
        }
        other => panic!("expected higher-ranked function type, got {other:?}"),
    }
    let apply_hr_interface = interface
        .functions
        .iter()
        .find(|function| function.name == "apply_hr")
        .expect("apply_hr interface");
    assert_eq!(
        apply_hr_interface.params[0],
        "for<'a> fn(&'a i64) -> &'a i64"
    );
    let borrow_value_interface = interface
        .functions
        .iter()
        .find(|function| function.name == "borrow_value")
        .expect("borrow_value interface");
    assert_eq!(
        borrow_value_interface.higher_ranked_bounds,
        vec![(
            "T".to_string(),
            vec!["'a".to_string()],
            "Borrow<'a>".to_string()
        )]
    );
    let borrow_trait_interface = interface
        .traits
        .iter()
        .find(|trait_def| trait_def.name == "Borrow")
        .expect("Borrow trait interface");
    assert_eq!(borrow_trait_interface.generics, vec!["'a"]);
    let get_bound_interface = interface
        .functions
        .iter()
        .find(|function| function.name == "get_bound")
        .expect("get_bound interface");
    assert_eq!(
        get_bound_interface.trait_bounds,
        vec![(
            "T".to_string(),
            vec!["'x".to_string()],
            "Borrow<'x>".to_string()
        )]
    );
    let dyn_value_interface = interface
        .functions
        .iter()
        .find(|function| function.name == "dyn_value")
        .expect("dyn_value interface");
    assert!(dyn_value_interface.params[0].starts_with("dyn "));
    assert!(dyn_value_interface.params[0].contains("Borrow<'a>"));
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
