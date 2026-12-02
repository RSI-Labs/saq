//! Stable module interface metadata.

use crate::hir::*;
use crate::ty::{Ty, TypePath};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InterfaceTrait {
    pub name: String,
    #[serde(default)]
    pub generics: Vec<String>,
    #[serde(default)]
    pub supertraits: Vec<String>,
    #[serde(default)]
    pub associated_types: Vec<(String, Vec<String>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_type_params: Vec<(String, Vec<String>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_type_lifetimes: Vec<(String, Vec<String>)>,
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
                        _ => generic.name.clone(),
                    })
                    .collect(),
                lifetime_bounds: lifetime_bounds(&function.generics),
                higher_ranked_bounds: higher_ranked_bounds(program, &function.generics),
                trait_bounds: trait_bounds(program, &function.generics),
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
                        _ => generic.name.clone(),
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
            abi_version: 3,
        }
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
