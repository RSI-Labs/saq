//! Semantic types used after name resolution.

use saq_ast::PrimitiveType;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TypePath {
    pub module: String,
    pub name: String,
    pub lifetimes: Vec<Lifetime>,
    pub args: Vec<Ty>,
}

impl TypePath {
    pub fn display(&self) -> String {
        if self.lifetimes.is_empty() && self.args.is_empty() {
            return self.name.clone();
        }
        let mut parameters = Vec::new();
        for lifetime in &self.lifetimes {
            if let Some(name) = lifetime.name() {
                parameters.push(format!("'{name}"));
            }
        }
        parameters.extend(self.args.iter().map(|arg| arg.to_string()));
        if parameters.is_empty() {
            self.name.clone()
        } else {
            format!("{}<{}>", self.name, parameters.join(", "))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ArraySize {
    Const(u64),
    Param(String),
}

impl ArraySize {
    pub fn is_const(&self) -> bool {
        matches!(self, Self::Const(_))
    }

    pub fn substitute(&self, consts: &BTreeMap<String, u64>) -> ArraySize {
        match self {
            Self::Param(name) => consts
                .get(name)
                .map(|value| Self::Const(*value))
                .unwrap_or_else(|| self.clone()),
            Self::Const(_) => self.clone(),
        }
    }
}

/// A reference lifetime. Explicit names are preserved until borrow checking;
/// type compatibility intentionally ignores the lifetime because actual loan
/// relationships are enforced by the NLL pass.
#[derive(Clone, Debug, Default)]
pub struct Lifetime(pub Option<String>);

impl Lifetime {
    pub fn named(name: impl Into<String>) -> Self {
        Self(Some(name.into()))
    }

    pub fn name(&self) -> Option<&str> {
        self.0.as_deref()
    }

    pub fn is_static(&self) -> bool {
        self.name() == Some("static")
    }

    pub fn substitute(&self, subst: &Subst) -> Lifetime {
        let Some(name) = self.name() else {
            return self.clone();
        };
        match subst.lifetimes.get(name) {
            Some(value) if value.is_empty() => Lifetime::default(),
            Some(value) => Lifetime::named(value),
            None => self.clone(),
        }
    }
}

impl PartialEq for Lifetime {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for Lifetime {}

impl std::hash::Hash for Lifetime {
    fn hash<H: std::hash::Hasher>(&self, _state: &mut H) {}
}

impl PartialOrd for Lifetime {
    fn partial_cmp(&self, _other: &Self) -> Option<std::cmp::Ordering> {
        Some(std::cmp::Ordering::Equal)
    }
}

impl Ord for Lifetime {
    fn cmp(&self, _other: &Self) -> std::cmp::Ordering {
        std::cmp::Ordering::Equal
    }
}

impl fmt::Display for Lifetime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = &self.0 {
            write!(f, "'{name}")
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DynTrait {
    pub trait_id: String,
    pub lifetimes: Vec<Lifetime>,
    pub args: Vec<Ty>,
}

impl DynTrait {
    pub fn display(&self) -> String {
        let mut text = self.trait_id.clone();
        let lifetimes = self
            .lifetimes
            .iter()
            .filter_map(|lifetime| lifetime.name().map(|name| format!("'{name}")))
            .collect::<Vec<_>>();
        let mut parameters = lifetimes;
        parameters.extend(self.args.iter().map(ToString::to_string));
        if !parameters.is_empty() {
            text.push('<');
            text.push_str(&parameters.join(", "));
            text.push('>');
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ty {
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
    Struct(TypePath),
    Enum(TypePath),
    Array(Box<Ty>, ArraySize),
    Slice(Box<Ty>),
    Ref {
        mutable: bool,
        lifetime: Lifetime,
        inner: Box<Ty>,
    },
    Ptr(Box<Ty>),
    Rc(Box<Ty>),
    Gc(Box<Ty>),
    Fn {
        binders: Vec<Lifetime>,
        params: Vec<Ty>,
        ret: Box<Ty>,
    },
    Closure {
        params: Vec<Ty>,
        ret: Box<Ty>,
    },
    Dyn(Vec<DynTrait>),
    Task(Box<Ty>),
    Range(Box<Ty>),
    /// A generic type parameter inside a template (`T`).
    Param(String),
    /// A concrete type constructor used as a higher-kinded argument.
    Ctor {
        name: String,
        arity: usize,
        template: Box<Ty>,
    },
    /// Application of a type constructor: `F<T>` / `Box<T>`.
    Apply {
        constructor: Box<Ty>,
        args: Vec<Ty>,
    },
    /// An associated-type projection with type arguments, e.g. `T.Item<U>`.
    Assoc {
        base: Box<Ty>,
        name: String,
        args: Vec<Ty>,
        lifetimes: Vec<Lifetime>,
        const_args: Vec<u64>,
    },
    /// A fresh inference variable.
    Infer(u32),
    /// Diverging expression.
    Never,
    Error,
}

impl Ty {
    pub fn primitive(primitive: PrimitiveType) -> Self {
        match primitive {
            PrimitiveType::Bool => Self::Bool,
            PrimitiveType::I8 => Self::I8,
            PrimitiveType::I16 => Self::I16,
            PrimitiveType::I32 => Self::I32,
            PrimitiveType::I64 => Self::I64,
            PrimitiveType::U8 => Self::U8,
            PrimitiveType::U16 => Self::U16,
            PrimitiveType::U32 => Self::U32,
            PrimitiveType::U64 => Self::U64,
            PrimitiveType::Usize => Self::Usize,
            PrimitiveType::F32 => Self::F32,
            PrimitiveType::F64 => Self::F64,
            PrimitiveType::Char => Self::Char,
            PrimitiveType::String => Self::String,
            PrimitiveType::Void => Self::Void,
        }
    }

    pub fn is_integer(&self) -> bool {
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

    pub fn is_signed(&self) -> bool {
        matches!(self, Self::I8 | Self::I16 | Self::I32 | Self::I64)
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    pub fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    pub fn is_copy(&self) -> bool {
        match self {
            Self::Bool
            | Self::I8
            | Self::I16
            | Self::I32
            | Self::I64
            | Self::U8
            | Self::U16
            | Self::U32
            | Self::U64
            | Self::Usize
            | Self::F32
            | Self::F64
            | Self::Char
            | Self::Ref { .. }
            | Self::Ptr(_)
            | Self::Fn { .. }
            | Self::Dyn(_)
            | Self::Range(_)
            | Self::Never
            | Self::Error => true,
            Self::Array(element, _) => element.is_copy(),
            Self::String
            | Self::Struct(_)
            | Self::Enum(_)
            | Self::Slice(_)
            | Self::Void
            | Self::Closure { .. }
            | Self::Rc(_)
            | Self::Gc(_)
            | Self::Task(_)
            | Self::Infer(_)
            | Self::Param(_)
            | Self::Ctor { .. }
            | Self::Apply { .. }
            | Self::Assoc { .. } => false,
        }
    }

    pub fn is_unit(&self) -> bool {
        matches!(self, Self::Void)
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error)
    }

    pub fn contains_infer(&self) -> bool {
        match self {
            Self::Infer(_) => true,
            Self::Struct(path) | Self::Enum(path) => path.args.iter().any(Self::contains_infer),
            Self::Array(element, _)
            | Self::Slice(element)
            | Self::Ptr(element)
            | Self::Rc(element)
            | Self::Gc(element)
            | Self::Task(element)
            | Self::Range(element) => element.contains_infer(),
            Self::Ref { inner, .. } => inner.contains_infer(),
            Self::Ctor { .. } => false,
            Self::Apply { constructor, args } => {
                constructor.contains_infer() || args.iter().any(Self::contains_infer)
            }
            Self::Assoc { base, args, .. } => {
                base.contains_infer() || args.iter().any(Self::contains_infer)
            }
            Self::Fn { params, ret, .. } | Self::Closure { params, ret } => {
                params.iter().any(Self::contains_infer) || ret.contains_infer()
            }
            _ => false,
        }
    }

    pub fn contains_param(&self) -> bool {
        match self {
            Self::Param(_) => true,
            Self::Struct(path) | Self::Enum(path) => path.args.iter().any(Self::contains_param),
            Self::Array(element, size) => {
                matches!(size, ArraySize::Param(_)) || element.contains_param()
            }
            Self::Slice(element)
            | Self::Ptr(element)
            | Self::Rc(element)
            | Self::Gc(element)
            | Self::Task(element)
            | Self::Range(element) => element.contains_param(),
            Self::Ref { inner, .. } => inner.contains_param(),
            Self::Ctor { .. } => false,
            Self::Apply { constructor, args } => {
                constructor.contains_param() || args.iter().any(Self::contains_param)
            }
            Self::Assoc { base, args, .. } => {
                base.contains_param() || args.iter().any(Self::contains_param)
            }
            Self::Fn { params, ret, .. } | Self::Closure { params, ret } => {
                params.iter().any(Self::contains_param) || ret.contains_param()
            }
            _ => false,
        }
    }

    pub fn substitute(&self, subst: &Subst) -> Ty {
        match self {
            Self::Struct(path) => Self::Struct(TypePath {
                module: path.module.clone(),
                name: path.name.clone(),
                lifetimes: path
                    .lifetimes
                    .iter()
                    .map(|lifetime| lifetime.substitute(subst))
                    .collect(),
                args: path.args.iter().map(|arg| arg.substitute(subst)).collect(),
            }),
            Self::Enum(path) => Self::Enum(TypePath {
                module: path.module.clone(),
                name: path.name.clone(),
                lifetimes: path
                    .lifetimes
                    .iter()
                    .map(|lifetime| lifetime.substitute(subst))
                    .collect(),
                args: path.args.iter().map(|arg| arg.substitute(subst)).collect(),
            }),
            Self::Array(element, size) => Self::Array(
                Box::new(element.substitute(subst)),
                size.substitute(&subst.consts),
            ),
            Self::Slice(element) => Self::Slice(Box::new(element.substitute(subst))),
            Self::Ref {
                mutable,
                lifetime,
                inner,
            } => Self::Ref {
                mutable: *mutable,
                lifetime: lifetime.substitute(subst),
                inner: Box::new(inner.substitute(subst)),
            },
            Self::Ptr(element) => Self::Ptr(Box::new(element.substitute(subst))),
            Self::Rc(element) => Self::Rc(Box::new(element.substitute(subst))),
            Self::Gc(element) => Self::Gc(Box::new(element.substitute(subst))),
            Self::Fn {
                binders,
                params,
                ret,
            } => Self::Fn {
                binders: binders.clone(),
                params: params.iter().map(|p| p.substitute(subst)).collect(),
                ret: Box::new(ret.substitute(subst)),
            },
            Self::Closure { params, ret } => Self::Closure {
                params: params.iter().map(|p| p.substitute(subst)).collect(),
                ret: Box::new(ret.substitute(subst)),
            },
            Self::Task(element) => Self::Task(Box::new(element.substitute(subst))),
            Self::Range(element) => Self::Range(Box::new(element.substitute(subst))),
            Self::Ctor {
                name,
                arity,
                template,
            } => {
                let template = template.substitute(subst);
                let name = ctor_name_from_template(&template).unwrap_or_else(|| name.clone());
                Self::Ctor {
                    name,
                    arity: *arity,
                    template: Box::new(template),
                }
            }
            Self::Apply { constructor, args } => {
                let constructor = constructor.substitute(subst);
                let args = args
                    .iter()
                    .map(|arg| arg.substitute(subst))
                    .collect::<Vec<_>>();
                if let Self::Ctor {
                    arity, template, ..
                } = &constructor
                {
                    if args.len() == *arity {
                        let mut local = subst.clone();
                        for (index, arg) in args.into_iter().enumerate() {
                            local.types.insert(format!("$ctor{index}"), arg);
                        }
                        return template.substitute(&local);
                    }
                }
                Self::Apply {
                    constructor: Box::new(constructor),
                    args,
                }
            }
            Self::Assoc {
                base,
                name,
                args,
                lifetimes,
                const_args,
            } => {
                let args = args
                    .iter()
                    .map(|arg| arg.substitute(subst))
                    .collect::<Vec<_>>();
                let lifetimes = lifetimes
                    .iter()
                    .map(|lifetime| lifetime.substitute(subst))
                    .collect::<Vec<_>>();
                let const_args = const_args.clone();
                let key = match base.as_ref() {
                    Self::Param(base_name) => format!("{base_name}.{name}"),
                    other => format!("{other}.{name}"),
                };
                if let Some(template) = subst.assoc.get(&key) {
                    let mut local = subst.clone();
                    for (param, arg) in template.params.iter().zip(&args) {
                        local.types.insert(param.clone(), arg.clone());
                    }
                    for (param, lifetime) in template.lifetimes.iter().zip(&lifetimes) {
                        local.lifetimes.insert(
                            param.clone(),
                            lifetime.name().map(str::to_string).unwrap_or_default(),
                        );
                    }
                    for (param, value) in template.const_params.iter().zip(&const_args) {
                        local.consts.insert(param.clone(), *value);
                    }
                    return template.value.substitute(&local);
                }
                if args.is_empty() && lifetimes.is_empty() && const_args.is_empty() {
                    if let Some(ty) = subst.types.get(&key) {
                        return ty.clone();
                    }
                }
                Self::Assoc {
                    base: Box::new(base.substitute(subst)),
                    name: name.clone(),
                    args,
                    lifetimes,
                    const_args,
                }
            }
            Self::Param(name) => subst
                .types
                .get(name)
                .cloned()
                .unwrap_or_else(|| self.clone()),
            _ => self.clone(),
        }
    }

    /// Collect generic parameter names appearing in this type.
    pub fn collect_params(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Param(name) => {
                out.insert(name.clone());
            }
            Self::Struct(path) | Self::Enum(path) => {
                for arg in &path.args {
                    arg.collect_params(out);
                }
            }
            Self::Array(element, size) => {
                if let ArraySize::Param(name) = size {
                    out.insert(name.clone());
                }
                element.collect_params(out);
            }
            Self::Slice(element)
            | Self::Ptr(element)
            | Self::Rc(element)
            | Self::Gc(element)
            | Self::Task(element)
            | Self::Range(element) => element.collect_params(out),
            Self::Ref { inner, .. } => inner.collect_params(out),
            Self::Ctor { .. } => {}
            Self::Apply { constructor, args } => {
                constructor.collect_params(out);
                for arg in args {
                    arg.collect_params(out);
                }
            }
            Self::Assoc { base, args, .. } => {
                base.collect_params(out);
                for arg in args {
                    arg.collect_params(out);
                }
            }
            Self::Fn { params, ret, .. } | Self::Closure { params, ret } => {
                for param in params {
                    param.collect_params(out);
                }
                ret.collect_params(out);
            }
            _ => {}
        }
    }

    pub fn fn_params(&self) -> Option<(&[Ty], &Ty)> {
        match self {
            Self::Fn { params, ret, .. } | Self::Closure { params, ret } => Some((params, ret)),
            _ => None,
        }
    }
}

fn is_ctor_placeholder(ty: &Ty) -> bool {
    matches!(ty, Ty::Param(name) if name.starts_with("$ctor"))
}

fn ctor_fixed_args(template: &Ty) -> Vec<Ty> {
    let args = match template {
        Ty::Struct(path) | Ty::Enum(path) => &path.args,
        Ty::Apply { args, .. } => args,
        _ => return Vec::new(),
    };
    args.iter()
        .take_while(|arg| !is_ctor_placeholder(arg))
        .cloned()
        .collect()
}

fn ctor_name_from_template(template: &Ty) -> Option<String> {
    match template {
        Ty::Struct(path) | Ty::Enum(path) => Some(path.name.clone()),
        Ty::Apply { constructor, .. } => match constructor.as_ref() {
            Ty::Param(name) => Some(name.clone()),
            Ty::Ctor { name, .. } => Some(name.clone()),
            _ => None,
        },
        _ => None,
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool => f.write_str("bool"),
            Self::I8 => f.write_str("i8"),
            Self::I16 => f.write_str("i16"),
            Self::I32 => f.write_str("i32"),
            Self::I64 => f.write_str("i64"),
            Self::U8 => f.write_str("u8"),
            Self::U16 => f.write_str("u16"),
            Self::U32 => f.write_str("u32"),
            Self::U64 => f.write_str("u64"),
            Self::Usize => f.write_str("usize"),
            Self::F32 => f.write_str("f32"),
            Self::F64 => f.write_str("f64"),
            Self::Char => f.write_str("char"),
            Self::String => f.write_str("string"),
            Self::Void => f.write_str("void"),
            Self::Struct(path) | Self::Enum(path) => f.write_str(&path.display()),
            Self::Array(element, size) => match size {
                ArraySize::Const(n) => write!(f, "[{element}; {n}]"),
                ArraySize::Param(name) => write!(f, "[{element}; {name}]"),
            },
            Self::Slice(element) => write!(f, "[]{element}"),
            Self::Ref {
                mutable,
                lifetime,
                inner,
            } => {
                write!(f, "&")?;
                if lifetime.name().is_some() {
                    write!(f, "{lifetime} ")?;
                }
                if *mutable {
                    write!(f, "mut ")?;
                }
                write!(f, "{inner}")
            }
            Self::Ptr(inner) => write!(f, "*{inner}"),
            Self::Rc(inner) => write!(f, "Rc<{inner}>"),
            Self::Gc(inner) => write!(f, "Gc<{inner}>"),
            Self::Fn {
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
                        write!(f, "{binder}")?;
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
            Self::Closure { params, ret } => {
                write!(f, "fn(")?;
                for (i, param) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{param}")?;
                }
                write!(f, ") -> {ret}")
            }
            Self::Dyn(traits) => write!(
                f,
                "dyn {}",
                traits
                    .iter()
                    .map(DynTrait::display)
                    .collect::<Vec<_>>()
                    .join(" + ")
            ),
            Self::Task(inner) => write!(f, "Task<{inner}>"),
            Self::Range(inner) => write!(f, "Range<{inner}>"),
            Self::Param(name) => f.write_str(name),
            Self::Ctor { name, template, .. } => {
                let fixed = ctor_fixed_args(template);
                if fixed.is_empty() {
                    f.write_str(name)
                } else {
                    write!(f, "{name}<")?;
                    for (index, arg) in fixed.iter().enumerate() {
                        if index > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{arg}")?;
                    }
                    write!(f, ">")
                }
            }
            Self::Apply { constructor, args } => {
                write!(f, "{constructor}<")?;
                for (index, arg) in args.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{arg}")?;
                }
                write!(f, ">")
            }
            Self::Assoc {
                base,
                name,
                args,
                lifetimes,
                const_args,
            } => {
                write!(f, "{base}.{name}")?;
                if !lifetimes.is_empty() || !args.is_empty() || !const_args.is_empty() {
                    write!(f, "<")?;
                    let mut first = true;
                    for lifetime in lifetimes {
                        if !first {
                            write!(f, ", ")?;
                        }
                        first = false;
                        write!(f, "{lifetime}")?;
                    }
                    for arg in args {
                        if !first {
                            write!(f, ", ")?;
                        }
                        first = false;
                        write!(f, "{arg}")?;
                    }
                    for value in const_args {
                        if !first {
                            write!(f, ", ")?;
                        }
                        first = false;
                        write!(f, "{value}")?;
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            Self::Infer(id) => write!(f, "?{id}"),
            Self::Never => f.write_str("!"),
            Self::Error => f.write_str("<error>"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssocTemplate {
    pub params: Vec<String>,
    pub lifetimes: Vec<String>,
    pub const_params: Vec<String>,
    pub value: Ty,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subst {
    pub types: BTreeMap<String, Ty>,
    pub consts: BTreeMap<String, u64>,
    pub lifetimes: BTreeMap<String, String>,
    pub assoc: BTreeMap<String, AssocTemplate>,
}

impl Subst {
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
            && self.consts.is_empty()
            && self.lifetimes.is_empty()
            && self.assoc.is_empty()
    }

    pub fn with_type(name: impl Into<String>, ty: Ty) -> Self {
        let mut subst = Self::default();
        subst.types.insert(name.into(), ty);
        subst
    }

    pub fn extend(&mut self, other: &Subst) {
        for (name, ty) in &other.types {
            self.types.insert(name.clone(), ty.substitute(self));
        }
        for (name, value) in &other.consts {
            self.consts.insert(name.clone(), *value);
        }
        for (name, value) in &other.lifetimes {
            self.lifetimes.insert(name.clone(), value.clone());
        }
        for (name, template) in &other.assoc {
            self.assoc.insert(
                name.clone(),
                AssocTemplate {
                    params: template.params.clone(),
                    lifetimes: template.lifetimes.clone(),
                    const_params: template.const_params.clone(),
                    value: template.value.substitute(self),
                },
            );
        }
    }
}

/// Inference table for local type variables.
#[derive(Clone, Debug, Default)]
pub struct Inference {
    next: u32,
    bindings: HashMap<u32, Ty>,
}

impl Inference {
    pub fn fresh(&mut self) -> Ty {
        let id = self.next;
        self.next += 1;
        Ty::Infer(id)
    }

    pub fn resolve(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Infer(id) => match self.bindings.get(id) {
                Some(bound) => self.resolve(bound),
                None => ty.clone(),
            },
            Ty::Struct(path) => Ty::Struct(TypePath {
                module: path.module.clone(),
                name: path.name.clone(),
                lifetimes: path.lifetimes.clone(),
                args: path.args.iter().map(|arg| self.resolve(arg)).collect(),
            }),
            Ty::Enum(path) => Ty::Enum(TypePath {
                module: path.module.clone(),
                name: path.name.clone(),
                lifetimes: path.lifetimes.clone(),
                args: path.args.iter().map(|arg| self.resolve(arg)).collect(),
            }),
            Ty::Array(element, size) => Ty::Array(Box::new(self.resolve(element)), size.clone()),
            Ty::Slice(element) => Ty::Slice(Box::new(self.resolve(element))),
            Ty::Ref {
                mutable,
                lifetime,
                inner,
            } => Ty::Ref {
                mutable: *mutable,
                lifetime: lifetime.clone(),
                inner: Box::new(self.resolve(inner)),
            },
            Ty::Ptr(element) => Ty::Ptr(Box::new(self.resolve(element))),
            Ty::Rc(element) => Ty::Rc(Box::new(self.resolve(element))),
            Ty::Gc(element) => Ty::Gc(Box::new(self.resolve(element))),
            Ty::Fn {
                binders,
                params,
                ret,
            } => Ty::Fn {
                binders: binders.clone(),
                params: params.iter().map(|p| self.resolve(p)).collect(),
                ret: Box::new(self.resolve(ret)),
            },
            Ty::Closure { params, ret } => Ty::Closure {
                params: params.iter().map(|p| self.resolve(p)).collect(),
                ret: Box::new(self.resolve(ret)),
            },
            Ty::Task(element) => Ty::Task(Box::new(self.resolve(element))),
            Ty::Range(element) => Ty::Range(Box::new(self.resolve(element))),
            _ => ty.clone(),
        }
    }

    pub fn unify(&mut self, a: &Ty, b: &Ty) -> UnifyResult {
        let a = self.resolve(a);
        let b = self.resolve(b);
        if a == b {
            return UnifyResult::Ok;
        }
        match (&a, &b) {
            (Ty::Error, _) | (_, Ty::Error) => UnifyResult::Ok,
            (Ty::Infer(id), other) | (other, Ty::Infer(id)) => {
                if self.occurs(*id, other) {
                    return UnifyResult::Error(format!(
                        "cannot construct an infinite type from {a} and {b}"
                    ));
                }
                self.bindings.insert(*id, other.clone());
                UnifyResult::Ok
            }
            (Ty::Never, _) | (_, Ty::Never) => UnifyResult::Ok,
            (Ty::Param(a_name), Ty::Param(b_name)) if a_name == b_name => UnifyResult::Ok,
            (Ty::Struct(a_path), Ty::Struct(b_path)) | (Ty::Enum(a_path), Ty::Enum(b_path))
                if a_path.module == b_path.module
                    && a_path.name == b_path.name
                    && a_path.args.len() == b_path.args.len() =>
            {
                self.unify_all(&a_path.args, &b_path.args)
            }
            (
                Ty::Apply {
                    constructor: a_ctor,
                    args: a_args,
                },
                Ty::Apply {
                    constructor: b_ctor,
                    args: b_args,
                },
            ) if a_args.len() == b_args.len() => {
                if let UnifyResult::Error(message) = self.unify(a_ctor, b_ctor) {
                    return UnifyResult::Error(message);
                }
                self.unify_all(a_args, b_args)
            }
            (
                Ty::Ctor {
                    name: a_name,
                    arity: a_arity,
                    template: a_template,
                },
                Ty::Ctor {
                    name: b_name,
                    arity: b_arity,
                    template: b_template,
                },
            ) if a_name == b_name && a_arity == b_arity => {
                if a_template == b_template {
                    UnifyResult::Ok
                } else {
                    UnifyResult::Error(
                        "partially applied type constructors have different fixed arguments".into(),
                    )
                }
            }
            (
                Ty::Assoc {
                    base: a_base,
                    name: a_name,
                    args: a_args,
                    ..
                },
                Ty::Assoc {
                    base: b_base,
                    name: b_name,
                    args: b_args,
                    ..
                },
            ) if a_name == b_name && a_args.len() == b_args.len() => {
                if let UnifyResult::Error(message) = self.unify(a_base, b_base) {
                    return UnifyResult::Error(message);
                }
                self.unify_all(a_args, b_args)
            }
            (Ty::Array(a_el, a_len), Ty::Array(b_el, b_len)) if a_len == b_len => {
                self.unify(a_el, b_el)
            }
            (Ty::Slice(a_el), Ty::Slice(b_el)) => self.unify(a_el, b_el),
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
            ) if a_mut == b_mut => self.unify(a_inner, b_inner),
            (Ty::Ptr(a_inner), Ty::Ptr(b_inner))
            | (Ty::Rc(a_inner), Ty::Rc(b_inner))
            | (Ty::Gc(a_inner), Ty::Gc(b_inner)) => self.unify(a_inner, b_inner),
            (
                Ty::Fn {
                    binders: a_binders,
                    params: a_params,
                    ret: a_ret,
                },
                Ty::Fn {
                    binders: b_binders,
                    params: b_params,
                    ret: b_ret,
                },
            ) if a_binders.len() == b_binders.len() && a_params.len() == b_params.len() => {
                for (a, b) in a_params.iter().zip(b_params) {
                    if let UnifyResult::Error(message) = self.unify(a, b) {
                        return UnifyResult::Error(message);
                    }
                }
                self.unify(a_ret, b_ret)
            }
            (
                Ty::Closure {
                    params: a_params,
                    ret: a_ret,
                },
                Ty::Closure {
                    params: b_params,
                    ret: b_ret,
                },
            ) if a_params.len() == b_params.len() => {
                if let UnifyResult::Error(message) = self.unify_all(a_params, b_params) {
                    return UnifyResult::Error(message);
                }
                self.unify(a_ret, b_ret)
            }
            (Ty::Dyn(a_traits), Ty::Dyn(b_traits)) if a_traits == b_traits => UnifyResult::Ok,
            (Ty::Task(a_inner), Ty::Task(b_inner)) => self.unify(a_inner, b_inner),
            (Ty::Range(a_inner), Ty::Range(b_inner)) => self.unify(a_inner, b_inner),
            _ => UnifyResult::Error(format!("expected `{a}`, found `{b}`")),
        }
    }

    fn unify_all(&mut self, a: &[Ty], b: &[Ty]) -> UnifyResult {
        for (a, b) in a.iter().zip(b) {
            if let UnifyResult::Error(message) = self.unify(a, b) {
                return UnifyResult::Error(message);
            }
        }
        UnifyResult::Ok
    }

    fn occurs(&self, id: u32, ty: &Ty) -> bool {
        match ty {
            Ty::Infer(other) => {
                if *other == id {
                    true
                } else if let Some(bound) = self.bindings.get(other) {
                    self.occurs(id, bound)
                } else {
                    false
                }
            }
            Ty::Struct(path) | Ty::Enum(path) => path.args.iter().any(|arg| self.occurs(id, arg)),
            Ty::Array(element, _)
            | Ty::Slice(element)
            | Ty::Ptr(element)
            | Ty::Rc(element)
            | Ty::Gc(element)
            | Ty::Task(element)
            | Ty::Range(element) => self.occurs(id, element),
            Ty::Ref { inner, .. } => self.occurs(id, inner),
            Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
                params.iter().any(|p| self.occurs(id, p)) || self.occurs(id, ret)
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UnifyResult {
    Ok,
    Error(String),
}

impl UnifyResult {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Error(message) => Some(message),
            Self::Ok => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inference_binds_and_resolves() {
        let mut inference = Inference::default();
        let a = inference.fresh();
        let b = inference.fresh();
        assert!(inference.unify(&a, &Ty::I64).is_ok());
        assert!(inference.unify(&a, &b).is_ok());
        assert_eq!(inference.resolve(&b), Ty::I64);
    }

    #[test]
    fn occurs_check_rejects_infinite_types() {
        let mut inference = Inference::default();
        let a = inference.fresh();
        let list = Ty::Slice(Box::new(a.clone()));
        assert!(!inference.unify(&a, &list).is_ok());
    }

    #[test]
    fn struct_unification() {
        let mut inference = Inference::default();
        let a = inference.fresh();
        let left = Ty::Struct(TypePath {
            module: "m".into(),
            name: "Pair".into(),
            lifetimes: Vec::new(),
            args: vec![a.clone(), Ty::Bool],
        });
        let right = Ty::Struct(TypePath {
            module: "m".into(),
            name: "Pair".into(),
            lifetimes: Vec::new(),
            args: vec![Ty::I32, Ty::Bool],
        });
        assert!(inference.unify(&left, &right).is_ok());
        assert_eq!(inference.resolve(&a), Ty::I32);
    }

    #[test]
    fn substitution_is_recursive() {
        let ty = Ty::Array(
            Box::new(Ty::Param("T".into())),
            ArraySize::Param("N".into()),
        );
        let mut subst = Subst::default();
        subst.types.insert("T".into(), Ty::I64);
        subst.consts.insert("N".into(), 4);
        assert_eq!(
            ty.substitute(&subst),
            Ty::Array(Box::new(Ty::I64), ArraySize::Const(4))
        );
    }

    #[test]
    fn copy_classification() {
        assert!(Ty::I64.is_copy());
        assert!(Ty::Ref {
            mutable: false,
            lifetime: Lifetime::default(),
            inner: Box::new(Ty::String)
        }
        .is_copy());
        assert!(!Ty::String.is_copy());
        assert!(Ty::Array(Box::new(Ty::I64), ArraySize::Const(3)).is_copy());
    }
}
