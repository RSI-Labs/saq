//! Checked, name-resolved HIR consumed by the LLVM backend.
//!
//! HIR is intentionally monomorphic-friendly: generic templates carry
//! `Ty::Param`/`ArraySize::Param`, and the backend substitutes them when it
//! instantiates a function or type.

use crate::ty::{ArraySize, Subst, Ty, TypePath};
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

    /// Find an impl of `trait_id` for `self_ty`, returning the impl and the
    /// substitution required to make the impl's self type equal to `self_ty`.
    pub fn find_impl(&self, trait_id: &str, self_ty: &Ty) -> Option<(&HirImpl, Subst)> {
        for implementation in &self.impls {
            if implementation.trait_id.as_deref() != Some(trait_id) {
                continue;
            }
            if let Some(subst) = match_type(&implementation.self_ty, self_ty) {
                return Some((implementation, subst));
            }
        }
        None
    }

    pub fn find_inherent_impl(&self, self_ty: &Ty) -> Option<(&HirImpl, Subst)> {
        for implementation in &self.impls {
            if implementation.trait_id.is_none() {
                if let Some(subst) = match_type(&implementation.self_ty, self_ty) {
                    return Some((implementation, subst));
                }
            }
        }
        None
    }

    pub fn resolve_method(&self, self_ty: &Ty, name: &str) -> Option<(FunctionId, Subst, bool)> {
        if let Ty::Dyn(traits) = self_ty {
            for trait_id in traits {
                if let Some(tr) = self.traits.get(trait_id) {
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
        if let Some((implementation, subst)) = self.find_inherent_impl(self_ty) {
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
        Ty::Dyn(traits) => traits.clone(),
        _ => program
            .impls
            .iter()
            .filter_map(|implementation| implementation.trait_id.clone())
            .filter(|trait_id| program.find_impl(trait_id, self_ty).is_some())
            .collect(),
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
            },
            Ty::Ref {
                mutable: b_mut,
                inner: b_inner,
            },
        ) => a_mut == b_mut && match_type_into(a_inner, b_inner, subst),
        (Ty::Ptr(a), Ty::Ptr(b)) => match_type_into(a, b, subst),
        (
            Ty::Fn {
                params: a_params,
                ret: a_ret,
            },
            Ty::Fn {
                params: b_params,
                ret: b_ret,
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
    Const(Ty),
    Lifetime,
}

#[derive(Clone, Debug)]
pub struct GenericInfo {
    pub name: String,
    pub kind: GenericKind,
    pub bounds: Vec<TraitId>,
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

#[derive(Clone, Debug)]
pub struct HirStruct {
    pub id: StructId,
    pub module: String,
    pub name: String,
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
    pub methods: Vec<HirTraitMethod>,
    pub span: Span,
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
    pub self_ty: Ty,
    pub generics: Vec<GenericInfo>,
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
    Panic,
    Exit,
    Assert,
    Len,
    SizeOf,
    StringEq,
    Sqrt,
    Floor,
    Ceil,
    Abs,
    Min,
    Max,
    TaskCancel,
    YieldNow,
}

impl Intrinsic {
    pub fn effects(self) -> &'static [&'static str] {
        match self {
            Intrinsic::Print | Intrinsic::Println => &["io"],
            Intrinsic::Alloc => &["alloc"],
            Intrinsic::Free => &["alloc"],
            Intrinsic::Panic => &["process"],
            Intrinsic::Exit => &["process"],
            Intrinsic::Assert => &[],
            Intrinsic::Len | Intrinsic::SizeOf | Intrinsic::StringEq => &[],
            Intrinsic::Sqrt | Intrinsic::Floor | Intrinsic::Ceil | Intrinsic::Abs => &[],
            Intrinsic::Min | Intrinsic::Max => &[],
            Intrinsic::TaskCancel => &["process"],
            Intrinsic::YieldNow => &[],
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
        args,
    }
}
