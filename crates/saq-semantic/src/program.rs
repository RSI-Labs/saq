//! Module collection, name scopes and signature resolution.

use crate::hir::*;
use crate::ty::{ArraySize, Subst, Ty, TypePath};
use saq_ast::*;
use saq_common::{Diagnostic, Span};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub struct ImportBinding {
    pub module: String,
    pub alias: String,
    pub span: Span,
}

#[derive(Clone, Debug, Default)]
pub struct ModuleScope {
    pub imports: Vec<ImportBinding>,
    pub types: BTreeSet<String>,
    pub functions: BTreeSet<String>,
    pub consts: BTreeSet<String>,
    pub traits: BTreeSet<String>,
}

impl ModuleScope {
    pub fn import_for(&self, alias: &str) -> Option<&ImportBinding> {
        self.imports.iter().find(|import| import.alias == alias)
    }

    pub fn imports_module(&self, module: &str) -> bool {
        self.imports.iter().any(|import| import.module == module)
    }
}

#[derive(Clone, Debug)]
pub struct FnEntry {
    pub id: FunctionId,
    pub module: String,
    pub decl: FnDecl,
    /// `None` for module-level functions, `Some` for impl methods.
    pub impl_index: Option<usize>,
    pub self_ty: Option<Ty>,
    pub generics: Vec<GenericInfo>,
    pub trait_id: Option<TraitId>,
}

#[derive(Clone, Debug, Default)]
pub struct ProgramContext {
    pub modules: BTreeMap<String, Module>,
    pub scopes: BTreeMap<String, ModuleScope>,
    pub structs: BTreeMap<StructId, StructDecl>,
    pub struct_modules: BTreeMap<StructId, String>,
    pub enums: BTreeMap<EnumId, EnumDecl>,
    pub enum_modules: BTreeMap<EnumId, String>,
    pub traits: BTreeMap<TraitId, TraitDecl>,
    pub trait_modules: BTreeMap<TraitId, String>,
    pub aliases: BTreeMap<(String, String), TypeAliasDecl>,
    pub consts: BTreeMap<ConstId, ConstDecl>,
    pub const_modules: BTreeMap<ConstId, String>,
    pub fn_entries: BTreeMap<FunctionId, FnEntry>,
    pub module_functions: BTreeMap<(String, String), FunctionId>,
    pub impls: Vec<ImplDecl>,
    pub impl_modules: Vec<String>,
    pub hir: HirProgram,
    pub diagnostics: Vec<Diagnostic>,
    pub entry: Option<FunctionId>,
    pub duplicate_modules: BTreeSet<String>,
    pub next_synthetic: usize,
    type_bounds: BTreeMap<String, Vec<TraitId>>,
    type_generic_kinds: BTreeMap<String, GenericKind>,
}

impl ProgramContext {
    pub fn build(modules: Vec<Module>) -> Self {
        let mut context = ProgramContext::default();
        context.collect_modules(modules);
        context.collect_items();
        context.build_scopes();
        context.build_skeleton();
        context.find_entry();
        context
    }

    pub fn diagnostics_mut(&mut self) -> &mut Vec<Diagnostic> {
        &mut self.diagnostics
    }

    fn error(&mut self, code: &str, message: impl Into<String>, span: Span) {
        self.diagnostics
            .push(Diagnostic::error(code, message).at(span));
    }

    fn collect_modules(&mut self, modules: Vec<Module>) {
        for module in modules {
            let name = module.name.display();
            if self.modules.contains_key(&name) {
                self.duplicate_modules.insert(name.clone());
                self.diagnostics.push(
                    Diagnostic::error("S001", format!("duplicate module `{name}`"))
                        .at(module.name.span),
                );
                continue;
            }
            if let Some(policy) = &module.effect_policy {
                self.hir
                    .effect_policies
                    .insert(name.clone(), policy.clone());
            }
            self.modules.insert(name, module);
        }
        self.hir.modules = self.modules.keys().cloned().collect();
    }

    fn collect_items(&mut self) {
        let module_names: Vec<String> = self.modules.keys().cloned().collect();
        for module_name in module_names {
            let module = self.modules.get(&module_name).expect("module").clone();
            for item in &module.items {
                match item {
                    Item::Import(_) => {}
                    Item::Const(decl) => {
                        let id = format!("{module_name}::{}", decl.name);
                        if self.consts.contains_key(&id) {
                            self.error(
                                "S002",
                                format!(
                                    "duplicate constant `{}` in module `{module_name}`",
                                    decl.name
                                ),
                                decl.span,
                            );
                        } else {
                            self.consts.insert(id.clone(), decl.clone());
                            self.const_modules.insert(id, module_name.clone());
                        }
                    }
                    Item::Struct(decl) => {
                        let id = format!("{module_name}::{}", decl.name);
                        if self.structs.contains_key(&id) || self.enums.contains_key(&id) {
                            self.error(
                                "S003",
                                format!("duplicate type `{}` in module `{module_name}`", decl.name),
                                decl.span,
                            );
                        } else {
                            self.structs.insert(id.clone(), decl.clone());
                            self.struct_modules.insert(id, module_name.clone());
                        }
                    }
                    Item::Enum(decl) => {
                        let id = format!("{module_name}::{}", decl.name);
                        if self.structs.contains_key(&id) || self.enums.contains_key(&id) {
                            self.error(
                                "S004",
                                format!("duplicate type `{}` in module `{module_name}`", decl.name),
                                decl.span,
                            );
                        } else {
                            self.enums.insert(id.clone(), decl.clone());
                            self.enum_modules.insert(id, module_name.clone());
                        }
                    }
                    Item::Trait(decl) => {
                        let id = format!("{module_name}::{}", decl.name);
                        if self.traits.contains_key(&id) {
                            self.error(
                                "S005",
                                format!(
                                    "duplicate trait `{}` in module `{module_name}`",
                                    decl.name
                                ),
                                decl.span,
                            );
                        } else {
                            self.traits.insert(id.clone(), decl.clone());
                            self.trait_modules.insert(id, module_name.clone());
                        }
                    }
                    Item::TypeAlias(decl) => {
                        let key = (module_name.clone(), decl.name.clone());
                        if self.aliases.contains_key(&key) {
                            self.error(
                                "S006",
                                format!("duplicate type alias `{}`", decl.name),
                                decl.span,
                            );
                        } else {
                            self.aliases.insert(key, decl.clone());
                        }
                    }
                    Item::Fn(decl) => {
                        let id = format!("{module_name}::{}", decl.name);
                        if self.fn_entries.contains_key(&id) {
                            self.error(
                                "S007",
                                format!(
                                    "duplicate function `{}` in module `{module_name}`",
                                    decl.name
                                ),
                                decl.span,
                            );
                        } else {
                            self.fn_entries.insert(
                                id.clone(),
                                FnEntry {
                                    id: id.clone(),
                                    module: module_name.clone(),
                                    decl: decl.clone(),
                                    impl_index: None,
                                    self_ty: None,
                                    generics: Vec::new(),
                                    trait_id: None,
                                },
                            );
                            self.module_functions
                                .insert((module_name.clone(), decl.name.clone()), id);
                        }
                    }
                    Item::Extern(block) => {
                        for decl in &block.functions {
                            let id = format!("{module_name}::{}", decl.name);
                            if self.fn_entries.contains_key(&id) {
                                self.error(
                                    "S008",
                                    format!("duplicate symbol `{}`", decl.name),
                                    decl.span,
                                );
                            } else {
                                self.fn_entries.insert(
                                    id.clone(),
                                    FnEntry {
                                        id: id.clone(),
                                        module: module_name.clone(),
                                        decl: decl.clone(),
                                        impl_index: None,
                                        self_ty: None,
                                        generics: Vec::new(),
                                        trait_id: None,
                                    },
                                );
                                self.module_functions
                                    .insert((module_name.clone(), decl.name.clone()), id);
                            }
                        }
                    }
                    Item::Impl(decl) => {
                        self.impls.push(decl.clone());
                        self.impl_modules.push(module_name.clone());
                    }
                }
            }
        }

        // Impl methods need unique function ids. Use the declaration order to
        // make ids deterministic.
        let impls = self.impls.clone();
        let impl_modules = self.impl_modules.clone();
        for (index, (decl, module_name)) in impls.iter().zip(&impl_modules).enumerate() {
            let self_key = match &decl.self_ty.kind {
                TypeKind::Named { path, .. } => path.last().to_string(),
                other => format!("impl{index}_{other:?}"),
            };
            for method in &decl.methods {
                let id = format!("{module_name}::impl{index}::{self_key}::{}", method.name);
                if self.fn_entries.contains_key(&id) {
                    self.error(
                        "S009",
                        format!("duplicate impl method `{}`", method.name),
                        method.span,
                    );
                    continue;
                }
                self.fn_entries.insert(
                    id.clone(),
                    FnEntry {
                        id,
                        module: module_name.clone(),
                        decl: method.clone(),
                        impl_index: Some(index),
                        self_ty: None,
                        generics: Vec::new(),
                        trait_id: None,
                    },
                );
            }
        }
    }

    fn build_scopes(&mut self) {
        let module_names: Vec<String> = self.modules.keys().cloned().collect();
        for module_name in module_names {
            let module = self.modules.get(&module_name).expect("module").clone();
            let mut scope = ModuleScope::default();
            for item in &module.items {
                match item {
                    Item::Import(import) => {
                        let alias = import
                            .alias
                            .clone()
                            .unwrap_or_else(|| import.path.last().to_string());
                        if scope.import_for(&alias).is_some() {
                            self.error(
                                "S010",
                                format!("duplicate import alias `{alias}`"),
                                import.span,
                            );
                        }
                        if let Some(existing) = scope.import_for(&alias) {
                            if existing.module != import.path.display() {
                                // Already reported; keep the first.
                            }
                        }
                        let target = import.path.display();
                        if !self.modules.contains_key(&target) {
                            self.error(
                                "S011",
                                format!("imported module `{target}` was not found"),
                                import.path.span,
                            );
                        }
                        scope.imports.push(ImportBinding {
                            module: target,
                            alias,
                            span: import.span,
                        });
                    }
                    Item::Struct(decl) => {
                        if !scope.types.insert(decl.name.clone()) {
                            self.error(
                                "S012",
                                format!("duplicate type `{}`", decl.name),
                                decl.span,
                            );
                        }
                    }
                    Item::Enum(decl) => {
                        if !scope.types.insert(decl.name.clone()) {
                            self.error(
                                "S013",
                                format!("duplicate type `{}`", decl.name),
                                decl.span,
                            );
                        }
                    }
                    Item::TypeAlias(decl) => {
                        if !scope.types.insert(decl.name.clone()) {
                            self.error(
                                "S014",
                                format!("duplicate type `{}`", decl.name),
                                decl.span,
                            );
                        }
                    }
                    Item::Trait(decl) => {
                        scope.traits.insert(decl.name.clone());
                    }
                    Item::Const(decl) => {
                        scope.consts.insert(decl.name.clone());
                    }
                    Item::Fn(decl) => {
                        scope.functions.insert(decl.name.clone());
                    }
                    Item::Extern(block) => {
                        for decl in &block.functions {
                            scope.functions.insert(decl.name.clone());
                        }
                    }
                    Item::Impl(_) => {}
                }
            }
            // Impl methods are in scope for method lookup but not as free
            // functions.
            self.scopes.insert(module_name, scope);
        }
    }

