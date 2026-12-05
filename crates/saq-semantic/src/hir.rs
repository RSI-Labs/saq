//! Checked, name-resolved HIR consumed by the LLVM backend.
//!
//! HIR is intentionally monomorphic-friendly: generic templates carry
//! `Ty::Param`/`ArraySize::Param`, and the backend substitutes them when it
//! instantiates a function or type.

use crate::ty::{ArraySize, DynTrait, Lifetime, Subst, Ty, TypePath};
use saq_ast::{AssignOp, BinaryOp, LiteralPattern, PrimitiveType, UnaryOp};
use saq_common::Span;
use std::collections::{BTreeMap, BTreeSet};

pub type FunctionId = String;
pub type StructId = String;
pub type EnumId = String;
pub type TraitId = String;
pub type ConstId = String;
pub type LocalId = u32;

pub fn mangle_module(module: &str) -> String {
    module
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

pub fn function_symbol(module: &str, name: &str) -> String {
    format!("saq_{}_{}", mangle_module(module), sanitize(name))
}

pub fn sanitize(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct HirProgram {
    pub modules: BTreeSet<String>,
    pub functions: BTreeMap<FunctionId, HirFunction>,
    pub structs: BTreeMap<StructId, HirStruct>,
    pub enums: BTreeMap<EnumId, HirEnum>,
    pub traits: BTreeMap<TraitId, HirTrait>,
    pub impls: Vec<HirImpl>,
    pub consts: BTreeMap<ConstId, HirConst>,
    pub effect_policies: BTreeMap<String, saq_ast::EffectPolicy>,
    pub entry: Option<FunctionId>,
}

impl HirProgram {
    pub fn empty() -> Self {
        Self {
            modules: BTreeSet::new(),
            functions: BTreeMap::new(),
            structs: BTreeMap::new(),
            enums: BTreeMap::new(),
            traits: BTreeMap::new(),
            impls: Vec::new(),
            consts: BTreeMap::new(),
            effect_policies: BTreeMap::new(),
            entry: None,
        }
    }

    pub fn function(&self, id: &str) -> Option<&HirFunction> {
        self.functions.get(id)
    }

    pub fn struct_by_ty(&self, ty: &Ty) -> Option<&HirStruct> {
        match ty {
            Ty::Struct(path) => self.structs.get(&format!("{}::{}", path.module, path.name)),
            _ => None,
        }
    }

    pub fn enum_by_ty(&self, ty: &Ty) -> Option<&HirEnum> {
        match ty {
            Ty::Enum(path) => self.enums.get(&format!("{}::{}", path.module, path.name)),
            _ => None,
        }
    }

    pub fn trait_by_id(&self, id: &str) -> Option<&HirTrait> {
        self.traits.get(id)
    }

    /// Find the maximal impl of `trait_id` for `self_ty`.
    ///
    /// Coherence guarantees overlapping impls form a strict specialization
    /// chain. The tie-break by `impl_order_key` makes selection independent of
    /// module/declaration order even if an invalid program bypasses coherence.
    pub fn find_impl(&self, trait_id: &str, self_ty: &Ty) -> Option<(&HirImpl, Subst)> {
        self.find_best_impl(
            |implementation| implementation.trait_id.as_deref() == Some(trait_id),
            self_ty,
        )
    }

    pub fn find_impl_with_args(
        &self,
        trait_id: &str,
        trait_args: &[Ty],
        self_ty: &Ty,
    ) -> Option<(&HirImpl, Subst)> {
        let candidates = self
            .impls
            .iter()
            .filter(|implementation| {
                implementation.trait_id.as_deref() == Some(trait_id)
                    && implementation.trait_args.len() == trait_args.len()
                    && implementation
                        .trait_args
                        .iter()
                        .zip(trait_args)
                        .all(|(left, right)| left == right)
            })
            .filter_map(|implementation| {
                match_type(&implementation.self_ty, self_ty).map(|subst| (implementation, subst))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return None;
        }
        let mut maximal = Vec::new();
        for (index, (candidate, _)) in candidates.iter().enumerate() {
            let dominated = candidates
                .iter()
                .enumerate()
                .any(|(other_index, (other, _))| {
                    other_index != index
                        && impl_strictly_more_specific(&other.self_ty, &candidate.self_ty)
                });
            if !dominated {
                maximal.push(index);
            }
        }
        if maximal.is_empty() {
            maximal.extend(0..candidates.len());
        }
        maximal.sort_by_key(|index| impl_order_key(candidates[*index].0));
        let (implementation, subst) = &candidates[maximal[0]];
        Some((*implementation, subst.clone()))
    }

    pub fn find_inherent_impl(&self, self_ty: &Ty) -> Option<(&HirImpl, Subst)> {
        self.find_best_impl(|implementation| implementation.trait_id.is_none(), self_ty)
    }

    pub fn find_method_impl(&self, method: &str, self_ty: &Ty) -> Option<(&HirImpl, Subst)> {
        self.find_best_impl(
            |implementation| implementation.methods.contains_key(method),
            self_ty,
        )
    }

    pub fn find_inherent_method_impl(
        &self,
        method: &str,
        self_ty: &Ty,
    ) -> Option<(&HirImpl, Subst)> {
        self.find_best_impl(
            |implementation| {
                implementation.trait_id.is_none() && implementation.methods.contains_key(method)
            },
            self_ty,
        )
    }

    fn find_best_impl<F>(&self, predicate: F, self_ty: &Ty) -> Option<(&HirImpl, Subst)>
    where
        F: Fn(&HirImpl) -> bool,
    {
        let candidates = self
            .impls
            .iter()
            .filter(|implementation| predicate(implementation))
            .filter_map(|implementation| {
                match_type(&implementation.self_ty, self_ty).map(|subst| (implementation, subst))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return None;
        }
        let mut maximal = Vec::new();
        for (index, (candidate, _)) in candidates.iter().enumerate() {
            let dominated = candidates
                .iter()
                .enumerate()
                .any(|(other_index, (other, _))| {
                    other_index != index
                        && impl_strictly_more_specific(&other.self_ty, &candidate.self_ty)
                });
            if !dominated {
                maximal.push(index);
            }
        }
        if maximal.is_empty() {
            maximal.extend(0..candidates.len());
        }
        maximal.sort_by_key(|index| impl_order_key(candidates[*index].0));
        let (implementation, subst) = &candidates[maximal[0]];
        Some((*implementation, subst.clone()))
    }

    pub fn resolve_method(&self, self_ty: &Ty, name: &str) -> Option<(FunctionId, Subst, bool)> {
        if let Ty::Dyn(traits) = self_ty {
            for dynamic_trait in traits {
                if let Some(tr) = self.traits.get(&dynamic_trait.trait_id) {
                    if let Some((index, method)) = tr
                        .methods
                        .iter()
                        .enumerate()
                        .find(|(_, method)| method.name == name)
                    {
                        let _ = (index, method);
                        return None; // handled as dynamic dispatch by the checker
                    }
                }
            }
        }
        if let Some((implementation, subst)) = self.find_inherent_method_impl(name, self_ty) {
            if let Some(id) = implementation.methods.get(name) {
                return Some((id.clone(), subst, true));
            }
        }
        for trait_id in known_traits(self_ty, self) {
            if let Some((implementation, subst)) = self.find_impl(&trait_id, self_ty) {
                if let Some(id) = implementation.methods.get(name) {
                    return Some((id.clone(), subst, true));
                }
            }
        }
        None
    }
}

fn known_traits(self_ty: &Ty, program: &HirProgram) -> Vec<String> {
    match self_ty {
        Ty::Dyn(traits) => traits
            .iter()
            .map(|dynamic_trait| dynamic_trait.trait_id.clone())
            .collect(),
        _ => program
            .impls
            .iter()
            .filter_map(|implementation| implementation.trait_id.clone())
            .filter(|trait_id| program.find_impl(trait_id, self_ty).is_some())
            .collect(),
    }
}

/// `specific` is at least as specific as `general`: every instance of
/// `specific` can be obtained by instantiating `general`'s parameters.
pub fn impl_more_specific(specific: &Ty, general: &Ty) -> bool {
    match_type(general, specific).is_some()
}

pub fn impl_strictly_more_specific(specific: &Ty, general: &Ty) -> bool {
    impl_more_specific(specific, general) && !impl_more_specific(general, specific)
}

/// Deterministic ordering key for impls that match the same concrete type.
pub fn impl_order_key(implementation: &HirImpl) -> String {
    let methods = implementation.methods.keys().cloned().collect::<Vec<_>>();
    format!(
        "{}|{}|{:?}|{:?}",
        implementation.module,
        implementation.trait_id.as_deref().unwrap_or(""),
        implementation.self_ty,
        methods
    )
}

/// Whether two impl self-type patterns can be instantiated to the same type.
/// Parameters from each side are independent, so repeated variables are
/// checked within each pattern.
pub fn impl_patterns_overlap(left: &Ty, right: &Ty) -> bool {
    let left = abstract_impl_pattern(left, 0);
    let right = abstract_impl_pattern(right, 1);
    let mut subst = BTreeMap::new();
    let mut consts = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    unify_impl_patterns(&left, &right, &mut subst, &mut consts, &mut aliases, 0)
}

fn abstract_impl_pattern(ty: &Ty, side: u8) -> Ty {
    let variable = |name: &str| format!("\0{side}:{name}");
    match ty {
        Ty::Param(name) => Ty::Param(variable(name)),
        Ty::Infer(id) => Ty::Param(variable(&format!("?{id}"))),
        Ty::Struct(path) => Ty::Struct(TypePath {
            module: path.module.clone(),
            name: path.name.clone(),
            lifetimes: path.lifetimes.clone(),
            args: path
                .args
                .iter()
                .map(|arg| abstract_impl_pattern(arg, side))
                .collect(),
        }),
        Ty::Enum(path) => Ty::Enum(TypePath {
            module: path.module.clone(),
            name: path.name.clone(),
            lifetimes: path.lifetimes.clone(),
            args: path
                .args
                .iter()
                .map(|arg| abstract_impl_pattern(arg, side))
                .collect(),
        }),
        Ty::Array(element, size) => Ty::Array(
            Box::new(abstract_impl_pattern(element, side)),
            match size {
                ArraySize::Const(value) => ArraySize::Const(*value),
                ArraySize::Param(name) => ArraySize::Param(variable(name)),
            },
        ),
        Ty::Slice(element) => Ty::Slice(Box::new(abstract_impl_pattern(element, side))),
        Ty::Ref {
            mutable,
            lifetime,
            inner,
        } => Ty::Ref {
            mutable: *mutable,
            lifetime: lifetime.clone(),
            inner: Box::new(abstract_impl_pattern(inner, side)),
        },
        Ty::Ptr(element) => Ty::Ptr(Box::new(abstract_impl_pattern(element, side))),
        Ty::Rc(element) => Ty::Rc(Box::new(abstract_impl_pattern(element, side))),
        Ty::Gc(element) => Ty::Gc(Box::new(abstract_impl_pattern(element, side))),
        Ty::Task(element) => Ty::Task(Box::new(abstract_impl_pattern(element, side))),
        Ty::Range(element) => Ty::Range(Box::new(abstract_impl_pattern(element, side))),
        Ty::Fn {
            binders,
            params,
            ret,
        } => Ty::Fn {
            binders: binders.clone(),
            params: params
                .iter()
                .map(|param| abstract_impl_pattern(param, side))
                .collect(),
            ret: Box::new(abstract_impl_pattern(ret, side)),
        },
        Ty::Closure { params, ret } => Ty::Closure {
            params: params
                .iter()
                .map(|param| abstract_impl_pattern(param, side))
                .collect(),
            ret: Box::new(abstract_impl_pattern(ret, side)),
        },
        other => other.clone(),
    }
}

fn resolve_pattern_type(ty: &Ty, subst: &BTreeMap<String, Ty>, depth: usize) -> Ty {
    if depth > 64 {
        return ty.clone();
    }
    if let Ty::Param(name) = ty {
        if let Some(bound) = subst.get(name) {
            return resolve_pattern_type(bound, subst, depth + 1);
        }
    }
    ty.clone()
}

fn pattern_occurs(name: &str, ty: &Ty, subst: &BTreeMap<String, Ty>, depth: usize) -> bool {
    if depth > 64 {
        return true;
    }
    match ty {
        Ty::Param(other) => {
            other == name
                || subst
                    .get(other)
                    .map(|bound| pattern_occurs(name, bound, subst, depth + 1))
                    .unwrap_or(false)
        }
        Ty::Struct(path) | Ty::Enum(path) => path
            .args
            .iter()
            .any(|arg| pattern_occurs(name, arg, subst, depth + 1)),
        Ty::Array(element, size) => {
            pattern_occurs(name, element, subst, depth + 1)
                || matches!(size, ArraySize::Param(other) if other == name)
        }
        Ty::Slice(element)
        | Ty::Ptr(element)
        | Ty::Rc(element)
        | Ty::Gc(element)
        | Ty::Task(element)
        | Ty::Range(element) => pattern_occurs(name, element, subst, depth + 1),
        Ty::Ref { inner, .. } => pattern_occurs(name, inner, subst, depth + 1),
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            params
                .iter()
                .any(|param| pattern_occurs(name, param, subst, depth + 1))
                || pattern_occurs(name, ret, subst, depth + 1)
        }
        _ => false,
    }
}

fn bind_pattern_variable(name: &str, ty: &Ty, subst: &mut BTreeMap<String, Ty>) -> bool {
    if let Ty::Param(other) = ty {
        if other == name {
            return true;
        }
    }
    if pattern_occurs(name, ty, subst, 0) {
        return false;
    }
    subst.insert(name.to_string(), ty.clone());
    true
}

fn resolve_const_alias(name: &str, aliases: &BTreeMap<String, String>) -> String {
    let mut current = name.to_string();
    for _ in 0..64 {
        let Some(next) = aliases.get(&current) else {
            break;
        };
        if *next == current {
            break;
        }
        current = next.clone();
    }
    current
}

fn set_const_value(
    name: &str,
    value: u64,
    consts: &mut BTreeMap<String, u64>,
    aliases: &BTreeMap<String, String>,
) -> bool {
    let name = resolve_const_alias(name, aliases);
    match consts.get(&name) {
        Some(existing) => *existing == value,
        None => {
            consts.insert(name, value);
            true
        }
    }
}

fn unify_const_variables(
    left: &str,
    right: &str,
    consts: &BTreeMap<String, u64>,
    aliases: &mut BTreeMap<String, String>,
) -> bool {
    let left = resolve_const_alias(left, aliases);
    let right = resolve_const_alias(right, aliases);
    if left == right {
        return true;
    }
    if let Some(value) = consts.get(&left) {
        if let Some(other) = consts.get(&right) {
            return value == other;
        }
        aliases.insert(right, left);
        return true;
    }
    if consts.contains_key(&right) {
        aliases.insert(left, right);
        return true;
    }
    aliases.insert(left, right);
    true
}

fn unify_impl_patterns(
    left: &Ty,
    right: &Ty,
    subst: &mut BTreeMap<String, Ty>,
    consts: &mut BTreeMap<String, u64>,
    aliases: &mut BTreeMap<String, String>,
    depth: usize,
) -> bool {
    if depth > 64 {
        return false;
    }
    let left = resolve_pattern_type(left, subst, depth);
    let right = resolve_pattern_type(right, subst, depth);
    match (&left, &right) {
        (Ty::Param(name), _) => bind_pattern_variable(name, &right, subst),
        (_, Ty::Param(name)) => bind_pattern_variable(name, &left, subst),
        (Ty::Struct(a), Ty::Struct(b)) | (Ty::Enum(a), Ty::Enum(b))
            if a.module == b.module && a.name == b.name && a.args.len() == b.args.len() =>
        {
            a.args
                .iter()
                .zip(&b.args)
                .all(|(a, b)| unify_impl_patterns(a, b, subst, consts, aliases, depth + 1))
        }
        (Ty::Array(a_el, a_len), Ty::Array(b_el, b_len)) => {
            let sizes = match (a_len, b_len) {
                (ArraySize::Const(a), ArraySize::Const(b)) => a == b,
                (ArraySize::Param(a), ArraySize::Const(b)) => {
                    set_const_value(a, *b, consts, aliases)
                }
                (ArraySize::Const(a), ArraySize::Param(b)) => {
                    set_const_value(b, *a, consts, aliases)
                }
                (ArraySize::Param(a), ArraySize::Param(b)) => {
                    unify_const_variables(a, b, consts, aliases)
                }
            };
            sizes && unify_impl_patterns(a_el, b_el, subst, consts, aliases, depth + 1)
        }
        (Ty::Slice(a), Ty::Slice(b))
        | (Ty::Ptr(a), Ty::Ptr(b))
        | (Ty::Rc(a), Ty::Rc(b))
        | (Ty::Gc(a), Ty::Gc(b))
        | (Ty::Task(a), Ty::Task(b))
        | (Ty::Range(a), Ty::Range(b)) => {
            unify_impl_patterns(a, b, subst, consts, aliases, depth + 1)
        }
        (
            Ty::Ref {
                mutable: a_mut,
                inner: a_inner,
                ..
            },
            Ty::Ref {
                mutable: b_mut,
                inner: b_inner,
                ..
            },
        ) => {
            a_mut == b_mut
                && unify_impl_patterns(a_inner, b_inner, subst, consts, aliases, depth + 1)
        }
        (
            Ty::Fn {
                params: a_params,
                ret: a_ret,
                ..
            },
            Ty::Fn {
                params: b_params,
                ret: b_ret,
                ..
            },
        )
        | (
            Ty::Closure {
                params: a_params,
                ret: a_ret,
            },
            Ty::Closure {
                params: b_params,
                ret: b_ret,
            },
        ) if a_params.len() == b_params.len() => {
            a_params
                .iter()
                .zip(b_params)
                .all(|(a, b)| unify_impl_patterns(a, b, subst, consts, aliases, depth + 1))
                && unify_impl_patterns(a_ret, b_ret, subst, consts, aliases, depth + 1)
        }
        _ => left == right,
    }
}

/// Structural match of a template type against a concrete type, producing a
/// substitution for parameters. This is used for generic impl lookup.
pub fn match_type(pattern: &Ty, concrete: &Ty) -> Option<Subst> {
    let mut subst = Subst::default();
    if match_type_into(pattern, concrete, &mut subst) {
        Some(subst)
    } else {
        None
    }
}

fn match_type_into(pattern: &Ty, concrete: &Ty, subst: &mut Subst) -> bool {
    match (pattern, concrete) {
        (Ty::Param(name), concrete) => {
            if let Some(existing) = subst.types.get(name) {
                existing == concrete
            } else {
                subst.types.insert(name.clone(), concrete.clone());
                true
            }
        }
        (Ty::Struct(a), Ty::Struct(b)) | (Ty::Enum(a), Ty::Enum(b))
            if a.module == b.module && a.name == b.name && a.args.len() == b.args.len() =>
        {
            a.args
                .iter()
                .zip(&b.args)
                .all(|(a, b)| match_type_into(a, b, subst))
        }
        (Ty::Array(a_el, a_len), Ty::Array(b_el, b_len)) => {
            if let ArraySize::Param(name) = a_len {
                match b_len {
                    ArraySize::Const(value) => {
                        if let Some(existing) = subst.consts.get(name) {
                            existing == value
                        } else {
                            subst.consts.insert(name.clone(), *value);
                            true
                        }
                    }
                    ArraySize::Param(other) => name == other,
                }
            } else {
                a_len == b_len && match_type_into(a_el, b_el, subst)
            }
        }
        (Ty::Slice(a), Ty::Slice(b)) => match_type_into(a, b, subst),
        (
            Ty::Ref {
                mutable: a_mut,
                inner: a_inner,
                ..
            },
            Ty::Ref {
                mutable: b_mut,
                inner: b_inner,
                ..
            },
        ) => a_mut == b_mut && match_type_into(a_inner, b_inner, subst),
        (Ty::Ptr(a), Ty::Ptr(b)) => match_type_into(a, b, subst),
        (
            Ty::Fn {
                params: a_params,
                ret: a_ret,
                ..
            },
            Ty::Fn {
                params: b_params,
                ret: b_ret,
                ..
            },
        )
        | (
            Ty::Closure {
                params: a_params,
                ret: a_ret,
            },
            Ty::Closure {
                params: b_params,
                ret: b_ret,
            },
        ) if a_params.len() == b_params.len() => {
            a_params
                .iter()
                .zip(b_params)
                .all(|(a, b)| match_type_into(a, b, subst))
                && match_type_into(a_ret, b_ret, subst)
        }
        (Ty::Task(a), Ty::Task(b)) => match_type_into(a, b, subst),
        (a, b) => a == b,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GenericKind {
    Type,
    Constructor(usize),
    Const(Ty),
    Lifetime,
}

#[derive(Clone, Debug)]
pub struct GenericInfo {
    pub name: String,
    pub kind: GenericKind,
    pub bounds: Vec<TraitId>,
    /// Lifetime arguments parallel to `bounds`.
    pub bound_lifetimes: Vec<Vec<Lifetime>>,
    /// Bounds introduced with `for<'a> Trait`.
    pub higher_ranked_bounds: Vec<(Vec<String>, TraitId, Vec<Lifetime>)>,
    /// Outlives bounds such as `'a: 'b` on a lifetime parameter.
    pub lifetime_bounds: Vec<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirCaptureSlot {
    pub slot: LocalId,
    pub name: String,
    pub ty: Ty,
    pub by_ref: bool,
    pub mutable: bool,
}

#[derive(Clone, Debug)]
pub struct HirParam {
    pub slot: LocalId,
    pub name: String,
    pub ty: Ty,
    pub is_self: bool,
    pub mutable: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirFunction {
    pub id: FunctionId,
    pub module: String,
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub params: Vec<HirParam>,
    pub ret: Ty,
    pub effects: BTreeSet<String>,
    pub is_async: bool,
    pub is_unsafe: bool,
    pub is_public: bool,
    pub is_closure: bool,
    pub self_ty: Option<Ty>,
    pub effects_explicit: bool,
    pub abi: Option<String>,
    pub captures: Vec<HirCaptureSlot>,
    pub body: Option<HirBlock>,
    pub contract: HirContract,
    pub attrs: Vec<String>,
    /// Declaration-only erased generic imported from a binary module.
    pub erased_generic: bool,
    /// Concrete instantiations exported by a source-less binary module.
    pub monomorphizations: Vec<String>,
    /// Declaration-only non-erased generic imported from a binary module.
    pub monomorphization_abi: bool,
    /// Compile-time `where` constraints such as `where N > 0`.
    pub value_constraints: Vec<saq_ast::Expr>,
    pub span: Span,
    pub path: Option<std::path::PathBuf>,
}

impl HirFunction {
    pub fn unit() -> Ty {
        Ty::Void
    }

    pub fn is_extern(&self) -> bool {
        self.body.is_none()
    }

    pub fn param_slots(&self) -> impl Iterator<Item = (LocalId, &Ty)> {
        self.params.iter().map(|param| (param.slot, &param.ty))
    }

    pub fn symbol(&self) -> String {
        let tail = self.id.rsplit("::").next().unwrap_or(&self.name);
        function_symbol(&self.module, tail)
    }
}

#[derive(Clone, Debug)]
pub struct HirContract {
    pub requires: Vec<HirExpr>,
    pub ensures: Vec<HirExpr>,
    pub result_slot: Option<LocalId>,
    pub span: Option<Span>,
}

impl HirContract {
    pub fn is_empty(&self) -> bool {
        self.requires.is_empty() && self.ensures.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StructAbi {
    #[default]
    Resilient,
    Frozen,
}

#[derive(Clone, Debug)]
pub struct HirStruct {
    pub id: StructId,
    pub module: String,
    pub name: String,
    pub abi: StructAbi,
    /// Explicit `@abi(resilient)` uses the field-accessor ABI across modules.
    pub explicit_resilient: bool,
    /// Concrete generic instantiations whose accessors a binary module exports.
    pub accessor_monomorphizations: Vec<String>,
    pub generics: Vec<GenericInfo>,
    pub fields: Vec<HirField>,
    pub invariants: Vec<HirExpr>,
    pub invariant_self: LocalId,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirField {
    pub name: String,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirEnum {
    pub id: EnumId,
    pub module: String,
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub variants: Vec<HirVariant>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirVariant {
    pub name: String,
    pub fields: Vec<HirField>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirTrait {
    pub id: TraitId,
    pub module: String,
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub supertraits: Vec<TraitId>,
    pub associated_types: BTreeMap<String, HirAssociatedType>,
    pub methods: Vec<HirTraitMethod>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirAssociatedType {
    pub generics: Vec<GenericInfo>,
    pub bounds: Vec<TraitId>,
}

#[derive(Clone, Debug)]
pub struct HirAssociatedValue {
    pub generics: Vec<GenericInfo>,
    pub ty: Ty,
}

#[derive(Clone, Debug)]
pub struct HirTraitMethod {
    pub name: String,
    /// Parameters including the receiver when `has_self` is true.
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub effects: BTreeSet<String>,
    pub effects_explicit: bool,
    pub has_self: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirImpl {
    pub trait_id: Option<TraitId>,
    pub trait_lifetimes: Vec<Lifetime>,
    pub trait_args: Vec<Ty>,
    pub self_ty: Ty,
    pub generics: Vec<GenericInfo>,
    pub associated_types: BTreeMap<String, HirAssociatedValue>,
    pub methods: BTreeMap<String, FunctionId>,
    pub module: String,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConstValue {
    Int(i128),
    UInt(u128),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(String),
    Unit,
    Array(Vec<ConstValue>),
}

#[derive(Clone, Debug)]
pub struct HirConst {
    pub id: ConstId,
    pub module: String,
    pub name: String,
    pub ty: Ty,
    pub value: ConstValue,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirBlock {
    pub statements: Vec<HirStmt>,
    pub tail: Option<Box<HirExpr>>,
    pub span: Span,
}

impl HirBlock {
    pub fn ty(&self) -> Ty {
        self.tail
            .as_ref()
            .map(|expr| expr.ty.clone())
            .unwrap_or(Ty::Void)
    }
}

#[derive(Clone, Debug)]
pub struct HirStmt {
    pub kind: HirStmtKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum HirStmtKind {
    Let {
        slot: LocalId,
        name: String,
        mutable: bool,
        ty: Ty,
        init: Option<HirExpr>,
    },
    Expr(HirExpr),
    Return(Option<HirExpr>),
    Break,
    Continue,
    While {
        condition: HirExpr,
        body: HirBlock,
    },
    For {
        slot: LocalId,
        name: String,
        mutable: bool,
        element_ty: Ty,
        iter: HirExpr,
        kind: ForKind,
        body: HirBlock,
    },
    Loop {
        body: HirBlock,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForKind {
    Range { inclusive: bool },
    Array,
    Slice,
    String,
}

#[derive(Clone, Debug)]
pub struct HirExpr {
    pub kind: HirExprKind,
    pub ty: Ty,
    pub span: Span,
}

impl HirExpr {
    pub fn new(kind: HirExprKind, ty: Ty, span: Span) -> Self {
        Self { kind, ty, span }
    }

    pub fn is_place(&self) -> bool {
        matches!(
            self.kind,
            HirExprKind::Local(_)
                | HirExprKind::Field { .. }
                | HirExprKind::Index { .. }
                | HirExprKind::Deref(_)
        )
    }
}

#[derive(Clone, Debug)]
pub enum HirExprKind {
    Int {
        value: u128,
    },
    Float {
        value: f64,
    },
    Bool(bool),
    Char(char),
    Str(String),
    Unit,
    SizeOf(Ty),
    Array(Vec<HirExpr>),
    Local(LocalId),
    Const(ConstId),
    Field {
        base: Box<HirExpr>,
        index: usize,
        name: String,
    },
    Index {
        base: Box<HirExpr>,
        index: Box<HirExpr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<HirExpr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<HirExpr>,
        rhs: Box<HirExpr>,
    },
    Assign {
        target: HirPlace,
        op: AssignOp,
        value: Box<HirExpr>,
    },
    Call {
        target: CallTarget,
        args: Vec<HirExpr>,
    },
    Cast {
        expr: Box<HirExpr>,
    },
    StructLit {
        struct_id: StructId,
        fields: Vec<HirExpr>,
    },
    EnumCtor {
        enum_id: EnumId,
        variant: usize,
        fields: Vec<HirExpr>,
    },
    If {
        condition: Box<HirExpr>,
        then_block: HirBlock,
        else_branch: Option<Box<HirExpr>>,
    },
    Match {
        scrutinee: Box<HirExpr>,
        arms: Vec<HirArm>,
    },
    Block(HirBlock),
    Borrow {
        mutable: bool,
        expr: Box<HirExpr>,
    },
    Deref(Box<HirExpr>),
    Await(Box<HirExpr>),
    Old(Box<HirExpr>),
    Unsafe(HirBlock),
    Closure {
        function: FunctionId,
        captures: Vec<HirCaptureInit>,
    },
    FnRef {
        function: FunctionId,
        type_args: Vec<Ty>,
        const_args: Vec<u64>,
    },
    Range {
        start: Option<Box<HirExpr>>,
        end: Option<Box<HirExpr>>,
        inclusive: bool,
    },
}

#[derive(Clone, Debug)]
pub struct HirCaptureInit {
    pub source: HirExpr,
    pub by_ref: bool,
    pub mutable: bool,
}

#[derive(Clone, Debug)]
pub enum CallTarget {
    Function {
        id: FunctionId,
        type_args: Vec<Ty>,
        const_args: Vec<u64>,
    },
    Intrinsic(Intrinsic),
    TraitMethod {
        trait_id: TraitId,
        method: usize,
        self_ty: Ty,
    },
    Dynamic {
        trait_id: TraitId,
        method: usize,
    },
    ClosureValue(Box<HirExpr>),
    FnValue(Box<HirExpr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intrinsic {
    Print,
    Println,
    Alloc,
    Free,
    PtrOffset,
    NullPtr,
    PtrMove,
    MemCopy,
    MemSet,
    MemZero,
    MemCompare,
    PtrIsNull,
    PtrRead,
    PtrWrite,
    Panic,
    Exit,
    Assert,
    Len,
    SizeOf,
    StringEq,
    StrCmp,
    StrClone,
    StrFromBytes,
    StrConcat,
    StrCopyTo,
    StrFindByte,
    StrLine,
    StrHash,
    StrToUpper,
    StrToLower,
    StrTrim,
    StrReplace,
    StrSubstring,
    HashBytes,
    BufferAppend,
    StrContains,
    StrStarts,
    StrEnds,
    Base64Encode,
    Sha256,
    Sha512,
    HmacSha256,
    Compress,
    Decompress,
    Base64Decode,
    HexEncode,
    HexDecode,
    UrlEncode,
    UrlDecode,
    ParseI64,
    I64ToString,
    ParseF64,
    F64ToString,
    Sqrt,
    Floor,
    Ceil,
    Abs,
    Sin,
    Cos,
    Tan,
    Exp,
    Log,
    PowF64,
    Min,
    Max,
    TaskCancel,
    YieldNow,
    AllocBalance,
    TaskPoll,
    RcNew,
    RcClone,
    RcGet,
    RcCount,
    GcNew,
    GcGet,
    GcCollect,
    GcCollectConcurrent,
    GcLive,
    GcMoves,
    GcMarkers,
    GcParallelCollections,
    GcStress,
    FileRead,
    FileWrite,
    FileExists,
    ThreadSpawn,
    ThreadJoin,
    ThreadId,
    ThreadYield,
    ThreadName,
    ThreadSetName,
    ThreadHandleId,
    CallI64,
    CallString,
    SandboxRun,
    MutexNew,
    MutexLock,
    MutexUnlock,
    ChannelNew,
    ChannelSend,
    ChannelRecv,
    AtomicNew,
    AtomicLoad,
    AtomicStore,
    AtomicAdd,
    AtomicSwap,
    AtomicCompareExchange,
    ProcessId,
    ProcessRun,
    ProcessArgs,
    ArgCount,
    ArgAt,
    TimeNow,
    SleepMs,
    RandomU64,
    EnvGet,
    EnvSet,
    OsName,
    Hostname,
    UnameInfo,
    Dlopen,
    Dlsym,
    Dlclose,
    Dlerror,
    SharedCreate,
    SharedOpen,
    SharedRead,
    SharedWrite,
    SharedClose,
    SharedUnlink,
    NetConnect,
    NetSend,
    NetRecv,
    NetClose,
    NetListen,
    NetAccept,
    UdpSocket,
    UdpBind,
    UdpSend,
    UdpRecv,
    UdpClose,
    NetSetNonblocking,
    NetWaitReadable,
    NetWaitWritable,
    NetTrySend,
    NetTryRecv,
    NetConnectTimeout,
    NetInterfaces,
    NetInterfaceAddresses,
    NetInterfaceIsUp,
    NetInterfaceMac,
    IpIsIpv4,
    IpIsIpv6,
    IpIsLoopback,
    IpIsPrivate,
    IpIsMulticast,
    DnsResolve,
    HttpGet,
    HttpPost,
    HttpServe,
    TlsConnect,
    TlsConnectInsecure,
    TlsServer,
    TlsAccept,
    TlsSend,
    TlsRecv,
    TlsClose,
    TlsListenerClose,
    FsCapability,
    FsRead,
    FsWrite,
    FsAllowed,
    FsClose,
    PathJoin,
    PathDirname,
    PathBasename,
    PathExtension,
    DirCreate,
    DirRemove,
    FileRemove,
    FileRename,
    DirList,
    FileAppend,
    IsDir,
}

impl Intrinsic {
    pub fn effects(self) -> &'static [&'static str] {
        match self {
            Intrinsic::Print | Intrinsic::Println => &["io"],
            Intrinsic::FileRead | Intrinsic::FileWrite | Intrinsic::FileExists => &["io"],
            Intrinsic::ThreadSpawn | Intrinsic::ThreadJoin | Intrinsic::ThreadId | Intrinsic::ThreadYield | Intrinsic::ThreadName | Intrinsic::ThreadSetName | Intrinsic::ThreadHandleId => &["thread"],
            Intrinsic::CallI64 => &["io", "network", "state", "alloc", "process", "unsafe", "time", "random", "ffi", "thread", "sync"],
            Intrinsic::CallString => &["io", "network", "state", "alloc", "process", "unsafe", "time", "random", "ffi", "thread", "sync"],
            Intrinsic::MutexNew
            | Intrinsic::MutexLock
            | Intrinsic::MutexUnlock
            | Intrinsic::ChannelNew
            | Intrinsic::ChannelSend
            | Intrinsic::ChannelRecv
            | Intrinsic::AtomicNew
            | Intrinsic::AtomicLoad
            | Intrinsic::AtomicStore
            | Intrinsic::AtomicAdd
            | Intrinsic::AtomicSwap
            | Intrinsic::AtomicCompareExchange => &["sync"],
            Intrinsic::ProcessId
            | Intrinsic::ProcessRun
            | Intrinsic::ProcessArgs
            | Intrinsic::ArgCount
            | Intrinsic::ArgAt
            | Intrinsic::SandboxRun
            | Intrinsic::SharedCreate
            | Intrinsic::SharedOpen
            | Intrinsic::SharedRead
            | Intrinsic::SharedWrite
            | Intrinsic::SharedClose
            | Intrinsic::SharedUnlink => &["process"],
            Intrinsic::NetConnect
            | Intrinsic::NetSend
            | Intrinsic::NetRecv
            | Intrinsic::NetClose
            | Intrinsic::NetListen
            | Intrinsic::NetAccept
            | Intrinsic::UdpSocket
            | Intrinsic::UdpBind
            | Intrinsic::UdpSend
            | Intrinsic::UdpRecv
            | Intrinsic::UdpClose
            | Intrinsic::NetSetNonblocking
            | Intrinsic::NetWaitReadable
            | Intrinsic::NetWaitWritable
            | Intrinsic::NetTrySend
            | Intrinsic::NetTryRecv
            | Intrinsic::NetConnectTimeout
            | Intrinsic::TlsConnect
            | Intrinsic::TlsConnectInsecure
            | Intrinsic::TlsServer
            | Intrinsic::TlsAccept
            | Intrinsic::TlsSend
            | Intrinsic::TlsRecv
            | Intrinsic::TlsClose
            | Intrinsic::TlsListenerClose => &["network"],
            Intrinsic::HttpGet | Intrinsic::HttpPost | Intrinsic::HttpServe => &["network"],
            Intrinsic::DnsResolve => &["network"],
            Intrinsic::NetInterfaces | Intrinsic::NetInterfaceAddresses | Intrinsic::NetInterfaceIsUp | Intrinsic::NetInterfaceMac => &["network"],
            Intrinsic::IpIsIpv4 | Intrinsic::IpIsIpv6 | Intrinsic::IpIsLoopback | Intrinsic::IpIsPrivate | Intrinsic::IpIsMulticast => &[],
            Intrinsic::FsCapability
            | Intrinsic::FsRead
            | Intrinsic::FsWrite
            | Intrinsic::FsAllowed
            | Intrinsic::FsClose
            | Intrinsic::DirCreate
            | Intrinsic::DirRemove
            | Intrinsic::FileRemove
            | Intrinsic::FileRename
            | Intrinsic::DirList
            | Intrinsic::FileAppend
            | Intrinsic::IsDir => &["io"],
            Intrinsic::PathJoin | Intrinsic::PathDirname | Intrinsic::PathBasename | Intrinsic::PathExtension => &[],
            Intrinsic::Alloc => &["alloc"],
            Intrinsic::Free => &["alloc"],
            Intrinsic::PtrOffset => &["alloc"],
            Intrinsic::PtrIsNull => &[],
            Intrinsic::NullPtr => &[],
            Intrinsic::PtrMove => &["alloc", "unsafe"],
            Intrinsic::MemCopy | Intrinsic::MemSet | Intrinsic::MemZero | Intrinsic::MemCompare => &["alloc", "unsafe"],
            Intrinsic::PtrRead | Intrinsic::PtrWrite => &["alloc", "unsafe"],
            Intrinsic::Panic => &["process"],
            Intrinsic::Exit => &["process"],
            Intrinsic::Assert => &[],
            Intrinsic::Len | Intrinsic::SizeOf | Intrinsic::StringEq | Intrinsic::StrCmp | Intrinsic::ParseI64 | Intrinsic::ParseF64 => &[],
            Intrinsic::StrClone | Intrinsic::StrFromBytes | Intrinsic::I64ToString | Intrinsic::F64ToString | Intrinsic::Compress | Intrinsic::Decompress | Intrinsic::Sha256 | Intrinsic::Sha512 | Intrinsic::HmacSha256 | Intrinsic::StrConcat => &["alloc"],
            Intrinsic::StrCopyTo => &["alloc", "unsafe"],
            Intrinsic::StrFindByte => &[],
            Intrinsic::StrLine => &[],
            Intrinsic::StrHash => &[],
            Intrinsic::HashBytes => &[],
            Intrinsic::StrToUpper | Intrinsic::StrToLower | Intrinsic::StrTrim | Intrinsic::StrReplace | Intrinsic::StrSubstring => &["alloc"],
            Intrinsic::BufferAppend => &["alloc"],
            Intrinsic::StrContains | Intrinsic::StrStarts | Intrinsic::StrEnds => &[],
            Intrinsic::Base64Encode | Intrinsic::Base64Decode | Intrinsic::HexEncode | Intrinsic::HexDecode | Intrinsic::UrlEncode | Intrinsic::UrlDecode => &[],
            Intrinsic::Sqrt | Intrinsic::Floor | Intrinsic::Ceil | Intrinsic::Abs => &[],
            Intrinsic::Sin | Intrinsic::Cos | Intrinsic::Tan | Intrinsic::Exp | Intrinsic::Log | Intrinsic::PowF64 => &[],
            Intrinsic::Min | Intrinsic::Max => &[],
            Intrinsic::TaskCancel => &["process"],
            Intrinsic::YieldNow => &[],
            Intrinsic::TimeNow => &["time"],
            Intrinsic::SleepMs => &["time"],
            Intrinsic::RandomU64 => &["random"],
            Intrinsic::EnvGet | Intrinsic::EnvSet | Intrinsic::OsName | Intrinsic::Hostname | Intrinsic::UnameInfo => &["process"],
            Intrinsic::Dlopen | Intrinsic::Dlsym | Intrinsic::Dlclose | Intrinsic::Dlerror => &["process", "ffi", "unsafe"],
            Intrinsic::AllocBalance => &[],
            Intrinsic::TaskPoll => &[],
            Intrinsic::RcNew
            | Intrinsic::RcClone
            | Intrinsic::GcNew
            | Intrinsic::GcCollect
            | Intrinsic::GcCollectConcurrent
            | Intrinsic::GcStress => &["alloc"],
            Intrinsic::RcGet
            | Intrinsic::RcCount
            | Intrinsic::GcGet
            | Intrinsic::GcLive
            | Intrinsic::GcMoves
            | Intrinsic::GcMarkers
            | Intrinsic::GcParallelCollections => &[],
        }
    }
}

#[derive(Clone, Debug)]
pub enum HirPlace {
    Local(LocalId),
    Field {
        base: Box<HirPlace>,
        index: usize,
    },
    Index {
        base: Box<HirPlace>,
        index: Box<HirExpr>,
    },
    Deref(Box<HirExpr>),
}

#[derive(Clone, Debug)]
pub struct HirArm {
    pub pattern: HirPattern,
    pub guard: Option<HirExpr>,
    pub body: HirExpr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct HirPattern {
    pub kind: HirPatternKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum HirPatternKind {
    Wildcard,
    Binding {
        slot: LocalId,
        name: String,
        mutable: bool,
        by_ref: bool,
    },
    Literal(LiteralPattern),
    Enum {
        enum_id: EnumId,
        variant: usize,
        payload: Vec<HirPattern>,
    },
    Or(Vec<HirPattern>),
}

#[derive(Clone, Debug)]
pub struct HirModuleInterface {
    pub module: String,
    pub functions: Vec<HirFunctionSignature>,
    pub structs: Vec<HirStructSignature>,
    pub enums: Vec<HirEnumSignature>,
    pub traits: Vec<HirTraitSignature>,
    pub consts: Vec<HirConstSignature>,
}

#[derive(Clone, Debug)]
pub struct HirFunctionSignature {
    pub id: FunctionId,
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub effects: BTreeSet<String>,
    pub is_async: bool,
    pub is_unsafe: bool,
    pub abi: Option<String>,
}

#[derive(Clone, Debug)]
pub struct HirStructSignature {
    pub id: StructId,
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub fields: Vec<(String, Ty)>,
}

#[derive(Clone, Debug)]
pub struct HirEnumSignature {
    pub id: EnumId,
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub variants: Vec<(String, Vec<(String, Ty)>)>,
}

#[derive(Clone, Debug)]
pub struct HirTraitSignature {
    pub id: TraitId,
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub supertraits: Vec<TraitId>,
    pub methods: Vec<HirTraitMethod>,
}

#[derive(Clone, Debug)]
pub struct HirConstSignature {
    pub id: ConstId,
    pub name: String,
    pub ty: Ty,
}

// Re-export a few AST aliases so downstream crates don't need both imports.
pub use saq_ast::{AssignOp as HirAssignOp, BinaryOp as HirBinaryOp, UnaryOp as HirUnaryOp};

/// Convenience used by tests and tooling.
pub fn primitive_ty(primitive: PrimitiveType) -> Ty {
    Ty::primitive(primitive)
}

pub fn type_path(module: &str, name: &str, args: Vec<Ty>) -> TypePath {
    TypePath {
        module: module.to_string(),
        name: name.to_string(),
        lifetimes: Vec::new(),
        args,
    }
}

/// Stable symbol for the type-erased generic entry point of a function.
/// Add concrete associated-type projections for a generic instantiation.
///
/// A generic function signature may contain `T.Item` (represented as
/// `Param("T.Item")`). At a call site with `T = Concrete`, the bound trait's
/// impl supplies the projection value used by substitution and codegen.
pub fn trait_closure(program: &HirProgram, trait_id: &str) -> Vec<TraitId> {
    fn visit(program: &HirProgram, id: &str, out: &mut Vec<TraitId>) {
        if out.iter().any(|existing| existing == id) {
            return;
        }
        out.push(id.to_string());
        if let Some(trait_def) = program.traits.get(id) {
            for supertrait in &trait_def.supertraits {
                visit(program, supertrait, out);
            }
        }
    }
    let mut out = Vec::new();
    visit(program, trait_id, &mut out);
    out
}

/// Build the target vtable slot map for an upcast from `source` traits to
/// `target` traits. Each entry is a source-vtable slot index. The target trait
/// set may be any subset of the source set, in any order.
pub fn dyn_upcast_map(
    program: &HirProgram,
    source: &[DynTrait],
    target: &[DynTrait],
) -> Option<Vec<usize>> {
    if target.is_empty() {
        return None;
    }
    let mut source_bases = BTreeMap::new();
    let mut base = 0usize;
    for dynamic_trait in source {
        let definition = program.traits.get(&dynamic_trait.trait_id)?;
        source_bases.insert(dynamic_trait.trait_id.clone(), base);
        base += definition.methods.len();
    }
    let mut map = Vec::new();
    for dynamic_trait in target {
        let base = *source_bases.get(&dynamic_trait.trait_id)?;
        let definition = program.traits.get(&dynamic_trait.trait_id)?;
        for method in 0..definition.methods.len() {
            map.push(base + method);
        }
    }
    Some(map)
}

pub fn trait_extends(program: &HirProgram, trait_id: &str, target: &str) -> bool {
    trait_closure(program, trait_id)
        .iter()
        .any(|id| id == target)
}

pub fn add_associated_type_subst(program: &HirProgram, function: &HirFunction, subst: &mut Subst) {
    for generic in function
        .generics
        .iter()
        .filter(|generic| matches!(generic.kind, GenericKind::Type))
    {
        let Some(concrete) = subst.types.get(&generic.name).cloned() else {
            continue;
        };
        for bound in &generic.bounds {
            for trait_id in trait_closure(program, bound) {
                let Some(trait_def) = program.traits.get(&trait_id) else {
                    continue;
                };
                let Some((implementation, impl_subst)) = program.find_impl(&trait_id, &concrete)
                else {
                    continue;
                };
                for associated in trait_def.associated_types.keys() {
                    if let Some(value) = implementation.associated_types.get(associated) {
                        let ty = value.ty.substitute(&impl_subst);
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
                            subst
                                .types
                                .entry(format!("{}.{}", generic.name, associated))
                                .or_insert(ty);
                        } else {
                            subst
                                .assoc
                                .entry(format!("{}.{}", generic.name, associated))
                                .or_insert(crate::ty::AssocTemplate {
                                    params,
                                    lifetimes,
                                    const_params,
                                    value: ty,
                                });
                        }
                    }
                }
            }
        }
    }
}

/// Stable suffix used by both codegen and binary-module interfaces for a
/// concrete generic instantiation: `type1,type2,|const1,const2,`.
/// Collect concrete instantiations of `struct_id` that appear anywhere in the
/// program. Used both for emitting resilient accessors and for the binary
/// module interface.
pub fn concrete_struct_instantiations(program: &HirProgram, struct_id: &str) -> Vec<Vec<Ty>> {
    let mut found = std::collections::BTreeMap::new();
    for function in program.functions.values() {
        for param in &function.params {
            collect_struct_uses_in_ty(&param.ty, struct_id, &mut found);
        }
        collect_struct_uses_in_ty(&function.ret, struct_id, &mut found);
        for capture in &function.captures {
            collect_struct_uses_in_ty(&capture.ty, struct_id, &mut found);
        }
        if let Some(body) = &function.body {
            collect_struct_uses_in_block(body, struct_id, &mut found);
        }
    }
    for structure in program.structs.values() {
        for field in &structure.fields {
            collect_struct_uses_in_ty(&field.ty, struct_id, &mut found);
        }
    }
    for enumeration in program.enums.values() {
        for variant in &enumeration.variants {
            for field in &variant.fields {
                collect_struct_uses_in_ty(&field.ty, struct_id, &mut found);
            }
        }
    }
    for constant in program.consts.values() {
        collect_struct_uses_in_ty(&constant.ty, struct_id, &mut found);
    }
    found.into_values().collect()
}

fn collect_struct_uses_in_ty(
    ty: &Ty,
    target: &str,
    found: &mut std::collections::BTreeMap<String, Vec<Ty>>,
) {
    match ty {
        Ty::Struct(path) | Ty::Enum(path) => {
            if format!("{}::{}", path.module, path.name) == target {
                let concrete = path
                    .args
                    .iter()
                    .all(|arg| !arg.contains_param() && !arg.contains_infer());
                if concrete {
                    found
                        .entry(instantiation_suffix(&path.args, &[]))
                        .or_insert_with(|| path.args.clone());
                }
            }
            for arg in &path.args {
                collect_struct_uses_in_ty(arg, target, found);
            }
        }
        Ty::Array(inner, _)
        | Ty::Slice(inner)
        | Ty::Ptr(inner)
        | Ty::Rc(inner)
        | Ty::Gc(inner)
        | Ty::Task(inner)
        | Ty::Range(inner) => collect_struct_uses_in_ty(inner, target, found),
        Ty::Ref { inner, .. } => collect_struct_uses_in_ty(inner, target, found),
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            for param in params {
                collect_struct_uses_in_ty(param, target, found);
            }
            collect_struct_uses_in_ty(ret, target, found);
        }
        Ty::Apply { constructor, args } => {
            collect_struct_uses_in_ty(constructor, target, found);
            for arg in args {
                collect_struct_uses_in_ty(arg, target, found);
            }
        }
        Ty::Assoc { base, args, .. } => {
            collect_struct_uses_in_ty(base, target, found);
            for arg in args {
                collect_struct_uses_in_ty(arg, target, found);
            }
        }
        Ty::Dyn(traits) => {
            for definition in traits {
                for arg in &definition.args {
                    collect_struct_uses_in_ty(arg, target, found);
                }
            }
        }
        _ => {}
    }
}

fn collect_struct_uses_in_block(
    block: &HirBlock,
    target: &str,
    found: &mut std::collections::BTreeMap<String, Vec<Ty>>,
) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { ty, init, .. } => {
                collect_struct_uses_in_ty(ty, target, found);
                if let Some(init) = init {
                    collect_struct_uses_in_expr(init, target, found);
                }
            }
            HirStmtKind::Expr(expr) => collect_struct_uses_in_expr(expr, target, found),
            HirStmtKind::Return(value) => {
                if let Some(value) = value {
                    collect_struct_uses_in_expr(value, target, found);
                }
            }
            HirStmtKind::While { condition, body } => {
                collect_struct_uses_in_expr(condition, target, found);
                collect_struct_uses_in_block(body, target, found);
            }
            HirStmtKind::For { iter, body, .. } => {
                collect_struct_uses_in_expr(iter, target, found);
                collect_struct_uses_in_block(body, target, found);
            }
            HirStmtKind::Loop { body } => collect_struct_uses_in_block(body, target, found),
            HirStmtKind::Break | HirStmtKind::Continue => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_struct_uses_in_expr(tail, target, found);
    }
}

fn collect_struct_uses_in_expr(
    expr: &HirExpr,
    target: &str,
    found: &mut std::collections::BTreeMap<String, Vec<Ty>>,
) {
    collect_struct_uses_in_ty(&expr.ty, target, found);
    match &expr.kind {
        HirExprKind::Call { args, .. } => {
            for arg in args {
                collect_struct_uses_in_expr(arg, target, found);
            }
        }
        HirExprKind::Array(items)
        | HirExprKind::StructLit { fields: items, .. }
        | HirExprKind::EnumCtor { fields: items, .. } => {
            for item in items {
                collect_struct_uses_in_expr(item, target, found);
            }
        }
        HirExprKind::Field { base, .. } => collect_struct_uses_in_expr(base, target, found),
        HirExprKind::Index { base, index } => {
            collect_struct_uses_in_expr(base, target, found);
            collect_struct_uses_in_expr(index, target, found);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr)
        | HirExprKind::Old(expr) => collect_struct_uses_in_expr(expr, target, found),
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_struct_uses_in_expr(lhs, target, found);
            collect_struct_uses_in_expr(rhs, target, found);
        }
        HirExprKind::Assign {
            target: place,
            value,
            ..
        } => {
            collect_struct_uses_in_place(place, target, found);
            collect_struct_uses_in_expr(value, target, found);
        }
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_struct_uses_in_expr(condition, target, found);
            collect_struct_uses_in_block(then_block, target, found);
            if let Some(branch) = else_branch {
                collect_struct_uses_in_expr(branch, target, found);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_struct_uses_in_expr(scrutinee, target, found);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_struct_uses_in_expr(guard, target, found);
                }
                collect_struct_uses_in_expr(&arm.body, target, found);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            collect_struct_uses_in_block(block, target, found)
        }
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                collect_struct_uses_in_expr(&capture.source, target, found);
            }
        }
        HirExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                collect_struct_uses_in_expr(start, target, found);
            }
            if let Some(end) = end {
                collect_struct_uses_in_expr(end, target, found);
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

fn collect_struct_uses_in_place(
    place: &HirPlace,
    target: &str,
    found: &mut std::collections::BTreeMap<String, Vec<Ty>>,
) {
    match place {
        HirPlace::Local(_) => {}
        HirPlace::Field { base, .. } => collect_struct_uses_in_place(base, target, found),
        HirPlace::Index { base, index } => {
            collect_struct_uses_in_place(base, target, found);
            collect_struct_uses_in_expr(index, target, found);
        }
        HirPlace::Deref(expr) => collect_struct_uses_in_expr(expr, target, found),
    }
}

pub fn instantiation_suffix(type_args: &[Ty], const_args: &[u64]) -> String {
    let mut suffix = String::new();
    for ty in type_args {
        suffix.push_str(&ty.to_string());
        suffix.push(',');
    }
    suffix.push('|');
    for value in const_args {
        suffix.push_str(&value.to_string());
        suffix.push(',');
    }
    suffix
}

pub fn erased_symbol(id: &str) -> String {
    format!(
        "saq_erased_{}",
        &saq_common::hash_bytes(id.as_bytes())[..16]
    )
}

/// Return the user-defined `Drop::drop` method for a concrete struct, if any.
///
/// Only non-generic impls are recognized; generic Drop impls are rejected by
/// the checker rather than silently miscompiled.
pub fn custom_drop_function(program: &HirProgram, ty: &Ty) -> Option<FunctionId> {
    if !matches!(ty, Ty::Struct(_)) {
        return None;
    }
    for implementation in &program.impls {
        let Some(trait_id) = &implementation.trait_id else {
            continue;
        };
        let Some(trait_def) = program.traits.get(trait_id) else {
            continue;
        };
        if trait_def.name == "Drop" && &implementation.self_ty == ty {
            return implementation.methods.get("drop").cloned();
        }
    }
    None
}

/// Deterministic, link-once drop specialization symbol for a fully concrete
/// type (including generic instantiations such as `lib.box::Box<i64>`).
pub fn type_drop_symbol(ty: &Ty) -> String {
    format!(
        "saq_drop_{}",
        &saq_common::hash_bytes(canonical_drop_key(ty).as_bytes())[..16]
    )
}

/// Drop specializations are lifetime-erased: relocation/drop behavior never
/// depends on region names, so two references that differ only in lifetimes
/// share one specialization.
pub fn canonical_drop_key(ty: &Ty) -> String {
    match ty {
        Ty::Struct(path) => format!(
            "struct:{}.{}{}",
            path.module,
            path.name,
            canonical_args(&path.args)
        ),
        Ty::Enum(path) => format!(
            "enum:{}.{}{}",
            path.module,
            path.name,
            canonical_args(&path.args)
        ),
        Ty::Array(element, size) => format!(
            "[{};{}]",
            canonical_drop_key(element),
            match size {
                ArraySize::Const(value) => value.to_string(),
                ArraySize::Param(name) => format!("param:{name}"),
            }
        ),
        Ty::Slice(element) => format!("[]{}", canonical_drop_key(element)),
        Ty::Ref { mutable, inner, .. } => format!(
            "&{}{}",
            if *mutable { "mut " } else { "" },
            canonical_drop_key(inner)
        ),
        Ty::Ptr(inner) => format!("*{}", canonical_drop_key(inner)),
        Ty::Rc(inner) => format!("Rc<{}>", canonical_drop_key(inner)),
        Ty::Gc(inner) => format!("Gc<{}>", canonical_drop_key(inner)),
        Ty::Task(inner) => format!("Task<{}>", canonical_drop_key(inner)),
        Ty::Range(inner) => format!("Range<{}>", canonical_drop_key(inner)),
        Ty::Fn { params, ret, .. } => format!(
            "fn({})->{}",
            params
                .iter()
                .map(canonical_drop_key)
                .collect::<Vec<_>>()
                .join(","),
            canonical_drop_key(ret)
        ),
        Ty::Closure { params, ret } => format!(
            "closure({})->{}",
            params
                .iter()
                .map(canonical_drop_key)
                .collect::<Vec<_>>()
                .join(","),
            canonical_drop_key(ret)
        ),
        Ty::Dyn(traits) => format!(
            "dyn {}",
            traits
                .iter()
                .map(|trait_ref| trait_ref.trait_id.clone())
                .collect::<Vec<_>>()
                .join("+")
        ),
        Ty::Param(name) => format!("param:{name}"),
        other => format!("{other:?}"),
    }
}

fn canonical_args(args: &[Ty]) -> String {
    if args.is_empty() {
        String::new()
    } else {
        format!(
            "<{}>",
            args.iter()
                .map(canonical_drop_key)
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}

pub fn type_needs_drop(program: &HirProgram, ty: &Ty) -> bool {
    type_needs_drop_with_subst(program, ty, &Subst::default())
}

pub fn type_needs_drop_with_subst(program: &HirProgram, ty: &Ty, subst: &Subst) -> bool {
    type_needs_drop_inner(program, ty, subst, 0)
}

fn type_needs_drop_inner(program: &HirProgram, ty: &Ty, subst: &Subst, depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    match ty.substitute(subst) {
        Ty::String | Ty::Task(_) | Ty::Closure { .. } | Ty::Rc(_) | Ty::Gc(_) => true,
        Ty::Param(_) => true,
        Ty::Struct(path) => {
            if custom_drop_function(program, &Ty::Struct(path.clone())).is_some() {
                return true;
            }
            program
                .structs
                .get(&format!("{}::{}", path.module, path.name))
                .map(|structure| {
                    let inner = struct_type_subst(&structure.generics, &path.args);
                    structure.fields.iter().any(|field| {
                        type_needs_drop_inner(
                            program,
                            &field.ty.substitute(&inner),
                            &Subst::default(),
                            depth + 1,
                        )
                    })
                })
                .unwrap_or(false)
        }
        Ty::Enum(path) => program
            .enums
            .get(&format!("{}::{}", path.module, path.name))
            .map(|enumeration| {
                let inner = struct_type_subst(&enumeration.generics, &path.args);
                enumeration.variants.iter().any(|variant| {
                    variant.fields.iter().any(|field| {
                        type_needs_drop_inner(
                            program,
                            &field.ty.substitute(&inner),
                            &Subst::default(),
                            depth + 1,
                        )
                    })
                })
            })
            .unwrap_or(false),
        Ty::Array(element, _) => {
            type_needs_drop_inner(program, &element, &Subst::default(), depth + 1)
        }
        _ => false,
    }
}

fn struct_type_subst(generics: &[GenericInfo], args: &[Ty]) -> Subst {
    let mut subst = Subst::default();
    for (generic, arg) in generics
        .iter()
        .filter(|generic| matches!(generic.kind, GenericKind::Type))
        .zip(args)
    {
        subst.types.insert(generic.name.clone(), arg.clone());
    }
    subst
}

/// One field of the runtime dictionary passed to an erased generic function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErasedDictionaryField {
    Size(String),
    Align(String),
    /// Drop function pointer for one owned function parameter whose type
    /// mentions a type parameter (for example `value: Box<T>`).
    ValueDrop {
        param: usize,
    },
    /// Pointer to a private `[N x i64]` root-offset array for one parameter.
    RootMap {
        param: usize,
    },
    /// Number of entries in the matching `RootMap`.
    RootCount {
        param: usize,
    },
    Method {
        type_param: String,
        trait_id: TraitId,
        method: usize,
    },
}

/// Ordered dictionary layout shared by the interface metadata, the erased
/// callee and every call site.
pub fn erased_dictionary_fields(
    program: &HirProgram,
    function: &HirFunction,
) -> Vec<ErasedDictionaryField> {
    let mut fields = Vec::new();
    for generic in function
        .generics
        .iter()
        .filter(|generic| matches!(generic.kind, GenericKind::Type))
    {
        fields.push(ErasedDictionaryField::Size(generic.name.clone()));
        fields.push(ErasedDictionaryField::Align(generic.name.clone()));
        for bound in &generic.bounds {
            for trait_id in trait_closure(program, bound) {
                let Some(trait_def) = program.traits.get(&trait_id) else {
                    continue;
                };
                for (method, _) in trait_def.methods.iter().enumerate() {
                    fields.push(ErasedDictionaryField::Method {
                        type_param: generic.name.clone(),
                        trait_id: trait_id.clone(),
                        method,
                    });
                }
            }
        }
    }
    for (index, param) in function.params.iter().enumerate() {
        if param.ty.contains_param() && type_needs_drop(program, &param.ty) {
            fields.push(ErasedDictionaryField::ValueDrop { param: index });
        }
    }
    for (index, param) in function.params.iter().enumerate() {
        if param.ty.contains_param() {
            fields.push(ErasedDictionaryField::RootMap { param: index });
            fields.push(ErasedDictionaryField::RootCount { param: index });
        }
    }
    fields
}

pub fn erased_dictionary_index(
    program: &HirProgram,
    function: &HirFunction,
    type_param: &str,
    trait_id: &str,
    method: usize,
) -> Option<usize> {
    erased_dictionary_fields(program, function)
        .iter()
        .position(|field| {
            matches!(
                field,
                ErasedDictionaryField::Method {
                    type_param: name,
                    trait_id: id,
                    method: index,
                } if name == type_param && id == trait_id && *index == method
            )
        })
}

pub fn erased_type_param_index(function: &HirFunction, name: &str) -> Option<usize> {
    function
        .generics
        .iter()
        .filter(|generic| matches!(generic.kind, GenericKind::Type))
        .position(|generic| generic.name == name)
}

/// Whether this generic function can be compiled through the opaque
/// dictionary ABI without exposing a concrete generic layout.
///
/// The supported subset is intentionally conservative: generic parameters
/// must be passed opaquely, generic values may only be borrowed for a trait
/// method or returned unchanged, and every other value is concrete. This is
/// enough for the hybrid ABI while monomorphization remains the fallback.
pub fn erased_compatible(program: &HirProgram, function: &HirFunction) -> bool {
    if function.is_async
        || function.is_closure
        || function.is_extern()
        || !function.contract.is_empty()
    {
        return false;
    }
    if function
        .generics
        .iter()
        .any(|generic| matches!(generic.kind, GenericKind::Const(_)))
    {
        return false;
    }
    let type_params = function
        .generics
        .iter()
        .filter(|generic| matches!(generic.kind, GenericKind::Type))
        .map(|generic| generic.name.clone())
        .collect::<BTreeSet<_>>();
    if type_params.is_empty() {
        return false;
    }
    for param in &function.params {
        if ty_has_associated_projection(&param.ty)
            || !erased_param_abi_type_ok(&param.ty, &type_params)
        {
            return false;
        }
    }
    if ty_has_associated_projection(&function.ret)
        || !erased_abi_type_ok(&function.ret, &type_params)
    {
        return false;
    }
    let Some(body) = &function.body else {
        return false;
    };
    erased_block_ok(program, body, function, &type_params)
}

fn bare_type_param(ty: &Ty) -> Option<&str> {
    match ty {
        Ty::Param(name) => Some(name),
        _ => None,
    }
}

fn ty_has_associated_projection(ty: &Ty) -> bool {
    match ty {
        Ty::Param(name) => name.contains('.'),
        Ty::Struct(path) | Ty::Enum(path) => path.args.iter().any(ty_has_associated_projection),
        Ty::Array(element, _)
        | Ty::Slice(element)
        | Ty::Ref { inner: element, .. }
        | Ty::Ptr(element)
        | Ty::Task(element)
        | Ty::Range(element) => ty_has_associated_projection(element),
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            params.iter().any(ty_has_associated_projection) || ty_has_associated_projection(ret)
        }
        _ => false,
    }
}

fn erased_param_abi_type_ok(ty: &Ty, type_params: &BTreeSet<String>) -> bool {
    match ty {
        // Named aggregates cross the erased ABI as opaque value pointers and
        // are dropped through the dictionary ValueDrop entry.
        Ty::Struct(_) | Ty::Enum(_) => true,
        _ => erased_abi_type_ok(ty, type_params),
    }
}

fn erased_abi_type_ok(ty: &Ty, type_params: &BTreeSet<String>) -> bool {
    match ty {
        Ty::Param(name) => type_params.contains(name),
        Ty::Ref { inner, .. } | Ty::Ptr(inner) => match bare_type_param(inner) {
            Some(name) => type_params.contains(name),
            None => !inner.contains_param(),
        },
        Ty::Void => true,
        other => !other.contains_param(),
    }
}

fn erased_block_ok(
    program: &HirProgram,
    block: &HirBlock,
    function: &HirFunction,
    type_params: &BTreeSet<String>,
) -> bool {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { ty, init, .. } => {
                if ty.contains_param() {
                    return false;
                }
                if let Some(init) = init {
                    if !erased_expr_ok(program, init, function, type_params) {
                        return false;
                    }
                }
            }
            HirStmtKind::Expr(expr) => {
                if expr.ty.contains_param() || !erased_expr_ok(program, expr, function, type_params)
                {
                    return false;
                }
            }
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    if !erased_return_ok(program, expr, function, type_params) {
                        return false;
                    }
                }
            }
            HirStmtKind::While { condition, body } => {
                if condition.ty.contains_param()
                    || !erased_expr_ok(program, condition, function, type_params)
                    || !erased_block_ok(program, body, function, type_params)
                {
                    return false;
                }
            }
            HirStmtKind::For {
                element_ty,
                iter,
                body,
                ..
            } => {
                if element_ty.contains_param()
                    || iter.ty.contains_param()
                    || !erased_expr_ok(program, iter, function, type_params)
                    || !erased_block_ok(program, body, function, type_params)
                {
                    return false;
                }
            }
            HirStmtKind::Loop { body } => {
                if !erased_block_ok(program, body, function, type_params) {
                    return false;
                }
            }
            HirStmtKind::Break | HirStmtKind::Continue => {}
        }
    }
    block
        .tail
        .as_ref()
        .map(|tail| erased_return_ok(program, tail, function, type_params))
        .unwrap_or(true)
}

fn erased_return_ok(
    program: &HirProgram,
    expr: &HirExpr,
    function: &HirFunction,
    type_params: &BTreeSet<String>,
) -> bool {
    if let Some(name) = bare_type_param(&expr.ty) {
        // Returning a generic value unchanged is a pure memory copy.
        return type_params.contains(name) && matches!(expr.kind, HirExprKind::Local(_));
    }
    if !erased_abi_type_ok(&expr.ty, type_params) {
        return false;
    }
    erased_expr_ok(program, expr, function, type_params)
}

fn erased_receiver_ok(expr: &HirExpr) -> bool {
    match &expr.ty {
        Ty::Ref { inner, .. } => matches!(bare_type_param(inner), Some(_)),
        Ty::Param(_) => matches!(expr.kind, HirExprKind::Borrow { .. }),
        _ => false,
    }
}

fn erased_expr_ok(
    program: &HirProgram,
    expr: &HirExpr,
    function: &HirFunction,
    type_params: &BTreeSet<String>,
) -> bool {
    match &expr.kind {
        HirExprKind::Local(_)
        | HirExprKind::Int { .. }
        | HirExprKind::Float { .. }
        | HirExprKind::Bool(_)
        | HirExprKind::Char(_)
        | HirExprKind::Str(_)
        | HirExprKind::Unit
        | HirExprKind::Const(_) => !expr.ty.contains_param() || bare_type_param(&expr.ty).is_some(),
        HirExprKind::SizeOf(ty) => !ty.contains_param(),
        HirExprKind::Borrow { expr, .. } => match bare_type_param(&expr.ty) {
            Some(name) => type_params.contains(name) && matches!(expr.kind, HirExprKind::Local(_)),
            None => {
                !expr.ty.contains_param() && erased_expr_ok(program, expr, function, type_params)
            }
        },
        HirExprKind::Unary { op, expr: inner } => match op {
            UnaryOp::Ref | UnaryOp::RefMut => erased_receiver_ok(expr),
            _ => {
                !inner.ty.contains_param()
                    && !expr.ty.contains_param()
                    && erased_expr_ok(program, inner, function, type_params)
            }
        },
        HirExprKind::Binary { lhs, rhs, .. } => {
            !lhs.ty.contains_param()
                && !rhs.ty.contains_param()
                && !expr.ty.contains_param()
                && erased_expr_ok(program, lhs, function, type_params)
                && erased_expr_ok(program, rhs, function, type_params)
        }
        HirExprKind::Cast { expr: inner } => {
            !inner.ty.contains_param()
                && !expr.ty.contains_param()
                && erased_expr_ok(program, inner, function, type_params)
        }
        HirExprKind::Call { target, args } => match target {
            CallTarget::TraitMethod {
                self_ty,
                trait_id,
                method,
            } => {
                let Some(type_param) = bare_type_param(self_ty) else {
                    return false;
                };
                if !type_params.contains(type_param) || expr.ty.contains_param() {
                    return false;
                }
                let Some(receiver) = args.first() else {
                    return false;
                };
                if !erased_receiver_ok(receiver) {
                    return false;
                }
                if erased_dictionary_index(program, function, type_param, trait_id, *method)
                    .is_none()
                {
                    return false;
                }
                args.iter().skip(1).all(|arg| {
                    !arg.ty.contains_param() && erased_expr_ok(program, arg, function, type_params)
                })
            }
            CallTarget::Function {
                id,
                type_args,
                const_args,
            } => {
                if !type_args.is_empty() || !const_args.is_empty() || expr.ty.contains_param() {
                    return false;
                }
                let Some(callee) = program.functions.get(id) else {
                    return false;
                };
                if !callee.generics.is_empty() {
                    return false;
                }
                args.iter().all(|arg| {
                    !arg.ty.contains_param() && erased_expr_ok(program, arg, function, type_params)
                })
            }
            CallTarget::Intrinsic(_) => {
                !expr.ty.contains_param()
                    && args.iter().all(|arg| {
                        !arg.ty.contains_param()
                            && erased_expr_ok(program, arg, function, type_params)
                    })
            }
            CallTarget::Dynamic { .. } | CallTarget::ClosureValue(_) | CallTarget::FnValue(_) => {
                false
            }
        },
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            !condition.ty.contains_param()
                && !expr.ty.contains_param()
                && erased_expr_ok(program, condition, function, type_params)
                && erased_block_ok(program, then_block, function, type_params)
                && else_branch
                    .as_ref()
                    .map(|branch| erased_return_ok(program, branch, function, type_params))
                    .unwrap_or(true)
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            !expr.ty.contains_param() && erased_block_ok(program, block, function, type_params)
        }
        HirExprKind::Assign { .. }
        | HirExprKind::StructLit { .. }
        | HirExprKind::EnumCtor { .. }
        | HirExprKind::Array(_)
        | HirExprKind::Field { .. }
        | HirExprKind::Index { .. }
        | HirExprKind::Deref(_)
        | HirExprKind::Match { .. }
        | HirExprKind::Closure { .. }
        | HirExprKind::FnRef { .. }
        | HirExprKind::Range { .. }
        | HirExprKind::Await(_)
        | HirExprKind::Old(_) => false,
    }
}
