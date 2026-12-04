//! Source-less binary module packages.
//!
//! A package may ship `.saq/bin/manifest.json`, interface JSON files and
//! precompiled object files. The consumer generates a declaration-only Saq
//! module from the interface, type-checks calls against it, and links the
//! original object instead of recompiling the module source.

use saq_common::ABI_VERSION;
use saq_semantic::interface::ModuleInterface;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const MANIFEST_PATH: &str = ".saq/bin/manifest.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BinaryManifest {
    pub abi_version: u32,
    pub compiler_version: String,
    pub target: String,
    pub optimization: String,
    pub modules: Vec<BinaryModuleEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BinaryModuleEntry {
    pub module: String,
    pub interface: String,
    pub object: String,
}

#[derive(Clone, Debug)]
pub struct BinaryModule {
    pub module: String,
    pub interface: ModuleInterface,
    pub interface_path: PathBuf,
    pub object: PathBuf,
    pub target: String,
    pub optimization: String,
    pub compiler_version: String,
}

/// Load and validate a binary package rooted at `root`.
///
/// Returns `Ok(None)` when the package has no binary manifest. Invalid ABI
/// metadata is rejected before any consumer source is type-checked.
pub fn load(root: &Path) -> Result<Option<(BinaryManifest, Vec<BinaryModule>)>, String> {
    let manifest_path = root.join(MANIFEST_PATH);
    if !manifest_path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("cannot read {}: {error}", manifest_path.display()))?;
    let manifest: BinaryManifest = serde_json::from_str(&text)
        .map_err(|error| format!("invalid {}: {error}", manifest_path.display()))?;
    if manifest.abi_version != ABI_VERSION {
        return Err(format!(
            "binary package ABI version {} does not match compiler ABI {}",
            manifest.abi_version, ABI_VERSION
        ));
    }
    if manifest.modules.is_empty() {
        return Err("binary package contains no modules".into());
    }
    let bin_root = manifest_path
        .parent()
        .expect("manifest has a parent directory");
    let mut modules = Vec::new();
    for entry in &manifest.modules {
        let interface_path = bin_root.join(&entry.interface);
        let object_path = bin_root.join(&entry.object);
        if !interface_path.is_file() {
            return Err(format!(
                "binary module `{}` interface is missing: {}",
                entry.module,
                interface_path.display()
            ));
        }
        if !object_path.is_file() {
            return Err(format!(
                "binary module `{}` object is missing: {}",
                entry.module,
                object_path.display()
            ));
        }
        let interface_text = fs::read_to_string(&interface_path)
            .map_err(|error| format!("cannot read {}: {error}", interface_path.display()))?;
        let interface: ModuleInterface = serde_json::from_str(&interface_text)
            .map_err(|error| format!("invalid {}: {error}", interface_path.display()))?;
        if interface.module != entry.module {
            return Err(format!(
                "binary module mismatch: manifest says `{}`, interface says `{}`",
                entry.module, interface.module
            ));
        }
        if interface.abi_version != ABI_VERSION {
            return Err(format!(
                "binary module `{}` interface ABI version {} does not match compiler ABI {}",
                entry.module, interface.abi_version, ABI_VERSION
            ));
        }
        modules.push(BinaryModule {
            module: entry.module.clone(),
            interface,
            interface_path,
            object: object_path,
            target: manifest.target.clone(),
            optimization: manifest.optimization.clone(),
            compiler_version: manifest.compiler_version.clone(),
        });
    }
    Ok(Some((manifest, modules)))
}

/// Generate a declaration-only Saq module from an interface. Function IDs and
/// therefore `saq_f_<hash>` symbols match the defining module, so calls resolve
/// to the precompiled object's symbols without source.

struct GenericParameterSpec<'a> {
    owner: &'a str,
    name: &'a str,
    generics: &'a [String],
    const_params: &'a [String],
    constructor_params: &'a [(String, usize)],
    lifetime_bounds: &'a [(String, String)],
    trait_bounds: &'a [(String, Vec<String>, String)],
    higher_ranked_bounds: &'a [(String, Vec<String>, String)],
}

