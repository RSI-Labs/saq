//! Stable module interface metadata.

use crate::hir::*;
use crate::ty::{Lifetime, Subst, Ty, TypePath};
use saq_common::Diagnostic;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModuleInterface {
    pub module: String,
    pub compiler_version: String,
    pub functions: Vec<InterfaceFunction>,
    pub structs: Vec<InterfaceStruct>,
    pub enums: Vec<InterfaceEnum>,
    pub traits: Vec<InterfaceTrait>,
    pub consts: Vec<InterfaceConst>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drops: Vec<InterfaceDrop>,
    pub abi_version: u32,
}

/// A drop specialization known to the defining module.
///
/// Non-generic types expose one concrete `saq_drop_<hash>` entry. Generic
/// types expose `generic: true` plus the runtime generic parameter names
/// (type and const) so consumers can derive the concrete specialization without
/// reading the definition body.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceDrop {
    pub ty: String,
    /// Concrete specialization symbol. Generic definitions leave this empty:
    /// consumers substitute `params` and derive `saq_drop_<hash(concrete)>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default)]
    pub generic: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
}

/// Branch-specific return sources selected by a runtime predicate.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ConditionalReturnSource {
    pub lifetime: String,
    pub predicate: PredicateSpec,
    pub when_true: Vec<usize>,
    pub when_false: Vec<usize>,
}