    fn build_skeleton(&mut self) {
        let structs = self.structs.clone();
        for (id, decl) in structs {
            let module = self.struct_modules.get(&id).cloned().unwrap_or_default();
            let generics = self.resolve_generics(&module, &decl.generics, None);
            let generic_names = generic_names(&generics);
            let saved_bounds = std::mem::take(&mut self.type_bounds);
            let saved_kinds = std::mem::take(&mut self.type_generic_kinds);
            self.set_type_context(&generics, None);
            let fields = decl
                .fields
                .iter()
                .map(|field| HirField {
                    name: field.name.clone(),
                    ty: self.resolve_type_checked(&module, &field.ty, &generic_names, None),
                    span: field.span,
                })
                .collect();
            self.type_bounds = saved_bounds;
            self.type_generic_kinds = saved_kinds;
            let abi = struct_abi_policy(&decl.attrs).unwrap_or_else(|message| {
                self.error("S059", message, decl.span);
                StructAbi::Resilient
            });
            let explicit_resilient = decl.attrs.iter().any(|attr| {
                attr.name == "abi" && attr.args.first().map(String::as_str) == Some("resilient")
            });
            self.hir.structs.insert(
                id.clone(),
                HirStruct {
                    id,
                    module,
                    name: decl.name.clone(),
                    abi,
                    explicit_resilient,
                    accessor_monomorphizations: decl
                        .attrs
                        .iter()
                        .filter(|attr| attr.name == "accessor_monomorphization")
                        .flat_map(|attr| attr.args.iter().cloned())
                        .collect(),
                    generics,
                    fields,
                    invariants: Vec::new(),
                    invariant_self: 0,
                    span: decl.span,
                },
            );
        }

        let enums = self.enums.clone();
        for (id, decl) in enums {
            let module = self.enum_modules.get(&id).cloned().unwrap_or_default();
            let generics = self.resolve_generics(&module, &decl.generics, None);
            let generic_names = generic_names(&generics);
            let saved_bounds = std::mem::take(&mut self.type_bounds);
            let saved_kinds = std::mem::take(&mut self.type_generic_kinds);
            self.set_type_context(&generics, None);
            let variants = decl
                .variants
                .iter()
                .map(|variant| {
                    let fields = match &variant.payload {
                        VariantPayload::Unit => Vec::new(),
                        VariantPayload::Tuple(types) => types
                            .iter()
                            .enumerate()
                            .map(|(index, ty)| HirField {
                                name: index.to_string(),
                                ty: self.resolve_type_checked(&module, ty, &generic_names, None),
                                span: ty.span,
                            })
                            .collect(),
                        VariantPayload::Struct(fields) => fields
                            .iter()
                            .map(|field| HirField {
                                name: field.name.clone(),
                                ty: self.resolve_type_checked(
                                    &module,
                                    &field.ty,
                                    &generic_names,
                                    None,
                                ),
                                span: field.span,
                            })
                            .collect(),
                    };
                    HirVariant {
                        name: variant.name.clone(),
                        fields,
                        span: variant.span,
                    }
                })
                .collect();
            self.type_bounds = saved_bounds;
            self.type_generic_kinds = saved_kinds;
            self.hir.enums.insert(
                id.clone(),
                HirEnum {
                    id,
                    module,
                    name: decl.name.clone(),
                    generics,
                    variants,
                    span: decl.span,
                },
            );
        }

        let traits = self.traits.clone();
        for (id, decl) in traits {
            let module = self.trait_modules.get(&id).cloned().unwrap_or_default();
            let mut generics = self.resolve_generics(&module, &decl.generics, None);
            // `Self` is an implicit type parameter of every trait.
            generics.push(GenericInfo {
                name: "Self".into(),
                kind: GenericKind::Type,
                bounds: Vec::new(),
                bound_lifetimes: Vec::new(),
                higher_ranked_bounds: Vec::new(),
                lifetime_bounds: Vec::new(),
                span: decl.span,
            });
            let generic_names = generic_names(&generics);
            let saved_bounds = std::mem::take(&mut self.type_bounds);
            let saved_kinds = std::mem::take(&mut self.type_generic_kinds);
            self.set_type_context(&generics, Some(&id));
            let mut methods = Vec::new();
            let self_param_ty = Ty::Param("Self".into());
            for method in &decl.methods {
                let params = method
                    .params
                    .iter()
                    .map(|param| {
                        self.resolve_type_checked(
                            &module,
                            &param.ty,
                            &generic_names,
                            Some(&self_param_ty),
                        )
                    })
                    .collect::<Vec<_>>();
                let ret = self.resolve_type_checked(
                    &module,
                    &method.return_type(),
                    &generic_names,
                    Some(&self_param_ty),
                );
                let effects = self.effects_from_spec(method).unwrap_or_default();
                methods.push(HirTraitMethod {
                    name: method.name.clone(),
                    params,
                    ret,
                    effects,
                    effects_explicit: method.effects.explicit,
                    has_self: method.params.first().map(|p| p.is_self).unwrap_or(false),
                    span: method.span,
                });
            }
            if decl.name == "Drop" {
                validate_drop_trait(&mut self.diagnostics, &decl, &methods);
            }
            let mut supertraits = Vec::new();
            for path in &decl.supertraits {
                match self.resolve_trait_id(&module, path) {
                    Ok(Some(trait_id)) => supertraits.push(trait_id),
                    Ok(None) => self.error(
                        "S045",
                        format!("supertrait `{}` was not found", path.display()),
                        path.span,
                    ),
                    Err(diagnostic) => self.diagnostics.push(diagnostic),
                }
            }
            let mut associated_types = BTreeMap::new();
            for associated in &decl.associated_types {
                let generics = self.resolve_generics(&module, &associated.generics, None);
                let mut bounds = Vec::new();
                for path in &associated.bounds {
                    match self.resolve_trait_id(&module, path) {
                        Ok(Some(trait_id)) => bounds.push(trait_id),
                        Ok(None) => self.error(
                            "S048",
                            format!("associated type bound `{}` was not found", path.display()),
                            path.span,
                        ),
                        Err(diagnostic) => self.diagnostics.push(diagnostic),
                    }
                }
                associated_types.insert(
                    associated.name.clone(),
                    HirAssociatedType { generics, bounds },
                );
            }
            self.type_bounds = saved_bounds;
            self.type_generic_kinds = saved_kinds;
            self.hir.traits.insert(
                id.clone(),
                HirTrait {
                    id,
                    module,
                    name: decl.name.clone(),
                    generics,
                    supertraits,
                    associated_types,
                    methods,
                    span: decl.span,
                },
            );
        }

        let trait_ids = self.hir.traits.keys().cloned().collect::<Vec<_>>();
        for id in trait_ids {
            let mut seen = BTreeSet::new();
            if self.hir.traits.get(&id).is_some()
                && trait_reaches(&self.hir.traits, &id, &id, &mut seen)
            {
                let span = self
                    .hir
                    .traits
                    .get(&id)
                    .map(|trait_def| trait_def.span)
                    .unwrap_or_else(|| Span::empty(0));
                let name = self
                    .hir
                    .traits
                    .get(&id)
                    .map(|definition| definition.name.clone())
                    .unwrap_or_else(|| id.clone());
                self.error("S046", format!("supertrait cycle involving `{name}`"), span);
            }
        }

        // Module functions and extern declarations.
        let entries = self.fn_entries.clone();
        for (id, entry) in entries {
            if entry.impl_index.is_some() {
                continue;
            }
            self.build_function(&id, &entry);
        }

        // Impls.
        let impls = self.impls.clone();
        let impl_modules = self.impl_modules.clone();
        for (index, (decl, module)) in impls.iter().zip(&impl_modules).enumerate() {
            self.build_impl(index, module, decl);
        }
        self.check_impl_coherence();

        let implementations = self.hir.impls.clone();
        for implementation in &implementations {
            let Some(trait_id) = &implementation.trait_id else {
                continue;
            };
            let Some(trait_def) = self.hir.traits.get(trait_id).cloned() else {
                continue;
            };
            for supertrait in &trait_def.supertraits {
                if self
                    .hir
                    .find_impl(supertrait, &implementation.self_ty)
                    .is_none()
                {
                    let supertrait_name = self
                        .hir
                        .traits
                        .get(supertrait)
                        .map(|definition| definition.name.clone())
                        .unwrap_or_else(|| supertrait.clone());
                    self.error(
                        "S049",
                        format!(
                            "implementation of `{}` also requires an impl of supertrait `{supertrait_name}`",
                            trait_def.name
                        ),
                        implementation.span,
                    );
                }
            }
            for (associated, associated_info) in &trait_def.associated_types {
                let Some(associated_value) = implementation.associated_types.get(associated) else {
                    continue;
                };
                if !associated_info.generics.is_empty() {
                    // Generic associated type bounds need instantiation at each
                    // use site; concrete values are checked by projection use.
                    continue;
                }
                for bound in &associated_info.bounds {
                    if !type_satisfies_trait(
                        &self.hir,
                        &associated_value.ty,
                        bound,
                        &implementation.generics,
                    ) {
                        let bound_name = self
                            .hir
                            .traits
                            .get(bound)
                            .map(|definition| definition.name.clone())
                            .unwrap_or_else(|| bound.clone());
                        self.error(
                            "S047",
                            format!(
                                "associated type `{associated}` = `{}` does not implement bound `{bound_name}`",
                                associated_value.ty
                            ),
                            implementation.span,
                        );
                    }
                }
            }
        }

        // Constants (types only; values are evaluated by the checker).
        let consts = self.consts.clone();
        for (id, decl) in consts {
            let module = self.const_modules.get(&id).cloned().unwrap_or_default();
            let generics = Vec::new();
            {
                let ty = self.resolve_type_checked(&module, &decl.ty, &generics, None);
                self.hir.consts.insert(
                    id.clone(),
                    HirConst {
                        id,
                        module,
                        name: decl.name.clone(),
                        ty,
                        value: ConstValue::Unit,
                        span: decl.span,
                    },
                );
            }
        }
    }

