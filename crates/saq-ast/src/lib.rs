//! Abstract syntax tree for Saq v0.1.
//!
//! The AST is deliberately explicit: every declaration carries visibility,
//! effects, generics and (for functions) contracts. Semantic stages can thus
//! reject invalid public interfaces before any lowering.

use saq_common::Span;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Path {
    pub segments: Vec<String>,
    /// Lifetime arguments on trait paths, e.g. `Borrow<'a>`.
    pub lifetimes: Vec<String>,
    /// Type/constructor arguments on trait paths (HKT impls).
    #[serde(default)]
    pub args: Vec<Type>,
    pub span: Span,
}

impl Path {
    pub fn new(segments: impl IntoIterator<Item = String>, span: Span) -> Self {
        Self {
            segments: segments.into_iter().collect(),
            lifetimes: Vec::new(),
            args: Vec::new(),
            span,
        }
    }

    pub fn single(name: impl Into<String>, span: Span) -> Self {
        Self {
            segments: vec![name.into()],
            lifetimes: Vec::new(),
            args: Vec::new(),
            span,
        }
    }

    pub fn last(&self) -> &str {
        self.segments.last().map(String::as_str).unwrap_or("")
    }

    pub fn starts_with(&self, name: &str) -> bool {
        self.segments.first().map(String::as_str) == Some(name)
    }