fn render_generic_parameters(spec: GenericParameterSpec<'_>) -> Result<String, String> {
    let mut parameters = Vec::new();
    for generic in spec.generics {
        if let Some(lifetime) = generic.strip_prefix('\'') {
            let bounds = spec
                .lifetime_bounds
                .iter()
                .filter(|(name, _)| name == lifetime)
                .map(|(_, bound)| format!("'{bound}"))
                .collect::<Vec<_>>();
            if bounds.is_empty() {
                parameters.push(generic.clone());
            } else {
                parameters.push(format!("'{lifetime}: {}", bounds.join(" + ")));
            }
        } else if let Some((_, arity)) = spec
            .constructor_params
            .iter()
            .find(|(name, _)| name == generic)
        {
            if *arity == 0 {
                return Err(format!(
                    "binary {} `{}` has zero-arity constructor `{generic}`",
                    spec.owner, spec.name
                ));
            }
            parameters.push(format!("{generic}<{}>", vec!["_"; *arity].join(", ")));
        } else if spec.const_params.iter().any(|name| name == generic) {
            parameters.push(format!("const {generic}: usize"));
        } else {
            let mut bounds = spec
                .trait_bounds
                .iter()
                .filter(|(param, _, _)| param == generic)
                .map(|(_, _, trait_name)| trait_name.clone())
                .collect::<Vec<_>>();
            bounds.extend(
                spec.higher_ranked_bounds
                    .iter()
                    .filter(|(param, _, _)| param == generic)
                    .map(|(_, binders, trait_name)| {
                        format!(
                            "for<{}> {trait_name}",
                            binders
                                .iter()
                                .map(|binder| format!("'{binder}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }),
            );
            if bounds.is_empty() {
                parameters.push(generic.clone());
            } else {
                parameters.push(format!("{generic}: {}", bounds.join(" + ")));
            }
        }
    }
    Ok(if parameters.is_empty() {
        String::new()
    } else {
        format!("<{}>", parameters.join(", "))
    })
}

pub fn stub_source(interface: &ModuleInterface) -> Result<String, String> {
    let mut source = format!("module {};\n", interface.module);
    for trait_def in &interface.traits {
        let generics = if trait_def.generics.is_empty() {
            String::new()
        } else {
            format!("<{}>", trait_def.generics.join(", "))
        };
        let supertraits = if trait_def.supertraits.is_empty() {
            String::new()
        } else {
            format!(": {}", trait_def.supertraits.join(" + "))
        };
        source.push_str(&format!(
            "export trait {}{generics}{supertraits} {{\n",
            trait_def.name
        ));
        for (name, bounds) in &trait_def.associated_types {
            let params = trait_def
                .associated_type_params
                .iter()
                .find(|(associated, _)| associated == name)
                .map(|(_, params)| params.clone())
                .unwrap_or_default();
            let lifetimes = trait_def
                .associated_type_lifetimes
                .iter()
                .find(|(associated, _)| associated == name)
                .map(|(_, lifetimes)| lifetimes.clone())
                .unwrap_or_default();
            let consts = trait_def
                .associated_type_consts
                .iter()
                .find(|(associated, _)| associated == name)
                .map(|(_, consts)| consts.clone())
                .unwrap_or_default();
            let constructors = trait_def
                .associated_type_constructors
                .iter()
                .find(|(associated, _)| associated == name)
                .map(|(_, constructors)| constructors.clone())
                .unwrap_or_default();
            let mut parameters = Vec::new();
            parameters.extend(lifetimes.iter().map(|lifetime| format!("'{lifetime}")));
            parameters.extend(params.iter().cloned());
            parameters.extend(consts.iter().map(|name| format!("const {name}: usize")));
            for (constructor, arity) in &constructors {
                if *arity == 0 {
                    return Err(format!(
                        "binary trait `{}` associated type `{name}` has zero-arity constructor `{constructor}`",
                        trait_def.name
                    ));
                }
                parameters.push(format!("{constructor}<{}>", vec!["_"; *arity].join(", ")));
            }
            let parameters = if parameters.is_empty() {
                String::new()
            } else {
                format!("<{}>", parameters.join(", "))
            };
            let bounds = if bounds.is_empty() {
                String::new()
            } else {
                format!(": {}", bounds.join(" + "))
            };
            source.push_str(&format!("    type {name}{parameters}{bounds};\n"));
        }
        for (method, params, ret, effects) in &trait_def.methods {
            let params = params
                .iter()
                .enumerate()
                .map(|(index, ty)| format!("p{index}: {ty}"))
                .collect::<Vec<_>>()
                .join(", ");
            let effects = if effects.is_empty() {
                "pure".to_string()
            } else {
                format!("[{}]", effects.join(", "))
            };
            source.push_str(&format!(
                "    fn {method}({params}) -> {ret} effect {effects};\n"
            ));
        }
        source.push_str("}\n");
    }
    for constant in &interface.consts {
        if constant.value.is_empty() {
            return Err(format!(
                "binary const `{}` has no serializable value",
                constant.name
            ));
        }
        source.push_str(&format!(
            "export const {}: {} = {};\n",
            constant.name, constant.ty, constant.value
        ));
    }
    for structure in &interface.structs {
        if structure.abi == "resilient" && !structure.opaque {
            return Err(format!(
                "binary struct `{}` is resilient without explicit accessor ABI; use `@abi(frozen)` or `@abi(resilient)`",
                structure.name
            ));
        }
        if structure.opaque
            && structure.generics.is_empty()
            && structure
                .fields
                .iter()
                .any(|(_, ty)| !is_known_accessor_type(ty, interface))
        {
            return Err(format!(
                "binary struct `{}` has a field type without a scalar accessor ABI",
                structure.name
            ));
        }
        if structure.opaque {
            source.push_str("@abi(resilient)\n");
            for instantiation in &structure.accessor_monomorphizations {
                if instantiation.contains('"') || instantiation.contains('\n') {
                    return Err(format!(
                        "binary struct `{}` has an invalid accessor monomorphization spelling",
                        structure.name
                    ));
                }
                source.push_str(&format!(
                    "@accessor_monomorphization(\"{instantiation}\")\n"
                ));
            }
        } else if structure.abi == "frozen" {
            source.push_str("@abi(frozen)\n");
        }
        let generics = render_generic_parameters(GenericParameterSpec {
            owner: "struct",
            name: &structure.name,
            generics: &structure.generics,
            const_params: &structure.const_params,
            constructor_params: &structure.constructor_params,
            lifetime_bounds: &structure.lifetime_bounds,
            trait_bounds: &structure.trait_bounds,
            higher_ranked_bounds: &structure.higher_ranked_bounds,
        })?;
        source.push_str(&format!("export struct {}{generics} {{", structure.name));
        for (field, ty) in &structure.fields {
            source.push_str(&format!(" {field}: {ty};"));
        }
        source.push_str(" }\n");
    }
    for enumeration in &interface.enums {
        let generics = render_generic_parameters(GenericParameterSpec {
            owner: "enum",
            name: &enumeration.name,
            generics: &enumeration.generics,
            const_params: &enumeration.const_params,
            constructor_params: &enumeration.constructor_params,
            lifetime_bounds: &enumeration.lifetime_bounds,
            trait_bounds: &enumeration.trait_bounds,
            higher_ranked_bounds: &enumeration.higher_ranked_bounds,
        })?;
        source.push_str(&format!("export enum {}{generics} {{\n", enumeration.name));
        for (variant, fields) in &enumeration.variants {
            if fields.is_empty() {
                source.push_str(&format!("    {variant},\n"));
                continue;
            }
            let tuple = fields.iter().all(|(name, _)| name.parse::<usize>().is_ok());
            let struct_fields = fields
                .iter()
                .all(|(name, _)| name.parse::<usize>().is_err());
            if tuple {
                source.push_str(&format!(
                    "    {variant}({}),\n",
                    fields
                        .iter()
                        .map(|(_, ty)| ty.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            } else if struct_fields {
                source.push_str(&format!("    {variant} {{ "));
                for (name, ty) in fields {
                    source.push_str(&format!("{name}: {ty}; "));
                }
                source.push_str("},\n");
            } else {
                return Err(format!(
                    "binary enum `{}` variant `{variant}` mixes tuple and struct fields",
                    enumeration.name
                ));
            }
        }
        source.push_str("}\n");
    }
    for function in &interface.functions {
        if let Some(template) = &function.template_source {
            source.push_str(template);
            source.push('\n');
            continue;
        }
        let runtime_generic = function
            .generics
            .iter()
            .any(|generic| !generic.starts_with('\''));
        if runtime_generic && (function.erased_compatible && function.erased_symbol.is_none()) {
            return Err(format!(
                "binary generic function `{}` claims the erased ABI without an erased symbol",
                function.name
            ));
        }
        for instantiation in &function.monomorphizations {
            if instantiation.contains('"') || instantiation.contains('\n') {
                return Err(format!(
                    "binary generic function `{}` has an invalid monomorphization spelling",
                    function.name
                ));
            }
        }
        if function.is_async {
            return Err(format!(
                "binary async function `{}` is not supported yet",
                function.name
            ));
        }
        if function.abi.is_some() {
            return Err(format!(
                "binary function `{}` uses an explicit ABI, which is not supported yet",
                function.name
            ));
        }
        let params = function
            .params
            .iter()
            .enumerate()
            .map(|(index, ty)| format!("p{index}: {ty}"))
            .collect::<Vec<_>>()
            .join(", ");
        let effects = if function.effects.is_empty() {
            "pure".to_string()
        } else {
            format!("[{}]", function.effects.join(", "))
        };
        let unsafe_prefix = if function.is_unsafe { "unsafe " } else { "" };
        let generics = if function.generics.is_empty() {
            String::new()
        } else {
            let mut bounds: std::collections::BTreeMap<&str, Vec<&str>> =
                std::collections::BTreeMap::new();
            for (param, _, trait_name) in &function.trait_bounds {
                bounds.entry(param.as_str()).or_default().push(trait_name);
            }
            let rendered = function
                .generics
                .iter()
                .map(|name| match bounds.get(name.as_str()) {
                    Some(traits) if !traits.is_empty() => {
                        format!("{name}: {}", traits.join(" + "))
                    }
                    _ => name.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("<{rendered}>")
        };
        if runtime_generic {
            if function.erased_compatible && function.erased_symbol.is_some() {
                source.push_str("@erased\n");
            } else {
                source.push_str("@monomorphization_abi\n");
                for instantiation in &function.monomorphizations {
                    source.push_str(&format!("@monomorphization(\"{instantiation}\")\n"));
                }
            }
        }
        source.push_str(&format!(
            "export {unsafe_prefix}fn {}{generics}({params}) -> {} effect {effects};\n",
            function.name, function.ret
        ));
    }
    Ok(source)
}

fn is_known_accessor_type(ty: &str, interface: &ModuleInterface) -> bool {
    is_scalar_accessor_type(ty)
        || interface.structs.iter().any(|structure| {
            ty == structure.name || ty.starts_with(&format!("{}<", structure.name))
        })
        || interface.enums.iter().any(|enumeration| {
            ty == enumeration.name || ty.starts_with(&format!("{}<", enumeration.name))
        })
}

fn is_scalar_accessor_type(ty: &str) -> bool {
    matches!(
        ty,
        "bool"
            | "string"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "char"
            | "f32"
            | "f64"
    ) || ty.starts_with('*')
        || ty.starts_with('&')
        || ty.starts_with('[')
        || ty.starts_with("fn(")
}