    fn build_function(&mut self, id: &str, entry: &FnEntry) {
        let module = entry.module.clone();
        let self_ty = entry.self_ty.clone();
        let generics = self.resolve_generics(&module, &entry.decl.generics, self_ty.as_ref());
        let generic_names = generic_names(&generics);
        let saved_bounds = std::mem::take(&mut self.type_bounds);
        let saved_kinds = std::mem::take(&mut self.type_generic_kinds);
        self.set_type_context(&generics, entry.trait_id.as_ref());
        let params = entry
            .decl
            .params
            .iter()
            .enumerate()
            .map(|(index, param)| HirParam {
                slot: index as LocalId,
                name: param.name.clone(),
                ty: self.resolve_type_checked(&module, &param.ty, &generic_names, self_ty.as_ref()),
                is_self: param.is_self,
                mutable: false,
                span: param.span,
            })
            .collect::<Vec<_>>();
        let ret = self.resolve_type_checked(
            &module,
            &entry.decl.return_type(),
            &generic_names,
            self_ty.as_ref(),
        );
        self.type_bounds = saved_bounds;
        self.type_generic_kinds = saved_kinds;
        if entry.decl.is_async
            && params
                .iter()
                .any(|param| matches!(param.ty, Ty::Ref { .. }))
        {
            self.error(
                "S037",
                "references across an async boundary are not supported in v0.1",
                entry.decl.span,
            );
        }
        if entry.decl.is_async
            && params
                .iter()
                .any(|param| matches!(param.ty, Ty::Ref { .. }))
        {
            self.error(
                "S037",
                "references across an async boundary are not supported in v0.1",
                entry.decl.span,
            );
        }
        let effects_explicit = entry.decl.effects.explicit;
        let effects = self.effects_from_spec(&entry.decl).unwrap_or_default();
        let abi = entry.decl.abi.clone();
        let attrs = entry
            .decl
            .attrs
            .iter()
            .map(|attr| attr.name.clone())
            .collect();
        let function = HirFunction {
            id: id.to_string(),
            module: module.clone(),
            name: entry.decl.name.clone(),
            generics,
            params,
            ret,
            effects,
            is_async: entry.decl.is_async,
            is_unsafe: entry.decl.is_unsafe,
            is_public: entry.decl.vis.is_public(),
            is_closure: false,
            self_ty: self_ty.clone(),
            effects_explicit,
            abi,
            captures: Vec::new(),
            body: None,
            contract: HirContract {
                requires: Vec::new(),
                ensures: Vec::new(),
                result_slot: None,
                span: None,
            },
            attrs,
            erased_generic: entry.decl.attrs.iter().any(|attr| attr.name == "erased"),
            monomorphizations: entry
                .decl
                .attrs
                .iter()
                .filter(|attr| attr.name == "monomorphization")
                .flat_map(|attr| attr.args.iter().cloned())
                .collect(),
            monomorphization_abi: entry
                .decl
                .attrs
                .iter()
                .any(|attr| attr.name == "monomorphization_abi"),
            value_constraints: entry.decl.value_constraints.clone(),
            span: entry.decl.span,
            path: self
                .modules
                .get(&module)
                .and_then(|module| module.path.clone()),
        };
        self.hir.functions.insert(id.to_string(), function);
    }

    fn check_impl_coherence(&mut self) {
        let implementations = self.hir.impls.clone();
        for (index, left) in implementations.iter().enumerate() {
            let Some(left_trait) = left.trait_id.as_deref() else {
                continue;
            };
            for right in implementations.iter().skip(index + 1) {
                if right.trait_id.as_deref() != Some(left_trait) {
                    continue;
                }
                // Exact duplicates are already reported as S038 during build.
                if left.self_ty == right.self_ty {
                    continue;
                }
                if !impl_patterns_overlap(&left.self_ty, &right.self_ty) {
                    continue;
                }
                let left_more = impl_more_specific(&left.self_ty, &right.self_ty);
                let right_more = impl_more_specific(&right.self_ty, &left.self_ty);
                if left_more && right_more {
                    let trait_name = self
                        .hir
                        .traits
                        .get(left_trait)
                        .map(|definition| definition.name.clone())
                        .unwrap_or_else(|| left_trait.to_string());
                    self.diagnostics.push(
                        Diagnostic::error(
                            "S057",
                            format!(
                                "equivalent implementations of trait `{trait_name}` for `{}` and `{}`",
                                left.self_ty, right.self_ty
                            ),
                        )
                        .at(right.span)
                        .note_line(format!(
                            "first implementation is in module `{}`",
                            left.module
                        ))
                        .help("rename or remove one implementation; type parameters are alpha-equivalent"),
                    );
                } else if !left_more && !right_more {
                    let trait_name = self
                        .hir
                        .traits
                        .get(left_trait)
                        .map(|definition| definition.name.clone())
                        .unwrap_or_else(|| left_trait.to_string());
                    self.diagnostics.push(
                        Diagnostic::error(
                            "S057",
                            format!(
                                "overlapping implementations of trait `{trait_name}` for `{}` and `{}` have no unique specialization",
                                left.self_ty, right.self_ty
                            ),
                        )
                        .at(right.span)
                        .note_line(format!(
                            "first implementation is in module `{}`",
                            left.module
                        ))
                        .help("make one self type strictly more specific, or make the impls disjoint"),
                    );
                }
            }
        }
    }

