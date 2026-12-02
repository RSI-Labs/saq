//! Stable module interface metadata.

use crate::hir::*;
use crate::ty::{Lifetime, Ty, TypePath};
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceFunction {
    pub name: String,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erased_symbol: Option<String>,
    #[serde(default)]
    pub erased_compatible: bool,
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
    pub higher_ranked_params: Vec<(usize, usize)>,
    pub contract: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceStruct {
    pub name: String,
    pub fields: Vec<(String, String)>,
    pub generics: Vec<String>,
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
    pub methods: Vec<(String, Vec<String>, String, Vec<String>)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceConst {
    pub name: String,
    pub ty: String,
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

fn collect_ty_lifetimes(ty: &Ty, out: &mut BTreeSet<String>) {
    match ty {
        Ty::Ref {
            lifetime, inner, ..
        } => {
            add_lifetime(lifetime, out);
            collect_ty_lifetimes(inner, out);
        }
        Ty::Struct(path) | Ty::Enum(path) => {
            for lifetime in &path.lifetimes {
                add_lifetime(lifetime, out);
            }
            for arg in &path.args {
                collect_ty_lifetimes(arg, out);
            }
        }
        Ty::Array(element, _)
        | Ty::Slice(element)
        | Ty::Ptr(element)
        | Ty::Rc(element)
        | Ty::Gc(element)
        | Ty::Task(element)
        | Ty::Range(element) => collect_ty_lifetimes(element, out),
        Ty::Fn {
            binders,
            params,
            ret,
        } => {
            for binder in binders {
                add_lifetime(binder, out);
            }
            for param in params {
                collect_ty_lifetimes(param, out);
            }
            collect_ty_lifetimes(ret, out);
        }
        Ty::Closure { params, ret } => {
            for param in params {
                collect_ty_lifetimes(param, out);
            }
            collect_ty_lifetimes(ret, out);
        }
        Ty::Dyn(traits) => {
            for dynamic_trait in traits {
                for lifetime in &dynamic_trait.lifetimes {
                    add_lifetime(lifetime, out);
                }
            }
        }
        Ty::Assoc {
            base,
            args,
            lifetimes,
            ..
        } => {
            collect_ty_lifetimes(base, out);
            for lifetime in lifetimes {
                add_lifetime(lifetime, out);
            }
            for arg in args {
                collect_ty_lifetimes(arg, out);
            }
        }
        _ => {}
    }
}

fn ty_lifetimes(ty: &Ty) -> Vec<String> {
    let mut lifetimes = BTreeSet::new();
    collect_ty_lifetimes(ty, &mut lifetimes);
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

fn function_return_from_params(
    function: &HirFunction,
    param_lifetimes: &[Vec<String>],
) -> Vec<(String, Vec<usize>)> {
    let bounds = lifetime_bounds(&function.generics);
    ty_lifetimes(&function.ret)
        .into_iter()
        .filter(|lifetime| lifetime != "'static")
        .map(|lifetime| {
            let sources = param_lifetimes
                .iter()
                .enumerate()
                .filter(|(_, lifetimes)| {
                    lifetimes.contains(&lifetime)
                        || lifetimes
                            .iter()
                            .any(|actual| lifetime_outlives(&bounds, actual, &lifetime))
                })
                .map(|(index, _)| index)
                .collect();
            (lifetime, sources)
        })
        .collect()
}

impl ModuleInterface {
    pub fn from_program(program: &HirProgram, module: &str) -> Self {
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
                param_lifetimes: function
                    .params
                    .iter()
                    .map(|param| ty_lifetimes(&param.ty))
                    .collect::<Vec<_>>(),
                return_lifetimes: ty_lifetimes(&function.ret),
                return_from_params: function_return_from_params(
                    function,
                    &function
                        .params
                        .iter()
                        .map(|param| ty_lifetimes(&param.ty))
                        .collect::<Vec<_>>(),
                ),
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
                lifetime_bounds: lifetime_bounds(&structure.generics),
                higher_ranked_bounds: higher_ranked_bounds(program, &structure.generics),
                trait_bounds: trait_bounds(program, &structure.generics),
                field_lifetimes: structure
                    .fields
                    .iter()
                    .map(|field| ty_lifetimes(&field.ty))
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
                                .map(|field| ty_lifetimes(&field.ty))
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
            abi_version: 8,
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
        }
        errors
    }

    /// Validate a call using the actual argument/result types, including
    /// elided lifetimes and higher-ranked callback binders.
    pub fn check_call_lifetimes_with_types(
        &self,
        function: &InterfaceFunction,
        argument_types: &[Ty],
        result_type: &Ty,
    ) -> Result<(), String> {
        let result_lifetimes = ty_lifetimes(result_type);
        for lifetime in &function.return_lifetimes {
            let Some((_, sources)) = function
                .return_from_params
                .iter()
                .find(|(formal, _)| formal == lifetime)
            else {
                return Err(format!(
                    "callee return lifetime `{lifetime}` has no source entry"
                ));
            };
            if sources.is_empty() {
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
                let actual = ty_lifetimes(argument);
                if actual.is_empty() || actual.iter().any(|value| value == "_") {
                    if !ty_contains_reference(argument) {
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
                        || lifetime_outlives(&function.lifetime_bounds, value, lifetime)
                }) {
                    return Err(format!(
                        "callee return lifetime `{lifetime}` is not carried by argument {source}"
                    ));
                }
            }
            if !result_lifetimes.is_empty()
                && !result_lifetimes.iter().any(|value| {
                    value == lifetime
                        || value == "_"
                        || value == "'static"
                        || lifetime_outlives(&function.lifetime_bounds, value, lifetime)
                })
            {
                return Err(format!(
                    "callee result does not expose return lifetime `{lifetime}`"
                ));
            }
        }
        for (index, expected) in &function.higher_ranked_params {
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
        let mut map = BTreeMap::new();
        map.insert("interface", self.to_json());
        saq_common::hash_bytes(self.to_json().as_bytes())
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
            walk_lifetime_block(body, function, interfaces, &mut diagnostics);
        }
    }
    diagnostics
}

fn walk_lifetime_block(
    block: &HirBlock,
    caller: &HirFunction,
    interfaces: &BTreeMap<String, ModuleInterface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { init, .. } => {
                if let Some(init) = init {
                    walk_lifetime_expr(init, caller, interfaces, diagnostics);
                }
            }
            HirStmtKind::Expr(expr) => walk_lifetime_expr(expr, caller, interfaces, diagnostics),
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    walk_lifetime_expr(expr, caller, interfaces, diagnostics);
                }
            }
            HirStmtKind::While { condition, body } => {
                walk_lifetime_expr(condition, caller, interfaces, diagnostics);
                walk_lifetime_block(body, caller, interfaces, diagnostics);
            }
            HirStmtKind::For { iter, body, .. } => {
                walk_lifetime_expr(iter, caller, interfaces, diagnostics);
                walk_lifetime_block(body, caller, interfaces, diagnostics);
            }
            HirStmtKind::Loop { body } => {
                walk_lifetime_block(body, caller, interfaces, diagnostics)
            }
            HirStmtKind::Break | HirStmtKind::Continue => {}
        }
    }
    if let Some(tail) = &block.tail {
        walk_lifetime_expr(tail, caller, interfaces, diagnostics);
    }
}