    pub fn display(&self) -> String {
        let mut text = self.segments.join(".");
        if !self.lifetimes.is_empty() || !self.args.is_empty() {
            text.push('<');
            let mut first = true;
            for lifetime in &self.lifetimes {
                if !first {
                    text.push_str(", ");
                }
                first = false;
                text.push('\'');
                text.push_str(lifetime);
            }
            for arg in &self.args {
                if !first {
                    text.push_str(", ");
                }
                first = false;
                text.push_str(&arg.to_string());
            }
            text.push('>');
        }
        text
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Visibility {
    Private,
    Public,
}

impl Visibility {
    pub fn is_public(self) -> bool {
        matches!(self, Self::Public)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<String>,
    pub span: Span,
}

impl Attribute {
    pub fn has_name(&self, name: &str) -> bool {
        self.name == name
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EffectPolicy {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Module {
    pub name: Path,
    pub items: Vec<Item>,
    pub span: Span,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_policy: Option<EffectPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<std::path::PathBuf>,
}

impl Module {
    pub fn display_name(&self) -> String {
        self.name.display()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Item {
    Import(ImportDecl),
    Const(ConstDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Trait(TraitDecl),
    Impl(ImplDecl),
    Fn(FnDecl),
    TypeAlias(TypeAliasDecl),
    Extern(ExternBlock),
}

impl Item {
    pub fn span(&self) -> Span {
        match self {
            Item::Import(item) => item.span,
            Item::Const(item) => item.span,
            Item::Struct(item) => item.span,
            Item::Enum(item) => item.span,
            Item::Trait(item) => item.span,
            Item::Impl(item) => item.span,
            Item::Fn(item) => item.span,
            Item::TypeAlias(item) => item.span,
            Item::Extern(item) => item.span,
        }
    }

    pub fn attrs(&self) -> &[Attribute] {
        match self {
            Item::Import(_) | Item::Extern(_) => &[],
            Item::Const(item) => &item.attrs,
            Item::Struct(item) => &item.attrs,
            Item::Enum(item) => &item.attrs,
            Item::Trait(item) => &item.attrs,
            Item::Impl(item) => &item.attrs,
            Item::Fn(item) => &item.attrs,
            Item::TypeAlias(item) => &item.attrs,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportDecl {
    pub path: Path,
    pub alias: Option<String>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConstDecl {
    pub name: String,
    pub vis: Visibility,
    pub ty: Type,
    pub value: Expr,
    pub attrs: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StructDecl {
    pub name: String,
    pub vis: Visibility,
    pub generics: Vec<GenericParam>,
    pub fields: Vec<Field>,
    pub invariants: Vec<Invariant>,
    pub attrs: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub ty: Type,
    pub vis: Visibility,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Invariant {
    pub expr: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnumDecl {
    pub name: String,
    pub vis: Visibility,
    pub generics: Vec<GenericParam>,
    pub variants: Vec<Variant>,
    pub attrs: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Variant {
    pub name: String,
    pub payload: VariantPayload,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum VariantPayload {
    Unit,
    Tuple(Vec<Type>),
    Struct(Vec<Field>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssociatedTypeDecl {
    pub name: String,
    #[serde(default)]
    pub generics: Vec<GenericParam>,
    pub bounds: Vec<Path>,
    /// Trait-side default or impl-side concrete value.
    pub value: Option<Type>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraitDecl {
    pub name: String,
    pub vis: Visibility,
    pub generics: Vec<GenericParam>,
    pub supertraits: Vec<Path>,
    pub associated_types: Vec<AssociatedTypeDecl>,
    pub methods: Vec<FnDecl>,
    pub attrs: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImplDecl {
    /// `None` denotes an inherent impl (`impl Type { ... }`).
    pub trait_path: Option<Path>,
    pub self_ty: Type,
    pub generics: Vec<GenericParam>,
    pub associated_types: Vec<AssociatedTypeDecl>,
    pub methods: Vec<FnDecl>,
    pub attrs: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FnDecl {
    pub name: String,
    pub vis: Visibility,
    pub is_async: bool,
    pub is_unsafe: bool,
    /// `extern "C"` ABI, if this is a foreign declaration/definition.
    pub abi: Option<String>,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub effects: EffectSpec,
    pub contract: Contract,
    pub body: Option<Block>,
    pub attrs: Vec<Attribute>,
    /// Statically evaluated `where` constraints, e.g. `where N > 0`.
    #[serde(default)]
    pub value_constraints: Vec<Expr>,
    pub span: Span,
}

impl FnDecl {
    pub fn return_type(&self) -> Type {
        self.ret
            .clone()
            .unwrap_or_else(|| Type::primitive(PrimitiveType::Void, self.span))
    }

    pub fn is_extern(&self) -> bool {
        self.body.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    pub is_self: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TypeAliasDecl {
    pub name: String,
    pub vis: Visibility,
    pub generics: Vec<GenericParam>,
    pub ty: Type,
    pub attrs: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExternBlock {
    pub abi: String,
    pub functions: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GenericParam {
    pub name: String,
    pub kind: GenericParamKind,
    pub bounds: Vec<Path>,
    /// Bounds introduced with `for<'a> Trait`.
    pub higher_ranked_bounds: Vec<HigherRankedBound>,
    /// Lifetime bounds such as `'a: 'b` (names stored without the apostrophe).
    pub lifetime_bounds: Vec<String>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HigherRankedBound {
    pub binders: Vec<String>,
    pub path: Path,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum GenericParamKind {
    Type,
    /// A higher-kinded type constructor parameter, e.g. `F<_>`.
    TypeConstructor(usize),
    /// A compile-time value parameter, e.g. `const N: usize`.
    Const(Type),
    /// An explicit lifetime parameter, e.g. `'a`.
    Lifetime,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WhereClause {
    pub bounds: Vec<(String, Vec<Path>)>,
    pub lifetime_bounds: Vec<(String, String)>,
    pub value_constraints: Vec<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectSpec {
    pub explicit: bool,
    pub pure: bool,
    pub effects: Vec<Path>,
    pub span: Span,
}

impl EffectSpec {
    pub fn inferred(span: Span) -> Self {
        Self {
            explicit: false,
            pure: false,
            effects: Vec::new(),
            span,
        }
    }

    pub fn pure(span: Span) -> Self {
        Self {
            explicit: true,
            pure: true,
            effects: Vec::new(),
            span,
        }
    }

    pub fn effect_names(&self) -> Vec<String> {
        if self.pure {
            Vec::new()
        } else {
            self.effects.iter().map(|p| p.display()).collect()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Contract {
    pub requires: Vec<Expr>,
    pub ensures: Vec<Expr>,
    pub span: Option<Span>,
}

impl Contract {
    pub fn is_empty(&self) -> bool {
        self.requires.is_empty() && self.ensures.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub statements: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub span: Span,
}

impl Block {
    pub fn is_empty(&self) -> bool {
        self.statements.is_empty() && self.tail.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StmtKind {
    Let {
        name: String,
        mutable: bool,
        ty: Option<Type>,
        init: Option<Expr>,
    },
    Const {
        name: String,
        ty: Option<Type>,
        value: Expr,
    },
    Expr(Expr),
    Return(Option<Expr>),
    Break,
    Continue,
    While {
        condition: Expr,
        body: Block,
    },
    For {
        name: String,
        mutable: bool,
        ty: Option<Type>,
        iter: Expr,
        body: Block,
    },
    Loop {
        body: Block,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self { kind, span }
    }

    pub fn is_literal(&self) -> bool {
        matches!(
            self.kind,
            ExprKind::Int { .. }
                | ExprKind::Float { .. }
                | ExprKind::Bool(_)
                | ExprKind::Str(_)
                | ExprKind::Char(_)
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ExprKind {
    Int {
        value: u128,
        suffix: Option<String>,
    },
    Float {
        value: f64,
        suffix: Option<String>,
    },
    Bool(bool),
    Str(String),
    Char(char),
    Name {
        path: Path,
        type_args: Vec<Type>,
        #[serde(default)]
        const_args: Vec<u64>,
    },
    StructLit {
        path: Path,
        type_args: Vec<Type>,
        #[serde(default)]
        const_args: Vec<u64>,
        fields: Vec<FieldInit>,
    },
    Array(Vec<Expr>),
    RepeatArray {
        value: Box<Expr>,
        count: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Assign {
        op: AssignOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
        type_args: Vec<Type>,
        #[serde(default)]
        const_args: Vec<u64>,
    },
    Field {
        base: Box<Expr>,
        name: String,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    Cast {
        ty: Type,
        expr: Box<Expr>,
    },
    If {
        condition: Box<Expr>,
        then_block: Block,
        else_branch: Option<Box<Expr>>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Block(Block),
    FnLit {
        params: Vec<Param>,
        ret: Option<Type>,
        captures: Vec<Capture>,
        body: Block,
        is_async: bool,
    },
    Range {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    Unsafe(Block),
    Await(Box<Expr>),
    Old(Box<Expr>),
    ResultRef,
    Forall {
        variable: String,
        start: Box<Expr>,
        end: Box<Expr>,
        body: Box<Expr>,
    },
    Exists {
        variable: String,
        start: Box<Expr>,
        end: Box<Expr>,
        body: Box<Expr>,
    },
    Unit,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldInit {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Capture {
    pub name: String,
    pub mutable: bool,
    pub by_ref: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PatternKind {
    Wildcard,
    Binding {
        name: String,
        mutable: bool,
    },
    Literal(LiteralPattern),
    Enum {
        path: Path,
        payload: Vec<Pattern>,
    },
    /// `Enum.Variant { field: pattern, ... }`
    EnumStruct {
        path: Path,
        fields: Vec<(String, Pattern)>,
    },
    /// `A | B`
    Or(Vec<Pattern>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LiteralPattern {
    Int(u128),
    Bool(bool),
    Char(char),
    Str(String),
    NegativeInt(u128),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
    Deref,
    Ref,
    RefMut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PrimitiveType {
    Bool,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Usize,
    F32,
    F64,
    Char,
    String,
    Void,
}

impl PrimitiveType {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "bool" => Self::Bool,
            "i8" => Self::I8,
            "i16" => Self::I16,
            "i32" => Self::I32,
            "i64" => Self::I64,
            "u8" => Self::U8,
            "u16" => Self::U16,
            "u32" => Self::U32,
            "u64" => Self::U64,
            "usize" => Self::Usize,
            "f32" => Self::F32,
            "f64" => Self::F64,
            "char" => Self::Char,
            "string" => Self::String,
            "void" => Self::Void,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::Usize => "usize",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::Char => "char",
            Self::String => "string",
            Self::Void => "void",
        }
    }

    pub fn is_integer(self) -> bool {
        matches!(
            self,
            Self::I8
                | Self::I16
                | Self::I32
                | Self::I64
                | Self::U8
                | Self::U16
                | Self::U32
                | Self::U64
                | Self::Usize
                | Self::Char
        )
    }

    pub fn is_signed(self) -> bool {
        matches!(self, Self::I8 | Self::I16 | Self::I32 | Self::I64)
    }

    pub fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    pub fn is_copy(self) -> bool {
        !matches!(self, Self::String)
    }

    pub fn bit_width(self) -> Option<u32> {
        Some(match self {
            Self::Bool => 1,
            Self::I8 | Self::U8 => 8,
            Self::I16 | Self::U16 => 16,
            Self::I32 | Self::U32 | Self::F32 | Self::Char => 32,
            Self::I64 | Self::U64 | Self::F64 | Self::Usize => 64,
            Self::String | Self::Void => return None,
        })
    }

    pub fn byte_size(self) -> Option<u64> {
        Some(match self {
            Self::Bool => 1,
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 | Self::Char => 4,
            Self::I64 | Self::U64 | Self::F64 | Self::Usize => 8,
            Self::String => 16,
            Self::Void => 0,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Type {
    pub kind: TypeKind,
    pub span: Span,
}

impl Type {
    pub fn new(kind: TypeKind, span: Span) -> Self {
        Self { kind, span }
    }

    pub fn primitive(primitive: PrimitiveType, span: Span) -> Self {
        Self::new(TypeKind::Primitive(primitive), span)
    }

    pub fn infer(span: Span) -> Self {
        Self::new(TypeKind::Infer, span)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TypeKind {
    Primitive(PrimitiveType),
    Named {
        path: Path,
        lifetimes: Vec<String>,
        args: Vec<Type>,
    },
    Array {
        element: Box<Type>,
        length: ArrayLength,
    },
    /// A const argument in a type/associated projection, e.g. `T.Item<3>`.
    ConstArg(u64),
    Slice(Box<Type>),
    Ref {
        mutable: bool,
        lifetime: Option<String>,
        inner: Box<Type>,
    },
    Ptr(Box<Type>),
    Fn {
        binders: Vec<String>,
        params: Vec<Type>,
        ret: Box<Type>,
    },
    Dyn(Vec<Path>),
    Infer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArrayLength {
    Const(u64),
    Param(String),
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            TypeKind::Primitive(p) => f.write_str(p.name()),
            TypeKind::Named {
                path,
                lifetimes,
                args,
            } => {
                write!(f, "{path}")?;
                if !lifetimes.is_empty() || !args.is_empty() {
                    write!(f, "<")?;
                    let mut first = true;
                    for lifetime in lifetimes {
                        if !first {
                            write!(f, ", ")?;
                        }
                        first = false;
                        write!(f, "'{lifetime}")?;
                    }
                    for arg in args {
                        if !first {
                            write!(f, ", ")?;
                        }
                        first = false;
                        write!(f, "{arg}")?;
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            TypeKind::Array { element, length } => match length {
                ArrayLength::Const(n) => write!(f, "[{element}; {n}]"),
                ArrayLength::Param(name) => write!(f, "[{element}; {name}]"),
            },
            TypeKind::ConstArg(value) => write!(f, "{value}"),
            TypeKind::Slice(element) => write!(f, "[]{element}"),
            TypeKind::Ref {
                mutable,
                lifetime,
                inner,
            } => {
                if let Some(lifetime) = lifetime {
                    write!(f, "&'{lifetime} ")?;
                } else if *mutable {
                    write!(f, "&mut ")?;
                } else {
                    write!(f, "&")?;
                }
                if *mutable && lifetime.is_some() {
                    write!(f, "mut ")?;
                }
                write!(f, "{inner}")
            }
            TypeKind::Ptr(inner) => write!(f, "*{inner}"),
            TypeKind::Fn {
                binders,
                params,
                ret,
            } => {
                if !binders.is_empty() {
                    write!(f, "for<")?;
                    for (index, binder) in binders.iter().enumerate() {
                        if index > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "'{binder}")?;
                    }
                    write!(f, "> ")?;
                }
                write!(f, "fn(")?;
                for (i, param) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{param}")?;
                }
                write!(f, ") -> {ret}")
            }
            TypeKind::Dyn(traits) => {
                write!(f, "dyn ")?;
                for (i, tr) in traits.iter().enumerate() {
                    if i > 0 {
                        write!(f, " + ")?;
                    }
                    write!(f, "{tr}")?;
                }
                Ok(())
            }
            TypeKind::Infer => f.write_str("_"),
        }
    }
}

/// Well-known effect names from the specification.
pub const BUILTIN_EFFECTS: &[&str] = &[
    "pure", "io", "network", "state", "alloc", "process", "unsafe", "time", "random", "ffi",
    "thread", "sync",
];

pub fn is_builtin_effect(name: &str) -> bool {
    BUILTIN_EFFECTS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_display() {
        let span = Span::empty(0);
        let ty = Type::new(
            TypeKind::Array {
                element: Box::new(Type::primitive(PrimitiveType::I64, span)),
                length: ArrayLength::Const(4),
            },
            span,
        );
        assert_eq!(ty.to_string(), "[i64; 4]");
        let slice = Type::new(
            TypeKind::Slice(Box::new(Type::primitive(PrimitiveType::String, span))),
            span,
        );
        assert_eq!(slice.to_string(), "[]string");
        assert_eq!(PrimitiveType::parse("usize"), Some(PrimitiveType::Usize));
    }

    #[test]
    fn effect_names() {
        let pure = EffectSpec::pure(Span::empty(0));
        assert!(pure.explicit && pure.effect_names().is_empty());
        let inferred = EffectSpec::inferred(Span::empty(0));
        assert!(!inferred.explicit);
    }
}
