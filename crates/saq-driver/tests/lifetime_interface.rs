use saq_common::CompileOptions;
use saq_driver::{compile_units, SourceUnit};
use saq_semantic::interface::{check_cross_module_lifetimes, ModuleInterface};
use saq_semantic::ty::{Lifetime, Ty};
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
        .check_call_lifetimes_with_types(&program, &borrow, &[Ty::I64], &Ty::I64)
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

#[test]
fn nested_elided_lifetime_sources_are_tracked_and_enforced() {
    let units = vec![
        SourceUnit::new(
            "lib.saq",
            r#"module lib.nested;
export struct Inner { value: &i64; }
export struct Outer { inner: Inner; }
export fn wrap(value: &i64) -> Outer effect pure {
    return Outer { inner: Inner { value: value } };
}
"#,
        ),
        SourceUnit::new(
            "main.saq",
            r#"module app.main;
import lib.nested;
fn use_it(value: &i64) -> i64 {
    let outer = lib.nested.wrap(value);
    return *outer.inner.value;
}
fn main() -> i64 {
    let value: i64 = 9;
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
    let library = interfaces.get_mut("lib.nested").expect("library interface");
    let wrap_index = library
        .functions
        .iter()
        .position(|function| function.name == "wrap")
        .expect("wrap interface");
    let wrap = library.functions[wrap_index].clone();
    assert_eq!(wrap.return_lifetimes, vec!["_".to_string()]);
    assert_eq!(wrap.return_from_params, vec![("_".to_string(), vec![0])]);
    assert_eq!(wrap.param_has_reference, vec![true]);
    library.functions[wrap_index].return_from_params.clear();
    let diagnostics = check_cross_module_lifetimes(&program, &interfaces);
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "B126"),
        "missing nested cross-module lifetime diagnostic: {diagnostics:?}"
    );
}

#[test]
fn cross_module_trait_method_lifetime_summaries_are_checked() {
    let units = vec![
        SourceUnit::new(
            "lib.saq",
            r#"module lib.methods;
export trait Borrowing {
    fn read(self: &Self) -> &i64;
}
export struct Number { value: i64; }
impl Borrowing for Number {
    fn read(self: &Number) -> &i64 effect pure { return &self.value; }
}
export fn read_number(value: &Number) -> i64 effect pure {
    return *value.read();
}
export fn read_dynamic(value: dyn Borrowing) -> i64 effect pure {
    return *value.read();
}
"#,
        ),
        SourceUnit::new(
            "main.saq",
            r#"module app.main;
import lib.methods;
export fn main() -> i64 {
    let number = lib.methods.Number { value: 7 };
    print(lib.methods.read_number(&number));
    print("\n");
    let dynamic: dyn lib.methods.Borrowing =
        cast<dyn lib.methods.Borrowing>(&number);
    print(lib.methods.read_dynamic(dynamic));
    print("\n");
    return 0;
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
        .get_mut("lib.methods")
        .expect("library interface");
    let trait_index = library
        .traits
        .iter()
        .position(|definition| definition.name == "Borrowing")
        .expect("Borrowing interface");
    let method = library.traits[trait_index].method_lifetimes[0].clone();
    assert_eq!(method.name, "read");
    assert_eq!(method.return_lifetimes, vec!["_".to_string()]);
    assert_eq!(method.return_from_params, vec![("_".to_string(), vec![0])]);
    assert_eq!(method.param_has_reference, vec![true]);
    assert!(library
        .check_method_lifetimes_with_types(&program, &method, &[Ty::I64], &Ty::I64)
        .is_err());

    library.traits[trait_index].method_lifetimes[0]
        .return_from_params
        .clear();
    let diagnostics = check_cross_module_lifetimes(&program, &interfaces);
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "B126"),
        "missing trait-method lifetime diagnostic: {diagnostics:?}"
    );
}

#[test]
fn return_sources_are_body_inferred_for_elided_and_unified_lifetimes() {
    let units = vec![
        SourceUnit::new(
            "lib.saq",
            r#"module lib.flow;
export fn first_ref(first: &i64, second: &i64) -> &i64 effect pure {
    return first;
}
export fn second_ref(first: &i64, second: &i64) -> &i64 effect pure {
    return second;
}
export fn forward_second(first: &i64, second: &i64) -> &i64 effect pure {
    return second_ref(first, second);
}
export fn choose<'a>(first: &'a mut i64, second: &'a mut i64) -> &'a mut i64 effect pure {
    return second;
}
"#,
        ),
        SourceUnit::new(
            "main.saq",
            r#"module app.main;
import lib.flow;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.flow.choose(&mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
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

    let library = interfaces.get("lib.flow").expect("library interface");
    let function = |name: &str| {
        library
            .functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("first_ref").return_from_params,
        vec![("_".to_string(), vec![0])]
    );
    assert_eq!(
        function("second_ref").return_from_params,
        vec![("_".to_string(), vec![1])]
    );
    assert_eq!(
        function("forward_second").return_from_params,
        vec![("_".to_string(), vec![1])]
    );
    assert_eq!(
        function("choose").return_from_params,
        vec![("'a".to_string(), vec![1])]
    );

    let choose = function("choose");
    let ref_a = Ty::Ref {
        mutable: true,
        lifetime: Lifetime::named("a"),
        inner: Box::new(Ty::I64),
    };
    let ref_b = Ty::Ref {
        mutable: true,
        lifetime: Lifetime::named("b"),
        inner: Box::new(Ty::I64),
    };
    assert!(library
        .check_call_lifetimes_with_types(&program, choose, &[ref_a.clone(), ref_a.clone()], &ref_a,)
        .is_ok());
    assert!(library
        .check_call_lifetimes_with_types(&program, choose, &[ref_a.clone(), ref_b], &ref_a,)
        .is_err());
    assert!(library
        .check_call_lifetimes_with_types(&program, choose, &[ref_a.clone(), Ty::I64], &ref_a)
        .is_err());
}

#[test]
fn path_sensitive_return_sources_merge_branches_and_loops() {
    let library = r#"module lib.path;
export fn branch_second(
    flag: bool,
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    let mut selected = first;
    if flag {
        selected = second;
    }
    return selected;
}
export fn loop_second(
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    let mut selected = first;
    let mut index: i64 = 0;
    while index < 1 {
        selected = second;
        index = index + 1;
    }
    return selected;
}
export fn direct_second(
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    return second;
}
"#;
    let main = r#"module app.main;
import lib.path;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.path.direct_second(&mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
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

    let library_interface = interfaces.get("lib.path").expect("library interface");
    let function = |name: &str| {
        library_interface
            .functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("branch_second").return_from_params,
        vec![("_".to_string(), vec![1, 2])]
    );
    assert_eq!(
        function("loop_second").return_from_params,
        vec![("_".to_string(), vec![0, 1])]
    );
    assert_eq!(
        function("direct_second").return_from_params,
        vec![("_".to_string(), vec![1])]
    );

    let bad_branch = r#"module app.bad;
import lib.path;
fn use_it() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.path.branch_second(true, &mut first, &mut second);
    *selected = 40;
    second = 42;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_branch),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "branch alias was accepted: {:?}",
        result.diagnostics
    );

    let bad_loop = r#"module app.bad;
import lib.path;
fn use_it() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.path.loop_second(&mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_loop),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "loop zero-iteration alias was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn field_and_constant_condition_return_sources() {
    let library = r#"module lib.fields;
export struct Pair { left: &i64, right: &i64 }
export struct PairMut<'a> { left: &'a mut i64, right: &'a mut i64 }
export struct Inner { value: &i64 }
export struct Outer { inner: Inner }
export fn left_of_pair(left: &i64, right: &i64) -> &i64 effect pure {
    let pair = Pair { left: left, right: right };
    return pair.left;
}
export fn updated_pair(left: &i64, right: &i64) -> &i64 effect pure {
    let mut pair = Pair { left: left, right: right };
    pair.left = right;
    return pair.left;
}
export fn updated_pair_mut(first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut pair = PairMut { left: first, right: second };
    pair.left = second;
    return pair.left;
}
export fn nested_second(first: &i64, second: &i64) -> &i64 effect pure {
    let outer = Outer { inner: Inner { value: second } };
    return outer.inner.value;
}
export fn true_branch(first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut selected = first;
    if true {
        selected = second;
    }
    return selected;
}
export fn folded_condition(first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut selected = first;
    if 1 < 2 {
        selected = second;
    }
    return selected;
}
export fn flag_branch(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut selected = first;
    if flag {
        selected = second;
    }
    return selected;
}
export fn maybe_left(flag: bool, left: &mut i64, right: &mut i64) -> &mut i64 effect pure {
    let mut pair = PairMut { left: left, right: right };
    if flag {
        pair.left = right;
    }
    return pair.left;
}
"#;
    let main = r#"module app.main;
import lib.fields;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.fields.updated_pair_mut(&mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    let selected2 = lib.fields.true_branch(&mut first, &mut second);
    *selected2 = 41;
    first = 43;
    print(first);
    print("\n");
    print(*selected2);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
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

    let library_interface = interfaces.get("lib.fields").expect("library interface");
    let function = |name: &str| {
        library_interface
            .functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("left_of_pair").return_from_params,
        vec![("_".to_string(), vec![0])]
    );
    assert_eq!(
        function("updated_pair").return_from_params,
        vec![("_".to_string(), vec![1])]
    );
    assert_eq!(
        function("updated_pair_mut").return_from_params,
        vec![("_".to_string(), vec![1])]
    );
    assert_eq!(
        function("nested_second").return_from_params,
        vec![("_".to_string(), vec![1])]
    );
    assert_eq!(
        function("true_branch").return_from_params,
        vec![("_".to_string(), vec![1])]
    );
    assert_eq!(
        function("folded_condition").return_from_params,
        vec![("_".to_string(), vec![1])]
    );
    assert_eq!(
        function("flag_branch").return_from_params,
        vec![("_".to_string(), vec![1, 2])]
    );
    assert_eq!(
        function("maybe_left").return_from_params,
        vec![("_".to_string(), vec![1, 2])]
    );
    assert_eq!(
        function("flag_branch").conditional_return_from_params,
        vec![saq_semantic::interface::ConditionalReturnSource {
            lifetime: "_".to_string(),
            predicate: saq_semantic::interface::PredicateSpec::BoolParam { index: 0 },
            when_true: vec![2],
            when_false: vec![1],
        }]
    );
    assert_eq!(
        function("maybe_left").conditional_return_from_params,
        vec![saq_semantic::interface::ConditionalReturnSource {
            lifetime: "_".to_string(),
            predicate: saq_semantic::interface::PredicateSpec::BoolParam { index: 0 },
            when_true: vec![2],
            when_false: vec![1],
        }]
    );

    let bad_flag = r#"module app.bad;
import lib.fields;
fn use_it(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.fields.flag_branch(flag, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_flag),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "unknown branch condition was not merged: {:?}",
        result.diagnostics
    );

    let bad_field = r#"module app.bad;
import lib.fields;
fn use_it(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.fields.maybe_left(flag, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_field),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "conditional field alias was not merged: {:?}",
        result.diagnostics
    );
}

#[test]
fn runtime_predicate_sensitive_return_sources() {
    let library = r#"module lib.pred;
export fn pick(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn chosen(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut selected = first;
    if flag {
        selected = second;
    }
    return selected;
}
"#;
    let main = r#"module app.main;
import lib.pred;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let a = lib.pred.pick(true, &mut first, &mut second);
    *a = 40;
    second = 42;
    print(second);
    print("\n");
    print(*a);
    print("\n");
    let b = lib.pred.pick(false, &mut first, &mut second);
    *b = 41;
    first = 43;
    print(first);
    print("\n");
    print(*b);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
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

    let library_interface = interfaces.get("lib.pred").expect("library interface");
    let function = |name: &str| {
        library_interface
            .functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    let pick = function("pick");
    assert_eq!(pick.return_from_params, vec![("_".to_string(), vec![1, 2])]);
    assert_eq!(
        pick.conditional_return_from_params,
        vec![saq_semantic::interface::ConditionalReturnSource {
            lifetime: "_".to_string(),
            predicate: saq_semantic::interface::PredicateSpec::BoolParam { index: 0 },
            when_true: vec![1],
            when_false: vec![2],
        }]
    );
    assert_eq!(
        function("chosen").conditional_return_from_params,
        vec![saq_semantic::interface::ConditionalReturnSource {
            lifetime: "_".to_string(),
            predicate: saq_semantic::interface::PredicateSpec::BoolParam { index: 0 },
            when_true: vec![2],
            when_false: vec![1],
        }]
    );

    let bad_true = r#"module app.bad;
import lib.pred;
fn use_it() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.pred.pick(true, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_true),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "true predicate selected the wrong source: {:?}",
        result.diagnostics
    );

    let bad_false = r#"module app.bad;
import lib.pred;
fn use_it() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.pred.pick(false, &mut first, &mut second);
    *selected = 40;
    second = 42;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_false),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "false predicate selected the wrong source: {:?}",
        result.diagnostics
    );

    let bad_unknown = r#"module app.bad;
import lib.pred;
fn use_it(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.pred.pick(flag, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_unknown),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "unknown predicate did not fall back to the merged summary: {:?}",
        result.diagnostics
    );
}

#[test]
fn compound_and_non_boolean_predicate_return_sources() {
    let library = r#"module lib.compound;
export fn pick_and(
    flag: bool,
    other: bool,
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    if flag && other {
        return first;
    }
    return second;
}
export fn pick_int(
    count: i64,
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
export fn pick_compound(
    count: i64,
    flag: bool,
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    if count >= 10 && flag {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.compound;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let a = lib.compound.pick_int(1, &mut first, &mut second);
    *a = 40;
    second = 42;
    print(second);
    print("\n");
    print(*a);
    print("\n");
    let b = lib.compound.pick_and(true, false, &mut first, &mut second);
    *b = 41;
    first = 43;
    print(first);
    print("\n");
    print(*b);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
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

    let library_interface = interfaces.get("lib.compound").expect("library interface");
    let function = |name: &str| {
        library_interface
            .functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("pick_and").conditional_return_from_params,
        vec![saq_semantic::interface::ConditionalReturnSource {
            lifetime: "_".to_string(),
            predicate: saq_semantic::interface::PredicateSpec::And {
                left: Box::new(saq_semantic::interface::PredicateSpec::BoolParam { index: 0 }),
                right: Box::new(saq_semantic::interface::PredicateSpec::BoolParam { index: 1 }),
            },
            when_true: vec![2],
            when_false: vec![3],
        }]
    );
    assert_eq!(
        function("pick_int").conditional_return_from_params,
        vec![saq_semantic::interface::ConditionalReturnSource {
            lifetime: "_".to_string(),
            predicate: saq_semantic::interface::PredicateSpec::Compare {
                index: 0,
                op: "gt".to_string(),
                value: 0,
            },
            when_true: vec![1],
            when_false: vec![2],
        }]
    );
    assert_eq!(
        function("pick_compound").conditional_return_from_params,
        vec![saq_semantic::interface::ConditionalReturnSource {
            lifetime: "_".to_string(),
            predicate: saq_semantic::interface::PredicateSpec::And {
                left: Box::new(saq_semantic::interface::PredicateSpec::Compare {
                    index: 0,
                    op: "ge".to_string(),
                    value: 10,
                }),
                right: Box::new(saq_semantic::interface::PredicateSpec::BoolParam { index: 1 }),
            },
            when_true: vec![2],
            when_false: vec![3],
        }]
    );

    let bad_true = r#"module app.bad;
import lib.compound;
fn use_it() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.compound.pick_int(1, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_true),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "compare predicate true branch selected the wrong source: {:?}",
        result.diagnostics
    );

    let bad_false = r#"module app.bad;
import lib.compound;
fn use_it() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.compound.pick_int(0, &mut first, &mut second);
    *selected = 40;
    second = 42;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_false),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "compare predicate false branch selected the wrong source: {:?}",
        result.diagnostics
    );

    let bad_compound = r#"module app.bad;
import lib.compound;
fn use_it() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.compound.pick_and(true, false, &mut first, &mut second);
    *selected = 40;
    second = 42;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_compound),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "compound predicate selected the wrong source: {:?}",
        result.diagnostics
    );

    let bad_unknown = r#"module app.bad;
import lib.compound;
fn use_it(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.compound.pick_int(count, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_unknown),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "non-literal predicate did not fall back to merged sources: {:?}",
        result.diagnostics
    );
}

#[test]
fn associated_type_constructor_projection() {
    let library = r#"module lib.hktassoc;
export struct Box<T> { value: T; }
export trait Nested {
    type Apply<F<_>, G<_>>;
    fn make(self: &Self) -> Self.Apply<Box, Box>;
}
export struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
    fn make(self: &Identity) -> Box<Box<i64>> effect pure {
        return Box { value: Box { value: 9 } };
    }
}
export fn use_it<T: Nested>(value: &T) -> T.Apply<Box, Box> effect pure {
    return value.make();
}
"#;
    let main = r#"module app.main;
import lib.hktassoc;
export fn main() -> i64 {
    let identity = lib.hktassoc.Identity {};
    let boxed = lib.hktassoc.use_it(&identity);
    print(boxed.value.value);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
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
    let library_interface = interfaces.get("lib.hktassoc").expect("library interface");
    let nested = library_interface
        .traits
        .iter()
        .find(|trait_def| trait_def.name == "Nested")
        .expect("Nested interface");
    assert_eq!(
        nested.associated_type_constructors,
        vec![(
            "Apply".to_string(),
            vec![("F".to_string(), 1), ("G".to_string(), 1)]
        )]
    );

    let bad_kind = r#"module app.bad;
struct Box<T> { value: T; }
trait Mapper {
    type Apply<F<_>>;
}
struct Identity {}
impl Mapper for Identity {
    type Apply<F<_>> = F<i64>;
}
fn use_it<T: Mapper>(value: &T) -> T.Apply<i64> {
    return value.make();
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", bad_kind)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "non-constructor associated argument was accepted: {:?}",
        result.diagnostics
    );

    let bad_type_param = r#"module app.bad;
struct Box<T> { value: T; }
trait Maker {
    type Item<T>;
}
struct Identity {}
impl Maker for Identity {
    type Item<T> = T;
}
fn use_it<T: Maker>(value: &T) -> T.Item<Box> {
    return value.item();
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", bad_type_param)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "S024"),
        "bare constructor used as a type argument was accepted: {:?}",
        result.diagnostics
    );

    let bad_arity = r#"module app.bad;
struct Box<T> { value: T; }
trait Nested {
    type Apply<F<_>, G<_>>;
}
struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
fn use_it<T: Nested>(value: &T) -> T.Apply<Box> {
    return value.make();
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", bad_arity)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "associated constructor arity mismatch was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn higher_rank_and_bound_resolved_hkt_projection() {
    let library = r#"module lib.hkthigher;
export struct Box<T> { value: T; }
export trait Nested {
    type Apply<F<_>, G<_>>;
    fn make(self: &Self) -> Self.Apply<Box, Box>;
}
export struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
    fn make(self: &Identity) -> Box<Box<i64>> effect pure {
        return Box { value: Box { value: 9 } };
    }
}
export fn use_it<T: Nested>(value: &T) -> T.Apply<Box, Box> effect pure {
    return value.make();
}
export fn passthrough<T: Nested, F<_>, G<_>>(
    value: T.Apply<F, G>,
) -> T.Apply<F, G> effect pure {
    return value;
}
"#;
    let main = r#"module app.main;
import lib.hkthigher;
export fn main() -> i64 {
    let identity = lib.hkthigher.Identity {};
    let boxed = lib.hkthigher.use_it(&identity);
    print(boxed.value.value);
    print("\n");
    let direct = lib.hkthigher.Box {
        value: lib.hkthigher.Box { value: 11i64 }
    };
    let passed = lib.hkthigher.passthrough<lib.hkthigher.Identity, lib.hkthigher.Box, lib.hkthigher.Box>(direct);
    print(passed.value.value);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces.get("lib.hkthigher").expect("library interface");
    let passthrough = library_interface
        .functions
        .iter()
        .find(|function| function.name == "passthrough")
        .expect("passthrough interface");
    assert_eq!(passthrough.params, vec!["T.Apply<F, G>".to_string()]);
    assert_eq!(passthrough.ret, "T.Apply<F, G>");
    assert_eq!(
        passthrough.generics,
        vec!["T".to_string(), "F<_>".to_string(), "G<_>".to_string()]
    );

    // The same associated-type name has different kinds in two traits. The
    // projection must resolve kinds from the base parameter's bound, not from a
    // global unique-name lookup.
    let bound_resolution = r#"module lib.bound;
struct Box<T> { value: T; }
trait CtorTrait { type Apply<F<_>>; }
trait TypeTrait { type Apply<T>; }
fn ctor_param<T: CtorTrait>(value: T.Apply<Box>) -> i64 { return 0; }
fn type_param<T: TypeTrait>(value: T.Apply<i64>) -> i64 { return 0; }
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", bound_resolution)],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bound_mismatch = r#"module lib.bound_bad;
struct Box<T> { value: T; }
trait TypeTrait { type Apply<T>; }
fn bad<T: TypeTrait>(value: T.Apply<Box>) -> i64 { return 0; }
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", bound_mismatch)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "S024"),
        "bound-directed type projection accepted a constructor: {:?}",
        result.diagnostics
    );

    let wrong_arity = r#"module app.bad;
struct Box<T> { value: T; }
struct Pair<A, B> { first: A, second: B; }
trait Nested {
    type Apply<F<_>, G<_>>;
}
struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
fn passthrough<T: Nested, F<_>, G<_>>(
    value: T.Apply<F, G>,
) -> T.Apply<F, G> effect pure {
    return value;
}
fn main() -> i64 {
    let value = Box { value: Box { value: 1i64 } };
    let passed = passthrough<Identity, Pair, Box>(value);
    return passed.value.value;
}
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", wrong_arity)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "higher-rank constructor arity mismatch was accepted: {:?}",
        result.diagnostics
    );

    let non_constructor = r#"module app.bad;
struct Box<T> { value: T; }
trait Nested {
    type Apply<F<_>, G<_>>;
}
struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
fn passthrough<T: Nested, F<_>, G<_>>(
    value: T.Apply<F, G>,
) -> T.Apply<F, G> effect pure {
    return value;
}
fn main() -> i64 {
    let value = Box { value: Box { value: 1i64 } };
    let passed = passthrough<Identity, i64, Box>(value);
    return passed.value.value;
}
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", non_constructor)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "non-constructor higher-rank argument was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn partial_hkt_application_and_supertrait_closure() {
    let library = r#"module lib.hktpartial;
export struct Box<T> { value: T; }
export struct Pair<A, B> { first: A, second: B; }
export trait Nested {
    type Apply<F<_>, G<_>>;
}
export struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
export fn passthrough<T: Nested, F<_>, G<_>>(
    value: T.Apply<F, G>,
) -> T.Apply<F, G> effect pure {
    return value;
}
export trait Parent { type Apply<F<_>>; }
export trait Child: Parent {}
export struct ChildIdentity {}
impl Parent for ChildIdentity {
    type Apply<F<_>> = F<i64>;
}
impl Child for ChildIdentity {}
export fn child_apply<T: Child>(value: T.Apply<Box>) -> i64 effect pure {
    return 0;
}
"#;
    let main = r#"module app.main;
import lib.hktpartial;
export fn main() -> i64 {
    let value = lib.hktpartial.Pair {
        first: 5i64,
        second: lib.hktpartial.Box { value: 7i64 }
    };
    let passed = lib.hktpartial.passthrough<lib.hktpartial.Identity, lib.hktpartial.Pair<i64>, lib.hktpartial.Box>(value);
    print(passed.first);
    print("\n");
    print(passed.second.value);
    print("\n");
    print(lib.hktpartial.child_apply<lib.hktpartial.ChildIdentity>(
        lib.hktpartial.Box { value: 3i64 }
    ));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces.get("lib.hktpartial").expect("library interface");
    let child = library_interface
        .traits
        .iter()
        .find(|trait_def| trait_def.name == "Child")
        .expect("Child interface");
    assert_eq!(child.supertraits, vec!["Parent".to_string()]);
    let parent = library_interface
        .traits
        .iter()
        .find(|trait_def| trait_def.name == "Parent")
        .expect("Parent interface");
    assert_eq!(
        parent.associated_type_constructors,
        vec![("Apply".to_string(), vec![("F".to_string(), 1)])]
    );

    let bad_super = r#"module lib.bad_super;
struct Box<T> { value: T; }
trait Parent { type Apply<T>; }
trait Child: Parent {}
fn bad<T: Child>(value: T.Apply<Box>) -> i64 { return 0; }
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", bad_super)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "S024"),
        "supertrait kind resolution accepted a constructor for a type parameter: {:?}",
        result.diagnostics
    );

    let full_application = r#"module app.bad;
struct Box<T> { value: T; }
struct Pair<A, B> { first: A, second: B; }
trait Nested {
    type Apply<F<_>, G<_>>;
}
struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
fn passthrough<T: Nested, F<_>, G<_>>(
    value: T.Apply<F, G>,
) -> T.Apply<F, G> effect pure {
    return value;
}
fn main() -> i64 {
    let value = Pair { first: 1i64, second: Box { value: 2i64 } };
    let passed = passthrough<Identity, Pair<i64, i64>, Box>(value);
    return passed.first;
}
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", full_application)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "fully applied constructor was accepted as a higher-rank argument: {:?}",
        result.diagnostics
    );

    let over_application = r#"module app.bad;
struct Box<T> { value: T; }
struct Triple<A, B, C> { first: A, second: B, third: C; }
trait Nested {
    type Apply<F<_>, G<_>>;
}
struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
fn passthrough<T: Nested, F<_>, G<_>>(
    value: T.Apply<F, G>,
) -> T.Apply<F, G> effect pure {
    return value;
}
fn main() -> i64 {
    let value = Triple { first: 1i64, second: 2i64, third: 3i64 };
    let passed = passthrough<Identity, Triple<i64, i64, i64>, Box>(value);
    return passed.first;
}
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", over_application)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "over-applied constructor was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn symbolic_predicate_reasoning_for_non_constant_arguments() {
    let library = r#"module lib.symbolic;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn choose_count(count: i64, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.symbolic;
fn use_flag(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if flag {
        let selected = lib.symbolic.choose(flag, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    } else {
        let selected = lib.symbolic.choose(flag, &mut first, &mut second);
        *selected = 41;
        first = 43;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_count(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if count > 0 {
        let selected = lib.symbolic.choose_count(count, &mut first, &mut second);
        *selected = 44;
        second = 45;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    } else {
        let selected = lib.symbolic.choose_count(count, &mut first, &mut second);
        *selected = 46;
        first = 47;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(use_flag(true));
    print("\n");
    print(use_count(1));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad_bool = r#"module app.bad;
import lib.symbolic;
fn use_it(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if flag {
        let selected = lib.symbolic.choose(flag, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_bool),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "symbolic true branch did not restrict the selected source: {:?}",
        result.diagnostics
    );

    let bad_count = r#"module app.bad;
import lib.symbolic;
fn use_it(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if count > 0 {
        let selected = lib.symbolic.choose_count(count, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(1); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_count),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "symbolic integer predicate did not restrict the selected source: {:?}",
        result.diagnostics
    );
}

#[test]
fn helper_and_loop_carried_predicate_reasoning() {
    let library = r#"module lib.symhelp;
export fn identity_flag(flag: bool) -> bool effect pure {
    return flag;
}
export fn negate_flag(flag: bool) -> bool effect pure {
    return !flag;
}
export fn is_positive(count: i64) -> bool effect pure {
    return count > 0;
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn choose_count(count: i64, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.symhelp;
fn use_helper(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.symhelp.identity_flag(flag) {
        let selected = lib.symhelp.choose(flag, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    if lib.symhelp.negate_flag(flag) {
        let selected = lib.symhelp.choose(flag, &mut first, &mut second);
        *selected = 41;
        first = 43;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_count_helper(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.symhelp.is_positive(count) {
        let selected = lib.symhelp.choose_count(count, &mut first, &mut second);
        *selected = 44;
        second = 45;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_loop(flag: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
    }
    let selected = lib.symhelp.choose(current, &mut first, &mut second);
    *selected = 46;
    first = 47;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    print(use_helper(true));
    print("\n");
    print(use_count_helper(1));
    print("\n");
    print(use_loop(true));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces.get("lib.symhelp").expect("library interface");
    let identity = library_interface
        .functions
        .iter()
        .find(|function| function.name == "identity_flag")
        .expect("identity_flag interface");
    assert_eq!(
        identity.return_predicate,
        Some(saq_semantic::interface::PredicateSpec::BoolParam { index: 0 })
    );
    let positive = library_interface
        .functions
        .iter()
        .find(|function| function.name == "is_positive")
        .expect("is_positive interface");
    assert_eq!(
        positive.return_predicate,
        Some(saq_semantic::interface::PredicateSpec::Compare {
            index: 0,
            op: "gt".to_string(),
            value: 0,
        })
    );

    let bad_helper_bool = r#"module app.bad;
import lib.symhelp;
fn use_it(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.symhelp.identity_flag(flag) {
        let selected = lib.symhelp.choose(flag, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_helper_bool),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "helper bool predicate did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_helper_count = r#"module app.bad;
import lib.symhelp;
fn use_it(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.symhelp.is_positive(count) {
        let selected = lib.symhelp.choose_count(count, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(1); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_helper_count),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "helper integer predicate did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_loop_exit = r#"module app.bad;
import lib.symhelp;
fn use_it(flag: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
    }
    let selected = lib.symhelp.choose(current, &mut first, &mut second);
    *selected = 40;
    second = 42;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_loop_exit),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "loop-exit predicate did not restrict the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn multihelper_and_break_continue_predicate_reasoning() {
    let library = r#"module lib.multisym;
export fn identity_flag(flag: bool) -> bool effect pure {
    return flag;
}
export fn forward_flag(flag: bool) -> bool effect pure {
    return identity_flag(flag);
}
export fn negate_flag(flag: bool) -> bool effect pure {
    return !flag;
}
export fn forward_not(flag: bool) -> bool effect pure {
    return negate_flag(flag);
}
export fn is_positive(count: i64) -> bool effect pure {
    return count > 0;
}
export fn forward_positive(count: i64) -> bool effect pure {
    return is_positive(count);
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn choose_count(count: i64, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.multisym;
fn use_helper(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.multisym.forward_flag(flag) {
        let selected = lib.multisym.choose(flag, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    if lib.multisym.forward_not(flag) {
        let selected = lib.multisym.choose(flag, &mut first, &mut second);
        *selected = 41;
        first = 43;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_count_helper(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.multisym.forward_positive(count) {
        let selected = lib.multisym.choose_count(count, &mut first, &mut second);
        *selected = 44;
        second = 45;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_break(flag: bool, stop: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
        if stop {
            break;
        }
    }
    let selected = lib.multisym.choose(current, &mut first, &mut second);
    *selected = 48;
    first = 49;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn use_continue(flag: bool, stop: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
        if stop {
            continue;
        }
    }
    let selected = lib.multisym.choose(current, &mut first, &mut second);
    *selected = 50;
    first = 51;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    print(use_helper(true));
    print("\n");
    print(use_count_helper(1));
    print("\n");
    print(use_break(true, true));
    print("\n");
    print(use_continue(true, true));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces.get("lib.multisym").expect("library interface");
    let forward_flag = library_interface
        .functions
        .iter()
        .find(|function| function.name == "forward_flag")
        .expect("forward_flag interface");
    assert_eq!(
        forward_flag.return_predicate,
        Some(saq_semantic::interface::PredicateSpec::BoolParam { index: 0 })
    );
    let forward_not = library_interface
        .functions
        .iter()
        .find(|function| function.name == "forward_not")
        .expect("forward_not interface");
    assert_eq!(
        forward_not.return_predicate,
        Some(saq_semantic::interface::PredicateSpec::Not {
            expr: Box::new(saq_semantic::interface::PredicateSpec::BoolParam { index: 0 }),
        })
    );
    let forward_positive = library_interface
        .functions
        .iter()
        .find(|function| function.name == "forward_positive")
        .expect("forward_positive interface");
    assert_eq!(
        forward_positive.return_predicate,
        Some(saq_semantic::interface::PredicateSpec::Compare {
            index: 0,
            op: "gt".to_string(),
            value: 0,
        })
    );

    let bad_helper = r#"module app.bad;
import lib.multisym;
fn use_it(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.multisym.forward_flag(flag) {
        let selected = lib.multisym.choose(flag, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_helper),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "multi-level helper predicate did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_break = r#"module app.bad;
import lib.multisym;
fn use_it(flag: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
        if flag {
            break;
        }
    }
    let selected = lib.multisym.choose(current, &mut first, &mut second);
    *selected = 40;
    second = 42;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_break),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "break exit fact did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_continue = r#"module app.bad;
import lib.multisym;
fn use_it(flag: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
        if flag {
            continue;
        }
    }
    let selected = lib.multisym.choose(current, &mut first, &mut second);
    *selected = 40;
    second = 42;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_continue),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "continue exit fact did not restrict the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn trait_and_fixed_point_predicate_reasoning() {
    let library = r#"module lib.traitinv;
export trait Check {
    fn ready(self: &Self, flag: bool) -> bool;
    fn positive(self: &Self, count: i64) -> bool;
}
export struct Widget {}
impl Check for Widget {
    fn ready(self: &Widget, flag: bool) -> bool effect pure {
        return flag;
    }
    fn positive(self: &Widget, count: i64) -> bool effect pure {
        return count > 0;
    }
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn choose_count(count: i64, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.traitinv;
fn use_static(flag: bool, count: i64) -> i64 {
    let widget = lib.traitinv.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if widget.ready(flag) {
        let selected = lib.traitinv.choose(flag, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    if widget.positive(count) {
        let selected = lib.traitinv.choose_count(count, &mut first, &mut second);
        *selected = 44;
        second = 45;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_dynamic(flag: bool) -> i64 {
    let widget = lib.traitinv.Widget {};
    let dynamic: dyn lib.traitinv.Check = cast<dyn lib.traitinv.Check>(&widget);
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if dynamic.ready(flag) {
        let selected = lib.traitinv.choose(flag, &mut first, &mut second);
        *selected = 46;
        second = 47;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_invariant(stop: bool) -> i64 {
    let mut ready = false;
    let mut run = true;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while run {
        ready = true;
        if stop {
            break;
        }
        run = false;
    }
    let selected = lib.traitinv.choose(ready, &mut first, &mut second);
    *selected = 48;
    second = 49;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    print(use_static(true, 1));
    print("\n");
    print(use_dynamic(true));
    print("\n");
    print(use_invariant(true));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces.get("lib.traitinv").expect("library interface");
    let check = library_interface
        .traits
        .iter()
        .find(|trait_def| trait_def.name == "Check")
        .expect("Check interface");
    assert_eq!(
        check.method_predicates,
        vec![
            (
                "ready".to_string(),
                saq_semantic::interface::PredicateSpec::BoolParam { index: 1 }
            ),
            (
                "positive".to_string(),
                saq_semantic::interface::PredicateSpec::Compare {
                    index: 1,
                    op: "gt".to_string(),
                    value: 0,
                }
            ),
        ]
    );

    let bad_static = r#"module app.bad;
import lib.traitinv;
fn use_it(flag: bool) -> i64 {
    let widget = lib.traitinv.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if widget.ready(flag) {
        let selected = lib.traitinv.choose(flag, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_static),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "static trait predicate did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_dynamic = r#"module app.bad;
import lib.traitinv;
fn use_it(flag: bool) -> i64 {
    let widget = lib.traitinv.Widget {};
    let dynamic: dyn lib.traitinv.Check = cast<dyn lib.traitinv.Check>(&widget);
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if dynamic.ready(flag) {
        let selected = lib.traitinv.choose(flag, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_dynamic),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "dynamic trait predicate did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_invariant = r#"module app.bad;
import lib.traitinv;
fn use_it(stop: bool) -> i64 {
    let mut ready = false;
    let mut run = true;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while run {
        ready = true;
        if stop {
            break;
        }
        run = false;
    }
    let selected = lib.traitinv.choose(ready, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_invariant),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "loop invariant fact did not restrict the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn generic_trait_and_iteration_predicate_reasoning() {
    let library = r#"module lib.generictrait;
export trait Check {
    fn ready(self: &Self, flag: bool) -> bool;
}
export struct Widget {}
impl Check for Widget {
    fn ready(self: &Widget, flag: bool) -> bool effect pure {
        return flag;
    }
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.generictrait;
fn generic_use<T: lib.generictrait.Check>(value: &T, flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if value.ready(flag) {
        let selected = lib.generictrait.choose(flag, &mut first, &mut second);
        *selected = 50;
        second = 51;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_iterations() -> i64 {
    let mut ready = false;
    let mut done = false;
    let mut iterations: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while !done {
        ready = true;
        iterations = iterations + 1;
        if iterations >= 3 {
            done = true;
        }
    }
    let selected = lib.generictrait.choose(ready, &mut first, &mut second);
    *selected = 52;
    second = 53;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    let widget = lib.generictrait.Widget {};
    print(generic_use(&widget, true));
    print("\n");
    print(use_iterations());
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces
        .get("lib.generictrait")
        .expect("library interface");
    let check = library_interface
        .traits
        .iter()
        .find(|trait_def| trait_def.name == "Check")
        .expect("Check interface");
    assert_eq!(
        check.method_predicates,
        vec![(
            "ready".to_string(),
            saq_semantic::interface::PredicateSpec::BoolParam { index: 1 }
        )]
    );

    let bad_generic = r#"module app.bad;
import lib.generictrait;
fn generic_use<T: lib.generictrait.Check>(value: &T, flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if value.ready(flag) {
        let selected = lib.generictrait.choose(flag, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 {
    let widget = lib.generictrait.Widget {};
    return generic_use(&widget, true);
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_generic),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "generic trait predicate did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_iterations = r#"module app.bad;
import lib.generictrait;
fn use_it() -> i64 {
    let mut ready = false;
    let mut done = false;
    let mut iterations: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while !done {
        ready = true;
        iterations = iterations + 1;
        if iterations >= 3 {
            done = true;
        }
    }
    let selected = lib.generictrait.choose(ready, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn main() -> i64 { return use_it(); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_iterations),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "multi-iteration loop invariant did not restrict the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn numeric_loop_fixed_point_reasoning() {
    let library = r#"module lib.numericloop;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.numericloop;
fn use_it() -> i64 {
    let mut i: i64 = 0;
    let mut ready = false;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while i < 3 {
        i = i + 1;
        if i == 3 {
            ready = true;
        }
    }
    let selected = lib.numericloop.choose(ready, &mut first, &mut second);
    *selected = 60;
    second = 61;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    let mut count: i64 = 0;
    while count < 4 {
        count = count + 1;
    }
    let selected2 = lib.numericloop.choose(count == 4, &mut first, &mut second);
    *selected2 = 62;
    second = 63;
    print(second);
    print("\n");
    print(*selected2);
    print("\n");
    return 0;
}
export fn main() -> i64 { return use_it(); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad_ready = r#"module app.bad;
import lib.numericloop;
fn use_it() -> i64 {
    let mut i: i64 = 0;
    let mut ready = false;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while i < 3 {
        i = i + 1;
        if i == 3 {
            ready = true;
        }
    }
    let selected = lib.numericloop.choose(ready, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn main() -> i64 { return use_it(); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_ready),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "numeric loop did not prove ready=true: {:?}",
        result.diagnostics
    );

    let bad_count = r#"module app.bad;
import lib.numericloop;
fn use_it() -> i64 {
    let mut count: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while count < 4 {
        count = count + 1;
    }
    let selected = lib.numericloop.choose(count == 4, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn main() -> i64 { return use_it(); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_count),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "numeric loop did not prove count==4: {:?}",
        result.diagnostics
    );
}

#[test]
fn partial_constructor_parameter_application() {
    let library = r#"module lib.partialparam;
export struct Box<T> { value: T; }
export struct Pair<A, B> { first: A, second: B; }
export trait Nested {
    type Apply<F<_>, G<_>>;
}
export struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
export fn passthrough<T: Nested, F<_, _>, G<_>>(
    value: T.Apply<F<i64>, G>,
) -> T.Apply<F<i64>, G> effect pure {
    return value;
}
"#;
    let main = r#"module app.main;
import lib.partialparam;
export fn main() -> i64 {
    let value = lib.partialparam.Pair {
        first: 5i64,
        second: lib.partialparam.Box { value: 7i64 }
    };
    let passed = lib.partialparam.passthrough<lib.partialparam.Identity, lib.partialparam.Pair, lib.partialparam.Box>(value);
    print(passed.first);
    print("\n");
    print(passed.second.value);
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces
        .get("lib.partialparam")
        .expect("library interface");
    let passthrough = library_interface
        .functions
        .iter()
        .find(|function| function.name == "passthrough")
        .expect("passthrough interface");
    assert_eq!(
        passthrough.generics,
        vec!["T".to_string(), "F<_, _>".to_string(), "G<_>".to_string()]
    );
    assert_eq!(
        passthrough.constructor_params,
        vec![("F".to_string(), 2), ("G".to_string(), 1)]
    );
    assert_eq!(passthrough.params, vec!["T.Apply<F<i64>, G>".to_string()]);
    assert_eq!(passthrough.ret, "T.Apply<F<i64>, G>");

    let full_application = r#"module test.bad;
struct Box<T> { value: T; }
struct Pair<A, B> { first: A, second: B; }
trait Nested {
    type Apply<F<_>, G<_>>;
}
struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
fn bad<T: Nested, F<_, _>, G<_>>(
    value: T.Apply<F<i64, i64>, G>,
) -> T.Apply<F<i64, i64>, G> effect pure {
    return value;
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", full_application)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "fully applied constructor parameter was accepted: {:?}",
        result.diagnostics
    );

    let too_few_remaining = r#"module test.bad;
struct Box<T> { value: T; }
trait Nested {
    type Apply<F<_>, G<_>>;
}
struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
fn bad<T: Nested, F<_>, G<_>>(
    value: T.Apply<F<i64>, G>,
) -> T.Apply<F<i64>, G> effect pure {
    return value;
}
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", too_few_remaining)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "over-applied unary constructor parameter was accepted: {:?}",
        result.diagnostics
    );

    let type_param_application = r#"module test.bad;
fn bad<T>(value: T<i64>) -> i64 { return 0; }
fn main() -> i64 { return 0; }
"#;
    let result = compile_units(
        vec![SourceUnit::new("main.saq", type_param_application)],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "T129"),
        "ordinary type parameter was accepted as a constructor: {:?}",
        result.diagnostics
    );
}

#[test]
fn relational_unbounded_loop_and_predicate_reasoning() {
    let library = r#"module lib.relloop;
export fn at_least(left: i64, right: i64) -> bool effect pure {
    return left >= right;
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.relloop;
fn run(start: i64, bound: i64) -> i64 {
    let mut i = start;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while i < bound {
        i = i + 1;
    }
    let selected = lib.relloop.choose(i >= bound, &mut first, &mut second);
    *selected = 70;
    second = 71;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    if lib.relloop.at_least(i, bound) {
        let selected2 = lib.relloop.choose(i >= bound, &mut first, &mut second);
        *selected2 = 72;
        second = 73;
        print(second);
        print("\n");
        print(*selected2);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(0, 3));
    print("\n");
    print(run(5, 3));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces.get("lib.relloop").expect("library interface");
    let at_least = library_interface
        .functions
        .iter()
        .find(|function| function.name == "at_least")
        .expect("at_least interface");
    assert_eq!(
        at_least.return_predicate,
        Some(saq_semantic::interface::PredicateSpec::CompareParams {
            left: 0,
            right: 1,
            op: "ge".to_string(),
        })
    );

    let bad_loop = r#"module app.bad;
import lib.relloop;
fn run(start: i64, bound: i64) -> i64 {
    let mut i = start;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while i < bound {
        i = i + 1;
    }
    let selected = lib.relloop.choose(i >= bound, &mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn main() -> i64 { return run(0, 3); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_loop),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "unbounded loop relation did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_helper = r#"module app.bad;
import lib.relloop;
fn run(start: i64, bound: i64) -> i64 {
    let mut i = start;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while i < bound {
        i = i + 1;
    }
    if lib.relloop.at_least(i, bound) {
        let selected = lib.relloop.choose(i >= bound, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(0, 3); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_helper),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "relational helper predicate did not restrict the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn associated_type_predicate_summaries() {
    let library = r#"module lib.assocpred;
export trait Judge {
    type Input;
    fn positive(self: &Self, value: Self.Input) -> bool;
}
export struct JudgeI64 {}
impl Judge for JudgeI64 {
    type Input = i64;
    fn positive(self: &JudgeI64, value: i64) -> bool effect pure {
        return value > 0;
    }
}
export fn judge<T: Judge>(value: &T, input: T.Input) -> bool effect pure {
    return value.positive(input);
}
export trait Flagged {
    type Output;
    fn ready(self: &Self, flag: bool) -> Self.Output;
}
export struct Widget {}
impl Flagged for Widget {
    type Output = bool;
    fn ready(self: &Widget, flag: bool) -> bool effect pure {
        return flag;
    }
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.assocpred;
fn use_judge(input: i64) -> i64 {
    let judge = lib.assocpred.JudgeI64 {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.assocpred.judge<lib.assocpred.JudgeI64>(&judge, input) {
        let selected = lib.assocpred.choose(input > 0, &mut first, &mut second);
        *selected = 80;
        second = 81;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_flagged(flag: bool) -> i64 {
    let widget = lib.assocpred.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if widget.ready(flag) {
        let selected = lib.assocpred.choose(flag, &mut first, &mut second);
        *selected = 82;
        second = 83;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(use_judge(1));
    print("\n");
    print(use_flagged(true));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces.get("lib.assocpred").expect("library interface");
    let judge_trait = library_interface
        .traits
        .iter()
        .find(|trait_def| trait_def.name == "Judge")
        .expect("Judge interface");
    assert_eq!(
        judge_trait.method_predicates,
        vec![(
            "positive".to_string(),
            saq_semantic::interface::PredicateSpec::Compare {
                index: 1,
                op: "gt".to_string(),
                value: 0,
            }
        )]
    );
    let flagged = library_interface
        .traits
        .iter()
        .find(|trait_def| trait_def.name == "Flagged")
        .expect("Flagged interface");
    assert_eq!(
        flagged.method_predicates,
        vec![(
            "ready".to_string(),
            saq_semantic::interface::PredicateSpec::BoolParam { index: 1 }
        )]
    );

    let bad_judge = r#"module app.bad;
import lib.assocpred;
fn use_it(input: i64) -> i64 {
    let judge = lib.assocpred.JudgeI64 {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.assocpred.judge<lib.assocpred.JudgeI64>(&judge, input) {
        let selected = lib.assocpred.choose(input > 0, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(1); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_judge),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "associated projection predicate did not restrict the source: {:?}",
        result.diagnostics
    );

    let bad_flag = r#"module app.bad;
import lib.assocpred;
fn use_it(flag: bool) -> i64 {
    let widget = lib.assocpred.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if widget.ready(flag) {
        let selected = lib.assocpred.choose(flag, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_flag),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "associated-type bool return predicate did not restrict the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn projected_bool_predicate_return() {
    let library = r#"module lib.projectedbool;
export trait Flagged {
    type Output;
    fn ready(self: &Self, flag: bool) -> Self.Output;
}
export struct Widget {}
impl Flagged for Widget {
    type Output = bool;
    fn ready(self: &Widget, flag: bool) -> bool effect pure {
        return flag;
    }
}
export fn is_ready<T: Flagged>(value: &T, flag: bool) -> T.Output effect pure {
    return value.ready(flag);
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export trait Mixed {
    type Output;
    fn check(self: &Self, flag: bool) -> Self.Output;
}
export struct BoolImpl {}
impl Mixed for BoolImpl {
    type Output = bool;
    fn check(self: &BoolImpl, flag: bool) -> bool effect pure {
        return flag;
    }
}
export struct IntImpl {}
impl Mixed for IntImpl {
    type Output = i64;
    fn check(self: &IntImpl, flag: bool) -> i64 effect pure {
        return 0;
    }
}
export fn mixed<T: Mixed>(value: &T, flag: bool) -> T.Output effect pure {
    return value.check(flag);
}
"#;
    let main = r#"module app.main;
import lib.projectedbool;
fn use_it(flag: bool) -> i64 {
    let widget = lib.projectedbool.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.projectedbool.is_ready(&widget, flag) {
        let selected = lib.projectedbool.choose(flag, &mut first, &mut second);
        *selected = 84;
        second = 85;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(use_it(true));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.expect("checked program");
    let mut interfaces = BTreeMap::new();
    for module in &program.modules {
        interfaces.insert(
            module.clone(),
            ModuleInterface::from_program(&program, module),
        );
    }
    let library_interface = interfaces
        .get("lib.projectedbool")
        .expect("library interface");
    let is_ready = library_interface
        .functions
        .iter()
        .find(|function| function.name == "is_ready")
        .expect("is_ready interface");
    assert_eq!(is_ready.ret, "T.Output");
    assert_eq!(
        is_ready.return_predicate,
        Some(saq_semantic::interface::PredicateSpec::BoolParam { index: 1 })
    );
    let mixed = library_interface
        .functions
        .iter()
        .find(|function| function.name == "mixed")
        .expect("mixed interface");
    assert_eq!(mixed.return_predicate, None);

    let bad_projected = r#"module app.bad;
import lib.projectedbool;
fn use_it(flag: bool) -> i64 {
    let widget = lib.projectedbool.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.projectedbool.is_ready(&widget, flag) {
        let selected = lib.projectedbool.choose(flag, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return use_it(true); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad_projected),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "projected bool predicate did not restrict the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn relational_loop_fixed_point_reasoning() {
    let library = r#"module lib.relfp;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.relfp;
fn run(bound: i64) -> i64 {
    let mut i: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i <= bound {
        while i < bound {
            i = i + 1;
        }
        let selected = lib.relfp.choose(i == bound, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(3));
    print("\n");
    print(run(0));
    print("\n");
    print(run(-1));
    print("\n");
    return 0;
}
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = r#"module app.bad;
import lib.relfp;
fn run(bound: i64) -> i64 {
    let mut i: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i <= bound {
        while i < bound {
            i = i + 1;
        }
        let selected = lib.relfp.choose(i == bound, &mut first, &mut second);
        *selected = 40;
        first = 42;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(3); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "relational loop invariant did not restrict the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn non_affine_step_loop_fixed_point_reasoning() {
    let library = r#"module lib.stepfp;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let main = r#"module app.main;
import lib.stepfp;
fn run(bound: i64, step: i64) -> i64 {
    let mut i: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if step >= 1 && step <= 1 && i <= bound {
        while i < bound {
            i = i + step;
        }
        let selected = lib.stepfp.choose(i == bound, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(3, 1); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", main),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let bad = r#"module app.bad;
import lib.stepfp;
fn run(bound: i64, step: i64) -> i64 {
    let mut i: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if step >= 1 && i <= bound {
        while i < bound {
            i = i + step;
        }
        let selected = lib.stepfp.choose(i == bound, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(3, 2); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", bad),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "runtime step loop invariant incorrectly restricted the source: {:?}",
        result.diagnostics
    );
}

#[test]
fn symbolic_step_bound_reasoning() {
    let library = r#"module lib.symstep;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let lower = r#"module app.lower;
import lib.symstep;
fn run(bound: i64, step: i64) -> i64 {
    let mut i: i64 = 10;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if step >= 1 && i <= bound {
        while i < bound {
            i = i + step;
        }
        let selected = lib.symstep.choose(i >= 10, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(13, 2); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", lower),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let lower_bad = lower
        .replace("i >= 10", "i >= 11")
        .replace("app.lower", "app.lower_bad");
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", lower_bad),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "symbolic lower bound incorrectly proved a strict bound: {:?}",
        result.diagnostics
    );

    let upper = r#"module app.upper;
import lib.symstep;
fn run(bound: i64, step: i64) -> i64 {
    let mut i: i64 = 10;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if step >= 1 && i >= bound {
        while i > bound {
            i = i - step;
        }
        let selected = lib.symstep.choose(i <= 10, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(7, 2); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", upper),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let upper_bad = upper
        .replace("i <= 10", "i <= 9")
        .replace("app.upper", "app.upper_bad");
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", upper_bad),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "symbolic upper bound incorrectly proved a strict bound: {:?}",
        result.diagnostics
    );
}

#[test]
fn multi_local_difference_bound_reasoning() {
    let library = r#"module lib.diffbounds;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let positive = r#"module app.diff;
import lib.diffbounds;
fn run(bound: i64) -> i64 {
    let mut i: i64 = 0;
    let mut j: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i - j <= 5 && i <= bound {
        while i < bound {
            i = i + 1;
            j = j + 1;
        }
        let selected = lib.diffbounds.choose(i - j <= 5, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(3); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", positive),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let negative = positive
        .replace("choose(i - j <= 5", "choose(i - j <= -1")
        .replace("app.diff", "app.diff_bad");
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", negative),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "difference bound was incorrectly strengthened: {:?}",
        result.diagnostics
    );
}

#[test]
fn three_local_difference_matrix_reasoning() {
    let library = r#"module lib.diffmatrix;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let positive = r#"module app.matrix;
import lib.diffmatrix;
fn run(a: i64, b: i64, c: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i <= j && j <= k {
        while i < bound {
            i = i + 1;
            j = j + 1;
            k = k + 1;
        }
        let selected = lib.diffmatrix.choose(i <= k, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(0, 0, 0, 3); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", positive),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let negative = positive
        .replace("i <= k", "i + 1 <= k")
        .replace("app.matrix", "app.matrix_bad");
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", negative),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "three-local difference closure was incorrectly strengthened: {:?}",
        result.diagnostics
    );
}

#[test]
fn symbolic_offset_four_local_difference_matrix() {
    let library = r#"module lib.symbolicoffset;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let positive = r#"module app.symbolic;
import lib.symbolicoffset;
fn run(a: i64, b: i64, c: i64, d: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let mut l: i64 = d;
    let offset: i64 = 5;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i - j <= offset && j - k <= offset && k - l <= offset {
        while i < bound {
            i = i + 1;
            j = j + 1;
            k = k + 1;
            l = l + 1;
        }
        let selected = lib.symbolicoffset.choose(i - l <= 15, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(0, 0, 0, 0, 3); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", positive),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let negative = positive
        .replace("i - l <= 15", "i - l <= 14")
        .replace("app.symbolic", "app.symbolic_bad");
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", negative),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "symbolic-offset difference matrix was incorrectly strengthened: {:?}",
        result.diagnostics
    );
}

#[test]
fn parameterized_offset_five_local_matrix_reasoning() {
    let library = r#"module lib.paramoffset;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let positive = r#"module app.param;
import lib.paramoffset;
fn run(a: i64, b: i64, c: i64, d: i64, e: i64, offset: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let mut l: i64 = d;
    let mut m: i64 = e;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if offset <= 5 && i - j <= offset && j - k <= offset && k - l <= offset && l - m <= offset {
        while i < bound {
            i = i + 1;
            j = j + 1;
            k = k + 1;
            l = l + 1;
            m = m + 1;
        }
        let selected = lib.paramoffset.choose(i - m <= 20, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(0, 0, 0, 0, 0, 5, 3); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", positive),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let negative = positive
        .replace("i - m <= 20", "i - m <= 19")
        .replace("app.param", "app.param_bad");
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", negative),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "parameterized offset matrix was incorrectly strengthened: {:?}",
        result.diagnostics
    );
}

#[test]
fn six_local_difference_of_differences_reasoning() {
    let library = r#"module lib.diff2matrix;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let positive = r#"module app.diff2;
import lib.diff2matrix;
fn run(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let mut l: i64 = d;
    let mut m: i64 = e;
    let mut n: i64 = f;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i - j <= 3 && j - k <= 3 && k - l <= 3 && l - m <= 3 && m - n <= 3 && i - j <= k - l {
        while i < bound {
            i = i + 1;
            j = j + 1;
            k = k + 1;
            l = l + 1;
            m = m + 1;
            n = n + 1;
        }
        let selected = lib.diff2matrix.choose(i - j <= k - l && i - n <= 15, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(0, 0, 0, 0, 0, 0, 3); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", positive),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let negative = positive
        .replace(
            "i - j <= k - l && i - n <= 15",
            "i - j <= k - l - 1 && i - n <= 15",
        )
        .replace("app.diff2", "app.diff2_bad");
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", negative),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "difference-of-differences matrix was incorrectly strengthened: {:?}",
        result.diagnostics
    );
}

#[test]
fn general_affine_loop_invariant_reasoning() {
    let library = r#"module lib.affineinv;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#;
    let positive = r#"module app.affine;
import lib.affineinv;
fn run(a: i64, b: i64, c: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let coeff: i64 = 2;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if coeff * i - 3 * j + k <= 4 {
        while i < bound {
            i = i + 3;
            j = j + 2;
        }
        let selected = lib.affineinv.choose(coeff * i - 3 * j + k <= 4, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn main() -> i64 { return run(0, 0, 0, 6); }
"#;
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", positive),
        ],
        &CompileOptions::default(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let negative = positive
        .replace(
            "coeff * i - 3 * j + k <= 4, &mut first",
            "coeff * i - 3 * j + k <= 3, &mut first",
        )
        .replace("app.affine", "app.affine_bad");
    let result = compile_units(
        vec![
            SourceUnit::new("lib.saq", library),
            SourceUnit::new("main.saq", negative),
        ],
        &CompileOptions::default(),
    );
    assert!(
        result.diagnostics.iter().any(|d| d.code == "B004"),
        "affine loop invariant was incorrectly strengthened: {:?}",
        result.diagnostics
    );
}