fn walk_lifetime_place(
    place: &HirPlace,
    caller: &HirFunction,
    interfaces: &BTreeMap<String, ModuleInterface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match place {
        HirPlace::Local(_) => {}
        HirPlace::Field { base, .. } => walk_lifetime_place(base, caller, interfaces, diagnostics),
        HirPlace::Index { base, index } => {
            walk_lifetime_place(base, caller, interfaces, diagnostics);
            walk_lifetime_expr(index, caller, interfaces, diagnostics);
        }
        HirPlace::Deref(expr) => walk_lifetime_expr(expr, caller, interfaces, diagnostics),
    }
}

fn walk_lifetime_expr(
    expr: &HirExpr,
    caller: &HirFunction,
    interfaces: &BTreeMap<String, ModuleInterface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match &expr.kind {
        HirExprKind::Call { target, args } => {
            if let CallTarget::Function { id, .. } = target {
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
                            if let Err(message) = interface
                                .check_call_lifetimes_with_types(signature, &arguments, &expr.ty)
                            {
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
            for arg in args {
                walk_lifetime_expr(arg, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Array(items)
        | HirExprKind::StructLit { fields: items, .. }
        | HirExprKind::EnumCtor { fields: items, .. } => {
            for item in items {
                walk_lifetime_expr(item, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Field { base, .. } => {
            walk_lifetime_expr(base, caller, interfaces, diagnostics)
        }
        HirExprKind::Index { base, index } => {
            walk_lifetime_expr(base, caller, interfaces, diagnostics);
            walk_lifetime_expr(index, caller, interfaces, diagnostics);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr)
        | HirExprKind::Old(expr) => walk_lifetime_expr(expr, caller, interfaces, diagnostics),
        HirExprKind::Binary { lhs, rhs, .. } => {
            walk_lifetime_expr(lhs, caller, interfaces, diagnostics);
            walk_lifetime_expr(rhs, caller, interfaces, diagnostics);
        }
        HirExprKind::Assign { target, value, .. } => {
            walk_lifetime_place(target, caller, interfaces, diagnostics);
            walk_lifetime_expr(value, caller, interfaces, diagnostics);
        }
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            walk_lifetime_expr(condition, caller, interfaces, diagnostics);
            walk_lifetime_block(then_block, caller, interfaces, diagnostics);
            if let Some(branch) = else_branch {
                walk_lifetime_expr(branch, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            walk_lifetime_expr(scrutinee, caller, interfaces, diagnostics);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    walk_lifetime_expr(guard, caller, interfaces, diagnostics);
                }
                walk_lifetime_expr(&arm.body, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            walk_lifetime_block(block, caller, interfaces, diagnostics)
        }
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                walk_lifetime_expr(&capture.source, caller, interfaces, diagnostics);
            }
        }
        HirExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                walk_lifetime_expr(start, caller, interfaces, diagnostics);
            }
            if let Some(end) = end {
                walk_lifetime_expr(end, caller, interfaces, diagnostics);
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