/// Serializable predicate used by conditional return-source metadata. The
/// leaves refer to parameter indices; `compare` is for integer parameters.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PredicateSpec {
    BoolParam {
        index: usize,
    },
    Compare {
        index: usize,
        op: String,
        value: i64,
    },
    CompareParams {
        left: usize,
        right: usize,
        op: String,
    },
    Not {
        expr: Box<PredicateSpec>,
    },
    And {
        left: Box<PredicateSpec>,
        right: Box<PredicateSpec>,
    },
    Or {
        left: Box<PredicateSpec>,
        right: Box<PredicateSpec>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceFunction {
    pub name: String,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erased_symbol: Option<String>,
    #[serde(default)]
    pub erased_compatible: bool,
    /// Concrete instantiations exported by a source-less binary module.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub monomorphizations: Vec<String>,
    /// Self-contained source template for consumer-driven monomorphization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dictionary_layout: Vec<String>,
    pub params: Vec<String>,
    pub ret: String,
    pub effects: Vec<String>,
    pub is_async: bool,
    pub is_unsafe: bool,
    pub abi: Option<String>,
    pub generics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifetime_bounds: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub higher_ranked_bounds: Vec<(String, Vec<String>, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trait_bounds: Vec<(String, Vec<String>, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constructor_params: Vec<(String, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifetime_params: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_lifetimes: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_lifetimes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_from_params: Vec<(String, Vec<usize>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_return_from_params: Vec<ConditionalReturnSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_predicate: Option<PredicateSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub higher_ranked_params: Vec<(usize, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_has_reference: Vec<bool>,
    pub contract: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceStruct {
    pub name: String,
    #[serde(default = "default_struct_abi")]
    pub abi: String,
    #[serde(default)]
    pub opaque: bool,
    pub fields: Vec<(String, String)>,
    pub generics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accessor_monomorphizations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub const_params: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constructor_params: Vec<(String, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifetime_bounds: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub higher_ranked_bounds: Vec<(String, Vec<String>, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trait_bounds: Vec<(String, Vec<String>, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub field_lifetimes: Vec<Vec<String>>,
    pub invariants: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceEnum {
    pub name: String,
    pub variants: Vec<(String, Vec<(String, String)>)>,
    pub generics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub const_params: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constructor_params: Vec<(String, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifetime_bounds: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub higher_ranked_bounds: Vec<(String, Vec<String>, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trait_bounds: Vec<(String, Vec<String>, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variant_lifetimes: Vec<(String, Vec<Vec<String>>)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceTrait {
    pub name: String,
    #[serde(default)]
    pub generics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constructor_params: Vec<(String, usize)>,
    #[serde(default)]
    pub supertraits: Vec<String>,
    #[serde(default)]
    pub associated_types: Vec<(String, Vec<String>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_type_params: Vec<(String, Vec<String>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_type_lifetimes: Vec<(String, Vec<String>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_type_consts: Vec<(String, Vec<String>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_type_constructors: Vec<(String, Vec<(String, usize)>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub method_predicates: Vec<(String, PredicateSpec)>,
    pub methods: Vec<(String, Vec<String>, String, Vec<String>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub method_lifetimes: Vec<InterfaceMethodLifetime>,
}

/// Stable lifetime summary for a trait method. Trait lifetime parameters are
/// treated as external inputs: `Self` may carry them even when no parameter
/// mentions them explicitly.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceMethodLifetime {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifetime_bounds: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trait_lifetimes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_lifetimes: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_lifetimes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_from_params: Vec<(String, Vec<usize>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub higher_ranked_params: Vec<(usize, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_has_reference: Vec<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceConst {
    pub name: String,
    pub ty: String,
    #[serde(default)]
    pub value: String,
}

fn default_struct_abi() -> String {
    "resilient".to_string()
}

fn trait_bounds(
    program: &HirProgram,
    generics: &[GenericInfo],
) -> Vec<(String, Vec<String>, String)> {
    generics
        .iter()
        .flat_map(|generic| {
            generic.bounds.iter().enumerate().map(|(index, trait_id)| {
                let lifetimes = generic
                    .bound_lifetimes
                    .get(index)
                    .cloned()
                    .unwrap_or_default();
                let mut trait_name = program
                    .traits
                    .get(trait_id)
                    .map(|definition| definition.name.clone())
                    .unwrap_or_else(|| trait_id.clone());
                if !lifetimes.is_empty() {
                    let arguments = lifetimes
                        .iter()
                        .map(|lifetime| {
                            lifetime
                                .name()
                                .map(|name| format!("'{name}"))
                                .unwrap_or_else(|| "'_".to_string())
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    trait_name.push_str(&format!("<{arguments}>"));
                }
                (
                    generic.name.clone(),
                    lifetimes
                        .iter()
                        .map(|lifetime| {
                            lifetime
                                .name()
                                .map(|name| format!("'{name}"))
                                .unwrap_or_else(|| "'_".to_string())
                        })
                        .collect(),
                    trait_name,
                )
            })
        })
        .collect()
}

fn higher_ranked_bounds(
    program: &HirProgram,
    generics: &[GenericInfo],
) -> Vec<(String, Vec<String>, String)> {
    generics
        .iter()
        .flat_map(|generic| {
            generic
                .higher_ranked_bounds
                .iter()
                .map(|(binders, trait_id, lifetimes)| {
                    let mut trait_name = program
                        .traits
                        .get(trait_id)
                        .map(|definition| definition.name.clone())
                        .unwrap_or_else(|| trait_id.clone());
                    if !lifetimes.is_empty() {
                        let arguments = lifetimes
                            .iter()
                            .map(|lifetime| {
                                lifetime
                                    .name()
                                    .map(|name| format!("'{name}"))
                                    .unwrap_or_else(|| "'_".to_string())
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        trait_name.push_str(&format!("<{arguments}>"));
                    }
                    (
                        generic.name.clone(),
                        binders.iter().map(|binder| format!("'{binder}")).collect(),
                        trait_name,
                    )
                })
        })
        .collect()
}

fn lifetime_bounds(generics: &[GenericInfo]) -> Vec<(String, String)> {
    generics
        .iter()
        .flat_map(|generic| {
            generic.lifetime_bounds.iter().map(|bound| {
                let name = match generic.kind {
                    GenericKind::Lifetime => format!("'{}", generic.name),
                    _ => generic.name.clone(),
                };
                (name, format!("'{bound}"))
            })
        })
        .collect()
}

fn add_lifetime(lifetime: &Lifetime, out: &mut BTreeSet<String>) {
    if let Some(name) = lifetime.name() {
        out.insert(format!("'{name}"));
    }
}

fn collect_ty_lifetimes(program: &HirProgram, ty: &Ty, out: &mut BTreeSet<String>, depth: usize) {
    if depth > 64 {
        return;
    }
    match ty {
        Ty::Ref {
            lifetime, inner, ..
        } => {
            if lifetime.name().is_some() {
                add_lifetime(lifetime, out);
            } else {
                out.insert("_".to_string());
            }
            collect_ty_lifetimes(program, inner, out, depth + 1);
        }
        Ty::Struct(path) | Ty::Enum(path) => {
            for lifetime in &path.lifetimes {
                add_lifetime(lifetime, out);
            }
            for arg in &path.args {
                collect_ty_lifetimes(program, arg, out, depth + 1);
            }
            let mut subst = Subst::default();
            let generics = match ty {
                Ty::Struct(_) => program
                    .structs
                    .get(&format!("{}::{}", path.module, path.name))
                    .map(|definition| definition.generics.clone()),
                Ty::Enum(_) => program
                    .enums
                    .get(&format!("{}::{}", path.module, path.name))
                    .map(|definition| definition.generics.clone()),
                _ => None,
            };
            if let Some(generics) = generics {
                for (generic, arg) in generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Type))
                    .zip(&path.args)
                {
                    subst.types.insert(generic.name.clone(), arg.clone());
                }
                for (generic, lifetime) in generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                    .zip(&path.lifetimes)
                {
                    subst.lifetimes.insert(
                        generic.name.clone(),
                        lifetime.name().unwrap_or_default().to_string(),
                    );
                }
            }
            match ty {
                Ty::Struct(_) => {
                    if let Some(definition) = program
                        .structs
                        .get(&format!("{}::{}", path.module, path.name))
                    {
                        for field in &definition.fields {
                            collect_ty_lifetimes(
                                program,
                                &field.ty.substitute(&subst),
                                out,
                                depth + 1,
                            );
                        }
                    }
                }
                Ty::Enum(_) => {
                    if let Some(definition) = program
                        .enums
                        .get(&format!("{}::{}", path.module, path.name))
                    {
                        for variant in &definition.variants {
                            for field in &variant.fields {
                                collect_ty_lifetimes(
                                    program,
                                    &field.ty.substitute(&subst),
                                    out,
                                    depth + 1,
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ty::Array(element, _)
        | Ty::Slice(element)
        | Ty::Ptr(element)
        | Ty::Rc(element)
        | Ty::Gc(element)
        | Ty::Task(element)
        | Ty::Range(element) => collect_ty_lifetimes(program, element, out, depth + 1),
        Ty::Fn {
            binders,
            params,
            ret,
        } => {
            for binder in binders {
                add_lifetime(binder, out);
            }
            for param in params {
                collect_ty_lifetimes(program, param, out, depth + 1);
            }
            collect_ty_lifetimes(program, ret, out, depth + 1);
        }
        Ty::Closure { params, ret } => {
            for param in params {
                collect_ty_lifetimes(program, param, out, depth + 1);
            }
            collect_ty_lifetimes(program, ret, out, depth + 1);
        }
        Ty::Dyn(traits) => {
            for dynamic_trait in traits {
                for lifetime in &dynamic_trait.lifetimes {
                    add_lifetime(lifetime, out);
                }
                for arg in &dynamic_trait.args {
                    collect_ty_lifetimes(program, arg, out, depth + 1);
                }
            }
        }
        Ty::Assoc {
            base,
            args,
            lifetimes,
            ..
        } => {
            collect_ty_lifetimes(program, base, out, depth + 1);
            for lifetime in lifetimes {
                add_lifetime(lifetime, out);
            }
            for arg in args {
                collect_ty_lifetimes(program, arg, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn ty_lifetimes(program: &HirProgram, ty: &Ty) -> Vec<String> {
    let mut lifetimes = BTreeSet::new();
    collect_ty_lifetimes(program, ty, &mut lifetimes, 0);
    lifetimes.into_iter().collect()
}

fn ty_contains_reference(ty: &Ty) -> bool {
    match ty {
        Ty::Ref { .. } | Ty::Slice(_) => true,
        Ty::Struct(path) | Ty::Enum(path) => path.args.iter().any(ty_contains_reference),
        Ty::Array(element, _)
        | Ty::Ptr(element)
        | Ty::Rc(element)
        | Ty::Gc(element)
        | Ty::Task(element)
        | Ty::Range(element) => ty_contains_reference(element),
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            params.iter().any(ty_contains_reference) || ty_contains_reference(ret)
        }
        Ty::Assoc { base, args, .. } => {
            ty_contains_reference(base) || args.iter().any(ty_contains_reference)
        }
        _ => false,
    }
}

fn function_lifetime_params(generics: &[GenericInfo]) -> Vec<String> {
    generics
        .iter()
        .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
        .map(|generic| format!("'{}", generic.name))
        .collect()
}

fn lifetime_outlives(bounds: &[(String, String)], from: &str, to: &str) -> bool {
    if from == to {
        return true;
    }
    let mut pending = vec![from.to_string()];
    let mut visited = BTreeSet::new();
    while let Some(current) = pending.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        for (source, target) in bounds {
            if source == &current {
                if target == to {
                    return true;
                }
                pending.push(target.clone());
            }
        }
    }
    false
}

fn return_from_params(
    return_lifetimes: &[String],
    param_lifetimes: &[Vec<String>],
    bounds: &[(String, String)],
) -> Vec<(String, Vec<usize>)> {
    return_lifetimes
        .iter()
        .map(|lifetime| {
            let sources = param_lifetimes
                .iter()
                .enumerate()
                .filter(|(_, lifetimes)| {
                    lifetimes.contains(lifetime)
                        || lifetimes
                            .iter()
                            .any(|actual| lifetime_outlives(bounds, actual, lifetime))
                })
                .map(|(index, _)| index)
                .collect();
            (lifetime.clone(), sources)
        })
        .collect()
}

fn predicate_spec(predicate: &crate::borrow::InferredPredicate) -> PredicateSpec {
    use crate::borrow::{InferredCompareOp, InferredPredicate};
    match predicate {
        InferredPredicate::BoolParam { index } => PredicateSpec::BoolParam { index: *index },
        InferredPredicate::Compare { index, op, value } => PredicateSpec::Compare {
            index: *index,
            op: match op {
                InferredCompareOp::Eq => "eq",
                InferredCompareOp::Ne => "ne",
                InferredCompareOp::Lt => "lt",
                InferredCompareOp::Le => "le",
                InferredCompareOp::Gt => "gt",
                InferredCompareOp::Ge => "ge",
            }
            .to_string(),
            value: *value,
        },
        InferredPredicate::CompareParams { left, right, op } => PredicateSpec::CompareParams {
            left: *left,
            right: *right,
            op: match op {
                InferredCompareOp::Eq => "eq",
                InferredCompareOp::Ne => "ne",
                InferredCompareOp::Lt => "lt",
                InferredCompareOp::Le => "le",
                InferredCompareOp::Gt => "gt",
                InferredCompareOp::Ge => "ge",
            }
            .to_string(),
        },
        InferredPredicate::Not { expr } => PredicateSpec::Not {
            expr: Box::new(predicate_spec(expr)),
        },
        InferredPredicate::And { left, right } => PredicateSpec::And {
            left: Box::new(predicate_spec(left)),
            right: Box::new(predicate_spec(right)),
        },
        InferredPredicate::Or { left, right } => PredicateSpec::Or {
            left: Box::new(predicate_spec(left)),
            right: Box::new(predicate_spec(right)),
        },
    }
}

fn validate_predicate(
    predicate: &PredicateSpec,
    function: &InterfaceFunction,
    errors: &mut Vec<String>,
) {
    match predicate {
        PredicateSpec::BoolParam { index } => {
            if *index >= function.params.len() {
                errors.push(format!(
                    "function `{}` conditional predicate references missing parameter {index}",
                    function.name
                ));
            } else if function.params[*index] != "bool" {
                errors.push(format!(
                    "function `{}` conditional predicate parameter {index} is not bool",
                    function.name
                ));
            }
        }
        PredicateSpec::Compare { index, .. } => {
            if *index >= function.params.len() {
                errors.push(format!(
                    "function `{}` conditional predicate references missing parameter {index}",
                    function.name
                ));
            }
        }
        PredicateSpec::CompareParams { left, right, .. } => {
            for index in [left, right] {
                if *index >= function.params.len() {
                    errors.push(format!(
                        "function `{}` conditional predicate references missing parameter {index}",
                        function.name
                    ));
                }
            }
        }
        PredicateSpec::Not { expr } => validate_predicate(expr, function, errors),
        PredicateSpec::And { left, right } | PredicateSpec::Or { left, right } => {
            validate_predicate(left, function, errors);
            validate_predicate(right, function, errors);
        }
    }
}

fn function_return_from_params(
    program: &HirProgram,
    function: &HirFunction,
    param_lifetimes: &[Vec<String>],
    inferred: Option<&crate::borrow::InferredReturnSources>,
) -> (
    Vec<(String, Vec<usize>)>,
    Vec<ConditionalReturnSource>,
    Option<PredicateSpec>,
) {
    let bounds = lifetime_bounds(&function.generics);
    let return_lifetimes = ty_lifetimes(program, &function.ret)
        .into_iter()
        .filter(|lifetime| lifetime != "'static")
        .collect::<Vec<_>>();
    let mut sources = return_from_params(&return_lifetimes, param_lifetimes, &bounds);
    if let Some(inferred) = inferred {
        // A single returned lifetime can use the body-inferred source set even
        // when it has a name: `fn choose<'a>(a: &'a mut i64, b: &'a mut i64)
        // -> &'a mut i64 { b }` only aliases `b`. Multiple distinct return
        // lifetimes keep the type-directed map because one body summary cannot
        // assign sources to each lifetime separately.
        let single_return_lifetime = sources.len() == 1;
        for (lifetime, params) in &mut sources {
            if lifetime != "_" && !single_return_lifetime {
                continue;
            }
            let filtered = params
                .iter()
                .copied()
                .filter(|index| inferred.params.contains(index))
                .collect::<Vec<_>>();
            if !filtered.is_empty() {
                *params = filtered;
            }
        }
    }
    let mut conditionals = Vec::new();
    if let Some(inferred) = inferred {
        if sources.len() == 1 {
            let (lifetime, sources_for_lifetime) = &sources[0];
            for conditional in &inferred.conditionals {
                let when_true = conditional
                    .when_true
                    .iter()
                    .copied()
                    .filter(|index| sources_for_lifetime.contains(index))
                    .collect::<Vec<_>>();
                let when_false = conditional
                    .when_false
                    .iter()
                    .copied()
                    .filter(|index| sources_for_lifetime.contains(index))
                    .collect::<Vec<_>>();
                if !when_true.is_empty() && !when_false.is_empty() {
                    conditionals.push(ConditionalReturnSource {
                        lifetime: lifetime.clone(),
                        predicate: predicate_spec(&conditional.predicate),
                        when_true,
                        when_false,
                    });
                }
            }
        }
    }
    let return_predicate = inferred
        .and_then(|inferred| inferred.return_predicate.as_ref())
        .map(predicate_spec);
    (sources, conditionals, return_predicate)
}

fn method_lifetime_summary(
    program: &HirProgram,
    trait_def: &HirTrait,
    method: &HirTraitMethod,
) -> InterfaceMethodLifetime {
    let bounds = lifetime_bounds(&trait_def.generics);
    let param_lifetimes = method
        .params
        .iter()
        .map(|ty| ty_lifetimes(program, ty))
        .collect::<Vec<_>>();
    let return_lifetimes = ty_lifetimes(program, &method.ret)
        .into_iter()
        .filter(|lifetime| lifetime != "'static")
        .collect::<Vec<_>>();
    InterfaceMethodLifetime {
        name: method.name.clone(),
        lifetime_bounds: bounds.clone(),
        trait_lifetimes: trait_def
            .generics
            .iter()
            .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
            .map(|generic| format!("'{}", generic.name))
            .collect(),
        return_from_params: return_from_params(&return_lifetimes, &param_lifetimes, &bounds),
        param_lifetimes,
        return_lifetimes,
        higher_ranked_params: method
            .params
            .iter()
            .enumerate()
            .filter_map(|(index, ty)| match ty {
                Ty::Fn { binders, .. } if !binders.is_empty() => Some((index, binders.len())),
                _ => None,
            })
            .collect(),
        param_has_reference: method
            .params
            .iter()
            .map(|ty| !ty_lifetimes(program, ty).is_empty())
            .collect(),
    }
}

struct LifetimeSummary<'a> {
    lifetime_bounds: &'a [(String, String)],
    external_lifetimes: &'a [String],
    return_lifetimes: &'a [String],
    return_from_params: &'a [(String, Vec<usize>)],
    higher_ranked_params: &'a [(usize, usize)],
    param_has_reference: &'a [bool],
}

fn check_lifetime_summary_with_types(
    program: &HirProgram,
    summary: &LifetimeSummary<'_>,
    argument_types: &[Ty],
    result_type: &Ty,
) -> Result<(), String> {
    let result_lifetimes = ty_lifetimes(program, result_type);
    for lifetime in summary.return_lifetimes {
        let external = summary
            .external_lifetimes
            .iter()
            .any(|value| value == lifetime);
        let Some((_, sources)) = summary
            .return_from_params
            .iter()
            .find(|(formal, _)| formal == lifetime)
        else {
            if external {
                continue;
            }
            return Err(format!(
                "callee return lifetime `{lifetime}` has no source entry"
            ));
        };
        if sources.is_empty() {
            if external {
                continue;
            }
            return Err(format!(
                "callee return lifetime `{lifetime}` is not tied to a parameter"
            ));
        }
        for source in sources {
            let Some(argument) = argument_types.get(*source) else {
                return Err(format!(
                    "callee return lifetime `{lifetime}` refers to missing argument {source}"
                ));
            };
            let actual = ty_lifetimes(program, argument);
            let formal_has_reference = summary
                .param_has_reference
                .get(*source)
                .copied()
                .unwrap_or(false);
            if actual.is_empty() {
                if formal_has_reference || ty_contains_reference(argument) {
                    return Err(format!(
                        "callee return lifetime `{lifetime}` is inferred from non-reference argument {source}"
                    ));
                }
                continue;
            }
            if actual.iter().any(|value| value == "_") {
                if !formal_has_reference && !ty_contains_reference(argument) {
                    return Err(format!(
                        "callee return lifetime `{lifetime}` is inferred from non-reference argument {source}"
                    ));
                }
                continue;
            }
            if !actual.iter().any(|value| {
                value == lifetime
                    || value == "'static"
                    || value == "_"
                    || lifetime_outlives(summary.lifetime_bounds, value, lifetime)
            }) {
                return Err(format!(
                    "callee return lifetime `{lifetime}` is not carried by argument {source}"
                ));
            }
        }
        if !external
            && !result_lifetimes.is_empty()
            && !result_lifetimes.iter().any(|value| {
                value == lifetime
                    || value == "_"
                    || value == "'static"
                    || lifetime_outlives(summary.lifetime_bounds, value, lifetime)
            })
        {
            return Err(format!(
                "callee result does not expose return lifetime `{lifetime}`"
            ));
        }
    }
    for (index, expected) in summary.higher_ranked_params {
        let Some(argument) = argument_types.get(*index) else {
            return Err(format!(
                "higher-ranked parameter {index} refers to a missing argument"
            ));
        };
        let actual = match argument {
            Ty::Fn { binders, .. } => binders.len(),
            Ty::Closure { .. } => *expected,
            _ => 0,
        };
        if actual != *expected {
            return Err(format!(
                "higher-ranked parameter {index} expects {expected} binder(s), found {actual}"
            ));
        }
    }
    Ok(())
}

fn verify_method_lifetime_contract(method: &InterfaceMethodLifetime) -> Vec<String> {
    let mut errors = Vec::new();
    let declared = method
        .trait_lifetimes
        .iter()
        .cloned()
        .chain(std::iter::once("'static".to_string()))
        .chain(std::iter::once("_".to_string()))
        .collect::<BTreeSet<_>>();
    let parameter_lifetimes = method
        .param_lifetimes
        .iter()
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    for lifetime in &method.return_lifetimes {
        if lifetime == "'static" || method.trait_lifetimes.contains(lifetime) {
            continue;
        }
        if !declared.contains(lifetime) && !parameter_lifetimes.contains(lifetime) {
            errors.push(format!("returns unbound lifetime `{lifetime}`"));
            continue;
        }
        let Some((_, sources)) = method
            .return_from_params
            .iter()
            .find(|(formal, _)| formal == lifetime)
        else {
            errors.push(format!(
                "has no return-source map for lifetime `{lifetime}`"
            ));
            continue;
        };
        if sources.is_empty() {
            errors.push(format!(
                "return lifetime `{lifetime}` is not tied to a parameter"
            ));
        }
        for source in sources {
            let okay = method
                .param_lifetimes
                .get(*source)
                .map(|set| {
                    set.contains(lifetime)
                        || set.iter().any(|actual| {
                            lifetime_outlives(&method.lifetime_bounds, actual, lifetime)
                        })
                })
                .unwrap_or(false);
            if !okay {
                errors.push(format!(
                    "return-source {source} does not carry lifetime `{lifetime}`"
                ));
            }
        }
    }
    errors
}

impl ModuleInterface {
    pub fn from_program(program: &HirProgram, module: &str) -> Self {
        let inferred_return_sources = crate::borrow::inferred_return_sources(program);
        Self::from_program_with_inferred_sources(program, module, &inferred_return_sources)
    }

    /// Build an interface using a precomputed body-inferred return-source map.
    /// Builds that emit many module interfaces should compute this once with
    /// [`crate::borrow::inferred_return_sources`].
    pub fn from_program_with_inferred_sources(
        program: &HirProgram,
        module: &str,
        inferred_return_sources: &BTreeMap<FunctionId, crate::borrow::InferredReturnSources>,
    ) -> Self {
        let mut functions = Vec::new();
        for function in program.functions.values() {
            if function.module != module || function.is_closure || function.is_extern() {
                continue;
            }
            if !function.is_public {
                continue;
            }
            let erased = erased_compatible(program, function);
            let dictionary_layout = if erased {
                erased_dictionary_fields(program, function)
                    .into_iter()
                    .map(|field| match field {
                        ErasedDictionaryField::Size(name) => format!("size:{name}"),
                        ErasedDictionaryField::Align(name) => format!("align:{name}"),
                        ErasedDictionaryField::ValueDrop { param } => format!("drop_arg:{param}"),
                        ErasedDictionaryField::RootMap { param } => format!("roots_arg:{param}"),
                        ErasedDictionaryField::RootCount { param } => {
                            format!("root_count_arg:{param}")
                        }
                        ErasedDictionaryField::Method {
                            type_param,
                            trait_id,
                            method,
                        } => {
                            let trait_name = program
                                .traits
                                .get(&trait_id)
                                .map(|trait_def| trait_def.name.clone())
                                .unwrap_or_else(|| trait_id.clone());
                            let method_name = program
                                .traits
                                .get(&trait_id)
                                .and_then(|trait_def| trait_def.methods.get(method))
                                .map(|method| method.name.clone())
                                .unwrap_or_else(|| format!("method{method}"));
                            format!("method:{type_param}:{trait_name}::{method_name}")
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let param_lifetimes = function
                .params
                .iter()
                .map(|param| ty_lifetimes(program, &param.ty))
                .collect::<Vec<_>>();
            let (return_from_params, conditional_return_from_params, return_predicate) =
                function_return_from_params(
                    program,
                    function,
                    &param_lifetimes,
                    inferred_return_sources.get(&function.id),
                );
            functions.push(InterfaceFunction {
                name: function.name.clone(),
                symbol: function.abi.clone().unwrap_or_else(|| {
                    format!(
                        "saq_f_{}",
                        &saq_common::hash_bytes(function.id.as_bytes())[..16]
                    )
                }),
                erased_symbol: (erased && !function.generics.is_empty())
                    .then(|| erased_symbol(&function.id)),
                erased_compatible: erased,
                monomorphizations: if erased {
                    Vec::new()
                } else {
                    concrete_monomorphizations(program, module, &function.id)
                },
                template_source: function_template_source(function),
                dictionary_layout,
                params: function
                    .params
                    .iter()
                    .map(|param| param.ty.to_string())
                    .collect(),
                ret: function.ret.to_string(),
                effects: function.effects.iter().cloned().collect(),
                is_async: function.is_async,
                is_unsafe: function.is_unsafe,
                abi: function.abi.clone(),
                generics: function
                    .generics
                    .iter()
                    .map(|generic| match generic.kind {
                        GenericKind::Lifetime => format!("'{}", generic.name),
                        GenericKind::Constructor(arity) => {
                            format!("{}<{}>", generic.name, vec!["_"; arity].join(", "))
                        }
                        _ => generic.name.clone(),
                    })
                    .collect(),
                constructor_params: function
                    .generics
                    .iter()
                    .filter_map(|generic| match generic.kind {
                        GenericKind::Constructor(arity) => Some((generic.name.clone(), arity)),
                        _ => None,
                    })
                    .collect(),
                lifetime_bounds: lifetime_bounds(&function.generics),
                higher_ranked_bounds: higher_ranked_bounds(program, &function.generics),
                trait_bounds: trait_bounds(program, &function.generics),
                lifetime_params: function_lifetime_params(&function.generics),
                param_lifetimes: param_lifetimes.clone(),
                return_lifetimes: ty_lifetimes(program, &function.ret),
                return_from_params,
                conditional_return_from_params,
                return_predicate,
                higher_ranked_params: function
                    .params
                    .iter()
                    .enumerate()
                    .filter_map(|(index, param)| match &param.ty {
                        Ty::Fn { binders, .. } if !binders.is_empty() => {
                            Some((index, binders.len()))
                        }
                        _ => None,
                    })
                    .collect(),
                param_has_reference: function
                    .params
                    .iter()
                    .map(|param| !ty_lifetimes(program, &param.ty).is_empty())
                    .collect(),
                contract: !function.contract.is_empty(),
            });
        }
        functions.sort_by(|a, b| a.name.cmp(&b.name));

        let mut structs = Vec::new();
        for structure in program.structs.values() {
            if structure.module != module {
                continue;
            }
            structs.push(InterfaceStruct {
                name: structure.name.clone(),
                abi: match structure.abi {
                    crate::hir::StructAbi::Frozen => "frozen",
                    crate::hir::StructAbi::Resilient => "resilient",
                }
                .to_string(),
                opaque: structure.explicit_resilient,
                fields: structure
                    .fields
                    .iter()
                    .map(|field| (field.name.clone(), field.ty.to_string()))
                    .collect(),
                generics: structure
                    .generics
                    .iter()
                    .map(|generic| match generic.kind {
                        GenericKind::Lifetime => format!("'{}", generic.name),
                        _ => generic.name.clone(),
                    })
                    .collect(),
                accessor_monomorphizations: if structure.explicit_resilient
                    && !structure.generics.is_empty()
                {
                    crate::hir::concrete_struct_instantiations(program, &structure.id)
                        .iter()
                        .map(|args| crate::hir::instantiation_suffix(args, &[]))
                        .collect()
                } else {
                    Vec::new()
                },
                const_params: structure
                    .generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Const(_)))
                    .map(|generic| generic.name.clone())
                    .collect(),
                constructor_params: structure
                    .generics
                    .iter()
                    .filter_map(|generic| match generic.kind {
                        GenericKind::Constructor(arity) => Some((generic.name.clone(), arity)),
                        _ => None,
                    })
                    .collect(),
                lifetime_bounds: lifetime_bounds(&structure.generics),
                higher_ranked_bounds: higher_ranked_bounds(program, &structure.generics),
                trait_bounds: trait_bounds(program, &structure.generics),
                field_lifetimes: structure
                    .fields
                    .iter()
                    .map(|field| ty_lifetimes(program, &field.ty))
                    .collect(),
                invariants: structure.invariants.len(),
            });
        }
        structs.sort_by(|a, b| a.name.cmp(&b.name));

        let mut enums = Vec::new();
        for enumeration in program.enums.values() {
            if enumeration.module != module {
                continue;
            }
            enums.push(InterfaceEnum {
                name: enumeration.name.clone(),
                variants: enumeration
                    .variants
                    .iter()
                    .map(|variant| {
                        (
                            variant.name.clone(),
                            variant
                                .fields
                                .iter()
                                .map(|field| (field.name.clone(), field.ty.to_string()))
                                .collect(),
                        )
                    })
                    .collect(),
                generics: enumeration
                    .generics
                    .iter()
                    .map(|generic| match generic.kind {
                        GenericKind::Lifetime => format!("'{}", generic.name),
                        _ => generic.name.clone(),
                    })
                    .collect(),
                const_params: enumeration
                    .generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Const(_)))
                    .map(|generic| generic.name.clone())
                    .collect(),
                constructor_params: enumeration
                    .generics
                    .iter()
                    .filter_map(|generic| match generic.kind {
                        GenericKind::Constructor(arity) => Some((generic.name.clone(), arity)),
                        _ => None,
                    })
                    .collect(),
                lifetime_bounds: lifetime_bounds(&enumeration.generics),
                higher_ranked_bounds: higher_ranked_bounds(program, &enumeration.generics),
                trait_bounds: trait_bounds(program, &enumeration.generics),
                variant_lifetimes: enumeration
                    .variants
                    .iter()
                    .map(|variant| {
                        (
                            variant.name.clone(),
                            variant
                                .fields
                                .iter()
                                .map(|field| ty_lifetimes(program, &field.ty))
                                .collect(),
                        )
                    })
                    .collect(),
            });
        }
        enums.sort_by(|a, b| a.name.cmp(&b.name));

        let mut traits = Vec::new();
        for trait_def in program.traits.values() {
            if trait_def.module != module {
                continue;
            }
            traits.push(InterfaceTrait {
                name: trait_def.name.clone(),
                generics: trait_def
                    .generics
                    .iter()
                    .filter(|generic| generic.name != "Self")
                    .map(|generic| match generic.kind {
                        GenericKind::Lifetime => format!("'{}", generic.name),
                        GenericKind::Constructor(arity) => {
                            format!("{}<{}>", generic.name, vec!["_"; arity].join(", "))
                        }
                        _ => generic.name.clone(),
                    })
                    .collect(),
                constructor_params: trait_def
                    .generics
                    .iter()
                    .filter(|generic| generic.name != "Self")
                    .filter_map(|generic| match generic.kind {
                        GenericKind::Constructor(arity) => Some((generic.name.clone(), arity)),
                        _ => None,
                    })
                    .collect(),
                supertraits: trait_def
                    .supertraits
                    .iter()
                    .map(|id| {
                        program
                            .traits
                            .get(id)
                            .map(|trait_def| trait_def.name.clone())
                            .unwrap_or_else(|| id.clone())
                    })
                    .collect(),
                associated_types: trait_def
                    .associated_types
                    .iter()
                    .map(|(name, bounds)| {
                        (
                            name.clone(),
                            bounds
                                .bounds
                                .iter()
                                .map(|id| {
                                    program
                                        .traits
                                        .get(id)
                                        .map(|trait_def| trait_def.name.clone())
                                        .unwrap_or_else(|| id.clone())
                                })
                                .collect(),
                        )
                    })
                    .collect(),
                associated_type_params: trait_def
                    .associated_types
                    .iter()
                    .filter_map(|(name, associated)| {
                        let params = associated
                            .generics
                            .iter()
                            .filter(|generic| matches!(generic.kind, GenericKind::Type))
                            .map(|generic| generic.name.clone())
                            .collect::<Vec<_>>();
                        (!params.is_empty()).then(|| (name.clone(), params))
                    })
                    .collect(),
                associated_type_lifetimes: trait_def
                    .associated_types
                    .iter()
                    .filter_map(|(name, associated)| {
                        let lifetimes = associated
                            .generics
                            .iter()
                            .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                            .map(|generic| format!("'{}", generic.name))
                            .collect::<Vec<_>>();
                        (!lifetimes.is_empty()).then(|| (name.clone(), lifetimes))
                    })
                    .collect(),
                associated_type_consts: trait_def
                    .associated_types
                    .iter()
                    .filter_map(|(name, associated)| {
                        let consts = associated
                            .generics
                            .iter()
                            .filter(|generic| matches!(generic.kind, GenericKind::Const(_)))
                            .map(|generic| generic.name.clone())
                            .collect::<Vec<_>>();
                        (!consts.is_empty()).then(|| (name.clone(), consts))
                    })
                    .collect(),
                associated_type_constructors: trait_def
                    .associated_types
                    .iter()
                    .filter_map(|(name, associated)| {
                        let constructors = associated
                            .generics
                            .iter()
                            .filter_map(|generic| match generic.kind {
                                GenericKind::Constructor(arity) => {
                                    Some((generic.name.clone(), arity))
                                }
                                _ => None,
                            })
                            .collect::<Vec<_>>();
                        (!constructors.is_empty()).then(|| (name.clone(), constructors))
                    })
                    .collect(),
                method_predicates: trait_def
                    .methods
                    .iter()
                    .filter_map(|method| {
                        let mut predicate: Option<crate::borrow::InferredPredicate> = None;
                        let mut valid = true;
                        for implementation in &program.impls {
                            if implementation.trait_id.as_deref() != Some(trait_def.id.as_str()) {
                                continue;
                            }
                            let Some(function_id) = implementation.methods.get(&method.name) else {
                                continue;
                            };
                            let Some(candidate) = inferred_return_sources
                                .get(function_id)
                                .and_then(|summary| summary.return_predicate.clone())
                            else {
                                valid = false;
                                break;
                            };
                            match &predicate {
                                Some(existing) if existing != &candidate => {
                                    valid = false;
                                    break;
                                }
                                Some(_) => {}
                                None => predicate = Some(candidate),
                            }
                        }
                        if valid {
                            predicate
                                .map(|predicate| (method.name.clone(), predicate_spec(&predicate)))
                        } else {
                            None
                        }
                    })
                    .collect(),
                methods: trait_def
                    .methods
                    .iter()
                    .map(|method| {
                        (
                            method.name.clone(),
                            method.params.iter().map(|ty| ty.to_string()).collect(),
                            method.ret.to_string(),
                            method.effects.iter().cloned().collect(),
                        )
                    })
                    .collect(),
                method_lifetimes: trait_def
                    .methods
                    .iter()
                    .map(|method| method_lifetime_summary(program, trait_def, method))
                    .collect(),
            });
        }
        traits.sort_by(|a, b| a.name.cmp(&b.name));

        let mut consts = Vec::new();
        for constant in program.consts.values() {
            if constant.module != module {
                continue;
            }
            consts.push(InterfaceConst {
                name: constant.name.clone(),
                ty: constant.ty.to_string(),
                value: const_value_spelling(&constant.value).unwrap_or_default(),
            });
        }
        consts.sort_by(|a, b| a.name.cmp(&b.name));

        let mut drops = Vec::new();
        for structure in program.structs.values() {
            if structure.module != module {
                continue;
            }
            let params = structure
                .generics
                .iter()
                .filter(|generic| !matches!(generic.kind, GenericKind::Lifetime))
                .map(|generic| generic.name.clone())
                .collect::<Vec<_>>();
            if params.is_empty() {
                let ty = Ty::Struct(TypePath {
                    module: structure.module.clone(),
                    name: structure.name.clone(),
                    lifetimes: Vec::new(),
                    args: Vec::new(),
                });
                if type_needs_drop(program, &ty) {
                    drops.push(InterfaceDrop {
                        ty: structure.name.clone(),
                        symbol: Some(type_drop_symbol(&ty)),
                        generic: false,
                        params: Vec::new(),
                    });
                }
            } else if structure
                .fields
                .iter()
                .any(|field| type_needs_drop(program, &field.ty))
            {
                drops.push(InterfaceDrop {
                    ty: format!("{}<{}>", structure.name, params.join(", ")),
                    symbol: None,
                    generic: true,
                    params,
                });
            }
        }
        for enumeration in program.enums.values() {
            if enumeration.module != module {
                continue;
            }
            let params = enumeration
                .generics
                .iter()
                .filter(|generic| !matches!(generic.kind, GenericKind::Lifetime))
                .map(|generic| generic.name.clone())
                .collect::<Vec<_>>();
            if params.is_empty() {
                let ty = Ty::Enum(TypePath {
                    module: enumeration.module.clone(),
                    name: enumeration.name.clone(),
                    lifetimes: Vec::new(),
                    args: Vec::new(),
                });
                if type_needs_drop(program, &ty) {
                    drops.push(InterfaceDrop {
                        ty: enumeration.name.clone(),
                        symbol: Some(type_drop_symbol(&ty)),
                        generic: false,
                        params: Vec::new(),
                    });
                }
            } else if enumeration.variants.iter().any(|variant| {
                variant
                    .fields
                    .iter()
                    .any(|field| type_needs_drop(program, &field.ty))
            }) {
                drops.push(InterfaceDrop {
                    ty: format!("{}<{}>", enumeration.name, params.join(", ")),
                    symbol: None,
                    generic: true,
                    params,
                });
            }
        }
        drops.sort_by(|a, b| a.ty.cmp(&b.ty));

        Self {
            module: module.to_string(),
            compiler_version: saq_common::compiler_version().to_string(),
            functions,
            structs,
            enums,
            traits,
            consts,
            drops,
            abi_version: saq_common::ABI_VERSION,
        }
    }

    /// Validate the stable lifetime/outlives summary in this interface.
    pub fn verify_lifetime_contracts(&self) -> Vec<String> {
        let mut errors = Vec::new();
        for function in &self.functions {
            let declared = function
                .lifetime_params
                .iter()
                .cloned()
                .chain(std::iter::once("'static".to_string()))
                .chain(std::iter::once("_".to_string()))
                .collect::<BTreeSet<_>>();
            let parameter_lifetimes = function
                .param_lifetimes
                .iter()
                .flatten()
                .cloned()
                .collect::<BTreeSet<_>>();
            for lifetime in &function.return_lifetimes {
                if lifetime == "'static" {
                    continue;
                }
                if !declared.contains(lifetime) && !parameter_lifetimes.contains(lifetime) {
                    errors.push(format!(
                        "function `{}` returns unbound lifetime `{lifetime}`",
                        function.name
                    ));
                    continue;
                }
                let Some((_, sources)) = function
                    .return_from_params
                    .iter()
                    .find(|(formal, _)| formal == lifetime)
                else {
                    errors.push(format!(
                        "function `{}` has no return-source map for lifetime `{lifetime}`",
                        function.name
                    ));
                    continue;
                };
                if sources.is_empty() {
                    errors.push(format!(
                        "function `{}` return lifetime `{lifetime}` is not tied to a parameter",
                        function.name
                    ));
                }
                for source in sources {
                    let okay = function
                        .param_lifetimes
                        .get(*source)
                        .map(|set| {
                            set.contains(lifetime)
                                || set.iter().any(|actual| {
                                    lifetime_outlives(&function.lifetime_bounds, actual, lifetime)
                                })
                        })
                        .unwrap_or(false);
                    if !okay {
                        errors.push(format!(
                            "function `{}` return-source {} does not carry lifetime `{lifetime}`",
                            function.name, source
                        ));
                    }
                }
            }
            if let Some(predicate) = &function.return_predicate {
                validate_predicate(predicate, function, &mut errors);
            }
            for conditional in &function.conditional_return_from_params {
                validate_predicate(&conditional.predicate, function, &mut errors);
                let Some((_, sources)) = function
                    .return_from_params
                    .iter()
                    .find(|(lifetime, _)| lifetime == &conditional.lifetime)
                else {
                    errors.push(format!(
                        "function `{}` conditional return uses unknown lifetime `{}`",
                        function.name, conditional.lifetime
                    ));
                    continue;
                };
                for source in conditional
                    .when_true
                    .iter()
                    .chain(conditional.when_false.iter())
                {
                    if !sources.contains(source) {
                        errors.push(format!(
                            "function `{}` conditional return-source {} is not in the unconditional map",
                            function.name, source
                        ));
                    }
                }
            }
        }
        for trait_def in &self.traits {
            for method in &trait_def.method_lifetimes {
                for error in verify_method_lifetime_contract(method) {
                    errors.push(format!(
                        "trait `{}` method `{}` {error}",
                        trait_def.name, method.name
                    ));
                }
            }
        }
        errors
    }

    /// Validate a call using the actual argument/result types, including
    /// elided lifetimes and higher-ranked callback binders.
    pub fn check_call_lifetimes_with_types(
        &self,
        program: &HirProgram,
        function: &InterfaceFunction,
        argument_types: &[Ty],
        result_type: &Ty,
    ) -> Result<(), String> {
        let summary = LifetimeSummary {
            lifetime_bounds: &function.lifetime_bounds,
            external_lifetimes: &[],
            return_lifetimes: &function.return_lifetimes,
            return_from_params: &function.return_from_params,
            higher_ranked_params: &function.higher_ranked_params,
            param_has_reference: &function.param_has_reference,
        };
        check_lifetime_summary_with_types(program, &summary, argument_types, result_type)
    }

    /// Validate a cross-module trait/dynamic method call against the method's
    /// stable lifetime summary. Trait lifetime parameters are external inputs
    /// because `Self` may carry them even when no parameter names them.
    pub fn check_method_lifetimes_with_types(
        &self,
        program: &HirProgram,
        method: &InterfaceMethodLifetime,
        argument_types: &[Ty],
        result_type: &Ty,
    ) -> Result<(), String> {
        let summary = LifetimeSummary {
            lifetime_bounds: &method.lifetime_bounds,
            external_lifetimes: &method.trait_lifetimes,
            return_lifetimes: &method.return_lifetimes,
            return_from_params: &method.return_from_params,
            higher_ranked_params: &method.higher_ranked_params,
            param_has_reference: &method.param_has_reference,
        };
        check_lifetime_summary_with_types(program, &summary, argument_types, result_type)
    }

    /// Validate one cross-module call against this callee's stable lifetime
    /// summary. Empty/elided actual lifetime sets are accepted because NLL has
    /// already inferred them; explicit sets must respect the recorded
    /// return-source relation.
    pub fn check_call_lifetimes(
        &self,
        function: &InterfaceFunction,
        argument_lifetimes: &[Vec<String>],
        result_lifetimes: &[String],
    ) -> Result<(), String> {
        for lifetime in result_lifetimes {
            if lifetime == "'static" {
                continue;
            }
            let Some((_, sources)) = function
                .return_from_params
                .iter()
                .find(|(formal, _)| formal == lifetime)
            else {
                return Err(format!(
                    "callee returns lifetime `{lifetime}` without a return-source entry"
                ));
            };
            if sources.is_empty() {
                return Err(format!(
                    "callee return lifetime `{lifetime}` is not tied to a parameter"
                ));
            }
            let mut explicit = 0usize;
            for source in sources {
                let Some(actual) = argument_lifetimes.get(*source) else {
                    return Err(format!(
                        "callee return lifetime `{lifetime}` refers to missing argument {source}"
                    ));
                };
                if actual.is_empty() {
                    continue;
                }
                explicit += 1;
                if !actual.iter().any(|actual| {
                    actual == lifetime
                        || actual == "'static"
                        || lifetime_outlives(&function.lifetime_bounds, actual, lifetime)
                }) {
                    return Err(format!(
                        "callee return lifetime `{lifetime}` is not carried by argument {source}"
                    ));
                }
            }
            let _ = explicit;
        }
        Ok(())
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("interface serialization")
    }

    pub fn hash(&self) -> String {
        // The compiler version is diagnostic metadata, not part of the stable
        // ABI hash. Excluding it lets ABI-compatible interfaces and objects be
        // reused across compiler releases (`shared_abi`).
        let mut value = serde_json::to_value(self).expect("interface serialization");
        if let serde_json::Value::Object(map) = &mut value {
            map.remove("compiler_version");
        }
        let canonical = serde_json::to_vec(&value).expect("interface serialization");
        saq_common::hash_bytes(&canonical)
    }
}

/// Validate stable lifetime contracts for every interface and every explicit
/// cross-module call in the whole program.
pub fn check_cross_module_lifetimes(
    program: &HirProgram,
    interfaces: &BTreeMap<String, ModuleInterface>,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for interface in interfaces.values() {
        for error in interface.verify_lifetime_contracts() {
            diagnostics.push(
                Diagnostic::error("B126", error)
                    .note_line(format!("module `{}` lifetime interface", interface.module)),
            );
        }
    }
    for function in program.functions.values() {
        if let Some(body) = &function.body {
            walk_lifetime_block(program, body, function, interfaces, &mut diagnostics);
        }
    }
    diagnostics
}

fn walk_lifetime_block(
    program: &HirProgram,
    block: &HirBlock,
    caller: &HirFunction,
    interfaces: &BTreeMap<String, ModuleInterface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { init, .. } => {
                if let Some(init) = init {
                    walk_lifetime_expr(program, init, caller, interfaces, diagnostics);
                }
            }
            HirStmtKind::Expr(expr) => {
                walk_lifetime_expr(program, expr, caller, interfaces, diagnostics)
            }
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    walk_lifetime_expr(program, expr, caller, interfaces, diagnostics);
                }
            }
            HirStmtKind::While { condition, body } => {
                walk_lifetime_expr(program, condition, caller, interfaces, diagnostics);
                walk_lifetime_block(program, body, caller, interfaces, diagnostics);
            }
            HirStmtKind::For { iter, body, .. } => {
                walk_lifetime_expr(program, iter, caller, interfaces, diagnostics);
                walk_lifetime_block(program, body, caller, interfaces, diagnostics);
            }
            HirStmtKind::Loop { body } => {
                walk_lifetime_block(program, body, caller, interfaces, diagnostics)
            }
            HirStmtKind::Break | HirStmtKind::Continue => {}
        }
    }
    if let Some(tail) = &block.tail {
        walk_lifetime_expr(program, tail, caller, interfaces, diagnostics);
    }
}

fn walk_lifetime_place(
    program: &HirProgram,
    place: &HirPlace,
    caller: &HirFunction,
    interfaces: &BTreeMap<String, ModuleInterface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match place {
        HirPlace::Local(_) => {}
        HirPlace::Field { base, .. } => {
            walk_lifetime_place(program, base, caller, interfaces, diagnostics)
        }
        HirPlace::Index { base, index } => {
            walk_lifetime_place(program, base, caller, interfaces, diagnostics);
            walk_lifetime_expr(program, index, caller, interfaces, diagnostics);
        }
        HirPlace::Deref(expr) => walk_lifetime_expr(program, expr, caller, interfaces, diagnostics),
    }
}

fn walk_lifetime_expr(
    program: &HirProgram,
    expr: &HirExpr,
    caller: &HirFunction,
    interfaces: &BTreeMap<String, ModuleInterface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match &expr.kind {
        HirExprKind::Call { target, args } => {
            match target {
                CallTarget::Function { id, .. } => {
                    if let Some(callee_fn) = program_function(interfaces, id) {
                        if let Some(interface) = interfaces.get(&callee_fn.0) {
                            if let Some(signature) = interface
                                .functions
                                .iter()
                                .find(|function| function.name == callee_fn.1)
                            {
                                let arguments = args
                                    .iter()
                                    .map(|argument| argument.ty.clone())
                                    .collect::<Vec<_>>();
                                if let Err(message) = interface.check_call_lifetimes_with_types(
                                    program, signature, &arguments, &expr.ty,
                                ) {
                                    let mut diagnostic = Diagnostic::error(
                                        "B126",
                                        format!(
                                            "cross-module lifetime contract violation for `{}`: {message}",
                                            callee_fn.1
                                        ),
                                    )
                                    .at(expr.span);
                                    if let Some(path) = &caller.path {
                                        diagnostic = diagnostic.in_file(path.clone());
                                    }
                                    diagnostics.push(diagnostic);
                                }
                            }
                        }
                    }
                }
                CallTarget::TraitMethod {
                    trait_id, method, ..
                }
                | CallTarget::Dynamic { trait_id, method } => {
                    check_trait_method_lifetimes(
                        program,
                        interfaces,
                        caller,
                        expr,
                        trait_id,
                        *method,
                        args,
                        matches!(target, CallTarget::Dynamic { .. }),
                        diagnostics,
                    );
                }
                _ => {}
            }
            for arg in args {
                walk_lifetime_expr(program, arg, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Array(items)
        | HirExprKind::StructLit { fields: items, .. }
        | HirExprKind::EnumCtor { fields: items, .. } => {
            for item in items {
                walk_lifetime_expr(program, item, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Field { base, .. } => {
            walk_lifetime_expr(program, base, caller, interfaces, diagnostics)
        }
        HirExprKind::Index { base, index } => {
            walk_lifetime_expr(program, base, caller, interfaces, diagnostics);
            walk_lifetime_expr(program, index, caller, interfaces, diagnostics);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr)
        | HirExprKind::Old(expr) => {
            walk_lifetime_expr(program, expr, caller, interfaces, diagnostics)
        }
        HirExprKind::Binary { lhs, rhs, .. } => {
            walk_lifetime_expr(program, lhs, caller, interfaces, diagnostics);
            walk_lifetime_expr(program, rhs, caller, interfaces, diagnostics);
        }
        HirExprKind::Assign { target, value, .. } => {
            walk_lifetime_place(program, target, caller, interfaces, diagnostics);
            walk_lifetime_expr(program, value, caller, interfaces, diagnostics);
        }
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            walk_lifetime_expr(program, condition, caller, interfaces, diagnostics);
            walk_lifetime_block(program, then_block, caller, interfaces, diagnostics);
            if let Some(branch) = else_branch {
                walk_lifetime_expr(program, branch, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            walk_lifetime_expr(program, scrutinee, caller, interfaces, diagnostics);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    walk_lifetime_expr(program, guard, caller, interfaces, diagnostics);
                }
                walk_lifetime_expr(program, &arm.body, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            walk_lifetime_block(program, block, caller, interfaces, diagnostics)
        }
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                walk_lifetime_expr(program, &capture.source, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                walk_lifetime_expr(program, start, caller, interfaces, diagnostics);
            }
            if let Some(end) = end {
                walk_lifetime_expr(program, end, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Int { .. }
        | HirExprKind::Float { .. }
        | HirExprKind::Bool(_)
        | HirExprKind::Char(_)
        | HirExprKind::Str(_)
        | HirExprKind::Unit
        | HirExprKind::SizeOf(_)
        | HirExprKind::Local(_)
        | HirExprKind::Const(_)
        | HirExprKind::FnRef { .. } => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn check_trait_method_lifetimes(
    program: &HirProgram,
    interfaces: &BTreeMap<String, ModuleInterface>,
    caller: &HirFunction,
    expr: &HirExpr,
    trait_id: &str,
    method_index: usize,
    args: &[HirExpr],
    dynamic_receiver: bool,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(trait_def) = program.traits.get(trait_id) else {
        return;
    };
    let Some(method) = trait_def.methods.get(method_index) else {
        return;
    };
    let Some(interface) = interfaces.get(&trait_def.module) else {
        return;
    };
    let Some(interface_trait) = interface
        .traits
        .iter()
        .find(|definition| definition.name == trait_def.name)
    else {
        return;
    };
    let Some(summary) = interface_trait
        .method_lifetimes
        .iter()
        .find(|summary| summary.name == method.name)
    else {
        return;
    };
    let arguments = args
        .iter()
        .enumerate()
        .map(|(index, argument)| {
            if dynamic_receiver && index == 0 {
                Ty::Ref {
                    mutable: false,
                    lifetime: Lifetime::default(),
                    inner: Box::new(argument.ty.clone()),
                }
            } else {
                argument.ty.clone()
            }
        })
        .collect::<Vec<_>>();
    if let Err(message) =
        interface.check_method_lifetimes_with_types(program, summary, &arguments, &expr.ty)
    {
        let mut diagnostic = Diagnostic::error(
            "B126",
            format!(
                "cross-module lifetime contract violation for `{}::{}`: {message}",
                trait_def.name, method.name
            ),
        )
        .at(expr.span);
        if let Some(path) = &caller.path {
            diagnostic = diagnostic.in_file(path.clone());
        }
        diagnostics.push(diagnostic);
    }
}

fn program_function<'a>(
    interfaces: &'a BTreeMap<String, ModuleInterface>,
    id: &str,
) -> Option<(String, String)> {
    // HIR ids are `module::name` (impl methods have additional segments).
    let module = id.split("::").next()?.to_string();
    if !interfaces.contains_key(&module) {
        return None;
    }
    let name = id.rsplit("::").next()?.to_string();
    Some((module, name))
}

fn const_value_spelling(value: &ConstValue) -> Option<String> {
    Some(match value {
        ConstValue::Int(value) => value.to_string(),
        ConstValue::UInt(value) => value.to_string(),
        ConstValue::Float(value) => format!("{value:?}"),
        ConstValue::Bool(value) => value.to_string(),
        ConstValue::Char(value) => format!("{value:?}"),
        ConstValue::Str(value) => format!("{value:?}"),
        ConstValue::Unit => "()".into(),
        ConstValue::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(const_value_spelling)
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
    })
}

fn concrete_monomorphizations(program: &HirProgram, module: &str, target: &str) -> Vec<String> {
    let mut found = BTreeSet::new();
    for function in program.functions.values() {
        if function.module != module {
            continue;
        }
        if let Some(body) = &function.body {
            collect_concrete_calls_block(body, target, &mut found);
        }
    }
    found.into_iter().collect()
}

fn collect_concrete_calls_block(block: &HirBlock, target: &str, found: &mut BTreeSet<String>) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { init, .. } => {
                if let Some(init) = init {
                    collect_concrete_calls_expr(init, target, found);
                }
            }
            HirStmtKind::Expr(expr) => collect_concrete_calls_expr(expr, target, found),
            HirStmtKind::Return(value) => {
                if let Some(value) = value {
                    collect_concrete_calls_expr(value, target, found);
                }
            }
            HirStmtKind::While { condition, body } => {
                collect_concrete_calls_expr(condition, target, found);
                collect_concrete_calls_block(body, target, found);
            }
            HirStmtKind::For { iter, body, .. } => {
                collect_concrete_calls_expr(iter, target, found);
                collect_concrete_calls_block(body, target, found);
            }
            HirStmtKind::Loop { body } => collect_concrete_calls_block(body, target, found),
            HirStmtKind::Break | HirStmtKind::Continue => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_concrete_calls_expr(tail, target, found);
    }
}

fn collect_concrete_calls_place(place: &HirPlace, target: &str, found: &mut BTreeSet<String>) {
    match place {
        HirPlace::Local(_) => {}
        HirPlace::Field { base, .. } => collect_concrete_calls_place(base, target, found),
        HirPlace::Index { base, index } => {
            collect_concrete_calls_place(base, target, found);
            collect_concrete_calls_expr(index, target, found);
        }
        HirPlace::Deref(expr) => collect_concrete_calls_expr(expr, target, found),
    }
}

fn collect_concrete_calls_expr(expr: &HirExpr, target: &str, found: &mut BTreeSet<String>) {
    match &expr.kind {
        HirExprKind::Call {
            target:
                CallTarget::Function {
                    id,
                    type_args,
                    const_args,
                },
            args,
        } => {
            if id == target
                && (!type_args.is_empty() || !const_args.is_empty())
                && type_args.iter().all(concrete_instantiation_ty)
            {
                found.insert(crate::hir::instantiation_suffix(type_args, const_args));
            }
            for arg in args {
                collect_concrete_calls_expr(arg, target, found);
            }
        }
        HirExprKind::Call { args, .. } => {
            for arg in args {
                collect_concrete_calls_expr(arg, target, found);
            }
        }
        HirExprKind::Array(items)
        | HirExprKind::StructLit { fields: items, .. }
        | HirExprKind::EnumCtor { fields: items, .. } => {
            for item in items {
                collect_concrete_calls_expr(item, target, found);
            }
        }
        HirExprKind::Field { base, .. } => collect_concrete_calls_expr(base, target, found),
        HirExprKind::Index { base, index } => {
            collect_concrete_calls_expr(base, target, found);
            collect_concrete_calls_expr(index, target, found);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr)
        | HirExprKind::Old(expr) => collect_concrete_calls_expr(expr, target, found),
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_concrete_calls_expr(lhs, target, found);
            collect_concrete_calls_expr(rhs, target, found);
        }
        HirExprKind::Assign {
            target: place,
            value,
            ..
        } => {
            collect_concrete_calls_place(place, target, found);
            collect_concrete_calls_expr(value, target, found);
        }
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_concrete_calls_expr(condition, target, found);
            collect_concrete_calls_block(then_block, target, found);
            if let Some(branch) = else_branch {
                collect_concrete_calls_expr(branch, target, found);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_concrete_calls_expr(scrutinee, target, found);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_concrete_calls_expr(guard, target, found);
                }
                collect_concrete_calls_expr(&arm.body, target, found);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            collect_concrete_calls_block(block, target, found)
        }
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                collect_concrete_calls_expr(&capture.source, target, found);
            }
        }
        HirExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                collect_concrete_calls_expr(start, target, found);
            }
            if let Some(end) = end {
                collect_concrete_calls_expr(end, target, found);
            }
        }
        HirExprKind::Int { .. }
        | HirExprKind::Float { .. }
        | HirExprKind::Bool(_)
        | HirExprKind::Char(_)
        | HirExprKind::Str(_)
        | HirExprKind::Unit
        | HirExprKind::SizeOf(_)
        | HirExprKind::Local(_)
        | HirExprKind::Const(_)
        | HirExprKind::FnRef { .. } => {}
    }
}

fn concrete_instantiation_ty(ty: &Ty) -> bool {
    match ty {
        Ty::Param(_)
        | Ty::Ctor { .. }
        | Ty::Assoc { .. }
        | Ty::Infer(_)
        | Ty::Error
        | Ty::Never => false,
        Ty::Struct(path) | Ty::Enum(path) => path.args.iter().all(concrete_instantiation_ty),
        Ty::Array(inner, _)
        | Ty::Slice(inner)
        | Ty::Ref { inner, .. }
        | Ty::Ptr(inner)
        | Ty::Rc(inner)
        | Ty::Gc(inner)
        | Ty::Task(inner)
        | Ty::Range(inner) => concrete_instantiation_ty(inner),
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            params.iter().all(concrete_instantiation_ty) && concrete_instantiation_ty(ret)
        }
        Ty::Apply { constructor, args } => {
            concrete_instantiation_ty(constructor) && args.iter().all(concrete_instantiation_ty)
        }
        Ty::Dyn(_) => true,
        _ => true,
    }
}

fn function_template_source(function: &HirFunction) -> Option<String> {
    if !function.attrs.iter().any(|attr| attr == "template") {
        return None;
    }
    let path = function.path.as_ref()?;
    let text = std::fs::read_to_string(path).ok()?;
    let start = function.span.start.min(text.len());
    let end = function.span.end.min(text.len());
    if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return None;
    }
    let mut source = text[start..end].trim_start();
    if source.starts_with("@template") {
        source = source
            .split_once('\n')
            .map(|(_, rest)| rest.trim_start())
            .unwrap_or("");
    }
    if !source.contains("fn ") {
        return None;
    }
    let exported = if source.starts_with("export ") {
        source.to_string()
    } else {
        format!("export {source}")
    };
    Some(exported)
}