    fn build_impl(&mut self, index: usize, module: &str, decl: &ImplDecl) {
        let generics = self.resolve_generics(module, &decl.generics, None);
        let generic_names = generic_names(&generics);
        let self_ty = match self.resolve_type(module, &decl.self_ty, &generic_names, None, 0) {
            Ok(ty) => ty,
            Err(diagnostic) => {
                self.diagnostics.push(diagnostic);
                Ty::Error
            }
        };
        let trait_id = decl
            .trait_path
            .as_ref()
            .and_then(|path| self.resolve_trait_id(module, path).ok())
            .flatten();
        if decl.trait_path.is_some() && trait_id.is_none() {
            self.error(
                "S015",
                format!(
                    "trait `{}` was not found",
                    decl.trait_path
                        .as_ref()
                        .map(|p| p.display())
                        .unwrap_or_default()
                ),
                decl.span,
            );
        }
        let mut associated_types = BTreeMap::new();
        for associated in &decl.associated_types {
            let Some(value) = &associated.value else {
                self.error(
                    "S043",
                    format!(
                        "associated type `{}` in impl needs a concrete value",
                        associated.name
                    ),
                    associated.span,
                );
                continue;
            };
            let associated_generics =
                self.resolve_generics(module, &associated.generics, Some(&self_ty));
            let mut assoc_names = generic_names.clone();
            assoc_names.extend(
                associated_generics
                    .iter()
                    .map(|generic| generic.name.clone())
                    .collect::<Vec<_>>(),
            );
            let mut context_generics = generics.clone();
            context_generics.extend(associated_generics.clone());
            let saved_bounds = std::mem::take(&mut self.type_bounds);
            let saved_kinds = std::mem::take(&mut self.type_generic_kinds);
            self.set_type_context(&context_generics, trait_id.as_ref());
            let ty = self.resolve_type_checked(module, value, &assoc_names, Some(&self_ty));
            self.type_bounds = saved_bounds;
            self.type_generic_kinds = saved_kinds;
            associated_types.insert(
                associated.name.clone(),
                HirAssociatedValue {
                    generics: associated_generics,
                    ty,
                },
            );
        }
        if let Some(trait_id) = &trait_id {
            if let Some(trait_decl) = self.traits.get(trait_id).cloned() {
                for associated in &trait_decl.associated_types {
                    if let Some(value) = associated_types.get(&associated.name) {
                        let declared = associated.generics.len();
                        let supplied = value.generics.len();
                        if declared != supplied {
                            self.error(
                                "S058",
                                format!(
                                    "associated type `{}` expects {declared} type parameter(s), found {supplied}",
                                    associated.name
                                ),
                                associated.span,
                            );
                        }
                    }
                    if !associated_types.contains_key(&associated.name) {
                        if let Some(default) = &associated.value {
                            let associated_generics =
                                self.resolve_generics(module, &associated.generics, Some(&self_ty));
                            let mut assoc_names = generic_names.clone();
                            assoc_names.extend(
                                associated_generics
                                    .iter()
                                    .map(|generic| generic.name.clone())
                                    .collect::<Vec<_>>(),
                            );
                            let mut context_generics = generics.clone();
                            context_generics.extend(associated_generics.clone());
                            let saved_bounds = std::mem::take(&mut self.type_bounds);
                            let saved_kinds = std::mem::take(&mut self.type_generic_kinds);
                            self.set_type_context(&context_generics, Some(trait_id));
                            let ty = self.resolve_type_checked(
                                module,
                                default,
                                &assoc_names,
                                Some(&self_ty),
                            );
                            self.type_bounds = saved_bounds;
                            self.type_generic_kinds = saved_kinds;
                            associated_types.insert(
                                associated.name.clone(),
                                HirAssociatedValue {
                                    generics: associated_generics,
                                    ty,
                                },
                            );
                            continue;
                        }
                    }
                    if !associated_types.contains_key(&associated.name)
                        && associated.value.is_none()
                    {
                        self.error(
                            "S043",
                            format!(
                                "missing associated type `{}` for impl of trait `{}`",
                                associated.name, trait_decl.name
                            ),
                            decl.span,
                        );
                    }
                }
                for name in associated_types.keys() {
                    if !trait_decl
                        .associated_types
                        .iter()
                        .any(|associated| &associated.name == name)
                    {
                        self.error(
                            "S044",
                            format!(
                                "associated type `{name}` is not a member of trait `{}`",
                                trait_decl.name
                            ),
                            decl.span,
                        );
                    }
                }
            }
        }
        let mut methods = BTreeMap::new();
        let mut method_ids = Vec::new();
        for method in &decl.methods {
            let id = format!(
                "{module}::impl{index}::{}::{}",
                impl_type_key(&self_ty),
                method.name
            );
            method_ids.push((method.name.clone(), id, method.clone()));
        }
        // The second pass over fn_entries created ids with the syntactic type
        // key; normalise them to the resolved impl key.
        for (name, id, method) in method_ids {
            let old_id = format!(
                "{module}::impl{index}::{}::{}",
                match &decl.self_ty.kind {
                    TypeKind::Named { path, .. } => path.last().to_string(),
                    other => format!("impl{index}_{other:?}"),
                },
                method.name
            );
            if old_id != id {
                if let Some(mut entry) = self.fn_entries.remove(&old_id) {
                    entry.id = id.clone();
                    entry.impl_index = Some(index);
                    entry.self_ty = Some(self_ty.clone());
                    entry.generics = generics.clone();
                    entry.trait_id = trait_id.clone();
                    self.fn_entries.insert(id.clone(), entry);
                }
            } else if let Some(entry) = self.fn_entries.get_mut(&id) {
                entry.impl_index = Some(index);
                entry.self_ty = Some(self_ty.clone());
                entry.generics = generics.clone();
                entry.trait_id = trait_id.clone();
            }
            methods.insert(name, id);
        }
        // Materialize trait default methods as concrete impl methods. This
        // keeps static lookup, vtable slots and monomorphization identical to
        // explicitly implemented methods.
        if let Some(trait_id) = &trait_id {
            if let Some(trait_decl) = self.traits.get(trait_id).cloned() {
                for method in &trait_decl.methods {
                    if method.body.is_none() || methods.contains_key(&method.name) {
                        continue;
                    }
                    let id = format!(
                        "{module}::impl{index}::{}::{}",
                        impl_type_key(&self_ty),
                        method.name
                    );
                    self.fn_entries.insert(
                        id.clone(),
                        FnEntry {
                            id: id.clone(),
                            module: module.to_string(),
                            decl: method.clone(),
                            impl_index: Some(index),
                            self_ty: Some(self_ty.clone()),
                            generics: generics.clone(),
                            trait_id: Some(trait_id.clone()),
                        },
                    );
                    methods.insert(method.name.clone(), id);
                }
            }
        }
        let impl_key = format!("{module}::impl{index}");
        if let Some(trait_id) = &trait_id {
            if self.hir.impls.iter().any(|existing| {
                existing.trait_id.as_ref() == Some(trait_id) && existing.self_ty == self_ty
            }) {
                self.error(
                    "S038",
                    format!("conflicting implementations of trait `{trait_id}` for `{self_ty}`"),
                    decl.span,
                );
            }
            let trait_module = self
                .trait_modules
                .get(trait_id)
                .cloned()
                .unwrap_or_default();
            let self_module = type_module(&self_ty);
            if self_module.as_deref() != Some(module) && trait_module != module {
                self.error(
                    "S039",
                    "orphan rule: a trait impl needs either the trait or the self type to be local",
                    decl.span,
                );
            }
        }
        let trait_args = if let (Some(trait_id), Some(trait_path)) = (&trait_id, &decl.trait_path) {
            let trait_generics = self
                .hir
                .traits
                .get(trait_id)
                .map(|definition| definition.generics.clone())
                .unwrap_or_default();
            let type_generics = trait_generics
                .iter()
                .filter(|generic| {
                    generic.name != "Self"
                        && matches!(
                            generic.kind,
                            GenericKind::Type | GenericKind::Constructor(_)
                        )
                })
                .cloned()
                .collect::<Vec<_>>();
            if trait_path.args.len() != type_generics.len() {
                self.error(
                    "T102",
                    format!(
                        "trait `{trait_id}` expects {} type argument(s), found {}",
                        type_generics.len(),
                        trait_path.args.len()
                    ),
                    decl.span,
                );
            }
            let mut resolved = Vec::new();
            for (arg, generic) in trait_path.args.iter().zip(type_generics) {
                match generic.kind {
                    GenericKind::Constructor(arity) => {
                        match self.resolve_constructor_type(module, arg, &generic_names) {
                            Ok(Ty::Ctor { arity: actual, .. }) if actual == arity => {
                                resolved.push(
                                    self.resolve_constructor_type(module, arg, &generic_names)
                                        .unwrap_or(Ty::Error),
                                );
                            }
                            Ok(_) => {
                                self.error(
                                    "T129",
                                    "trait type-constructor argument has the wrong kind",
                                    arg.span,
                                );
                                resolved.push(Ty::Error);
                            }
                            Err(diagnostic) => {
                                self.diagnostics.push(diagnostic);
                                resolved.push(Ty::Error);
                            }
                        }
                    }
                    _ => resolved.push(self.resolve_type_checked(
                        module,
                        arg,
                        &generic_names,
                        Some(&self_ty),
                    )),
                }
            }
            resolved
        } else {
            Vec::new()
        };
        let trait_lifetimes = if let Some(trait_id) = &trait_id {
            let allowed = generics
                .iter()
                .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                .map(|generic| generic.name.clone())
                .collect::<Vec<_>>();
            let lifetimes = decl
                .trait_path
                .as_ref()
                .map(|path| path.lifetimes.clone())
                .unwrap_or_default();
            self.resolve_bound_lifetimes(trait_id, &lifetimes, &allowed, decl.span)
        } else {
            Vec::new()
        };
        let implementation = HirImpl {
            trait_id: trait_id.clone(),
            trait_lifetimes,
            trait_args,
            self_ty: self_ty.clone(),
            generics: generics.clone(),
            associated_types: associated_types.clone(),
            methods: methods.clone(),
            module: module.to_string(),
            span: decl.span,
        };
        self.hir.impls.push(implementation);

        // Check trait implementation completeness and build bodies later.
        if let Some(trait_id) = &trait_id {
            if let Some(tr) = self.hir.traits.get(trait_id).cloned() {
                for method in &tr.methods {
                    if !methods.contains_key(&method.name) {
                        self.error(
                            "S016",
                            format!(
                                "missing implementation of trait method `{}.{}`",
                                tr.name, method.name
                            ),
                            decl.span,
                        );
                    }
                }
                for name in methods.keys() {
                    if !tr.methods.iter().any(|method| &method.name == name) {
                        self.error(
                            "S017",
                            format!("method `{name}` is not a member of trait `{}`", tr.name),
                            decl.span,
                        );
                    }
                }
            }
        }

        // Build the signatures now that self_ty and generics are known.
        for (name, id) in methods {
            let entry = self.fn_entries.get(&id).cloned();
            let Some(entry) = entry else {
                continue;
            };
            let mut entry = entry;
            entry.self_ty = Some(self_ty.clone());
            entry.generics = generics.clone();
            entry.trait_id = trait_id.clone();
            self.fn_entries.insert(id.clone(), entry.clone());
            let old_id = id.clone();
            self.build_function_with_entry(&old_id, &entry, &impl_key);
            let mut assoc_subst = Subst::default();
            for (name, value) in &associated_types {
                let params = value
                    .generics
                    .iter()
                    .filter(|generic| {
                        matches!(
                            generic.kind,
                            GenericKind::Type | GenericKind::Constructor(_)
                        )
                    })
                    .map(|generic| generic.name.clone())
                    .collect::<Vec<_>>();
                let lifetimes = value
                    .generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                    .map(|generic| generic.name.clone())
                    .collect::<Vec<_>>();
                let const_params = value
                    .generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Const(_)))
                    .map(|generic| generic.name.clone())
                    .collect::<Vec<_>>();
                if params.is_empty() && lifetimes.is_empty() && const_params.is_empty() {
                    assoc_subst
                        .types
                        .insert(format!("Self.{name}"), value.ty.clone());
                } else {
                    assoc_subst.assoc.insert(
                        format!("Self.{name}"),
                        crate::ty::AssocTemplate {
                            params,
                            lifetimes,
                            const_params,
                            value: value.ty.clone(),
                        },
                    );
                }
            }
            if !assoc_subst.types.is_empty() {
                if let Some(function) = self.hir.functions.get_mut(&id) {
                    for param in &mut function.params {
                        param.ty = param.ty.substitute(&assoc_subst);
                    }
                    function.ret = function.ret.substitute(&assoc_subst);
                }
            }
            let _ = name;
        }
    }

    fn build_function_with_entry(&mut self, id: &str, entry: &FnEntry, _impl_key: &str) {
        let module = entry.module.clone();
        let self_ty = entry.self_ty.clone();
        let mut generics = if entry.generics.is_empty() {
            self.resolve_generics(&module, &entry.decl.generics, self_ty.as_ref())
        } else {
            entry.generics.clone()
        };
        let method_generics =
            self.resolve_generics(&module, &entry.decl.generics, self_ty.as_ref());
        for generic in method_generics {
            if !generics
                .iter()
                .any(|existing| existing.name == generic.name)
            {
                generics.push(generic);
            }
        }
        let generic_names = generic_names(&generics);
        let saved_bounds = std::mem::take(&mut self.type_bounds);
        let saved_kinds = std::mem::take(&mut self.type_generic_kinds);
        self.set_type_context(&generics, entry.trait_id.as_ref());
        let params = entry
            .decl
            .params
            .iter()
            .enumerate()
            .map(|(index, param)| HirParam {
                slot: index as LocalId,
                name: param.name.clone(),
                ty: self.resolve_type_checked(&module, &param.ty, &generic_names, self_ty.as_ref()),
                is_self: param.is_self,
                mutable: false,
                span: param.span,
            })
            .collect::<Vec<_>>();
        let ret = self.resolve_type_checked(
            &module,
            &entry.decl.return_type(),
            &generic_names,
            self_ty.as_ref(),
        );
        self.type_bounds = saved_bounds;
        self.type_generic_kinds = saved_kinds;
        if entry.decl.is_async
            && params
                .iter()
                .any(|param| matches!(param.ty, Ty::Ref { .. }))
        {
            self.error(
                "S037",
                "references across an async boundary are not supported in v0.1",
                entry.decl.span,
            );
        }
        if entry.decl.is_async
            && params
                .iter()
                .any(|param| matches!(param.ty, Ty::Ref { .. }))
        {
            self.error(
                "S037",
                "references across an async boundary are not supported in v0.1",
                entry.decl.span,
            );
        }
        let effects_explicit = entry.decl.effects.explicit;
        let effects = self.effects_from_spec(&entry.decl).unwrap_or_default();
        let abi = entry.decl.abi.clone();
        let attrs = entry
            .decl
            .attrs
            .iter()
            .map(|attr| attr.name.clone())
            .collect();
        let function = HirFunction {
            id: id.to_string(),
            module: module.clone(),
            name: entry.decl.name.clone(),
            generics,
            params,
            ret,
            effects,
            is_async: entry.decl.is_async,
            is_unsafe: entry.decl.is_unsafe,
            is_public: entry.decl.vis.is_public() || entry.trait_id.is_some(),
            is_closure: false,
            self_ty: self_ty.clone(),
            effects_explicit,
            abi,
            captures: Vec::new(),
            body: None,
            contract: HirContract {
                requires: Vec::new(),
                ensures: Vec::new(),
                result_slot: None,
                span: None,
            },
            attrs,
            erased_generic: entry.decl.attrs.iter().any(|attr| attr.name == "erased"),
            monomorphizations: entry
                .decl
                .attrs
                .iter()
                .filter(|attr| attr.name == "monomorphization")
                .flat_map(|attr| attr.args.iter().cloned())
                .collect(),
            monomorphization_abi: entry
                .decl
                .attrs
                .iter()
                .any(|attr| attr.name == "monomorphization_abi"),
            value_constraints: entry.decl.value_constraints.clone(),
            span: entry.decl.span,
            path: self
                .modules
                .get(&module)
                .and_then(|module| module.path.clone()),
        };
        self.hir.functions.insert(id.to_string(), function);
    }

    fn find_entry(&mut self) {
        let mut candidates = Vec::new();
        for ((module, name), id) in &self.module_functions {
            if name == "main" {
                candidates.push((module.clone(), id.clone()));
            }
        }
        candidates.sort();
        if candidates.len() > 1 {
            if let Some((_, id)) = candidates.iter().find(|(module, _)| module == "main") {
                self.entry = Some(id.clone());
            } else {
                self.entry = Some(candidates[0].1.clone());
                self.diagnostics.push(Diagnostic::warning(
                    "S018",
                    format!(
                        "multiple `main` functions found; using `{}`",
                        candidates[0].1
                    ),
                ));
            }
        } else if let Some((_, id)) = candidates.into_iter().next() {
            self.entry = Some(id);
        }
    }

    // ------------------------------------------------------------------
    // resolution helpers

    pub fn module_scope(&self, module: &str) -> Option<&ModuleScope> {
        self.scopes.get(module)
    }

    fn set_type_context(&mut self, generics: &[GenericInfo], self_trait: Option<&TraitId>) {
        self.type_bounds = generics
            .iter()
            .filter(|generic| !generic.bounds.is_empty())
            .map(|generic| (generic.name.clone(), generic.bounds.clone()))
            .collect();
        self.type_generic_kinds = generics
            .iter()
            .map(|generic| (generic.name.clone(), generic.kind.clone()))
            .collect();
        if let Some(trait_id) = self_trait {
            self.type_bounds
                .insert("Self".to_string(), vec![trait_id.clone()]);
        }
    }

    pub fn resolve_generics(
        &mut self,
        module: &str,
        params: &[GenericParam],
        _self_ty: Option<&Ty>,
    ) -> Vec<GenericInfo> {
        let lifetime_names = params
            .iter()
            .filter(|param| matches!(param.kind, GenericParamKind::Lifetime))
            .map(|param| param.name.clone())
            .collect::<Vec<_>>();
        let mut result = Vec::new();
        for param in params {
            for bound in &param.lifetime_bounds {
                if bound != "static" && !lifetime_names.iter().any(|name| name == bound) {
                    self.error(
                        "S052",
                        format!(
                            "unknown lifetime bound `'{bound}` on parameter `{}`",
                            param.name
                        ),
                        param.span,
                    );
                }
            }
            let kind = match &param.kind {
                GenericParamKind::Type => GenericKind::Type,
                GenericParamKind::TypeConstructor(arity) => GenericKind::Constructor(*arity),
                GenericParamKind::Const(ty) => {
                    let ty = self.resolve_type_checked(module, ty, &[], None);
                    GenericKind::Const(ty)
                }
                GenericParamKind::Lifetime => GenericKind::Lifetime,
            };
            let mut bounds = Vec::new();
            let mut bound_lifetimes = Vec::new();
            for bound in &param.bounds {
                match self.resolve_trait_id(module, bound) {
                    Ok(Some(id)) => {
                        let lifetimes = self.resolve_bound_lifetimes(
                            &id,
                            &bound.lifetimes,
                            &lifetime_names,
                            bound.span,
                        );
                        bounds.push(id);
                        bound_lifetimes.push(lifetimes);
                    }
                    Ok(None) => self.error(
                        "S019",
                        format!("trait bound `{}` was not found", bound.display()),
                        bound.span,
                    ),
                    Err(diagnostic) => self.diagnostics.push(diagnostic),
                }
            }
            let mut higher_ranked_bounds = Vec::new();
            for bound in &param.higher_ranked_bounds {
                match self.resolve_trait_id(module, &bound.path) {
                    Ok(Some(id)) => {
                        let mut allowed = lifetime_names.clone();
                        allowed.extend(bound.binders.iter().cloned());
                        let lifetimes = self.resolve_bound_lifetimes(
                            &id,
                            &bound.path.lifetimes,
                            &allowed,
                            bound.span,
                        );
                        if !bounds.contains(&id) {
                            bounds.push(id.clone());
                            bound_lifetimes.push(lifetimes.clone());
                        }
                        higher_ranked_bounds.push((bound.binders.clone(), id, lifetimes));
                    }
                    Ok(None) => self.error(
                        "S019",
                        format!("trait bound `{}` was not found", bound.path.display()),
                        bound.span,
                    ),
                    Err(diagnostic) => self.diagnostics.push(diagnostic),
                }
            }
            result.push(GenericInfo {
                name: param.name.clone(),
                kind,
                bounds,
                bound_lifetimes,
                higher_ranked_bounds,
                lifetime_bounds: param.lifetime_bounds.clone(),
                span: param.span,
            });
        }
        result
    }

    pub fn resolve_type(
        &mut self,
        module: &str,
        ty: &Type,
        generics: &[String],
        self_ty: Option<&Ty>,
        depth: usize,
    ) -> Result<Ty, Diagnostic> {
        if depth > 32 {
            return Err(Diagnostic::error("S020", "type alias expansion is too deep").at(ty.span));
        }
        match &ty.kind {
            TypeKind::Primitive(primitive) => Ok(Ty::primitive(*primitive)),
            TypeKind::ConstArg(_) => Err(Diagnostic::error(
                "T129",
                "a const argument is only valid in a const generic/associated projection",
            )
            .at(ty.span)),
            TypeKind::Infer => Ok(Ty::Error),
            TypeKind::Array { element, length } => {
                let element = self.resolve_type(module, element, generics, self_ty, depth + 1)?;
                let length = match length {
                    ArrayLength::Const(value) => ArraySize::Const(*value),
                    ArrayLength::Param(name) => {
                        if !generics.contains(name) {
                            return Err(Diagnostic::error(
                                "S021",
                                format!("unknown const generic parameter `{name}`"),
                            )
                            .at(ty.span));
                        }
                        ArraySize::Param(name.clone())
                    }
                };
                Ok(Ty::Array(Box::new(element), length))
            }
            TypeKind::Slice(element) => Ok(Ty::Slice(Box::new(self.resolve_type(
                module,
                element,
                generics,
                self_ty,
                depth + 1,
            )?))),
            TypeKind::Ref {
                mutable,
                lifetime,
                inner,
            } => {
                let lifetime = match lifetime {
                    Some(name) if name == "static" || generics.iter().any(|g| g == name) => {
                        crate::ty::Lifetime::named(name)
                    }
                    Some(name) => {
                        return Err(Diagnostic::error(
                            "S050",
                            format!("unknown lifetime parameter `'{name}`"),
                        )
                        .at(ty.span))
                    }
                    None => crate::ty::Lifetime::default(),
                };
                Ok(Ty::Ref {
                    mutable: *mutable,
                    lifetime,
                    inner: Box::new(self.resolve_type(
                        module,
                        inner,
                        generics,
                        self_ty,
                        depth + 1,
                    )?),
                })
            }
            TypeKind::Ptr(inner) => Ok(Ty::Ptr(Box::new(self.resolve_type(
                module,
                inner,
                generics,
                self_ty,
                depth + 1,
            )?))),
            TypeKind::Fn {
                binders,
                params,
                ret,
            } => {
                for (index, binder) in binders.iter().enumerate() {
                    if binders[..index].contains(binder) {
                        return Err(Diagnostic::error(
                            "S053",
                            format!("duplicate higher-ranked lifetime `'{binder}`"),
                        )
                        .at(ty.span));
                    }
                }
                let mut inner_generics = generics.to_vec();
                inner_generics.extend(binders.iter().cloned());
                let params = params
                    .iter()
                    .map(|param| {
                        self.resolve_type(module, param, &inner_generics, self_ty, depth + 1)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let ret = self.resolve_type(module, ret, &inner_generics, self_ty, depth + 1)?;
                Ok(Ty::Fn {
                    binders: binders.iter().map(crate::ty::Lifetime::named).collect(),
                    params,
                    ret: Box::new(ret),
                })
            }
            TypeKind::Dyn(traits) => {
                let mut resolved = Vec::new();
                for trait_path in traits {
                    match self.resolve_trait_id(module, trait_path)? {
                        Some(id) => {
                            let lifetimes = self.resolve_bound_lifetimes(
                                &id,
                                &trait_path.lifetimes,
                                generics,
                                trait_path.span,
                            );
                            let trait_generics = self
                                .hir
                                .traits
                                .get(&id)
                                .map(|definition| {
                                    definition
                                        .generics
                                        .iter()
                                        .filter(|generic| {
                                            generic.name != "Self"
                                                && matches!(
                                                    generic.kind,
                                                    GenericKind::Type | GenericKind::Constructor(_)
                                                )
                                        })
                                        .cloned()
                                        .collect::<Vec<_>>()
                                })
                                .unwrap_or_default();
                            let mut args = Vec::new();
                            for (arg, generic) in trait_path.args.iter().zip(trait_generics.iter())
                            {
                                match generic.kind {
                                    GenericKind::Constructor(arity) => {
                                        match self.resolve_constructor_type(module, arg, generics) {
                                            Ok(Ty::Ctor { arity: actual, .. })
                                                if actual == arity =>
                                            {
                                                args.push(
                                                    self.resolve_constructor_type(
                                                        module, arg, generics,
                                                    )
                                                    .unwrap_or(Ty::Error),
                                                );
                                            }
                                            Ok(_) => {
                                                self.error(
                                                    "T129",
                                                    "dyn trait type-constructor argument has the wrong kind",
                                                    arg.span,
                                                );
                                                args.push(Ty::Error);
                                            }
                                            Err(diagnostic) => {
                                                self.diagnostics.push(diagnostic);
                                                args.push(Ty::Error);
                                            }
                                        }
                                    }
                                    _ => args.push(self.resolve_type(
                                        module,
                                        arg,
                                        generics,
                                        self_ty,
                                        depth + 1,
                                    )?),
                                }
                            }
                            resolved.push((id, lifetimes, args));
                        }
                        None => {
                            return Err(Diagnostic::error(
                                "S022",
                                format!("trait `{}` was not found", trait_path.display()),
                            )
                            .at(trait_path.span))
                        }
                    }
                }
                let mut flattened = Vec::new();
                for (id, lifetimes, args) in resolved {
                    for closure_id in trait_closure(&self.hir, &id) {
                        if flattened
                            .iter()
                            .any(|existing: &crate::ty::DynTrait| existing.trait_id == closure_id)
                        {
                            continue;
                        }
                        let closure_count = self
                            .hir
                            .traits
                            .get(&closure_id)
                            .map(|trait_def| {
                                trait_def
                                    .generics
                                    .iter()
                                    .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                                    .count()
                            })
                            .unwrap_or(0);
                        let closure_lifetimes = if closure_id == id
                            || closure_count == lifetimes.len()
                        {
                            lifetimes.clone()
                        } else {
                            self.resolve_bound_lifetimes(&closure_id, &[], generics, Span::empty(0))
                        };
                        flattened.push(crate::ty::DynTrait {
                            trait_id: closure_id.clone(),
                            lifetimes: closure_lifetimes,
                            args: if closure_id == id {
                                args.clone()
                            } else {
                                Vec::new()
                            },
                        });
                    }
                }
                Ok(Ty::Dyn(flattened))
            }
            TypeKind::Named {
                path,
                lifetimes,
                args,
            } => {
                if path.segments.len() == 2 && generics.contains(&path.segments[0]) {
                    let (args, const_args) = self.resolve_assoc_args(
                        module,
                        &path.segments[0],
                        &path.segments[1],
                        path.span,
                        args,
                        generics,
                        self_ty,
                        depth,
                    )?;
                    let lifetime_args = lifetimes
                        .iter()
                        .map(crate::ty::Lifetime::named)
                        .collect::<Vec<_>>();
                    if args.is_empty() && lifetime_args.is_empty() && const_args.is_empty() {
                        return Ok(Ty::Param(format!(
                            "{}.{}",
                            path.segments[0], path.segments[1]
                        )));
                    }
                    return Ok(Ty::Assoc {
                        base: Box::new(Ty::Param(path.segments[0].clone())),
                        name: path.segments[1].clone(),
                        args,
                        lifetimes: lifetime_args,
                        const_args,
                    });
                }
                if path.segments.len() == 2 && path.segments[0] == "Self" {
                    if self_ty.is_none() {
                        return Err(Diagnostic::error(
                            "S023",
                            "`Self` is only valid inside a trait impl",
                        )
                        .at(path.span));
                    }
                    let (args, const_args) = self.resolve_assoc_args(
                        module,
                        &path.segments[0],
                        &path.segments[1],
                        path.span,
                        args,
                        generics,
                        self_ty,
                        depth,
                    )?;
                    let lifetime_args = lifetimes
                        .iter()
                        .map(crate::ty::Lifetime::named)
                        .collect::<Vec<_>>();
                    if args.is_empty() && lifetime_args.is_empty() && const_args.is_empty() {
                        return Ok(Ty::Param(format!("Self.{}", path.segments[1])));
                    }
                    return Ok(Ty::Assoc {
                        base: Box::new(Ty::Param("Self".into())),
                        name: path.segments[1].clone(),
                        args,
                        lifetimes: lifetime_args,
                        const_args,
                    });
                }
                if path.segments.len() == 1 && matches!(path.last(), "Rc" | "Gc") {
                    if args.len() != 1 {
                        return Err(Diagnostic::error(
                            "S056",
                            format!("`{}` expects exactly one type argument", path.last()),
                        )
                        .at(path.span));
                    }
                    let inner =
                        self.resolve_type(module, &args[0], generics, self_ty, depth + 1)?;
                    return Ok(if path.last() == "Rc" {
                        Ty::Rc(Box::new(inner))
                    } else {
                        Ty::Gc(Box::new(inner))
                    });
                }
                if path.segments.len() == 1 {
                    let name = path.last();
                    if name == "Self" {
                        return self_ty.cloned().ok_or_else(|| {
                            Diagnostic::error("S023", "`Self` is only valid inside a trait impl")
                                .at(path.span)
                        });
                    }
                    if generics.iter().any(|generic| generic == name) {
                        let resolved = self.resolve_args(module, args, generics, self_ty, depth)?;
                        if resolved.is_empty() {
                            return Ok(Ty::Param(name.to_string()));
                        }
                        return Ok(Ty::Apply {
                            constructor: Box::new(Ty::Param(name.to_string())),
                            args: resolved,
                        });
                    }
                    // Current module type or alias.
                    if let Some(alias) = self
                        .aliases
                        .get(&(module.to_string(), name.to_string()))
                        .cloned()
                    {
                        return self.expand_alias(
                            module, &alias, lifetimes, args, generics, self_ty, depth,
                        );
                    }
                    if let Some(id) = self.struct_id(module, name) {
                        let args = self.resolve_args(module, args, generics, self_ty, depth)?;
                        let decl = self.structs.get(&id).cloned();
                        let arity = decl
                            .as_ref()
                            .map(|decl| {
                                decl.generics
                                    .iter()
                                    .filter(|param| {
                                        !matches!(param.kind, saq_ast::GenericParamKind::Lifetime)
                                    })
                                    .count()
                            })
                            .unwrap_or(args.len());
                        if arity != args.len() {
                            return Err(Diagnostic::error(
                                "S024",
                                format!(
                                    "type `{name}` expects {arity} type arguments, found {}",
                                    args.len()
                                ),
                            )
                            .at(path.span));
                        }
                        let lifetime_args = self.resolve_lifetime_args(
                            lifetimes,
                            generics,
                            decl.as_ref().map(|decl| decl.generics.as_slice()),
                            name,
                            path.span,
                        )?;
                        return Ok(Ty::Struct(TypePath {
                            module: module.to_string(),
                            name: name.to_string(),
                            lifetimes: lifetime_args,
                            args,
                        }));
                    }
                    if let Some(id) = self.enum_id(module, name) {
                        let args = self.resolve_args(module, args, generics, self_ty, depth)?;
                        let decl = self.enums.get(&id).cloned();
                        let arity = decl
                            .as_ref()
                            .map(|decl| {
                                decl.generics
                                    .iter()
                                    .filter(|param| {
                                        !matches!(param.kind, saq_ast::GenericParamKind::Lifetime)
                                    })
                                    .count()
                            })
                            .unwrap_or(args.len());
                        if arity != args.len() {
                            return Err(Diagnostic::error(
                                "S025",
                                format!(
                                    "type `{name}` expects {arity} type arguments, found {}",
                                    args.len()
                                ),
                            )
                            .at(path.span));
                        }
                        let lifetime_args = self.resolve_lifetime_args(
                            lifetimes,
                            generics,
                            decl.as_ref().map(|decl| decl.generics.as_slice()),
                            name,
                            path.span,
                        )?;
                        return Ok(Ty::Enum(TypePath {
                            module: module.to_string(),
                            name: name.to_string(),
                            lifetimes: lifetime_args,
                            args,
                        }));
                    }
                    if let Some((target_module, public)) = self.resolve_imported_type(module, name)
                    {
                        if !public {
                            return Err(Diagnostic::error(
                                "S033",
                                format!("type `{name}` is private to module `{target_module}`"),
                            )
                            .at(path.span));
                        }
                        let imported_args =
                            self.resolve_args(module, args, generics, self_ty, depth)?;
                        if let Some(alias) = self
                            .aliases
                            .get(&(target_module.clone(), name.to_string()))
                            .cloned()
                        {
                            return self.expand_alias(
                                &target_module,
                                &alias,
                                lifetimes,
                                args,
                                generics,
                                self_ty,
                                depth,
                            );
                        }
                        if let Some(id) = self.struct_id(&target_module, name) {
                            let decl = self.structs.get(&id).cloned();
                            let arity = decl
                                .as_ref()
                                .map(|decl| {
                                    decl.generics
                                        .iter()
                                        .filter(|param| {
                                            !matches!(
                                                param.kind,
                                                saq_ast::GenericParamKind::Lifetime
                                            )
                                        })
                                        .count()
                                })
                                .unwrap_or(imported_args.len());
                            if arity != imported_args.len() {
                                return Err(Diagnostic::error(
                                    "S034",
                                    format!(
                                        "type `{name}` expects {arity} type arguments, found {}",
                                        imported_args.len()
                                    ),
                                )
                                .at(path.span));
                            }
                            let lifetime_args = self.resolve_lifetime_args(
                                lifetimes,
                                generics,
                                decl.as_ref().map(|decl| decl.generics.as_slice()),
                                name,
                                path.span,
                            )?;
                            return Ok(Ty::Struct(TypePath {
                                module: target_module,
                                name: name.to_string(),
                                lifetimes: lifetime_args,
                                args: imported_args,
                            }));
                        }
                        if let Some(id) = self.enum_id(&target_module, name) {
                            let decl = self.enums.get(&id).cloned();
                            let arity = decl
                                .as_ref()
                                .map(|decl| {
                                    decl.generics
                                        .iter()
                                        .filter(|param| {
                                            !matches!(
                                                param.kind,
                                                saq_ast::GenericParamKind::Lifetime
                                            )
                                        })
                                        .count()
                                })
                                .unwrap_or(imported_args.len());
                            if arity != imported_args.len() {
                                return Err(Diagnostic::error(
                                    "S035",
                                    format!(
                                        "type `{name}` expects {arity} type arguments, found {}",
                                        imported_args.len()
                                    ),
                                )
                                .at(path.span));
                            }
                            let lifetime_args = self.resolve_lifetime_args(
                                lifetimes,
                                generics,
                                decl.as_ref().map(|decl| decl.generics.as_slice()),
                                name,
                                path.span,
                            )?;
                            return Ok(Ty::Enum(TypePath {
                                module: target_module,
                                name: name.to_string(),
                                lifetimes: lifetime_args,
                                args: imported_args,
                            }));
                        }
                    }
                }

                if let Some((target_module, name, public)) =
                    self.resolve_qualified_symbol(module, &path.segments)
                {
                    if !public && target_module != module {
                        return Err(Diagnostic::error(
                            "S026",
                            format!("type `{name}` is private to module `{target_module}`"),
                        )
                        .at(path.span));
                    }
                    if let Some(alias) = self
                        .aliases
                        .get(&(target_module.clone(), name.clone()))
                        .cloned()
                    {
                        return self.expand_alias(
                            &target_module,
                            &alias,
                            lifetimes,
                            args,
                            generics,
                            self_ty,
                            depth,
                        );
                    }
                    if let Some(id) = self.struct_id(&target_module, &name) {
                        let args = self.resolve_args(module, args, generics, self_ty, depth)?;
                        let decl = self.structs.get(&id).cloned();
                        let arity = decl
                            .as_ref()
                            .map(|decl| {
                                decl.generics
                                    .iter()
                                    .filter(|param| {
                                        !matches!(param.kind, saq_ast::GenericParamKind::Lifetime)
                                    })
                                    .count()
                            })
                            .unwrap_or(args.len());
                        if arity != args.len() {
                            return Err(Diagnostic::error(
                                "S027",
                                format!(
                                    "type `{name}` expects {arity} type arguments, found {}",
                                    args.len()
                                ),
                            )
                            .at(path.span));
                        }
                        let lifetime_args = self.resolve_lifetime_args(
                            lifetimes,
                            generics,
                            decl.as_ref().map(|decl| decl.generics.as_slice()),
                            &name,
                            path.span,
                        )?;
                        return Ok(Ty::Struct(TypePath {
                            module: target_module,
                            name,
                            lifetimes: lifetime_args,
                            args,
                        }));
                    }
                    if let Some(id) = self.enum_id(&target_module, &name) {
                        let args = self.resolve_args(module, args, generics, self_ty, depth)?;
                        let decl = self.enums.get(&id).cloned();
                        let arity = decl
                            .as_ref()
                            .map(|decl| {
                                decl.generics
                                    .iter()
                                    .filter(|param| {
                                        !matches!(param.kind, saq_ast::GenericParamKind::Lifetime)
                                    })
                                    .count()
                            })
                            .unwrap_or(args.len());
                        if arity != args.len() {
                            return Err(Diagnostic::error(
                                "S028",
                                format!(
                                    "type `{name}` expects {arity} type arguments, found {}",
                                    args.len()
                                ),
                            )
                            .at(path.span));
                        }
                        let lifetime_args = self.resolve_lifetime_args(
                            lifetimes,
                            generics,
                            decl.as_ref().map(|decl| decl.generics.as_slice()),
                            &name,
                            path.span,
                        )?;
                        return Ok(Ty::Enum(TypePath {
                            module: target_module,
                            name,
                            lifetimes: lifetime_args,
                            args,
                        }));
                    }
                }
                Err(
                    Diagnostic::error("S029", format!("unknown type `{}`", path.display()))
                        .at(path.span),
                )
            }
        }
    }

    /// Look up a type introduced by `import module;` without a module path.
    /// Returns the target module and whether the type is public.
    pub fn resolve_imported_type(&self, module: &str, name: &str) -> Option<(String, bool)> {
        let scope = self.scopes.get(module)?;
        let mut found: Option<(String, bool)> = None;
        for import in &scope.imports {
            let target = import.module.clone();
            let id = format!("{target}::{name}");
            if self.structs.contains_key(&id)
                || self.enums.contains_key(&id)
                || self.traits.contains_key(&id)
                || self
                    .aliases
                    .contains_key(&(target.clone(), name.to_string()))
            {
                let public = self.symbol_public(&target, name);
                if found.is_none() {
                    found = Some((target, public));
                }
            }
        }
        found
    }

    fn resolve_type_checked(
        &mut self,
        module: &str,
        ty: &Type,
        generics: &[String],
        self_ty: Option<&Ty>,
    ) -> Ty {
        match self.resolve_type(module, ty, generics, self_ty, 0) {
            Ok(ty) => ty,
            Err(mut diagnostic) => {
                if diagnostic.path.is_none() {
                    diagnostic.path = self
                        .modules
                        .get(module)
                        .and_then(|module| module.path.clone());
                }
                self.diagnostics.push(diagnostic);
                Ty::Error
            }
        }
    }

    fn resolve_assoc_args(
        &mut self,
        module: &str,
        base: &str,
        name: &str,
        span: Span,
        args: &[Type],
        generics: &[String],
        self_ty: Option<&Ty>,
        depth: usize,
    ) -> Result<(Vec<Ty>, Vec<u64>), Diagnostic> {
        let kinds = self.associated_type_kinds(base, name, generics);
        let mut kind_index = 0usize;
        let mut types = Vec::new();
        let mut consts = Vec::new();
        for arg in args {
            if let TypeKind::ConstArg(value) = arg.kind {
                consts.push(value);
                continue;
            }
            let kind = kinds
                .as_ref()
                .and_then(|kinds| kinds.get(kind_index))
                .cloned();
            kind_index += 1;
            match kind {
                Some(GenericKind::Constructor(arity)) => {
                    match self.resolve_constructor_type(module, arg, generics) {
                        Ok(Ty::Ctor { arity: actual, .. }) if actual == arity => {
                            types.push(
                                self.resolve_constructor_type(module, arg, generics)
                                    .unwrap_or(Ty::Error),
                            );
                        }
                        Ok(Ty::Param(name)) => match self.type_generic_kinds.get(&name) {
                            Some(GenericKind::Constructor(actual)) if *actual == arity => {
                                types.push(Ty::Param(name));
                            }
                            Some(GenericKind::Constructor(actual)) => {
                                self.error(
                                    "T129",
                                    format!(
                                        "associated type-constructor argument `{name}` has arity {actual}, expected {arity}"
                                    ),
                                    arg.span,
                                );
                                types.push(Ty::Error);
                            }
                            _ => {
                                self.error(
                                    "T129",
                                    format!(
                                        "associated type-constructor argument `{name}` is not a type constructor"
                                    ),
                                    arg.span,
                                );
                                types.push(Ty::Error);
                            }
                        },
                        Ok(_) => {
                            self.error(
                                "T129",
                                "associated type-constructor argument has the wrong kind",
                                arg.span,
                            );
                            types.push(Ty::Error);
                        }
                        Err(diagnostic) => {
                            self.diagnostics.push(diagnostic);
                            types.push(Ty::Error);
                        }
                    }
                }
                _ => types.push(self.resolve_type(module, arg, generics, self_ty, depth + 1)?),
            }
        }
        if let Some(kinds) = &kinds {
            if types.len() != kinds.len() {
                self.error(
                    "T129",
                    format!(
                        "associated type `{name}` expects {} type/constructor argument(s), found {}",
                        kinds.len(),
                        types.len()
                    ),
                    span,
                );
            }
        }
        Ok((types, consts))
    }

    /// Find the declared type/constructor parameter kinds for an associated
    /// type through the base parameter's trait bounds. A base generic without
    /// bound information never falls back to a global name lookup.
    fn associated_type_kinds(
        &mut self,
        base: &str,
        name: &str,
        generic_params: &[String],
    ) -> Option<Vec<GenericKind>> {
        let bounds = self.type_bounds.get(base)?.clone();
        let _ = generic_params;
        let mut found: Option<Vec<GenericKind>> = None;
        let mut ambiguous = false;
        let mut seen = BTreeSet::new();
        for trait_id in bounds {
            self.collect_associated_type_kinds(
                &trait_id,
                name,
                &mut seen,
                &mut found,
                &mut ambiguous,
            );
        }
        if ambiguous {
            None
        } else {
            found
        }
    }

    fn collect_associated_type_kinds(
        &mut self,
        trait_id: &str,
        name: &str,
        seen: &mut BTreeSet<TraitId>,
        found: &mut Option<Vec<GenericKind>>,
        ambiguous: &mut bool,
    ) {
        if !seen.insert(trait_id.to_string()) {
            return;
        }
        let module = self
            .trait_modules
            .get(trait_id)
            .cloned()
            .unwrap_or_default();
        let Some(trait_decl) = self.traits.get(trait_id).cloned() else {
            return;
        };
        for associated in &trait_decl.associated_types {
            if associated.name != name {
                continue;
            }
            let kinds = associated
                .generics
                .iter()
                .filter_map(|param| match param.kind {
                    GenericParamKind::Type => Some(GenericKind::Type),
                    GenericParamKind::TypeConstructor(arity) => {
                        Some(GenericKind::Constructor(arity))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if let Some(existing) = found {
                if existing != &kinds {
                    *ambiguous = true;
                }
            } else {
                *found = Some(kinds);
            }
        }
        for supertrait in &trait_decl.supertraits {
            if let Ok(Some(id)) = self.resolve_trait_id(&module, supertrait) {
                self.collect_associated_type_kinds(&id, name, seen, found, ambiguous);
            }
        }
    }

    fn resolve_args(
        &mut self,
        module: &str,
        args: &[Type],
        generics: &[String],
        self_ty: Option<&Ty>,
        depth: usize,
    ) -> Result<Vec<Ty>, Diagnostic> {
        args.iter()
            .map(|arg| self.resolve_type(module, arg, generics, self_ty, depth + 1))
            .collect()
    }

    fn resolve_bound_lifetimes(
        &mut self,
        trait_id: &str,
        lifetimes: &[String],
        allowed: &[String],
        span: Span,
    ) -> Vec<crate::ty::Lifetime> {
        let declared = self
            .hir
            .traits
            .get(trait_id)
            .map(|trait_def| {
                trait_def
                    .generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                    .count()
            })
            .unwrap_or(0);
        let mut resolved = Vec::new();
        if lifetimes.is_empty() {
            resolved.extend(std::iter::repeat_n(
                crate::ty::Lifetime::default(),
                declared,
            ));
            return resolved;
        }
        if lifetimes.len() != declared {
            self.error(
                "S055",
                format!(
                    "trait `{trait_id}` expects {declared} lifetime argument(s), found {}",
                    lifetimes.len()
                ),
                span,
            );
            return resolved;
        }
        for name in lifetimes {
            if name == "static" || allowed.iter().any(|allowed| allowed == name) {
                resolved.push(crate::ty::Lifetime::named(name));
            } else {
                self.error(
                    "S054",
                    format!("unknown lifetime `'{name}` in trait bound"),
                    span,
                );
                resolved.push(crate::ty::Lifetime::default());
            }
        }
        resolved
    }

    fn resolve_lifetime_args(
        &self,
        lifetime_args: &[String],
        outer_generics: &[String],
        generics: Option<&[GenericParam]>,
        type_name: &str,
        span: Span,
    ) -> Result<Vec<crate::ty::Lifetime>, Diagnostic> {
        let declared = generics
            .map(|generics| {
                generics
                    .iter()
                    .filter(|param| matches!(param.kind, GenericParamKind::Lifetime))
                    .count()
            })
            .unwrap_or(0);
        if lifetime_args.is_empty() {
            return Ok(vec![crate::ty::Lifetime::default(); declared]);
        }
        if lifetime_args.len() != declared {
            return Err(Diagnostic::error(
                "S051",
                format!(
                    "type `{type_name}` expects {declared} lifetime argument(s), found {}",
                    lifetime_args.len()
                ),
            )
            .at(span));
        }
        let mut resolved = Vec::new();
        for name in lifetime_args {
            if name == "static" || outer_generics.iter().any(|generic| generic == name) {
                resolved.push(crate::ty::Lifetime::named(name));
            } else {
                return Err(Diagnostic::error(
                    "S050",
                    format!("unknown lifetime parameter `'{name}`"),
                )
                .at(span));
            }
        }
        Ok(resolved)
    }

    fn expand_alias(
        &mut self,
        module: &str,
        alias: &TypeAliasDecl,
        lifetimes: &[String],
        args: &[Type],
        outer_generics: &[String],
        self_ty: Option<&Ty>,
        depth: usize,
    ) -> Result<Ty, Diagnostic> {
        let resolved_lifetimes = self.resolve_lifetime_args(
            lifetimes,
            outer_generics,
            Some(alias.generics.as_slice()),
            &alias.name,
            alias.span,
        )?;
        let resolved_args = self.resolve_args(module, args, outer_generics, self_ty, depth)?;
        let alias_arity = alias
            .generics
            .iter()
            .filter(|param| !matches!(param.kind, saq_ast::GenericParamKind::Lifetime))
            .count();
        if resolved_args.len() != alias_arity {
            return Err(Diagnostic::error(
                "S030",
                format!(
                    "type alias `{}` expects {alias_arity} type arguments, found {}",
                    alias.name,
                    resolved_args.len()
                ),
            )
            .at(alias.span));
        }
        let alias_generics = alias
            .generics
            .iter()
            .map(|param| param.name.clone())
            .collect::<Vec<_>>();
        let mut subst = Subst::default();
        for (param, arg) in alias
            .generics
            .iter()
            .filter(|param| !matches!(param.kind, saq_ast::GenericParamKind::Lifetime))
            .zip(resolved_args)
        {
            subst.types.insert(param.name.clone(), arg);
        }
        for (param, arg) in alias
            .generics
            .iter()
            .filter(|param| matches!(param.kind, saq_ast::GenericParamKind::Lifetime))
            .zip(resolved_lifetimes)
        {
            subst.lifetimes.insert(
                param.name.clone(),
                arg.name().map(str::to_string).unwrap_or_default(),
            );
        }
        let ty = self.resolve_type(module, &alias.ty, &alias_generics, self_ty, depth + 1)?;
        Ok(ty.substitute(&subst))
    }

    /// Resolve a type-constructor argument such as `Box` in `call<Box, T>`.
    pub fn resolve_constructor_type(
        &mut self,
        module: &str,
        ty: &Type,
        generics: &[String],
    ) -> Result<Ty, Diagnostic> {
        let TypeKind::Named { path, args, .. } = &ty.kind else {
            return Err(Diagnostic::error(
                "T129",
                "expected a type constructor (a generic struct or enum name)",
            )
            .at(ty.span));
        };
        if path.segments.len() == 1 && generics.contains(&path.last().to_string()) {
            let name = path.last().to_string();
            if args.is_empty() {
                return Ok(Ty::Param(name));
            }
            let Some(GenericKind::Constructor(arity)) = self.type_generic_kinds.get(&name).cloned()
            else {
                return Err(Diagnostic::error(
                    "T129",
                    format!("type parameter `{name}` is not a type constructor"),
                )
                .at(ty.span));
            };
            if args.len() >= arity {
                return Err(Diagnostic::error(
                    "T129",
                    format!(
                        "partial type-constructor application `{name}` must supply fewer than {arity} type argument(s)"
                    ),
                )
                .at(ty.span));
            }
            let supplied = self.resolve_args(module, args, generics, None, 0)?;
            let remaining = arity - supplied.len();
            let placeholders = (0..remaining)
                .map(|index| Ty::Param(format!("$ctor{index}")))
                .collect::<Vec<_>>();
            let mut template_args = supplied;
            template_args.extend(placeholders);
            return Ok(Ty::Ctor {
                name,
                arity: remaining,
                template: Box::new(Ty::Apply {
                    constructor: Box::new(Ty::Param(path.last().to_string())),
                    args: template_args,
                }),
            });
        }
        let Some((target_module, name, public)) =
            self.resolve_qualified_symbol(module, &path.segments)
        else {
            return Err(
                Diagnostic::error("S029", format!("unknown type `{}`", path.display()))
                    .at(path.span),
            );
        };
        if !public && target_module != module {
            return Err(Diagnostic::error(
                "S033",
                format!("type `{name}` is private to module `{target_module}`"),
            )
            .at(path.span));
        }
        let (is_struct, arity) = if let Some(id) = self.struct_id(&target_module, &name) {
            let arity = self
                .structs
                .get(&id)
                .map(|decl| {
                    decl.generics
                        .iter()
                        .filter(|param| {
                            !matches!(
                                param.kind,
                                GenericParamKind::Lifetime | GenericParamKind::Const(_)
                            )
                        })
                        .count()
                })
                .unwrap_or(0);
            (true, arity)
        } else if let Some(id) = self.enum_id(&target_module, &name) {
            let arity = self
                .enums
                .get(&id)
                .map(|decl| {
                    decl.generics
                        .iter()
                        .filter(|param| {
                            !matches!(
                                param.kind,
                                GenericParamKind::Lifetime | GenericParamKind::Const(_)
                            )
                        })
                        .count()
                })
                .unwrap_or(0);
            (false, arity)
        } else {
            return Err(Diagnostic::error(
                "T129",
                format!("`{name}` is not a generic struct or enum constructor"),
            )
            .at(path.span));
        };
        if arity == 0 {
            return Err(
                Diagnostic::error("T129", format!("`{name}` is not a type constructor"))
                    .at(path.span),
            );
        }
        let supplied = if args.is_empty() {
            Vec::new()
        } else {
            self.resolve_args(module, args, generics, None, 0)?
        };
        if supplied.len() >= arity {
            return Err(Diagnostic::error(
                "T129",
                format!(
                    "partial type-constructor application `{name}` must supply fewer than {arity} type argument(s)"
                ),
            )
            .at(ty.span));
        }
        let remaining = arity - supplied.len();
        let placeholders = (0..remaining)
            .map(|index| Ty::Param(format!("$ctor{index}")))
            .collect::<Vec<_>>();
        let mut template_args = supplied;
        template_args.extend(placeholders);
        let template = if is_struct {
            Ty::Struct(TypePath {
                module: target_module,
                name: name.clone(),
                lifetimes: Vec::new(),
                args: template_args,
            })
        } else {
            Ty::Enum(TypePath {
                module: target_module,
                name: name.clone(),
                lifetimes: Vec::new(),
                args: template_args,
            })
        };
        Ok(Ty::Ctor {
            name,
            arity: remaining,
            template: Box::new(template),
        })
    }

    pub fn resolve_trait_id(
        &mut self,
        module: &str,
        path: &Path,
    ) -> Result<Option<TraitId>, Diagnostic> {
        if path.segments.len() == 1 {
            let name = path.last();
            let id = format!("{module}::{name}");
            if self.traits.contains_key(&id) {
                return Ok(Some(id));
            }
            if let Some((target, public)) = self.resolve_imported_type(module, name) {
                if !public {
                    return Err(Diagnostic::error(
                        "S036",
                        format!("trait `{name}` is private to module `{target}`"),
                    )
                    .at(path.span));
                }
                let imported = format!("{target}::{name}");
                if self.traits.contains_key(&imported) {
                    return Ok(Some(imported));
                }
            }
        }
        if let Some((target_module, name, public)) =
            self.resolve_qualified_symbol(module, &path.segments)
        {
            if !public && target_module != module {
                return Err(Diagnostic::error(
                    "S031",
                    format!("trait `{name}` is private to module `{target_module}`"),
                )
                .at(path.span));
            }
            let id = format!("{target_module}::{name}");
            if self.traits.contains_key(&id) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    fn struct_id(&self, module: &str, name: &str) -> Option<StructId> {
        let id = format!("{module}::{name}");
        self.structs.contains_key(&id).then_some(id)
    }

    fn enum_id(&self, module: &str, name: &str) -> Option<EnumId> {
        let id = format!("{module}::{name}");
        self.enums.contains_key(&id).then_some(id)
    }

    /// Resolve `[module..., symbol]` to a module and symbol name, respecting
    /// imports. Returns whether the symbol is public.
    pub fn resolve_qualified_symbol(
        &self,
        module: &str,
        segments: &[String],
    ) -> Option<(String, String, bool)> {
        if segments.is_empty() {
            return None;
        }
        let scope = self.scopes.get(module)?;
        if segments.len() == 1 {
            let name = &segments[0];
            let public = self.symbol_public(module, name);
            return Some((module.to_string(), name.clone(), public));
        }

        // Alias form: io.println -> std.io + println.
        if let Some(import) = scope.import_for(&segments[0]) {
            if segments.len() == 2 {
                let target = import.module.clone();
                let name = segments[1].clone();
                let public = self.symbol_public(&target, &name);
                return Some((target, name, public));
            }
        }

        // Full module form: choose the longest module prefix.
        for split in (1..segments.len()).rev() {
            let candidate = segments[..split].join(".");
            if self.modules.contains_key(&candidate)
                && (candidate == module || scope.imports_module(&candidate))
                && segments.len() == split + 1
            {
                let name = segments[split].clone();
                let public = self.symbol_public(&candidate, &name);
                return Some((candidate, name, public));
            }
        }

        // Current module qualified by its own name.
        for split in (1..segments.len()).rev() {
            let candidate = segments[..split].join(".");
            if candidate == module && segments.len() == split + 1 {
                let name = segments[split].clone();
                return Some((module.to_string(), name, true));
            }
        }
        None
    }

    pub fn symbol_public(&self, module: &str, name: &str) -> bool {
        if let Some(module_ast) = self.modules.get(module) {
            for item in &module_ast.items {
                match item {
                    Item::Fn(decl) if decl.name == name => return decl.vis.is_public(),
                    Item::Struct(decl) if decl.name == name => return decl.vis.is_public(),
                    Item::Enum(decl) if decl.name == name => return decl.vis.is_public(),
                    Item::Trait(decl) if decl.name == name => return decl.vis.is_public(),
                    Item::TypeAlias(decl) if decl.name == name => return decl.vis.is_public(),
                    Item::Const(decl) if decl.name == name => return decl.vis.is_public(),
                    Item::Extern(block) => {
                        if block.functions.iter().any(|decl| decl.name == name) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
        true
    }

    pub fn effects_from_spec(&mut self, decl: &FnDecl) -> Option<BTreeSet<String>> {
        if !decl.effects.explicit {
            return None;
        }
        if decl.effects.pure {
            return Some(BTreeSet::new());
        }
        let mut effects = BTreeSet::new();
        for effect in &decl.effects.effects {
            let name = effect.display();
            if name == "pure" {
                continue;
            }
            if !is_builtin_effect(&name) {
                self.error(
                    "S032",
                    format!("unknown effect `{name}`; expected one of the built-in effects"),
                    effect.span,
                );
                continue;
            }
            effects.insert(name);
        }
        Some(effects)
    }

    pub fn entry_function(&self) -> Option<&HirFunction> {
        self.entry
            .as_ref()
            .and_then(|id| self.hir.functions.get(id))
    }
}

fn generic_names(generics: &[GenericInfo]) -> Vec<String> {
    generics
        .iter()
        .map(|generic| generic.name.clone())
        .collect()
}

fn type_module(ty: &Ty) -> Option<String> {
    match ty {
        Ty::Struct(path) | Ty::Enum(path) => Some(path.module.clone()),
        _ => None,
    }
}

fn impl_type_key(ty: &Ty) -> String {
    format!("{ty}")
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn is_builtin_effect(name: &str) -> bool {
    saq_ast::is_builtin_effect(name)
}

fn trait_reaches(
    traits: &BTreeMap<TraitId, HirTrait>,
    current: &str,
    target: &str,
    seen: &mut BTreeSet<String>,
) -> bool {
    if !seen.insert(current.to_string()) {
        return false;
    }
    let Some(trait_def) = traits.get(current) else {
        return false;
    };
    for supertrait in &trait_def.supertraits {
        if supertrait == target || trait_reaches(traits, supertrait, target, seen) {
            return true;
        }
    }
    false
}

fn type_satisfies_trait(
    program: &HirProgram,
    ty: &Ty,
    trait_id: &str,
    generics: &[GenericInfo],
) -> bool {
    match ty {
        Ty::Param(name) => generics
            .iter()
            .find(|generic| &generic.name == name)
            .map(|generic| {
                generic
                    .bounds
                    .iter()
                    .any(|bound| bound == trait_id || trait_extends(program, bound, trait_id))
            })
            .unwrap_or(false),
        Ty::Error => true,
        _ if ty.contains_param() => true,
        _ => program.find_impl(trait_id, ty).is_some(),
    }
}

fn struct_abi_policy(attrs: &[saq_ast::Attribute]) -> Result<StructAbi, String> {
    let mut policy = StructAbi::Resilient;
    for attr in attrs {
        if attr.name != "abi" {
            continue;
        }
        let value = attr.args.first().map(String::as_str).unwrap_or("");
        policy = match value {
            "frozen" => StructAbi::Frozen,
            "resilient" => StructAbi::Resilient,
            other => {
                return Err(format!(
                    "unknown ABI policy `{other}`; expected `frozen` or `resilient`"
                ))
            }
        };
    }
    Ok(policy)
}

fn validate_drop_trait(
    diagnostics: &mut Vec<Diagnostic>,
    decl: &TraitDecl,
    methods: &[HirTraitMethod],
) {
    let error = |diagnostics: &mut Vec<Diagnostic>, message: &str| {
        diagnostics.push(Diagnostic::error("S060", message).at(decl.span));
    };
    if !decl.generics.is_empty() || !decl.associated_types.is_empty() {
        error(
            diagnostics,
            "the Drop interface may not declare generics or associated types",
        );
        return;
    }
    if methods.len() != 1 || methods[0].name != "drop" {
        error(
            diagnostics,
            "the Drop interface must declare exactly `fn drop(self: &mut Self) -> void`",
        );
        return;
    }
    let method = &methods[0];
    let valid_receiver = matches!(
        method.params.as_slice(),
        [Ty::Ref {
            mutable: true,
            inner,
            ..
        }] if **inner == Ty::Param("Self".into())
    );
    if !valid_receiver || method.ret != Ty::Void {
        error(
            diagnostics,
            "the Drop interface method must be `fn drop(self: &mut Self) -> void`",
        );
    }
}
