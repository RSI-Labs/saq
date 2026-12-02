use saq_common::{CompileOptions, Span};
use saq_semantic::ty::{ArraySize, Inference, Lifetime, Subst, Ty, TypePath};

#[test]
fn inference_handles_nested_structures() {
    let mut inference = Inference::default();
    let item = inference.fresh();
    let expected = Ty::Struct(TypePath {
        module: "m".into(),
        name: "Pair".into(),
        lifetimes: Vec::new(),
        args: vec![Ty::I64, Ty::String],
    });
    let actual = Ty::Struct(TypePath {
        module: "m".into(),
        name: "Pair".into(),
        lifetimes: Vec::new(),
        args: vec![item.clone(), Ty::String],
    });
    assert!(inference.unify(&expected, &actual).is_ok());
    assert_eq!(inference.resolve(&item), Ty::I64);
}

#[test]
fn subst_applies_types_and_consts() {
    let mut subst = Subst::default();
    subst.types.insert("T".into(), Ty::U64);
    subst.consts.insert("N".into(), 8);
    let ty = Ty::Array(
        Box::new(Ty::Param("T".into())),
        ArraySize::Param("N".into()),
    );
    assert_eq!(
        ty.substitute(&subst),
        Ty::Array(Box::new(Ty::U64), ArraySize::Const(8))
    );
}

#[test]
fn type_display_is_stable() {
    let ty = Ty::Ref {
        mutable: true,
        lifetime: Lifetime::default(),
        inner: Box::new(Ty::Array(Box::new(Ty::String), ArraySize::Const(3))),
    };
    assert_eq!(ty.to_string(), "&mut [string; 3]");
}

#[test]
fn copy_classification_is_conservative() {
    assert!(Ty::I32.is_copy());
    assert!(Ty::Ptr(Box::new(Ty::String)).is_copy());
    assert!(!Ty::String.is_copy());
    assert!(!Ty::Struct(TypePath {
        module: "m".into(),
        name: "S".into(),
        lifetimes: Vec::new(),
        args: vec![]
    })
    .is_copy());
    let _ = Span::empty(0);
    let _ = CompileOptions::default();
}
