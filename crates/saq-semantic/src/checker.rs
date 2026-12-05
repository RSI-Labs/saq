//! Type checking and HIR construction.

use crate::hir::*;
use crate::program::{FnEntry, ProgramContext};
use crate::ty::{ArraySize, Inference, Lifetime, Subst, Ty, TypePath, UnifyResult};
use saq_ast::*;
use saq_common::{CompileOptions, Diagnostic, Span};
use std::collections::{BTreeMap, BTreeSet};

pub fn check_program(ctx: &mut ProgramContext, options: &CompileOptions) {
    // Functions with bodies.
    let entries: Vec<FnEntry> = ctx
        .fn_entries
        .values()
        .filter(|entry| entry.decl.body.is_some())
        .cloned()
        .collect();
    for entry in entries {
        if let Some(function) = ctx.hir.functions.get(&entry.id).cloned() {
            let info = FunctionInfo::from_hir(&function, ctx.entry.as_deref() == Some(&entry.id));
            let mut checker = FunctionChecker::new(ctx, options, info);
            checker.check_function(&entry.decl);
        }
    }

    // Top-level constants.
    check_constants(ctx);

    // Struct invariants.
    check_invariants(ctx, options);

    // Trait/impl signature conformance.
    check_impl_signatures(ctx);

    // Effects (inference, propagation and policy).
    let effects_diagnostics = crate::effects::check_effects(&mut ctx.hir, options);
    ctx.diagnostics.extend(effects_diagnostics);

    // Ownership and borrow checking.
    let borrow_diagnostics = crate::borrow::check_program(&ctx.hir);
    ctx.diagnostics.extend(borrow_diagnostics);

    // Static contract verification (requires/ensures/loop-exit invariants).
    let contract_diagnostics = crate::borrow::check_contracts(&ctx.hir, options);
    ctx.diagnostics.extend(contract_diagnostics);
}

#[derive(Clone, Debug)]
struct FunctionInfo {
    id: FunctionId,
    module: String,
    ret: Ty,
    is_async: bool,
    is_unsafe: bool,
    #[allow(dead_code)]
    is_entry: bool,
    generics: Vec<GenericInfo>,
    self_ty: Option<Ty>,
    params: Vec<HirParam>,
    captures: Vec<HirCaptureSlot>,
    #[allow(dead_code)]
    is_closure: bool,
}

impl FunctionInfo {
    fn from_hir(function: &HirFunction, is_entry: bool) -> Self {
        Self {
            id: function.id.clone(),
            module: function.module.clone(),
            ret: function.ret.clone(),
            is_async: function.is_async,
            is_unsafe: function.is_unsafe,
            is_entry,
            generics: function.generics.clone(),
            self_ty: None,
            params: function.params.clone(),
            captures: function.captures.clone(),
            is_closure: function.is_closure,
        }
    }
}

#[derive(Clone, Debug)]
struct LocalInfo {
    id: LocalId,
    name: String,
    ty: Ty,
    mutable: bool,
    #[allow(dead_code)]
    is_self: bool,
    auto_deref: bool,
    #[allow(dead_code)]
    span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContractPhase {
    Requires,
    Ensures,
    Body,
}

struct FunctionChecker<'a> {
    ctx: &'a mut ProgramContext,
    options: &'a CompileOptions,
    info: FunctionInfo,
    scopes: Vec<BTreeMap<String, LocalInfo>>,
    next_local: LocalId,
    inference: Inference,
    loop_depth: usize,
    unsafe_depth: usize,
    contract_phase: ContractPhase,
    result_slot: Option<LocalId>,
    invariant_self: Option<(LocalId, Ty, StructId)>,
}

impl<'a> FunctionChecker<'a> {
    fn new(ctx: &'a mut ProgramContext, options: &'a CompileOptions, info: FunctionInfo) -> Self {
        let next_local = info
            .captures
            .iter()
            .map(|capture| capture.slot + 1)
            .chain(info.params.iter().map(|param| param.slot + 1))
            .max()
            .unwrap_or(0);
        let unsafe_depth = if info.is_unsafe { 1 } else { 0 };
        let mut checker = Self {
            ctx,
            options,
            info,
            scopes: vec![BTreeMap::new()],
            next_local,
            inference: Inference::default(),
            loop_depth: 0,
            unsafe_depth,
            contract_phase: ContractPhase::Body,
            result_slot: None,
            invariant_self: None,
        };
        for capture in checker.info.captures.clone() {
            let (local_ty, auto_deref) = if capture.by_ref {
                match &capture.ty {
                    Ty::Ref { inner, .. } => ((**inner).clone(), true),
                    other => (other.clone(), false),
                }
            } else {
                (capture.ty.clone(), false)
            };
            checker.declare_local(LocalInfo {
                id: capture.slot,
                name: capture.name.clone(),
                ty: local_ty,
                mutable: capture.mutable,
                is_self: false,
                auto_deref,
                span: Span::empty(0),
            });
        }
        for param in checker.info.params.clone() {
            checker.declare_local(LocalInfo {
                id: param.slot,
                name: param.name.clone(),
                ty: param.ty.clone(),
                mutable: param.mutable,
                is_self: param.is_self,
                auto_deref: false,
                span: param.span,
            });
        }
        checker
    }

    fn module(&self) -> &str {
        &self.info.module
    }

    fn generic_names(&self) -> Vec<String> {
        self.info
            .generics
            .iter()
            .map(|generic| generic.name.clone())
            .collect()
    }

    fn error(&mut self, code: &str, message: impl Into<String>, span: Span) {
        let mut diagnostic = Diagnostic::error(code, message).at(span);
        if let Some(path) = self
            .ctx
            .modules
            .get(self.module())
            .and_then(|module| module.path.clone())
        {
            diagnostic = diagnostic.in_file(path);
        }
        self.ctx.diagnostics.push(diagnostic);
    }

    fn push_scope(&mut self) {
        self.scopes.push(BTreeMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn declare_local(&mut self, local: LocalInfo) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(local.name.clone(), local);
        }
    }

    fn lookup_local(&self, name: &str) -> Option<LocalInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(local) = scope.get(name) {
                return Some(local.clone());
            }
        }
        None
    }

    fn fresh_local(&mut self) -> LocalId {
        let id = self.next_local;
        self.next_local += 1;
        id
    }

    fn resolve_ty(&self, ty: &Ty) -> Ty {
        self.inference.resolve(ty)
    }

    fn unify(&mut self, expected: &Ty, actual: &Ty, span: Span) -> bool {
        match self.inference.unify(expected, actual) {
            UnifyResult::Ok => true,
            UnifyResult::Error(message) => {
                self.error("T001", message, span);
                false
            }
        }
    }

    fn resolve_type_ast(&mut self, ty: &Type) -> Ty {
        let generics = self.generic_names();
        let module = self.module().to_string();
        let self_ty = self.info.self_ty.clone();
        let resolved = match self
            .ctx
            .resolve_type(&module, ty, &generics, self_ty.as_ref(), 0)
        {
            Ok(ty) => ty,
            Err(diagnostic) => {
                self.ctx.diagnostics.push(diagnostic);
                Ty::Error
            }
        };
        self.validate_type_lifetime_bounds(&resolved, ty.span);
        resolved
    }

    fn coerce(&mut self, mut expr: HirExpr, expected: &Ty, span: Span) -> HirExpr {
        let expected = self.resolve_ty(expected);
        let actual = self.resolve_ty(&expr.ty);
        if expected == actual || expected.is_error() || actual.is_error() {
            expr.ty = actual;
            return expr;
        }
        if matches!(actual, Ty::Never) {
            return expr;
        }
        if matches!(actual, Ty::Infer(_)) || matches!(expected, Ty::Infer(_)) {
            self.unify(&expected, &actual, span);
            expr.ty = self.resolve_ty(&expected);
            return expr;
        }
        match (&expected, &actual) {
            (Ty::Array(e_elem, ArraySize::Param(_)), Ty::Array(a_elem, ArraySize::Const(_))) => {
                let _ = self.unify(e_elem, a_elem, span);
                expr.ty = actual;
                return expr;
            }
            (
                Ty::Ref {
                    mutable: false,
                    inner: e_inner,
                    ..
                },
                Ty::Ref {
                    mutable: true,
                    inner: a_inner,
                    ..
                },
            ) if self.resolve_ty(e_inner) == self.resolve_ty(a_inner) => {
                expr.ty = expected.clone();
                expr
            }
            (
                Ty::Slice(e_elem),
                Ty::Ref {
                    mutable: _,
                    inner: a_inner,
                    ..
                },
            ) if matches!(a_inner.as_ref(), Ty::Array(..)) => {
                let Ty::Array(a_elem, _) = a_inner.as_ref() else {
                    unreachable!()
                };
                if self.unify(e_elem, a_elem, span) {
                    expr.ty = expected.clone();
                    HirExpr::new(
                        HirExprKind::Cast {
                            expr: Box::new(expr),
                        },
                        expected,
                        span,
                    )
                } else {
                    expr
                }
            }
            (
                Ty::Ref {
                    mutable: _,
                    inner: e_inner,
                    ..
                },
                Ty::Ref {
                    mutable: _,
                    inner: a_inner,
                    ..
                },
            ) if matches!(e_inner.as_ref(), Ty::Slice(_))
                && matches!(a_inner.as_ref(), Ty::Array(..)) =>
            {
                let (Ty::Slice(e_elem), Ty::Array(a_elem, _)) =
                    (e_inner.as_ref(), a_inner.as_ref())
                else {
                    unreachable!()
                };
                if self.unify(e_elem, a_elem, span) {
                    expr.ty = expected.clone();
                    HirExpr::new(
                        HirExprKind::Cast {
                            expr: Box::new(expr),
                        },
                        expected,
                        span,
                    )
                } else {
                    expr
                }
            }
            _ => {
                if !self.unify(&expected, &actual, span) {
                    // Keep a typed node so downstream stages do not cascade.
                }
                expr.ty = self.resolve_ty(&expected);
                expr
            }
        }
    }

    fn expect_bool(&mut self, expr: HirExpr, span: Span) -> HirExpr {
        self.coerce(expr, &Ty::Bool, span)
    }

    // ------------------------------------------------------------------
    // functions

    fn check_function(&mut self, decl: &FnDecl) {
        let Some(body) = &decl.body else {
            return;
        };
        let ret = self.info.ret.clone();
        let params = self.info.params.clone();
        for param in &params {
            self.validate_type_lifetime_bounds(&param.ty, param.span);
            self.validate_type_kinds(&param.ty, param.span);
        }
        self.validate_type_lifetime_bounds(&ret, decl.span);
        self.validate_type_kinds(&ret, decl.span);

        // `requires` clauses are checked in the parameter scope.
        self.contract_phase = ContractPhase::Requires;
        let mut requires = Vec::new();
        for expr in &decl.contract.requires {
            let hir = self.check_expr(expr, Some(&Ty::Bool));
            let hir = self.expect_bool(hir, expr.span);
            if self.options.contracts == saq_common::ContractMode::Static {
                if let HirExprKind::Bool(false) = hir.kind {
                    self.error(
                        "T124",
                        "static contract check proved this precondition false",
                        expr.span,
                    );
                }
            }
            requires.push(hir);
        }

        // `ensures` clauses see a synthetic `result` binding.
        self.push_scope();
        let mut ensures = Vec::new();
        let mut result_slot = None;
        if !matches!(self.resolve_ty(&ret), Ty::Void) {
            let slot = self.fresh_local();
            result_slot = Some(slot);
            self.declare_local(LocalInfo {
                id: slot,
                name: "result".into(),
                ty: ret.clone(),
                mutable: false,
                is_self: false,
                auto_deref: false,
                span: decl.span,
            });
        }
        self.contract_phase = ContractPhase::Ensures;
        self.result_slot = result_slot;
        for expr in &decl.contract.ensures {
            let hir = self.check_expr(expr, Some(&Ty::Bool));
            let hir = self.expect_bool(hir, expr.span);
            ensures.push(hir);
        }
        self.pop_scope();
        self.contract_phase = ContractPhase::Body;

        let mut body_hir = self.check_block(body, Some(&ret));
        if self.info.is_async {
            let path = self
                .ctx
                .modules
                .get(self.module())
                .and_then(|module| module.path.clone());
            check_async_refs_across_await(
                &body_hir,
                body.span,
                path.clone(),
                &mut self.ctx.diagnostics,
            );
            let mut next_local = self.next_local;
            body_hir = crate::async_lower::lower_async_body(body_hir, &mut next_local);
            requires = requires
                .into_iter()
                .map(|expr| crate::async_lower::lower_async_contract_expr(expr, &mut next_local))
                .collect();
            ensures = ensures
                .into_iter()
                .map(|expr| crate::async_lower::lower_async_contract_expr(expr, &mut next_local))
                .collect();
            self.next_local = next_local;
        }
        if !matches!(self.resolve_ty(&ret), Ty::Void)
            && body_hir.tail.is_none()
            && !block_always_returns(&body_hir)
        {
            self.error(
                "T003",
                format!(
                    "function `{}` must return a value of type `{}` on every path",
                    self.info.id, ret
                ),
                body.span,
            );
        }

        let contract = HirContract {
            requires,
            ensures,
            result_slot,
            span: decl.contract.span,
        };
        if let Some(function) = self.ctx.hir.functions.get_mut(&self.info.id) {
            function.body = Some(body_hir);
            function.contract = contract;
        }
    }

    fn check_block(&mut self, block: &Block, expected: Option<&Ty>) -> HirBlock {
        self.push_scope();
        let mut statements = Vec::new();
        for stmt in &block.statements {
            if let Some(stmt) = self.check_stmt(stmt) {
                statements.push(stmt);
            }
        }
        let tail = match &block.tail {
            Some(expr) => {
                let hir = if let Some(expected) = expected {
                    self.check_expr(expr, Some(expected))
                } else {
                    self.check_expr(expr, None)
                };
                Some(Box::new(hir))
            }
            None => None,
        };
        self.pop_scope();
        HirBlock {
            statements,
            tail,
            span: block.span,
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt) -> Option<HirStmt> {
        let span = stmt.span;
        let kind = match &stmt.kind {
            StmtKind::Let {
                name,
                mutable,
                ty,
                init,
            } => {
                let annotated = ty.as_ref().map(|ty| self.resolve_type_ast(ty));
                let (value, ty) = match init {
                    Some(expr) => {
                        let hir = if let Some(ty) = &annotated {
                            self.check_expr(expr, Some(ty))
                        } else {
                            self.check_expr(expr, None)
                        };
                        (Some(hir.clone()), self.resolve_ty(&hir.ty))
                    }
                    None => {
                        let ty = annotated.clone().unwrap_or(Ty::Error);
                        if annotated.is_none() {
                            self.error(
                                "T004",
                                "a variable without an initializer needs a type annotation",
                                span,
                            );
                        }
                        (None, ty)
                    }
                };
                let slot = self.fresh_local();
                self.declare_local(LocalInfo {
                    id: slot,
                    name: name.clone(),
                    ty: ty.clone(),
                    mutable: *mutable,
                    is_self: false,
                    auto_deref: false,
                    span,
                });
                HirStmtKind::Let {
                    slot,
                    name: name.clone(),
                    mutable: *mutable,
                    ty,
                    init: value,
                }
            }
            StmtKind::Const { name, ty, value } => {
                let annotated = ty.as_ref().map(|ty| self.resolve_type_ast(ty));
                let hir = if let Some(ty) = &annotated {
                    self.check_expr(value, Some(ty))
                } else {
                    self.check_expr(value, None)
                };
                let ty = self.resolve_ty(&hir.ty);
                let slot = self.fresh_local();
                self.declare_local(LocalInfo {
                    id: slot,
                    name: name.clone(),
                    ty: ty.clone(),
                    mutable: false,
                    is_self: false,
                    auto_deref: false,
                    span,
                });
                HirStmtKind::Let {
                    slot,
                    name: name.clone(),
                    mutable: false,
                    ty,
                    init: Some(hir),
                }
            }
            StmtKind::Expr(expr) => HirStmtKind::Expr(self.check_expr(expr, None)),
            StmtKind::Return(value) => {
                let ret = self.info.ret.clone();
                let value = match value {
                    Some(expr) => Some(self.check_expr(expr, Some(&ret))),
                    None => {
                        if !matches!(self.resolve_ty(&ret), Ty::Void) {
                            self.error(
                                "T005",
                                format!("`return;` is not valid in a function returning `{ret}`"),
                                span,
                            );
                        }
                        None
                    }
                };
                HirStmtKind::Return(value)
            }
            StmtKind::Break => {
                if self.loop_depth == 0 {
                    self.error("T006", "`break` outside of a loop", span);
                }
                HirStmtKind::Break
            }
            StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.error("T007", "`continue` outside of a loop", span);
                }
                HirStmtKind::Continue
            }
            StmtKind::While { condition, body } => {
                let cond = self.check_expr(condition, Some(&Ty::Bool));
                let cond = self.expect_bool(cond, condition.span);
                self.loop_depth += 1;
                let body = self.check_block(body, None);
                self.loop_depth -= 1;
                HirStmtKind::While {
                    condition: cond,
                    body,
                }
            }
            StmtKind::For {
                name,
                mutable,
                ty,
                iter,
                body,
            } => {
                let iter_hir = self.check_expr(iter, None);
                let iter_ty = self.resolve_ty(&iter_hir.ty);
                let (element, kind) = match &iter_ty {
                    Ty::Range(element) => (
                        (**element).clone(),
                        ForKind::Range {
                            inclusive: matches!(
                                iter_hir.kind,
                                HirExprKind::Range {
                                    inclusive: true,
                                    ..
                                }
                            ),
                        },
                    ),
                    Ty::Array(element, _) => ((**element).clone(), ForKind::Array),
                    Ty::Slice(element) => ((**element).clone(), ForKind::Slice),
                    Ty::String => (Ty::Char, ForKind::String),
                    Ty::Error => (Ty::Error, ForKind::Array),
                    other => {
                        self.error(
                            "T008",
                            format!("`for` cannot iterate over a value of type `{other}`"),
                            iter.span,
                        );
                        (Ty::Error, ForKind::Array)
                    }
                };
                let annotated = ty.as_ref().map(|ty| self.resolve_type_ast(ty));
                let element = annotated.unwrap_or(element);
                self.push_scope();
                let slot = self.fresh_local();
                self.declare_local(LocalInfo {
                    id: slot,
                    name: name.clone(),
                    ty: element.clone(),
                    mutable: *mutable,
                    is_self: false,
                    auto_deref: false,
                    span,
                });
                self.loop_depth += 1;
                let body = self.check_block(body, None);
                self.loop_depth -= 1;
                self.pop_scope();
                HirStmtKind::For {
                    slot,
                    name: name.clone(),
                    mutable: *mutable,
                    element_ty: element,
                    iter: iter_hir,
                    kind,
                    body,
                }
            }
            StmtKind::Loop { body } => {
                self.loop_depth += 1;
                let body = self.check_block(body, None);
                self.loop_depth -= 1;
                HirStmtKind::Loop { body }
            }
        };
        Some(HirStmt { kind, span })
    }

    // ------------------------------------------------------------------
    // expressions

    fn check_expr(&mut self, expr: &Expr, expected: Option<&Ty>) -> HirExpr {
        let span = expr.span;
        let hir = match &expr.kind {
            ExprKind::Int { value, suffix } => {
                self.check_int(*value, suffix.as_deref(), expected, span)
            }
            ExprKind::Float { value, suffix } => {
                self.check_float(*value, suffix.as_deref(), expected, span)
            }
            ExprKind::Bool(value) => HirExpr::new(HirExprKind::Bool(*value), Ty::Bool, span),
            ExprKind::Str(value) => HirExpr::new(HirExprKind::Str(value.clone()), Ty::String, span),
            ExprKind::Char(value) => HirExpr::new(HirExprKind::Char(*value), Ty::Char, span),
            ExprKind::Unit => HirExpr::new(HirExprKind::Unit, Ty::Void, span),
            ExprKind::Name {
                path,
                type_args,
                const_args,
            } => {
                let _ = const_args;
                self.check_name(path, type_args, expected, span)
            }
            ExprKind::StructLit {
                path,
                type_args,
                const_args,
                fields,
            } => {
                let _ = const_args;
                self.check_struct_lit(path, type_args, fields, expected, span)
            }
            ExprKind::Array(values) => self.check_array(values, None, expected, span),
            ExprKind::RepeatArray { value, count } => {
                self.check_repeat_array(value, count, expected, span)
            }
            ExprKind::Unary { op, expr } => self.check_unary(*op, expr, expected, span),
            ExprKind::Binary { op, lhs, rhs } => self.check_binary(*op, lhs, rhs, span),
            ExprKind::Assign { op, target, value } => self.check_assign(*op, target, value, span),
            ExprKind::Call {
                callee,
                args,
                type_args,
                const_args,
            } => self.check_call(callee, args, type_args, const_args, expected, span),
            ExprKind::Field { base, name } => {
                let base = self.check_expr(base, None);
                self.check_field(base, name, span)
            }
            ExprKind::Index { base, index } => {
                let base = self.check_expr(base, None);
                self.check_index(base, index, span)
            }
            ExprKind::Cast { ty, expr } => {
                let target = self.resolve_type_ast(ty);
                let value = self.check_expr(expr, None);
                self.check_cast(value, target, span)
            }
            ExprKind::If {
                condition,
                then_block,
                else_branch,
            } => self.check_if(
                condition,
                then_block,
                else_branch.as_deref(),
                expected,
                span,
            ),
            ExprKind::Match { scrutinee, arms } => {
                self.check_match(scrutinee, arms, expected, span)
            }
            ExprKind::Forall {
                variable,
                start,
                end,
                body,
            } => {
                let module = self.module().to_string();
                let lower = eval_const_int(self.ctx, &module, start);
                let upper = eval_const_int(self.ctx, &module, end);
                let (Some(lower), Some(upper)) = (lower, upper) else {
                    self.error(
                        "T141",
                        "quantifier bounds must be compile-time integers",
                        start.span,
                    );
                    return HirExpr::new(HirExprKind::Bool(true), Ty::Bool, span);
                };
                if upper <= lower {
                    return HirExpr::new(HirExprKind::Bool(true), Ty::Bool, span);
                }
                if upper - lower > 64 {
                    self.error("T141", "quantifier range is limited to 64 elements", span);
                    return HirExpr::new(HirExprKind::Bool(true), Ty::Bool, span);
                }
                let mut result = None;
                for value in lower..upper {
                    let substituted = substitute_quantified_expr(body, variable, value as u128);
                    let hir = self.check_expr(&substituted, Some(&Ty::Bool));
                    let hir = self.expect_bool(hir, substituted.span);
                    result = Some(match result {
                        None => hir,
                        Some(previous) => HirExpr::new(
                            HirExprKind::Binary {
                                op: BinaryOp::And,
                                lhs: Box::new(previous),
                                rhs: Box::new(hir),
                            },
                            Ty::Bool,
                            span,
                        ),
                    });
                }
                result.unwrap_or_else(|| HirExpr::new(HirExprKind::Bool(true), Ty::Bool, span))
            }
            ExprKind::Exists {
                variable,
                start,
                end,
                body,
            } => {
                let module = self.module().to_string();
                let lower = eval_const_int(self.ctx, &module, start);
                let upper = eval_const_int(self.ctx, &module, end);
                let (Some(lower), Some(upper)) = (lower, upper) else {
                    self.error(
                        "T141",
                        "quantifier bounds must be compile-time integers",
                        start.span,
                    );
                    return HirExpr::new(HirExprKind::Bool(false), Ty::Bool, span);
                };
                if upper <= lower {
                    return HirExpr::new(HirExprKind::Bool(false), Ty::Bool, span);
                }
                if upper - lower > 64 {
                    self.error("T141", "quantifier range is limited to 64 elements", span);
                    return HirExpr::new(HirExprKind::Bool(false), Ty::Bool, span);
                }
                let mut result = None;
                for value in lower..upper {
                    let substituted = substitute_quantified_expr(body, variable, value as u128);
                    let hir = self.check_expr(&substituted, Some(&Ty::Bool));
                    let hir = self.expect_bool(hir, substituted.span);
                    result = Some(match result {
                        None => hir,
                        Some(previous) => HirExpr::new(
                            HirExprKind::Binary {
                                op: BinaryOp::Or,
                                lhs: Box::new(previous),
                                rhs: Box::new(hir),
                            },
                            Ty::Bool,
                            span,
                        ),
                    });
                }
                result.unwrap_or_else(|| HirExpr::new(HirExprKind::Bool(false), Ty::Bool, span))
            }
            ExprKind::Block(block) => {
                let hir = self.check_block(block, expected);
                let ty = if hir.tail.is_none() && block_always_returns(&hir) {
                    Ty::Never
                } else {
                    hir.ty()
                };
                HirExpr::new(HirExprKind::Block(hir), ty, span)
            }
            ExprKind::FnLit {
                params,
                ret,
                captures,
                body,
                is_async,
            } => self.check_closure(
                params,
                ret.as_ref(),
                captures,
                body,
                *is_async,
                expected,
                span,
            ),
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let start = start.as_ref().map(|expr| self.check_expr(expr, None));
                let end = end.as_ref().map(|expr| self.check_expr(expr, None));
                let element = match (&start, &end) {
                    (Some(start), _) => self.resolve_ty(&start.ty),
                    (_, Some(end)) => self.resolve_ty(&end.ty),
                    (None, None) => Ty::I64,
                };
                if !element.is_integer() && !matches!(element, Ty::Error) {
                    self.error("T009", "range bounds must be integers", span);
                }
                if let Some(start) = &start {
                    self.expect_integer(start.ty.clone(), start.span);
                }
                if let Some(end) = &end {
                    self.expect_integer(end.ty.clone(), end.span);
                }
                HirExpr::new(
                    HirExprKind::Range {
                        start: start.map(Box::new),
                        end: end.map(Box::new),
                        inclusive: *inclusive,
                    },
                    Ty::Range(Box::new(element)),
                    span,
                )
            }
            ExprKind::Unsafe(block) => {
                self.unsafe_depth += 1;
                let hir = self.check_block(block, None);
                self.unsafe_depth -= 1;
                let ty = hir.ty();
                HirExpr::new(HirExprKind::Unsafe(hir), ty, span)
            }
            ExprKind::Await(expr) => {
                if !self.info.is_async {
                    self.error(
                        "T010",
                        "`await` is only allowed inside an async function",
                        span,
                    );
                }
                let value = self.check_expr(expr, None);
                let ty = self.resolve_ty(&value.ty);
                match ty {
                    Ty::Task(inner) => {
                        HirExpr::new(HirExprKind::Await(Box::new(value)), *inner, span)
                    }
                    Ty::Error => HirExpr::new(HirExprKind::Await(Box::new(value)), Ty::Error, span),
                    other => {
                        self.error(
                            "T011",
                            format!("cannot await a value of type `{other}`; expected `Task<T>`"),
                            span,
                        );
                        HirExpr::new(HirExprKind::Await(Box::new(value)), Ty::Error, span)
                    }
                }
            }
            ExprKind::Old(inner) => {
                if self.contract_phase != ContractPhase::Ensures {
                    self.error(
                        "T012",
                        "`old(...)` is only valid in an `ensures` clause",
                        span,
                    );
                }
                let value = self.check_expr(inner, None);
                let ty = value.ty.clone();
                HirExpr::new(HirExprKind::Old(Box::new(value)), ty, span)
            }
            ExprKind::ResultRef => {
                if self.contract_phase != ContractPhase::Ensures {
                    self.error(
                        "T013",
                        "`result` is only valid in an `ensures` clause",
                        span,
                    );
                    HirExpr::new(HirExprKind::Unit, Ty::Error, span)
                } else if let Some(slot) = self.result_slot {
                    HirExpr::new(HirExprKind::Local(slot), self.info.ret.clone(), span)
                } else {
                    self.error(
                        "T014",
                        "`result` is not available for a void function",
                        span,
                    );
                    HirExpr::new(HirExprKind::Unit, Ty::Error, span)
                }
            }
        };
        if let Some(expected) = expected {
            self.coerce(hir, expected, span)
        } else {
            hir
        }
    }

    fn expect_integer(&mut self, ty: Ty, span: Span) -> Ty {
        let ty = self.resolve_ty(&ty);
        if ty.is_integer() || matches!(ty, Ty::Infer(_)) || ty.is_error() {
            ty
        } else {
            self.error("T015", format!("expected an integer, found `{ty}`"), span);
            Ty::Error
        }
    }

    fn check_int(
        &mut self,
        value: u128,
        suffix: Option<&str>,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let ty = if let Some(suffix) = suffix {
            match int_suffix_ty(suffix) {
                Some(ty) => ty,
                None => {
                    self.error("T016", format!("unknown integer suffix `{suffix}`"), span);
                    Ty::Error
                }
            }
        } else {
            match expected.map(|ty| self.resolve_ty(ty)) {
                Some(ty) if ty.is_integer() => ty,
                Some(Ty::Infer(_)) | None => default_int_ty(value),
                Some(Ty::F32) | Some(Ty::F64) => {
                    self.error(
                        "T017",
                        "an integer literal cannot be used as a floating-point value without `cast`",
                        span,
                    );
                    default_int_ty(value)
                }
                Some(other) => {
                    self.error(
                        "T018",
                        format!("expected `{other}`, found integer literal"),
                        span,
                    );
                    default_int_ty(value)
                }
            }
        };
        if !fits_integer(value, &ty) {
            self.error(
                "T019",
                format!("integer literal `{value}` does not fit in `{ty}`"),
                span,
            );
        }
        HirExpr::new(HirExprKind::Int { value }, ty, span)
    }

    fn check_float(
        &mut self,
        value: f64,
        suffix: Option<&str>,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let ty = if let Some(suffix) = suffix {
            match suffix {
                "f32" => Ty::F32,
                "f64" => Ty::F64,
                _ => {
                    self.error("T020", format!("unknown float suffix `{suffix}`"), span);
                    Ty::Error
                }
            }
        } else {
            match expected.map(|ty| self.resolve_ty(ty)) {
                Some(Ty::F32) => Ty::F32,
                Some(Ty::F64) => Ty::F64,
                Some(Ty::Infer(_)) | None => Ty::F64,
                Some(other) => {
                    self.error(
                        "T021",
                        format!("expected `{other}`, found floating-point literal"),
                        span,
                    );
                    Ty::F64
                }
            }
        };
        HirExpr::new(HirExprKind::Float { value }, ty, span)
    }

    fn check_name(
        &mut self,
        path: &Path,
        type_args: &[Type],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        // A local variable, possibly followed by field accesses.
        if let Some(local) = path
            .segments
            .first()
            .and_then(|name| self.lookup_local(name))
        {
            let mut expr = if local.auto_deref {
                HirExpr::new(
                    HirExprKind::Deref(Box::new(HirExpr::new(
                        HirExprKind::Local(local.id),
                        Ty::Ref {
                            mutable: local.mutable,
                            lifetime: crate::ty::Lifetime::default(),
                            inner: Box::new(local.ty.clone()),
                        },
                        span,
                    ))),
                    local.ty.clone(),
                    span,
                )
            } else {
                HirExpr::new(HirExprKind::Local(local.id), local.ty.clone(), span)
            };
            if path.segments.len() > 1 {
                for segment in &path.segments[1..] {
                    expr = self.check_field(expr, segment, span);
                }
            }
            return expr;
        }

        // A single name may be a constant or function reference.
        if path.segments.len() == 1 {
            let name = path.last();
            if let Some(constant) = self.lookup_const_current(name) {
                return HirExpr::new(
                    HirExprKind::Const(constant.id.clone()),
                    constant.ty.clone(),
                    span,
                );
            }
            if let Some(id) = self.lookup_function_id(path) {
                return self.function_value(&id, type_args, expected, span);
            }
            // Invariant field fallback.
            if let Some((slot, self_ty, _)) = self.invariant_self.clone() {
                let struct_ty = match &self_ty {
                    Ty::Ref { inner, .. } => inner.as_ref().clone(),
                    other => other.clone(),
                };
                if let Ty::Struct(path) = &struct_ty {
                    if let Some(struct_id) = self
                        .ctx
                        .hir
                        .structs
                        .get(&format!("{}::{}", path.module, path.name))
                    {
                        if let Some((index, field)) = struct_id
                            .fields
                            .iter()
                            .enumerate()
                            .find(|(_, field)| field.name == name)
                        {
                            let mut base =
                                HirExpr::new(HirExprKind::Local(slot), self_ty.clone(), span);
                            if let Ty::Ref { inner, .. } = &self_ty {
                                base = HirExpr::new(
                                    HirExprKind::Deref(Box::new(base)),
                                    (**inner).clone(),
                                    span,
                                );
                            }
                            let subst = struct_args_subst(struct_id, &path.args, &path.lifetimes);
                            return HirExpr::new(
                                HirExprKind::Field {
                                    base: Box::new(base),
                                    index,
                                    name: field.name.clone(),
                                },
                                field.ty.substitute(&subst),
                                span,
                            );
                        }
                    }
                }
            }
            self.error("T022", format!("unknown value `{name}`"), span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        }

        // Enum unit variant.
        if let Some((enum_ty, variant)) = self.resolve_enum_variant(path, type_args, expected, span)
        {
            if !variant.fields.is_empty() {
                self.error(
                    "T023",
                    format!(
                        "enum variant `{}` has {} field(s); call it with arguments",
                        variant.name,
                        variant.fields.len()
                    ),
                    span,
                );
            }
            return HirExpr::new(
                HirExprKind::EnumCtor {
                    enum_id: enum_id(&enum_ty),
                    variant: variant_index(&self.ctx.hir, &enum_ty, &variant.name),
                    fields: Vec::new(),
                },
                enum_ty,
                span,
            );
        }

        // Qualified constant or function.
        if let Some((target_module, name, public)) = self
            .ctx
            .resolve_qualified_symbol(self.module(), &path.segments)
        {
            if !public && target_module != self.module() {
                self.error(
                    "T024",
                    format!(
                        "`{}` is private to module `{target_module}`",
                        path.display()
                    ),
                    span,
                );
            }
            let const_id = format!("{target_module}::{name}");
            if let Some(constant) = self.ctx.hir.consts.get(&const_id).cloned() {
                return HirExpr::new(
                    HirExprKind::Const(constant.id.clone()),
                    constant.ty.clone(),
                    span,
                );
            }
            if let Some(id) = self.lookup_function_in_module(&target_module, &name) {
                return self.function_value(&id, type_args, expected, span);
            }
        }

        self.error("T025", format!("unknown value `{}`", path.display()), span);
        HirExpr::new(HirExprKind::Unit, Ty::Error, span)
    }

    fn lookup_const_current(&self, name: &str) -> Option<&HirConst> {
        let id = format!("{}::{name}", self.module());
        self.ctx.hir.consts.get(&id)
    }

    fn lookup_function_in_module(&self, module: &str, name: &str) -> Option<FunctionId> {
        self.ctx
            .module_functions
            .get(&(module.to_string(), name.to_string()))
            .cloned()
    }

    fn lookup_function_id(&self, path: &Path) -> Option<FunctionId> {
        if path.segments.len() == 1 {
            return self.lookup_function_in_module(self.module(), path.last());
        }
        let (module, name, public) = self
            .ctx
            .resolve_qualified_symbol(self.module(), &path.segments)?;
        if !public && module != self.module() {
            return None;
        }
        self.lookup_function_in_module(&module, &name)
    }

    fn function_value(
        &mut self,
        id: &FunctionId,
        type_args: &[Type],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let Some(function) = self.ctx.hir.functions.get(id).cloned() else {
            self.error("T026", format!("unknown function `{id}`"), span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        let explicit = type_args
            .iter()
            .map(|ty| self.resolve_type_ast(ty))
            .collect::<Vec<_>>();
        let type_generics = function
            .generics
            .iter()
            .filter(|generic| matches!(generic.kind, GenericKind::Type))
            .collect::<Vec<_>>();
        if !explicit.is_empty() && explicit.len() != type_generics.len() {
            self.error(
                "T027",
                format!(
                    "function `{}` expects {} type argument(s), found {}",
                    function.name,
                    type_generics.len(),
                    explicit.len()
                ),
                span,
            );
        }
        if function
            .generics
            .iter()
            .any(|generic| matches!(generic.kind, GenericKind::Type | GenericKind::Const(_)))
            && explicit.is_empty()
        {
            self.error(
                "T028",
                format!(
                    "generic function `{}` cannot be used as a value without type arguments",
                    function.name
                ),
                span,
            );
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        }
        let mut subst = Subst::default();
        for (generic, ty) in type_generics.iter().zip(explicit.iter()) {
            subst.types.insert(generic.name.clone(), ty.clone());
        }
        for generic in &function.generics {
            if let GenericKind::Type = generic.kind {
                if !subst.types.contains_key(&generic.name) {
                    let var = self.inference.fresh();
                    subst.types.insert(generic.name.clone(), var);
                }
            }
        }
        let params = function
            .params
            .iter()
            .map(|param| param.ty.substitute(&subst))
            .collect::<Vec<_>>();
        let ret = function.ret.substitute(&subst);
        let ret = if function.is_async {
            Ty::Task(Box::new(ret))
        } else {
            ret
        };
        let mut binders = function
            .generics
            .iter()
            .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
            .map(|generic| Lifetime::named(&generic.name))
            .collect::<Vec<_>>();
        if binders.is_empty() {
            if let Some(Ty::Fn {
                binders: expected_binders,
                ..
            }) = expected.map(|ty| self.resolve_ty(ty))
            {
                binders = expected_binders;
            }
        }
        let ty = Ty::Fn {
            binders,
            params,
            ret: Box::new(ret),
        };
        if let Some(expected) = expected {
            self.unify(expected, &ty, span);
        }
        HirExpr::new(
            HirExprKind::FnRef {
                function: id.clone(),
                type_args: explicit,
                const_args: Vec::new(),
            },
            ty,
            span,
        )
    }

    fn check_struct_lit(
        &mut self,
        path: &Path,
        type_args: &[Type],
        fields: &[FieldInit],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        // A struct-shaped enum payload uses `Enum.Variant { field: value }`.
        if path.segments.len() >= 2 {
            if let Some((enum_ty, variant, subst)) =
                self.resolve_enum_variant_struct(path, expected, span)
            {
                let mut provided = BTreeMap::new();
                for field in fields {
                    if provided.insert(field.name.clone(), field).is_some() {
                        self.error(
                            "T029",
                            format!("duplicate field `{}` in enum variant", field.name),
                            field.span,
                        );
                    }
                }
                let mut values = Vec::new();
                for field_def in &variant.fields {
                    let Some(init) = provided.remove(&field_def.name) else {
                        self.error(
                            "T030",
                            format!("missing field `{}` in enum variant literal", field_def.name),
                            span,
                        );
                        continue;
                    };
                    let expected_field = field_def.ty.substitute(&subst);
                    values.push(self.check_expr(&init.value, Some(&expected_field)));
                }
                for (name, init) in provided {
                    self.error("T031", format!("unknown field `{name}`"), init.span);
                }
                let variant_index = variant_index(&self.ctx.hir, &enum_ty, &variant.name);
                return HirExpr::new(
                    HirExprKind::EnumCtor {
                        enum_id: enum_id(&enum_ty),
                        variant: variant_index,
                        fields: values,
                    },
                    enum_ty,
                    span,
                );
            }
        }

        let Some((struct_id, struct_ty, subst)) =
            self.resolve_struct_literal(path, type_args, expected, span)
        else {
            self.error("T032", format!("unknown struct `{}`", path.display()), span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        let Some(struct_def) = self.ctx.hir.structs.get(&struct_id).cloned() else {
            self.error("T033", format!("unknown struct `{}`", path.display()), span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        let mut provided = BTreeMap::new();
        for field in fields {
            if provided.insert(field.name.clone(), field).is_some() {
                self.error(
                    "T034",
                    format!("duplicate field `{}`", field.name),
                    field.span,
                );
            }
        }
        let mut values = Vec::new();
        for field_def in &struct_def.fields {
            let Some(init) = provided.remove(&field_def.name) else {
                self.error(
                    "T035",
                    format!(
                        "missing field `{}` when constructing `{}`",
                        field_def.name, struct_def.name
                    ),
                    span,
                );
                continue;
            };
            let expected_field = field_def.ty.substitute(&subst);
            values.push(self.check_expr(&init.value, Some(&expected_field)));
        }
        for (name, init) in provided {
            self.error("T036", format!("unknown field `{name}`"), init.span);
        }
        let struct_ty = self.resolve_ty(&struct_ty);
        if struct_ty.contains_infer() {
            self.error(
                "T037",
                format!(
                    "cannot infer the type arguments of `{}`; add an annotation",
                    struct_def.name
                ),
                span,
            );
        }
        HirExpr::new(
            HirExprKind::StructLit {
                struct_id,
                fields: values,
            },
            struct_ty,
            span,
        )
    }

    fn resolve_struct_literal(
        &mut self,
        path: &Path,
        type_args: &[Type],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<(StructId, Ty, Subst)> {
        let (module, name, public) = self.resolve_symbol_path(path)?;
        if !public && module != self.module() {
            self.error("T038", format!("`{}` is private", path.display()), span);
        }
        let struct_id = format!("{module}::{name}");
        let struct_def = self.ctx.hir.structs.get(&struct_id)?.clone();
        let args = if !type_args.is_empty() {
            type_args
                .iter()
                .map(|ty| self.resolve_type_ast(ty))
                .collect::<Vec<_>>()
        } else if let Some(Ty::Struct(expected_path)) = expected.map(|ty| self.resolve_ty(ty)) {
            if expected_path.module == module && expected_path.name == name {
                expected_path.args
            } else {
                self.fresh_type_args(&struct_def.generics)
            }
        } else {
            self.fresh_type_args(&struct_def.generics)
        };
        let arity = runtime_generic_count(&struct_def.generics);
        if args.len() != arity {
            self.error(
                "T115",
                format!(
                    "struct `{name}` expects {arity} type argument(s), found {}",
                    args.len()
                ),
                span,
            );
        }
        let lifetimes = expected
            .and_then(|expected| match self.resolve_ty(expected) {
                Ty::Struct(expected_path)
                    if expected_path.module == module && expected_path.name == name =>
                {
                    Some(expected_path.lifetimes)
                }
                _ => None,
            })
            .unwrap_or_else(|| fresh_lifetime_args(&struct_def.generics));
        let subst = struct_args_subst(&struct_def, &args, &lifetimes);
        let ty = Ty::Struct(TypePath {
            module,
            name,
            lifetimes,
            args,
        });
        self.validate_type_lifetime_bounds(&ty, span);
        Some((struct_id, ty, subst))
    }

    fn resolve_enum_variant_struct(
        &mut self,
        path: &Path,
        expected: Option<&Ty>,
        _span: Span,
    ) -> Option<(Ty, HirVariant, Subst)> {
        let (enum_ty, variant) = self.resolve_enum_variant(path, &[], expected, Span::empty(0))?;
        if variant.fields.is_empty() {
            return None;
        }
        let Ty::Enum(enum_path) = &enum_ty else {
            return None;
        };
        let enum_def = self
            .ctx
            .hir
            .enums
            .get(&format!("{}::{}", enum_path.module, enum_path.name))?
            .clone();
        let subst =
            type_and_lifetime_args_subst(&enum_def.generics, &enum_path.args, &enum_path.lifetimes);
        self.validate_type_lifetime_bounds(&enum_ty, _span);
        Some((enum_ty, variant, subst))
    }

    fn resolve_enum_variant(
        &mut self,
        path: &Path,
        type_args: &[Type],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<(Ty, HirVariant)> {
        if path.segments.len() < 2 {
            return None;
        }
        let (type_segments, variant_name) = path.segments.split_at(path.segments.len() - 1);
        let (module, name, public) = self.resolve_symbol_path_segments(type_segments)?;
        if !public && module != self.module() {
            self.error(
                "T039",
                format!("enum `{}` is private", path.display()),
                span,
            );
        }
        let enum_id = format!("{module}::{name}");
        let enum_def = self.ctx.hir.enums.get(&enum_id)?.clone();
        let variant_index = enum_def
            .variants
            .iter()
            .position(|variant| variant.name == variant_name[0])?;
        let mut args = if !type_args.is_empty() {
            type_args
                .iter()
                .map(|ty| self.resolve_type_ast(ty))
                .collect::<Vec<_>>()
        } else if let Some(Ty::Enum(expected_path)) = expected.map(|ty| self.resolve_ty(ty)) {
            if expected_path.module == module && expected_path.name == name {
                expected_path.args
            } else {
                self.fresh_type_args(&enum_def.generics)
            }
        } else {
            self.fresh_type_args(&enum_def.generics)
        };
        let arity = runtime_generic_count(&enum_def.generics);
        if args.len() != arity {
            self.error(
                "T040",
                format!(
                    "enum `{name}` expects {arity} type argument(s), found {}",
                    args.len()
                ),
                span,
            );
            args = self.fresh_type_args(&enum_def.generics);
        }
        let lifetimes = expected
            .and_then(|expected| match self.resolve_ty(expected) {
                Ty::Enum(expected_path)
                    if expected_path.module == module && expected_path.name == name =>
                {
                    Some(expected_path.lifetimes)
                }
                _ => None,
            })
            .unwrap_or_else(|| fresh_lifetime_args(&enum_def.generics));
        let ty = Ty::Enum(TypePath {
            module,
            name,
            lifetimes,
            args,
        });
        self.validate_type_lifetime_bounds(&ty, span);
        Some((ty, enum_def.variants[variant_index].clone()))
    }

    fn resolve_symbol_path(&mut self, path: &Path) -> Option<(String, String, bool)> {
        self.resolve_symbol_path_segments(&path.segments)
    }

    fn resolve_symbol_path_segments(
        &mut self,
        segments: &[String],
    ) -> Option<(String, String, bool)> {
        if segments.len() == 1 {
            let name = &segments[0];
            let module = self.module().to_string();
            let exists = self
                .ctx
                .hir
                .structs
                .contains_key(&format!("{module}::{name}"))
                || self
                    .ctx
                    .hir
                    .enums
                    .contains_key(&format!("{module}::{name}"))
                || self
                    .ctx
                    .hir
                    .consts
                    .contains_key(&format!("{module}::{name}"))
                || self
                    .ctx
                    .module_functions
                    .contains_key(&(module.clone(), name.clone()));
            if exists {
                return Some((module, name.clone(), true));
            }
            if let Some((target, public)) = self.ctx.resolve_imported_type(self.module(), name) {
                return Some((target, name.clone(), public));
            }
        }
        self.ctx.resolve_qualified_symbol(self.module(), segments)
    }

    fn fresh_type_args(&mut self, generics: &[GenericInfo]) -> Vec<Ty> {
        generics
            .iter()
            .filter_map(|generic| match generic.kind {
                GenericKind::Type => Some(self.inference.fresh()),
                _ => None,
            })
            .collect()
    }

    fn check_field(&mut self, mut base: HirExpr, name: &str, span: Span) -> HirExpr {
        // Auto-deref references, and raw pointers in unsafe context.
        loop {
            let ty = self.resolve_ty(&base.ty);
            match ty {
                Ty::Ref { inner, .. } => {
                    base = HirExpr::new(HirExprKind::Deref(Box::new(base)), *inner, span);
                }
                Ty::Ptr(inner) => {
                    if self.unsafe_depth == 0 {
                        self.error(
                            "T041",
                            "dereferencing a raw pointer requires `unsafe`",
                            span,
                        );
                    }
                    base = HirExpr::new(HirExprKind::Deref(Box::new(base)), *inner, span);
                }
                _ => break,
            }
        }
        let ty = self.resolve_ty(&base.ty);
        let Ty::Struct(path) = &ty else {
            self.error("T042", format!("type `{ty}` has no field `{name}`"), span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        let struct_id = format!("{}::{}", path.module, path.name);
        let Some(struct_def) = self.ctx.hir.structs.get(&struct_id) else {
            self.error("T043", format!("unknown struct `{struct_id}`"), span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        let Some((index, field)) = struct_def
            .fields
            .iter()
            .enumerate()
            .find(|(_, field)| field.name == name)
        else {
            self.error(
                "T044",
                format!("struct `{}` has no field `{name}`", struct_def.name),
                span,
            );
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        let field = field.clone();
        let subst = struct_args_subst(&struct_def, &path.args, &path.lifetimes);
        let field_ty = field.ty.substitute(&subst);
        HirExpr::new(
            HirExprKind::Field {
                base: Box::new(base),
                index,
                name: name.to_string(),
            },
            field_ty,
            span,
        )
    }

    fn check_index(&mut self, mut base: HirExpr, index: &Expr, span: Span) -> HirExpr {
        loop {
            let ty = self.resolve_ty(&base.ty);
            match ty {
                Ty::Ref { inner, .. } => {
                    base = HirExpr::new(HirExprKind::Deref(Box::new(base)), *inner, span);
                }
                Ty::Ptr(inner) => {
                    if self.unsafe_depth == 0 {
                        self.error(
                            "T045",
                            "dereferencing a raw pointer requires `unsafe`",
                            span,
                        );
                    }
                    base = HirExpr::new(HirExprKind::Deref(Box::new(base)), *inner, span);
                }
                _ => break,
            }
        }
        let ty = self.resolve_ty(&base.ty);
        let element = match &ty {
            Ty::Array(element, _) => (**element).clone(),
            Ty::Slice(element) => (**element).clone(),
            Ty::String => Ty::U8,
            Ty::Error => Ty::Error,
            other => {
                self.error("T046", format!("type `{other}` cannot be indexed"), span);
                Ty::Error
            }
        };
        let index_hir = self.check_expr(index, None);
        let _ = self.expect_integer(index_hir.ty.clone(), index.span);
        HirExpr::new(
            HirExprKind::Index {
                base: Box::new(base),
                index: Box::new(index_hir),
            },
            element,
            span,
        )
    }

    fn check_array(
        &mut self,
        values: &[Expr],
        element_expected: Option<Ty>,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let (element_ty, length) = match expected.map(|ty| self.resolve_ty(ty)) {
            Some(Ty::Array(element, length)) => (Some((*element).clone()), Some(length)),
            Some(Ty::Slice(element)) => (Some((*element).clone()), None),
            Some(Ty::Infer(_)) | None => (element_expected, None),
            Some(_) => (element_expected, None),
        };
        if values.is_empty() {
            let element = element_ty.unwrap_or(Ty::Error);
            if element.is_error() {
                self.error(
                    "T047",
                    "cannot infer the element type of an empty array",
                    span,
                );
            }
            return HirExpr::new(
                HirExprKind::Array(Vec::new()),
                Ty::Array(Box::new(element), ArraySize::Const(0)),
                span,
            );
        }
        let mut hir_values = Vec::new();
        let mut actual_element = element_ty.clone();
        for value in values {
            let hir = if let Some(element) = &actual_element {
                self.check_expr(value, Some(element))
            } else {
                self.check_expr(value, None)
            };
            if actual_element.is_none() {
                actual_element = Some(self.resolve_ty(&hir.ty));
            } else if let Some(element) = &actual_element {
                self.unify(element, &hir.ty, value.span);
            }
            hir_values.push(hir);
        }
        let element = self.resolve_ty(&actual_element.unwrap_or(Ty::Error));
        if let Some(ArraySize::Const(expected)) = &length {
            if *expected as usize != hir_values.len() {
                self.error(
                    "T118",
                    format!(
                        "array literal has {} element(s), but the type expects {}",
                        hir_values.len(),
                        expected
                    ),
                    span,
                );
            }
        }
        let length = length.unwrap_or(ArraySize::Const(hir_values.len() as u64));
        HirExpr::new(
            HirExprKind::Array(hir_values),
            Ty::Array(Box::new(element), length),
            span,
        )
    }

    fn check_repeat_array(
        &mut self,
        value: &Expr,
        count: &Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let count_value = self.eval_const_usize(count);
        let element_expected = match expected.map(|ty| self.resolve_ty(ty)) {
            Some(Ty::Array(element, _)) => Some(*element),
            Some(Ty::Infer(_)) | None => None,
            _ => None,
        };
        let value_hir = if let Some(element) = &element_expected {
            self.check_expr(value, Some(element))
        } else {
            self.check_expr(value, None)
        };
        let element = self.resolve_ty(&self.resolve_ty(&value_hir.ty));
        let count = count_value.unwrap_or_else(|| {
            self.error(
                "T048",
                "array repeat count must be a constant integer",
                count.span,
            );
            0
        });
        HirExpr::new(
            HirExprKind::Array(vec![value_hir; count as usize]),
            Ty::Array(Box::new(element), ArraySize::Const(count)),
            span,
        )
    }

    fn eval_const_usize(&mut self, expr: &Expr) -> Option<u64> {
        let module = self.module().to_string();
        match crate::checker::eval_const_int(self.ctx, &module, expr) {
            Some(value) if value >= 0 && value <= u64::MAX as i128 => Some(value as u64),
            _ => None,
        }
    }

    fn check_unary(
        &mut self,
        op: UnaryOp,
        expr: &Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        match op {
            UnaryOp::Neg => {
                // Special-case negative literals so the minimum signed value is
                // representable.
                if let ExprKind::Int { value, suffix } = &expr.kind {
                    let ty = if let Some(suffix) = suffix {
                        int_suffix_ty(suffix).unwrap_or(Ty::Error)
                    } else {
                        match expected.map(|ty| self.resolve_ty(ty)) {
                            Some(ty) if ty.is_integer() => ty,
                            _ => default_int_ty(*value),
                        }
                    };
                    if !fits_neg_integer(*value, &ty) {
                        self.error(
                            "T049",
                            format!("integer literal `-{value}` does not fit in `{ty}`"),
                            span,
                        );
                    }
                    let inner =
                        HirExpr::new(HirExprKind::Int { value: *value }, ty.clone(), expr.span);
                    return HirExpr::new(
                        HirExprKind::Unary {
                            op: UnaryOp::Neg,
                            expr: Box::new(inner),
                        },
                        ty,
                        span,
                    );
                }
                let value = self.check_expr(expr, expected);
                let ty = self.resolve_ty(&value.ty);
                if !ty.is_numeric() && !ty.is_error() && !matches!(ty, Ty::Infer(_)) {
                    self.error("T050", format!("cannot negate `{ty}`"), span);
                }
                HirExpr::new(
                    HirExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(value),
                    },
                    ty,
                    span,
                )
            }
            UnaryOp::Not => {
                let value = self.check_expr(expr, None);
                let ty = self.resolve_ty(&value.ty);
                if !matches!(ty, Ty::Bool) && !ty.is_integer() && !ty.is_error() {
                    self.error("T051", format!("cannot apply `!` to `{ty}`"), span);
                }
                HirExpr::new(
                    HirExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(value),
                    },
                    ty,
                    span,
                )
            }
            UnaryOp::BitNot => {
                let value = self.check_expr(expr, None);
                let ty = self.resolve_ty(&value.ty);
                if !ty.is_integer() && !ty.is_error() && !matches!(ty, Ty::Infer(_)) {
                    self.error("T051", format!("cannot apply `~` to `{ty}`"), span);
                }
                HirExpr::new(
                    HirExprKind::Unary {
                        op: UnaryOp::BitNot,
                        expr: Box::new(value),
                    },
                    ty,
                    span,
                )
            }
            UnaryOp::Deref => {
                let value = self.check_expr(expr, None);
                let ty = self.resolve_ty(&value.ty);
                let inner = match ty {
                    Ty::Ref { inner, .. } => *inner,
                    Ty::Ptr(inner) => {
                        if self.unsafe_depth == 0 {
                            self.error(
                                "T052",
                                "dereferencing a raw pointer requires `unsafe`",
                                span,
                            );
                        }
                        *inner
                    }
                    Ty::Error => Ty::Error,
                    other => {
                        self.error("T053", format!("cannot dereference `{other}`"), span);
                        Ty::Error
                    }
                };
                HirExpr::new(HirExprKind::Deref(Box::new(value)), inner, span)
            }
            UnaryOp::Ref | UnaryOp::RefMut => {
                let expected_inner = match expected.map(|ty| self.resolve_ty(ty)) {
                    Some(Ty::Ref { inner, .. }) => Some(*inner),
                    _ => None,
                };
                let value = if let Some(inner) = &expected_inner {
                    self.check_expr(expr, Some(inner))
                } else {
                    self.check_expr(expr, None)
                };
                let mutable = op == UnaryOp::RefMut;
                let ty = Ty::Ref {
                    mutable,
                    lifetime: crate::ty::Lifetime::default(),
                    inner: Box::new(value.ty.clone()),
                };
                HirExpr::new(
                    HirExprKind::Borrow {
                        mutable,
                        expr: Box::new(value),
                    },
                    ty,
                    span,
                )
            }
        }
    }

    fn check_binary(&mut self, op: BinaryOp, lhs: &Expr, rhs: &Expr, span: Span) -> HirExpr {
        let (left, right) = if is_unsuffixed_numeric(lhs) && !is_unsuffixed_numeric(rhs) {
            let right = self.check_expr(rhs, None);
            let right_ty = self.resolve_ty(&right.ty);
            let left = if right_ty.is_numeric() {
                self.check_expr(lhs, Some(&right_ty))
            } else {
                self.check_expr(lhs, None)
            };
            (left, right)
        } else {
            let left = self.check_expr(lhs, None);
            let left_ty = self.resolve_ty(&left.ty);
            let right = if matches!(op, BinaryOp::And | BinaryOp::Or) || left_ty == Ty::Bool {
                self.check_expr(rhs, Some(&Ty::Bool))
            } else if left_ty.is_numeric() || left_ty.is_integer() {
                self.check_expr(rhs, Some(&left_ty))
            } else {
                self.check_expr(rhs, None)
            };
            (left, right)
        };
        let left_ty = self.resolve_ty(&left.ty);
        let right_ty = self.resolve_ty(&right.ty);
        match op {
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                if !left_ty.is_numeric() && !matches!(left_ty, Ty::Error | Ty::Infer(_)) {
                    self.error(
                        "T054",
                        format!(
                            "operator `{}` cannot be applied to `{left_ty}`",
                            binary_op_name(op)
                        ),
                        span,
                    );
                }
                self.unify(&left_ty, &right_ty, span);
                HirExpr::new(
                    HirExprKind::Binary {
                        op,
                        lhs: Box::new(left),
                        rhs: Box::new(right),
                    },
                    self.resolve_ty(&left_ty),
                    span,
                )
            }
            BinaryOp::Eq | BinaryOp::Ne => {
                if !types_comparable(&left_ty) && !matches!(left_ty, Ty::Error | Ty::Infer(_)) {
                    self.error(
                        "T055",
                        format!("type `{left_ty}` cannot be compared with `==`"),
                        span,
                    );
                }
                self.unify(&left_ty, &right_ty, span);
                HirExpr::new(
                    HirExprKind::Binary {
                        op,
                        lhs: Box::new(left),
                        rhs: Box::new(right),
                    },
                    Ty::Bool,
                    span,
                )
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                if !left_ty.is_numeric()
                    && !matches!(left_ty, Ty::Char)
                    && !matches!(left_ty, Ty::String)
                    && !matches!(left_ty, Ty::Error | Ty::Infer(_))
                {
                    self.error("T056", format!("type `{left_ty}` cannot be ordered"), span);
                }
                self.unify(&left_ty, &right_ty, span);
                HirExpr::new(
                    HirExprKind::Binary {
                        op,
                        lhs: Box::new(left),
                        rhs: Box::new(right),
                    },
                    Ty::Bool,
                    span,
                )
            }
            BinaryOp::And | BinaryOp::Or => {
                let left = self.expect_bool(left, lhs.span);
                let right = self.expect_bool(right, rhs.span);
                HirExpr::new(
                    HirExprKind::Binary {
                        op,
                        lhs: Box::new(left),
                        rhs: Box::new(right),
                    },
                    Ty::Bool,
                    span,
                )
            }
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                let left_ty = self.expect_integer(left.ty.clone(), lhs.span);
                let right_ty = self.expect_integer(right.ty.clone(), rhs.span);
                self.unify(&left_ty, &right_ty, span);
                let result_ty = self.resolve_ty(&left_ty);
                HirExpr::new(
                    HirExprKind::Binary {
                        op,
                        lhs: Box::new(left),
                        rhs: Box::new(right),
                    },
                    result_ty,
                    span,
                )
            }
            BinaryOp::Shl | BinaryOp::Shr => {
                let left_ty = self.expect_integer(left.ty.clone(), lhs.span);
                let _right_ty = self.expect_integer(right.ty.clone(), rhs.span);
                let result_ty = self.resolve_ty(&left_ty);
                HirExpr::new(
                    HirExprKind::Binary {
                        op,
                        lhs: Box::new(left),
                        rhs: Box::new(right),
                    },
                    result_ty,
                    span,
                )
            }
        }
    }

    fn check_assign(&mut self, op: AssignOp, target: &Expr, value: &Expr, span: Span) -> HirExpr {
        let (place, target_ty) = self.check_place(target);
        if op == AssignOp::Assign {
            let value = self.check_expr(value, Some(&target_ty));
            HirExpr::new(
                HirExprKind::Assign {
                    target: place,
                    op,
                    value: Box::new(value),
                },
                Ty::Void,
                span,
            )
        } else {
            let binary = match op {
                AssignOp::Add => BinaryOp::Add,
                AssignOp::Sub => BinaryOp::Sub,
                AssignOp::Mul => BinaryOp::Mul,
                AssignOp::Div => BinaryOp::Div,
                AssignOp::Rem => BinaryOp::Rem,
                AssignOp::BitAnd => BinaryOp::BitAnd,
                AssignOp::BitOr => BinaryOp::BitOr,
                AssignOp::BitXor => BinaryOp::BitXor,
                AssignOp::Shl => BinaryOp::Shl,
                AssignOp::Shr => BinaryOp::Shr,
                AssignOp::Assign => unreachable!(),
            };
            let value = self.check_expr(value, Some(&target_ty));
            let _ = binary;
            if !target_ty.is_numeric()
                && !target_ty.is_integer()
                && !target_ty.is_error()
                && !matches!(target_ty, Ty::Infer(_))
            {
                self.error(
                    "T057",
                    format!("compound assignment requires a numeric target, found `{target_ty}`"),
                    span,
                );
            }
            self.unify(&target_ty, &value.ty, span);
            HirExpr::new(
                HirExprKind::Assign {
                    target: place,
                    op,
                    value: Box::new(value),
                },
                Ty::Void,
                span,
            )
        }
    }

    fn check_place(&mut self, expr: &Expr) -> (HirPlace, Ty) {
        match &expr.kind {
            ExprKind::Name { path, .. } if path.segments.len() == 1 => {
                let name = path.last();
                if let Some(local) = self.lookup_local(name) {
                    if local.auto_deref {
                        (
                            HirPlace::Deref(Box::new(HirExpr::new(
                                HirExprKind::Local(local.id),
                                Ty::Ref {
                                    mutable: local.mutable,
                                    lifetime: crate::ty::Lifetime::default(),
                                    inner: Box::new(local.ty.clone()),
                                },
                                expr.span,
                            ))),
                            local.ty,
                        )
                    } else {
                        (HirPlace::Local(local.id), local.ty)
                    }
                } else {
                    self.error("T058", format!("unknown variable `{name}`"), expr.span);
                    (HirPlace::Local(self.fresh_local()), Ty::Error)
                }
            }
            ExprKind::Name { path, .. } if path.segments.len() > 1 => {
                let name = &path.segments[0];
                if let Some(local) = self.lookup_local(name) {
                    let mut base = if local.auto_deref {
                        HirExpr::new(
                            HirExprKind::Deref(Box::new(HirExpr::new(
                                HirExprKind::Local(local.id),
                                Ty::Ref {
                                    mutable: local.mutable,
                                    lifetime: crate::ty::Lifetime::default(),
                                    inner: Box::new(local.ty.clone()),
                                },
                                expr.span,
                            ))),
                            local.ty.clone(),
                            expr.span,
                        )
                    } else {
                        HirExpr::new(HirExprKind::Local(local.id), local.ty.clone(), expr.span)
                    };
                    for segment in &path.segments[1..] {
                        base = self.check_field(base, segment, expr.span);
                    }
                    let ty = base.ty.clone();
                    match base.kind {
                        HirExprKind::Field { base, index, .. } => {
                            let (place, _) = self.expr_to_place(*base, expr.span);
                            (
                                HirPlace::Field {
                                    base: Box::new(place),
                                    index,
                                },
                                ty,
                            )
                        }
                        _ => {
                            self.error("T059", "expression is not assignable", expr.span);
                            (HirPlace::Local(self.fresh_local()), ty)
                        }
                    }
                } else {
                    self.error("T060", "expression is not assignable", expr.span);
                    (HirPlace::Local(self.fresh_local()), Ty::Error)
                }
            }
            ExprKind::Field { base, name } => {
                let base_expr = self.check_expr(base, None);
                let field = self.check_field(base_expr, name, expr.span);
                let ty = field.ty.clone();
                let (place, _) = self.expr_to_place(field, expr.span);
                (place, ty)
            }
            ExprKind::Index { base, index } => {
                let base_expr = self.check_expr(base, None);
                let indexed = self.check_index(base_expr, index, expr.span);
                let ty = indexed.ty.clone();
                let (place, _) = self.expr_to_place(indexed, expr.span);
                (place, ty)
            }
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr,
            } => {
                let inner = self.check_expr(expr, None);
                let ty = match self.resolve_ty(&inner.ty) {
                    Ty::Ref { inner, .. } => *inner,
                    Ty::Ptr(inner) => {
                        if self.unsafe_depth == 0 {
                            self.error(
                                "T061",
                                "dereferencing a raw pointer requires `unsafe`",
                                expr.span,
                            );
                        }
                        *inner
                    }
                    other => {
                        self.error("T062", format!("cannot dereference `{other}`"), expr.span);
                        Ty::Error
                    }
                };
                (HirPlace::Deref(Box::new(inner)), ty)
            }
            _ => {
                self.error("T063", "expression is not assignable", expr.span);
                (HirPlace::Local(self.fresh_local()), Ty::Error)
            }
        }
    }

    fn expr_to_place(&mut self, expr: HirExpr, span: Span) -> (HirPlace, Ty) {
        let ty = expr.ty.clone();
        match expr.kind {
            HirExprKind::Local(slot) => (HirPlace::Local(slot), ty),
            HirExprKind::Field { base, index, .. } => {
                let (base, _) = self.expr_to_place(*base, span);
                (
                    HirPlace::Field {
                        base: Box::new(base),
                        index,
                    },
                    ty,
                )
            }
            HirExprKind::Index { base, index } => {
                let (base, _) = self.expr_to_place(*base, span);
                (
                    HirPlace::Index {
                        base: Box::new(base),
                        index,
                    },
                    ty,
                )
            }
            HirExprKind::Deref(inner) => (HirPlace::Deref(inner), ty),
            _ => {
                self.error("T064", "expression is not a place", span);
                (HirPlace::Local(self.fresh_local()), ty)
            }
        }
    }

    fn check_cast(&mut self, value: HirExpr, target: Ty, span: Span) -> HirExpr {
        let source = self.resolve_ty(&value.ty);
        let target = self.resolve_ty(&target);
        let allowed = source == target
            || source.is_error()
            || target.is_error()
            || (source.is_numeric() && target.is_numeric())
            || (source.is_integer() && target.is_integer())
            || matches!((&source, &target), (Ty::Char, t) if t.is_integer())
            || matches!((&source, &target), (s, Ty::Char) if s.is_integer())
            || matches!((&source, &target), (Ty::Ref { inner, .. }, Ty::Ptr(p)) if self.resolve_ty(inner) == self.resolve_ty(p))
            || matches!((&source, &target), (Ty::Ptr(p), Ty::Ref { inner, .. }) if self.resolve_ty(p) == self.resolve_ty(inner))
            || matches!((&source, &target), (Ty::Ptr(_), Ty::Ptr(_)))
            || matches!((&source, &target), (Ty::Ref { inner, .. }, Ty::Slice(_)) if matches!(inner.as_ref(), Ty::Array(..)))
            || matches!((&source, &target), (Ty::Ref { inner, .. }, Ty::Ref { inner: t_inner, .. }) if matches!(inner.as_ref(), Ty::Array(..)) && matches!(t_inner.as_ref(), Ty::Slice(_)))
            || matches!((&source, &target), (Ty::Ref { inner, .. }, Ty::Dyn(_)) if !matches!(inner.as_ref(), Ty::Dyn(_)))
            || matches!(
                (&source, &target),
                (Ty::Dyn(source_traits), Ty::Dyn(target_traits))
                    if crate::hir::dyn_upcast_map(&self.ctx.hir, source_traits, target_traits)
                        .is_some()
            );
        if !allowed {
            self.error(
                "T065",
                format!("cannot cast `{source}` to `{target}`"),
                span,
            );
        }
        HirExpr::new(
            HirExprKind::Cast {
                expr: Box::new(value),
            },
            target,
            span,
        )
    }

    fn check_if(
        &mut self,
        condition: &Expr,
        then_block: &Block,
        else_branch: Option<&Expr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let condition = self.check_expr(condition, Some(&Ty::Bool));
        let condition_span = condition.span;
        let condition = self.expect_bool(condition, condition_span);
        let then_hir = self.check_block(then_block, expected);
        let then_ty = if let Some(tail) = &then_hir.tail {
            tail.ty.clone()
        } else if block_always_returns(&then_hir) {
            Ty::Never
        } else {
            Ty::Void
        };
        let (else_ty, else_hir) = match else_branch {
            Some(expr) => {
                let hir = if let Some(expected) = expected {
                    self.check_expr(expr, Some(expected))
                } else {
                    self.check_expr(expr, None)
                };
                let ty = hir.ty.clone();
                (ty, Some(Box::new(hir)))
            }
            None => (Ty::Void, None),
        };
        let mut result_ty = then_ty;
        self.unify(&result_ty, &else_ty, span);
        result_ty = self.resolve_ty(&result_ty);
        if matches!(result_ty, Ty::Never) {
            result_ty = Ty::Void;
        }
        if else_branch.is_none() && !matches!(result_ty, Ty::Void | Ty::Never | Ty::Error) {
            self.error(
                "T066",
                "an `if` expression without `else` must have type `void`",
                span,
            );
        }
        HirExpr::new(
            HirExprKind::If {
                condition: Box::new(condition),
                then_block: then_hir,
                else_branch: else_hir,
            },
            result_ty,
            span,
        )
    }

    fn check_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let scrutinee_hir = self.check_expr(scrutinee, None);
        let scrutinee_ty = self.resolve_ty(&scrutinee_hir.ty);
        let mut result_ty = expected.cloned().unwrap_or_else(|| self.inference.fresh());
        let mut hir_arms = Vec::new();
        let mut coverage = Coverage::default();
        let mut has_catch_all = false;
        for arm in arms {
            self.push_scope();
            let pattern = self.check_pattern(&arm.pattern, &scrutinee_ty);
            if pattern_is_catch_all(&pattern) {
                has_catch_all = true;
            } else {
                coverage.record(&pattern);
            }
            let guard = arm.guard.as_ref().map(|guard| {
                let hir = self.check_expr(guard, Some(&Ty::Bool));
                self.expect_bool(hir, guard.span)
            });
            let body = if let Some(expected) = expected {
                self.check_expr(&arm.body, Some(expected))
            } else {
                self.check_expr(&arm.body, None)
            };
            self.unify(&result_ty, &body.ty, arm.span);
            self.pop_scope();
            hir_arms.push(HirArm {
                pattern,
                guard,
                body,
                span: arm.span,
            });
        }
        result_ty = self.resolve_ty(&result_ty);
        if !has_catch_all && !is_exhaustive(&scrutinee_ty, &coverage, &self.ctx.hir) {
            self.error(
                "T067",
                format!("non-exhaustive `match` on `{scrutinee_ty}`"),
                span,
            );
        }
        HirExpr::new(
            HirExprKind::Match {
                scrutinee: Box::new(scrutinee_hir),
                arms: hir_arms,
            },
            result_ty,
            span,
        )
    }

    fn check_pattern(&mut self, pattern: &Pattern, expected: &Ty) -> HirPattern {
        let ty = self.resolve_ty(expected);
        let kind = match &pattern.kind {
            PatternKind::Wildcard => HirPatternKind::Wildcard,
            PatternKind::Binding { name, mutable } => {
                let slot = self.fresh_local();
                self.declare_local(LocalInfo {
                    id: slot,
                    name: name.clone(),
                    ty: ty.clone(),
                    mutable: *mutable,
                    is_self: false,
                    auto_deref: false,
                    span: pattern.span,
                });
                HirPatternKind::Binding {
                    slot,
                    name: name.clone(),
                    mutable: *mutable,
                    by_ref: false,
                }
            }
            PatternKind::Literal(literal) => {
                let literal_ty = match literal {
                    LiteralPattern::Int(_) | LiteralPattern::NegativeInt(_) => ty.clone(),
                    LiteralPattern::Bool(_) => Ty::Bool,
                    LiteralPattern::Char(_) => Ty::Char,
                    LiteralPattern::Str(_) => Ty::String,
                };
                self.unify(&ty, &literal_ty, pattern.span);
                HirPatternKind::Literal(literal.clone())
            }
            PatternKind::Enum { path, payload } => {
                let (enum_ty, variant) =
                    if let Some(found) = self.resolve_enum_variant_path_only(path, &ty) {
                        found
                    } else {
                        self.error(
                            "T068",
                            format!("unknown enum variant `{}`", path.display()),
                            pattern.span,
                        );
                        return HirPattern {
                            kind: HirPatternKind::Wildcard,
                            ty,
                            span: pattern.span,
                        };
                    };
                let Ty::Enum(enum_path) = &enum_ty else {
                    unreachable!()
                };
                let enum_def = self
                    .ctx
                    .hir
                    .enums
                    .get(&format!("{}::{}", enum_path.module, enum_path.name))
                    .cloned();
                let subst = enum_def
                    .as_ref()
                    .map(|def| {
                        type_and_lifetime_args_subst(
                            &def.generics,
                            &enum_path.args,
                            &enum_path.lifetimes,
                        )
                    })
                    .unwrap_or_default();
                if payload.len() != variant.fields.len() {
                    self.error(
                        "T069",
                        format!(
                            "variant `{}` expects {} field(s), found {}",
                            variant.name,
                            variant.fields.len(),
                            payload.len()
                        ),
                        pattern.span,
                    );
                }
                self.unify(&ty, &enum_ty, pattern.span);
                let payload = payload
                    .iter()
                    .zip(&variant.fields)
                    .map(|(pattern, field)| {
                        let field_ty = field.ty.substitute(&subst);
                        self.check_pattern(pattern, &field_ty)
                    })
                    .collect();
                HirPatternKind::Enum {
                    enum_id: enum_id(&enum_ty),
                    variant: variant_index(&self.ctx.hir, &enum_ty, &variant.name),
                    payload,
                }
            }
            PatternKind::EnumStruct { path, fields } => {
                let (enum_ty, variant) =
                    if let Some(found) = self.resolve_enum_variant_path_only(path, &ty) {
                        found
                    } else {
                        self.error(
                            "T119",
                            format!("unknown enum variant `{}`", path.display()),
                            pattern.span,
                        );
                        return HirPattern {
                            kind: HirPatternKind::Wildcard,
                            ty,
                            span: pattern.span,
                        };
                    };
                let Ty::Enum(enum_path) = &enum_ty else {
                    unreachable!()
                };
                let enum_def = self
                    .ctx
                    .hir
                    .enums
                    .get(&format!("{}::{}", enum_path.module, enum_path.name))
                    .cloned();
                let subst = enum_def
                    .as_ref()
                    .map(|def| {
                        type_and_lifetime_args_subst(
                            &def.generics,
                            &enum_path.args,
                            &enum_path.lifetimes,
                        )
                    })
                    .unwrap_or_default();
                let mut provided = BTreeMap::new();
                for (name, pattern) in fields {
                    provided.insert(name.clone(), pattern);
                }
                let mut payload = Vec::new();
                for field in &variant.fields {
                    if let Some(pattern) = provided.remove(&field.name) {
                        let field_ty = field.ty.substitute(&subst);
                        payload.push(self.check_pattern(pattern, &field_ty));
                    } else {
                        self.error(
                            "T120",
                            format!("missing field `{}` in pattern", field.name),
                            pattern.span,
                        );
                        payload.push(HirPattern {
                            kind: HirPatternKind::Wildcard,
                            ty: field.ty.substitute(&subst),
                            span: pattern.span,
                        });
                    }
                }
                for (name, _) in provided {
                    self.error(
                        "T121",
                        format!("unknown field `{name}` in pattern"),
                        pattern.span,
                    );
                }
                self.unify(&ty, &enum_ty, pattern.span);
                HirPatternKind::Enum {
                    enum_id: enum_id(&enum_ty),
                    variant: variant_index(&self.ctx.hir, &enum_ty, &variant.name),
                    payload,
                }
            }
            PatternKind::Or(alternatives) => {
                if alternatives.iter().any(pattern_binds) {
                    self.error(
                        "T122",
                        "or-patterns with bindings are not supported in v0.1",
                        pattern.span,
                    );
                }
                let patterns = alternatives
                    .iter()
                    .map(|pattern| self.check_pattern(pattern, &ty))
                    .collect::<Vec<_>>();
                HirPatternKind::Or(patterns)
            }
        };
        HirPattern {
            kind,
            ty,
            span: pattern.span,
        }
    }

    fn resolve_enum_variant_path_only(
        &mut self,
        path: &Path,
        expected: &Ty,
    ) -> Option<(Ty, HirVariant)> {
        if path.segments.len() < 2 {
            return None;
        }
        let (type_segments, variant_name) = path.segments.split_at(path.segments.len() - 1);
        let (module, name, _) = self.resolve_symbol_path_segments(type_segments)?;
        let enum_id = format!("{module}::{name}");
        let enum_def = self.ctx.hir.enums.get(&enum_id)?.clone();
        let variant = enum_def
            .variants
            .iter()
            .find(|variant| variant.name == variant_name[0])?
            .clone();
        let args = if let Ty::Enum(path) = expected {
            if path.module == module && path.name == name {
                path.args.clone()
            } else {
                self.fresh_type_args(&enum_def.generics)
            }
        } else {
            self.fresh_type_args(&enum_def.generics)
        };
        Some((
            Ty::Enum(TypePath {
                module,
                name,
                lifetimes: Vec::new(),
                args,
            }),
            variant,
        ))
    }

    fn check_closure(
        &mut self,
        params: &[Param],
        ret: Option<&Type>,
        captures: &[Capture],
        body: &Block,
        is_async: bool,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        if is_async {
            self.error(
                "T070",
                "async closures are not supported yet; declare a named async function",
                span,
            );
        }
        let mut capture_slots = Vec::new();
        let mut capture_inits = Vec::new();
        let mut seen = BTreeSet::new();
        for capture in captures {
            if !seen.insert(capture.name.clone()) {
                self.error(
                    "T071",
                    format!("duplicate capture `{}`", capture.name),
                    capture.span,
                );
                continue;
            }
            let Some(local) = self.lookup_local(&capture.name) else {
                self.error(
                    "T072",
                    format!("cannot capture unknown variable `{}`", capture.name),
                    capture.span,
                );
                continue;
            };
            let slot = self.next_closure_capture_slot(&capture_slots);
            let (stored_ty, source) = if capture.by_ref {
                let ref_ty = Ty::Ref {
                    mutable: capture.mutable,
                    lifetime: crate::ty::Lifetime::default(),
                    inner: Box::new(local.ty.clone()),
                };
                (
                    ref_ty.clone(),
                    HirExpr::new(
                        HirExprKind::Borrow {
                            mutable: capture.mutable,
                            expr: Box::new(HirExpr::new(
                                HirExprKind::Local(local.id),
                                local.ty.clone(),
                                capture.span,
                            )),
                        },
                        ref_ty,
                        capture.span,
                    ),
                )
            } else {
                (
                    local.ty.clone(),
                    HirExpr::new(HirExprKind::Local(local.id), local.ty.clone(), capture.span),
                )
            };
            capture_slots.push(HirCaptureSlot {
                slot,
                name: capture.name.clone(),
                ty: stored_ty,
                by_ref: capture.by_ref,
                mutable: capture.mutable,
            });
            capture_inits.push(HirCaptureInit {
                source,
                by_ref: capture.by_ref,
                mutable: capture.mutable,
            });
        }

        // Resolve the parameter types in the enclosing generic context.
        let mut param_types = Vec::new();
        for param in params {
            param_types.push(self.resolve_type_ast(&param.ty));
        }
        if let Some(expected) = expected.map(|ty| self.resolve_ty(ty)) {
            if let Ty::Fn {
                params: expected_params,
                ret: _expected_ret,
                ..
            }
            | Ty::Closure {
                params: expected_params,
                ret: _expected_ret,
            } = expected
            {
                if expected_params.len() == param_types.len() {
                    for (param, expected) in param_types.iter_mut().zip(&expected_params) {
                        if matches!(param, Ty::Error) {
                            *param = expected.clone();
                        }
                    }
                }
                if ret.is_none() {
                    // The expected return type is used below.
                }
            }
        }
        let ret_ty = match ret {
            Some(ret) => self.resolve_type_ast(ret),
            None => self.inference.fresh(),
        };

        let closure_index = self.ctx.next_synthetic;
        self.ctx.next_synthetic += 1;
        let closure_id = format!("{}::__closure{closure_index}", self.module());
        let mut function = HirFunction {
            id: closure_id.clone(),
            module: self.module().to_string(),
            name: format!("__closure{closure_index}"),
            generics: Vec::new(),
            params: Vec::new(),
            ret: ret_ty.clone(),
            effects: BTreeSet::new(),
            is_async: false,
            is_unsafe: self.info.is_unsafe,
            is_public: false,
            is_closure: true,
            self_ty: None,
            effects_explicit: false,
            abi: None,
            captures: capture_slots.clone(),
            body: None,
            contract: HirContract {
                requires: Vec::new(),
                ensures: Vec::new(),
                result_slot: None,
                span: None,
            },
            attrs: Vec::new(),
            erased_generic: false,
            monomorphizations: Vec::new(),
            monomorphization_abi: false,
            value_constraints: Vec::new(),
            span,
            path: self
                .ctx
                .modules
                .get(self.module())
                .and_then(|module| module.path.clone()),
        };
        let mut next_slot = capture_slots.iter().map(|c| c.slot + 1).max().unwrap_or(0);
        for param in params {
            function.params.push(HirParam {
                slot: next_slot,
                name: param.name.clone(),
                ty: self.resolve_type_ast(&param.ty),
                is_self: false,
                mutable: false,
                span: param.span,
            });
            next_slot += 1;
        }
        // Use the parameter types inferred above.
        for (param, ty) in function.params.iter_mut().zip(&param_types) {
            param.ty = ty.clone();
        }

        // Insert a placeholder so nested closures can resolve the id.
        self.ctx
            .hir
            .functions
            .insert(closure_id.clone(), function.clone());
        let info = FunctionInfo {
            id: closure_id.clone(),
            module: self.module().to_string(),
            ret: ret_ty.clone(),
            is_async: false,
            is_unsafe: self.info.is_unsafe,
            is_entry: false,
            generics: Vec::new(),
            self_ty: None,
            params: function.params.clone(),
            captures: capture_slots.clone(),
            is_closure: true,
        };
        let mut checker = FunctionChecker::new(self.ctx, self.options, info);
        let body_hir = checker.check_block(body, Some(&ret_ty));
        let ret_resolved = checker.resolve_ty(&ret_ty);
        if !matches!(ret_resolved, Ty::Void | Ty::Infer(_) | Ty::Error)
            && body_hir.tail.is_none()
            && !block_always_returns(&body_hir)
        {
            checker.error(
                "T074",
                "closure must return a value on every path",
                body.span,
            );
        }
        function.ret = ret_resolved.clone();
        function.body = Some(body_hir);
        drop(checker);
        self.ctx.hir.functions.insert(closure_id.clone(), function);
        let params = param_types;
        let ty = Ty::Closure {
            params,
            ret: Box::new(ret_resolved),
        };
        HirExpr::new(
            HirExprKind::Closure {
                function: closure_id,
                captures: capture_inits,
            },
            ty,
            span,
        )
    }

    fn next_closure_capture_slot(&self, captures: &[HirCaptureSlot]) -> LocalId {
        captures
            .iter()
            .map(|capture| capture.slot + 1)
            .max()
            .unwrap_or(0)
    }

    // ------------------------------------------------------------------
    // calls

    fn check_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        call_type_args: &[Type],
        call_const_args: &[u64],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        if let ExprKind::Name {
            path,
            type_args,
            const_args,
        } = &callee.kind
        {
            let merged_type_args: Vec<Type> = if !call_type_args.is_empty() {
                call_type_args.to_vec()
            } else {
                type_args.clone()
            };
            let merged_const_args: Vec<u64> = if !call_const_args.is_empty() {
                call_const_args.to_vec()
            } else {
                const_args.clone()
            };
            if path.segments.len() == 1 {
                let name = path.last();
                if name == "cast" {
                    return self.check_cast_call(&merged_type_args, args, span);
                }
                if let Some(hir) =
                    self.check_intrinsic(name, &merged_type_args, args, expected, span)
                {
                    return hir;
                }
            }
            if let Some(local) = path
                .segments
                .first()
                .and_then(|name| self.lookup_local(name))
            {
                if path.segments.len() == 1 {
                    let callee = if local.auto_deref {
                        HirExpr::new(
                            HirExprKind::Deref(Box::new(HirExpr::new(
                                HirExprKind::Local(local.id),
                                Ty::Ref {
                                    mutable: local.mutable,
                                    lifetime: crate::ty::Lifetime::default(),
                                    inner: Box::new(local.ty.clone()),
                                },
                                span,
                            ))),
                            local.ty.clone(),
                            span,
                        )
                    } else {
                        HirExpr::new(HirExprKind::Local(local.id), local.ty.clone(), span)
                    };
                    return self.check_value_call(callee, args, expected, span);
                }
                // Method call on a local (possibly through fields).
                let (receiver, method) = if path.segments.len() == 2 {
                    (
                        HirExpr::new(HirExprKind::Local(local.id), local.ty.clone(), span),
                        path.segments[1].clone(),
                    )
                } else {
                    let prefix = Path::new(path.segments[..path.segments.len() - 1].to_vec(), span);
                    let receiver = self.check_name(&prefix, &[], None, span);
                    (receiver, path.segments.last().cloned().unwrap_or_default())
                };
                return self.check_method_call(receiver, &method, args, expected, span);
            }

            // Enum constructor.
            if path.segments.len() >= 2 {
                if let Some((enum_ty, variant)) =
                    self.resolve_enum_variant(path, &merged_type_args, expected, span)
                {
                    if variant.fields.len() != args.len() {
                        self.error(
                            "T075",
                            format!(
                                "enum variant `{}` expects {} field(s), found {}",
                                variant.name,
                                variant.fields.len(),
                                args.len()
                            ),
                            span,
                        );
                    }
                    let Ty::Enum(enum_path) = &enum_ty else {
                        unreachable!()
                    };
                    let enum_def = self
                        .ctx
                        .hir
                        .enums
                        .get(&format!("{}::{}", enum_path.module, enum_path.name))
                        .cloned();
                    let subst = enum_def
                        .as_ref()
                        .map(|def| {
                            type_and_lifetime_args_subst(
                                &def.generics,
                                &enum_path.args,
                                &enum_path.lifetimes,
                            )
                        })
                        .unwrap_or_default();
                    let fields = args
                        .iter()
                        .zip(&variant.fields)
                        .map(|(arg, field)| {
                            let ty = field.ty.substitute(&subst);
                            self.check_expr(arg, Some(&ty))
                        })
                        .collect();
                    let enum_ty = self.resolve_ty(&enum_ty);
                    if enum_ty.contains_infer() {
                        self.error(
                            "T116",
                            format!(
                                "cannot infer the type arguments of enum variant `{}`",
                                variant.name
                            ),
                            span,
                        );
                    }
                    return HirExpr::new(
                        HirExprKind::EnumCtor {
                            enum_id: enum_id(&enum_ty),
                            variant: variant_index(&self.ctx.hir, &enum_ty, &variant.name),
                            fields,
                        },
                        enum_ty,
                        span,
                    );
                }
            }

            // Static trait dispatch: `Trait.method(&value, ...)`.
            if path.segments.len() >= 2 {
                let trait_segments = &path.segments[..path.segments.len() - 1];
                let method_name = path.segments.last().cloned().unwrap_or_default();
                if let Some(trait_id) = self.resolve_trait_id_path(trait_segments) {
                    return self.check_static_trait_call(
                        &trait_id,
                        &method_name,
                        args,
                        expected,
                        span,
                    );
                }
                // Associated function on a type: `Type.new(...)`.
                if let Some(type_ty) = self.resolve_type_prefix(trait_segments, span) {
                    return self.check_associated_call(
                        &type_ty,
                        &method_name,
                        args,
                        expected,
                        span,
                    );
                }
            }

            if let Some(id) = self.lookup_function_id(path) {
                return self.call_function(
                    &id,
                    &BTreeMap::new(),
                    &BTreeMap::new(),
                    &merged_type_args,
                    &merged_const_args,
                    args,
                    expected,
                    span,
                );
            }

            // Maybe a function stored in a constant.
            if let Some(hir) = self.try_name_as_value(path, expected, span) {
                return self.check_value_call(hir, args, expected, span);
            }

            self.error(
                "T076",
                format!("unknown function `{}`", path.display()),
                span,
            );
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        }

        if let ExprKind::Field { base, name } = &callee.kind {
            let receiver = self.check_expr(base, None);
            return self.check_method_call(receiver, name, args, expected, span);
        }
        let callee_hir = self.check_expr(callee, None);
        self.check_value_call(callee_hir, args, expected, span)
    }

    fn try_name_as_value(
        &mut self,
        path: &Path,
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<HirExpr> {
        let hir = self.check_name(path, &[], expected, span);
        if matches!(hir.ty, Ty::Fn { .. } | Ty::Closure { .. }) {
            Some(hir)
        } else {
            None
        }
    }

    fn check_value_call(
        &mut self,
        callee: HirExpr,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let callee_ty = self.resolve_ty(&callee.ty);
        let (params, ret, is_closure) = match callee_ty {
            Ty::Fn { params, ret, .. } => (params, *ret, false),
            Ty::Closure { params, ret } => (params, *ret, true),
            Ty::Error => return HirExpr::new(HirExprKind::Unit, Ty::Error, span),
            other => {
                self.error(
                    "T077",
                    format!("value of type `{other}` is not callable"),
                    span,
                );
                return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
            }
        };
        if params.len() != args.len() {
            self.error(
                "T078",
                format!(
                    "expected {} argument(s), found {}",
                    params.len(),
                    args.len()
                ),
                span,
            );
        }
        let mut hir_args = Vec::new();
        for (arg, param) in args.iter().zip(&params) {
            hir_args.push(self.check_expr(arg, Some(param)));
        }
        let target = if is_closure {
            CallTarget::ClosureValue(Box::new(callee))
        } else {
            CallTarget::FnValue(Box::new(callee))
        };
        let mut hir = HirExpr::new(
            HirExprKind::Call {
                target,
                args: hir_args,
            },
            ret,
            span,
        );
        if let Some(expected) = expected {
            hir = self.coerce(hir, expected, span);
        }
        hir
    }

    fn check_cast_call(&mut self, type_args: &[Type], args: &[Expr], span: Span) -> HirExpr {
        if type_args.len() != 1 || args.len() != 1 {
            self.error(
                "T079",
                "`cast<T>(value)` requires exactly one type argument and one value",
                span,
            );
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        }
        let target = self.resolve_type_ast(&type_args[0]);
        let value = self.check_expr(&args[0], None);
        self.check_cast(value, target, span)
    }

    fn check_intrinsic(
        &mut self,
        name: &str,
        type_args: &[Type],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<HirExpr> {
        let intrinsic = match name {
            "print" => Intrinsic::Print,
            "println" => Intrinsic::Println,
            "__file_read" => Intrinsic::FileRead,
            "__file_write" => Intrinsic::FileWrite,
            "__file_exists" => Intrinsic::FileExists,
            "__str_cmp" => Intrinsic::StrCmp,
            "__str_clone" => Intrinsic::StrClone,
            "__str_from_bytes" => Intrinsic::StrFromBytes,
            "__str_concat" => Intrinsic::StrConcat,
            "__str_copy_to" => Intrinsic::StrCopyTo,
            "__str_find_byte" => Intrinsic::StrFindByte,
            "__str_line" => Intrinsic::StrLine,
            "__str_hash" => Intrinsic::StrHash,
            "__str_to_upper" => Intrinsic::StrToUpper,
            "__str_to_lower" => Intrinsic::StrToLower,
            "__str_trim" => Intrinsic::StrTrim,
            "__str_replace" => Intrinsic::StrReplace,
            "__str_substring" => Intrinsic::StrSubstring,
            "__hash_bytes" => Intrinsic::HashBytes,
            "__buffer_append" => Intrinsic::BufferAppend,
            "__str_contains" => Intrinsic::StrContains,
            "__str_starts_with" => Intrinsic::StrStarts,
            "__str_ends_with" => Intrinsic::StrEnds,
            "__base64_encode" => Intrinsic::Base64Encode,
            "__base64_decode" => Intrinsic::Base64Decode,
            "__hex_encode" => Intrinsic::HexEncode,
            "__hex_decode" => Intrinsic::HexDecode,
            "__url_encode" => Intrinsic::UrlEncode,
            "__url_decode" => Intrinsic::UrlDecode,
            "__sha256" => Intrinsic::Sha256,
            "__sha512" => Intrinsic::Sha512,
            "__hmac_sha256" => Intrinsic::HmacSha256,
            "__compress" => Intrinsic::Compress,
            "__decompress" => Intrinsic::Decompress,
            "__parse_i64" => Intrinsic::ParseI64,
            "__i64_to_string" => Intrinsic::I64ToString,
            "__parse_f64" => Intrinsic::ParseF64,
            "__f64_to_string" => Intrinsic::F64ToString,
            "__thread_spawn" => Intrinsic::ThreadSpawn,
            "__thread_join" => Intrinsic::ThreadJoin,
            "__thread_id" => Intrinsic::ThreadId,
            "__thread_yield" => Intrinsic::ThreadYield,
            "__thread_name" => Intrinsic::ThreadName,
            "__thread_set_name" => Intrinsic::ThreadSetName,
            "__thread_handle_id" => Intrinsic::ThreadHandleId,
            "__call_i64" => Intrinsic::CallI64,
            "__call_string" => Intrinsic::CallString,
            "__sandbox_run" => Intrinsic::SandboxRun,
            "__mutex_new" => Intrinsic::MutexNew,
            "__mutex_lock" => Intrinsic::MutexLock,
            "__mutex_unlock" => Intrinsic::MutexUnlock,
            "__channel_new" => Intrinsic::ChannelNew,
            "__channel_send" => Intrinsic::ChannelSend,
            "__channel_recv" => Intrinsic::ChannelRecv,
            "__atomic_new" => Intrinsic::AtomicNew,
            "__atomic_load" => Intrinsic::AtomicLoad,
            "__atomic_store" => Intrinsic::AtomicStore,
            "__atomic_add" => Intrinsic::AtomicAdd,
            "__atomic_swap" => Intrinsic::AtomicSwap,
            "__atomic_cas" => Intrinsic::AtomicCompareExchange,
            "__process_id" => Intrinsic::ProcessId,
            "__process_run" => Intrinsic::ProcessRun,
            "__process_args" => Intrinsic::ProcessArgs,
            "__arg_count" => Intrinsic::ArgCount,
            "__arg_at" => Intrinsic::ArgAt,
            "__time_now" => Intrinsic::TimeNow,
            "__sleep_ms" => Intrinsic::SleepMs,
            "__random_u64" => Intrinsic::RandomU64,
            "__env_get" => Intrinsic::EnvGet,
            "__env_set" => Intrinsic::EnvSet,
            "__os_name" => Intrinsic::OsName,
            "__hostname" => Intrinsic::Hostname,
            "__uname_info" => Intrinsic::UnameInfo,
            "__dlopen" => Intrinsic::Dlopen,
            "__dlsym" => Intrinsic::Dlsym,
            "__dlclose" => Intrinsic::Dlclose,
            "__dlerror" => Intrinsic::Dlerror,
            "__shared_create" => Intrinsic::SharedCreate,
            "__shared_open" => Intrinsic::SharedOpen,
            "__shared_read" => Intrinsic::SharedRead,
            "__shared_write" => Intrinsic::SharedWrite,
            "__shared_close" => Intrinsic::SharedClose,
            "__shared_unlink" => Intrinsic::SharedUnlink,
            "__net_connect" => Intrinsic::NetConnect,
            "__net_send" => Intrinsic::NetSend,
            "__net_recv" => Intrinsic::NetRecv,
            "__net_close" => Intrinsic::NetClose,
            "__net_listen" => Intrinsic::NetListen,
            "__net_accept" => Intrinsic::NetAccept,
            "__udp_socket" => Intrinsic::UdpSocket,
            "__udp_bind" => Intrinsic::UdpBind,
            "__udp_send" => Intrinsic::UdpSend,
            "__udp_recv" => Intrinsic::UdpRecv,
            "__udp_close" => Intrinsic::UdpClose,
            "__net_set_nonblocking" => Intrinsic::NetSetNonblocking,
            "__net_wait_readable" => Intrinsic::NetWaitReadable,
            "__net_wait_writable" => Intrinsic::NetWaitWritable,
            "__net_try_send" => Intrinsic::NetTrySend,
            "__net_try_recv" => Intrinsic::NetTryRecv,
            "__net_connect_timeout" => Intrinsic::NetConnectTimeout,
            "__net_interfaces" => Intrinsic::NetInterfaces,
            "__net_interface_addresses" => Intrinsic::NetInterfaceAddresses,
            "__net_interface_is_up" => Intrinsic::NetInterfaceIsUp,
            "__net_interface_mac" => Intrinsic::NetInterfaceMac,
            "__ip_is_ipv4" => Intrinsic::IpIsIpv4,
            "__ip_is_ipv6" => Intrinsic::IpIsIpv6,
            "__ip_is_loopback" => Intrinsic::IpIsLoopback,
            "__ip_is_private" => Intrinsic::IpIsPrivate,
            "__ip_is_multicast" => Intrinsic::IpIsMulticast,
            "__dns_resolve" => Intrinsic::DnsResolve,
            "__http_get" => Intrinsic::HttpGet,
            "__http_post" => Intrinsic::HttpPost,
            "__http_serve" => Intrinsic::HttpServe,
            "__tls_connect" => Intrinsic::TlsConnect,
            "__tls_connect_insecure" => Intrinsic::TlsConnectInsecure,
            "__tls_server" => Intrinsic::TlsServer,
            "__tls_accept" => Intrinsic::TlsAccept,
            "__tls_send" => Intrinsic::TlsSend,
            "__tls_recv" => Intrinsic::TlsRecv,
            "__tls_close" => Intrinsic::TlsClose,
            "__tls_listener_close" => Intrinsic::TlsListenerClose,
            "__fs_capability" => Intrinsic::FsCapability,
            "__fs_read" => Intrinsic::FsRead,
            "__fs_write" => Intrinsic::FsWrite,
            "__fs_allowed" => Intrinsic::FsAllowed,
            "__fs_close" => Intrinsic::FsClose,
            "__path_join" => Intrinsic::PathJoin,
            "__path_dirname" => Intrinsic::PathDirname,
            "__path_basename" => Intrinsic::PathBasename,
            "__path_extension" => Intrinsic::PathExtension,
            "__dir_create" => Intrinsic::DirCreate,
            "__dir_remove" => Intrinsic::DirRemove,
            "__file_remove" => Intrinsic::FileRemove,
            "__file_rename" => Intrinsic::FileRename,
            "__dir_list" => Intrinsic::DirList,
            "__file_append" => Intrinsic::FileAppend,
            "__is_dir" => Intrinsic::IsDir,
            "panic" => Intrinsic::Panic,
            "exit" => Intrinsic::Exit,
            "assert" => Intrinsic::Assert,
            "alloc" => Intrinsic::Alloc,
            "free" => Intrinsic::Free,
            "__ptr_offset" => Intrinsic::PtrOffset,
            "__null_ptr" => Intrinsic::NullPtr,
            "__ptr_move" => Intrinsic::PtrMove,
            "__mem_copy" => Intrinsic::MemCopy,
            "__mem_set" => Intrinsic::MemSet,
            "__mem_zero" => Intrinsic::MemZero,
            "__mem_compare" => Intrinsic::MemCompare,
            "__ptr_is_null" => Intrinsic::PtrIsNull,
            "__ptr_read" => Intrinsic::PtrRead,
            "__ptr_write" => Intrinsic::PtrWrite,
            "len" => Intrinsic::Len,
            "size_of" => Intrinsic::SizeOf,
            "yield_now" => Intrinsic::YieldNow,
            "alloc_balance" => Intrinsic::AllocBalance,
            "task_poll" => Intrinsic::TaskPoll,
            "task_cancel" => Intrinsic::TaskCancel,
            "rc_new" => Intrinsic::RcNew,
            "rc_clone" => Intrinsic::RcClone,
            "rc_get" => Intrinsic::RcGet,
            "rc_count" => Intrinsic::RcCount,
            "gc_new" => Intrinsic::GcNew,
            "gc_get" => Intrinsic::GcGet,
            "gc_collect" => Intrinsic::GcCollect,
            "gc_collect_concurrent" => Intrinsic::GcCollectConcurrent,
            "gc_live" => Intrinsic::GcLive,
            "gc_moves" => Intrinsic::GcMoves,
            "gc_markers" => Intrinsic::GcMarkers,
            "gc_parallel_collections" => Intrinsic::GcParallelCollections,
            "gc_stress" => Intrinsic::GcStress,
            "sqrt" => Intrinsic::Sqrt,
            "floor" => Intrinsic::Floor,
            "ceil" => Intrinsic::Ceil,
            "abs" => Intrinsic::Abs,
            "__sin" => Intrinsic::Sin,
            "__cos" => Intrinsic::Cos,
            "__tan" => Intrinsic::Tan,
            "__exp" => Intrinsic::Exp,
            "__log" => Intrinsic::Log,
            "__pow_f64" => Intrinsic::PowF64,
            "min" => Intrinsic::Min,
            "max" => Intrinsic::Max,
            _ => return None,
        };
        let result = match intrinsic {
            Intrinsic::YieldNow => {
                if !args.is_empty() {
                    self.error("T127", "`yield_now()` takes no arguments", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::YieldNow),
                        args: Vec::new(),
                    },
                    Ty::Task(Box::new(Ty::Void)),
                    span,
                ));
            }
            Intrinsic::TaskCancel => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let _ = value;
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::TaskCancel),
                        args: Vec::new(),
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::Print | Intrinsic::Println => {
                if args.len() != 1 {
                    self.error("T080", "`print` expects exactly one argument", span);
                    return Some(HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                }
                let value = self.check_expr(&args[0], None);
                let ty = self.resolve_ty(&value.ty);
                if !is_printable(&ty) && !ty.is_error() {
                    self.error(
                        "T081",
                        format!("cannot print a value of type `{ty}`"),
                        args[0].span,
                    );
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![value],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::FileRead => {
                if args.len() != 1 {
                    self.error("T131", "`read_file` expects one path argument", span);
                }
                let path = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::FileRead),
                        args: vec![path],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::FileWrite => {
                if args.len() != 2 {
                    self.error("T132", "`write_file` expects path and contents", span);
                }
                let path = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let contents = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::FileWrite),
                        args: vec![path, contents],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::FileExists => {
                if args.len() != 1 {
                    self.error("T133", "`file_exists` expects one path argument", span);
                }
                let path = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::FileExists),
                        args: vec![path],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::ThreadSpawn => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let ty = self.resolve_ty(&value.ty);
                let valid = matches!(
                    ty,
                    Ty::Fn { ref params, ref ret, .. }
                        if params.is_empty() && **ret == Ty::I64
                );
                if !valid && !ty.is_error() {
                    self.error("T134", "`thread.spawn` expects `fn() -> i64`", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ThreadSpawn),
                        args: vec![value],
                    },
                    Ty::Ptr(Box::new(Ty::U8)),
                    span,
                ));
            }
            Intrinsic::ThreadJoin => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let ty = self.resolve_ty(&value.ty);
                if !matches!(ty, Ty::Ptr(_)) && !ty.is_error() {
                    self.error("T135", "`thread.join` expects a thread handle", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ThreadJoin),
                        args: vec![value],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::MutexNew | Intrinsic::ChannelNew => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: Vec::new(),
                    },
                    Ty::Ptr(Box::new(Ty::U8)),
                    span,
                ));
            }
            Intrinsic::MutexLock | Intrinsic::MutexUnlock => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                if !matches!(self.resolve_ty(&value.ty), Ty::Ptr(_) | Ty::Error) {
                    self.error("T136", "`mutex` operation expects a pointer handle", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![value],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::ChannelSend => {
                let channel = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let value = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                if !matches!(self.resolve_ty(&channel.ty), Ty::Ptr(_) | Ty::Error) {
                    self.error("T137", "`channel.send` expects a channel handle", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ChannelSend),
                        args: vec![channel, value],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::ChannelRecv => {
                let channel = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                if !matches!(self.resolve_ty(&channel.ty), Ty::Ptr(_) | Ty::Error) {
                    self.error("T138", "`channel.recv` expects a channel handle", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ChannelRecv),
                        args: vec![channel],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::AtomicNew => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::AtomicNew),
                        args: vec![value],
                    },
                    Ty::Ptr(Box::new(Ty::U8)),
                    span,
                ));
            }
            Intrinsic::AtomicLoad | Intrinsic::AtomicAdd | Intrinsic::AtomicSwap => {
                let atomic = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                if !matches!(self.resolve_ty(&atomic.ty), Ty::Ptr(_) | Ty::Error) {
                    self.error("T139", "atomic operation expects a pointer handle", span);
                }
                if intrinsic == Intrinsic::AtomicLoad {
                    return Some(HirExpr::new(
                        HirExprKind::Call {
                            target: CallTarget::Intrinsic(intrinsic),
                            args: vec![atomic],
                        },
                        Ty::I64,
                        span,
                    ));
                }
                let value = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![atomic, value],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::AtomicStore => {
                let atomic = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let value = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                if !matches!(self.resolve_ty(&atomic.ty), Ty::Ptr(_) | Ty::Error) {
                    self.error("T139", "atomic operation expects a pointer handle", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::AtomicStore),
                        args: vec![atomic, value],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::AtomicCompareExchange => {
                let atomic = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let expected = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let desired = args
                    .get(2)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                if !matches!(self.resolve_ty(&atomic.ty), Ty::Ptr(_) | Ty::Error) {
                    self.error("T139", "atomic operation expects a pointer handle", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::AtomicCompareExchange),
                        args: vec![atomic, expected, desired],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::ThreadId => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ThreadId),
                        args: Vec::new(),
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::ThreadYield => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ThreadYield),
                        args: Vec::new(),
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::ThreadName => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ThreadName),
                        args: Vec::new(),
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::ThreadSetName => {
                let name = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ThreadSetName),
                        args: vec![name],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::ThreadHandleId => {
                let handle = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ThreadHandleId),
                        args: vec![handle],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::SandboxRun => {
                let profile = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let task = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::SandboxRun),
                        args: vec![profile, task],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::ProcessId => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ProcessId),
                        args: Vec::new(),
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::ProcessRun => {
                let command = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ProcessRun),
                        args: vec![command],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::ProcessArgs => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ProcessArgs),
                        args: Vec::new(),
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::ArgCount => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ArgCount),
                        args: Vec::new(),
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::ArgAt => {
                let index = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ArgAt),
                        args: vec![index],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::TimeNow => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::TimeNow),
                        args: Vec::new(),
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::SleepMs => {
                let ms = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::SleepMs),
                        args: vec![ms],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::RandomU64 => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::RandomU64),
                        args: Vec::new(),
                    },
                    Ty::U64,
                    span,
                ));
            }
            Intrinsic::EnvGet => {
                let name = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::EnvGet),
                        args: vec![name],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::EnvSet => {
                let name = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                let value = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::EnvSet),
                        args: vec![name, value],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::OsName => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::OsName),
                        args: Vec::new(),
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::Hostname => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::Hostname),
                        args: Vec::new(),
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::PathJoin => {
                let a = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                let b = args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::PathJoin), args: vec![a, b] }, Ty::String, span));
            }
            Intrinsic::PathDirname | Intrinsic::PathBasename | Intrinsic::PathExtension | Intrinsic::DirList => {
                let path = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(intrinsic), args: vec![path] }, Ty::String, span));
            }
            Intrinsic::DirCreate | Intrinsic::DirRemove | Intrinsic::FileRemove | Intrinsic::FileRename | Intrinsic::FileAppend | Intrinsic::IsDir => {
                let path = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                let path2 = if intrinsic == Intrinsic::FileRename || intrinsic == Intrinsic::FileAppend {
                    args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span))
                } else {
                    HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                };
                let args = if intrinsic == Intrinsic::FileRename || intrinsic == Intrinsic::FileAppend {
                    vec![path, path2]
                } else {
                    vec![path]
                };
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(intrinsic), args }, Ty::Bool, span));
            }
            Intrinsic::CallI64 => {
                let func = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let value = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::CallI64),
                        args: vec![func, value],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::CallString => {
                let func = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let value = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::CallString),
                        args: vec![func, value],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::Dlopen => {
                let path = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::Dlopen), args: vec![path] }, Ty::Ptr(Box::new(Ty::U8)), span));
            }
            Intrinsic::Dlsym => {
                let handle = args.first().map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let symbol = args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::Dlsym), args: vec![handle, symbol] }, Ty::Ptr(Box::new(Ty::U8)), span));
            }
            Intrinsic::Dlclose => {
                let handle = args.first().map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::Dlclose), args: vec![handle] }, Ty::I64, span));
            }
            Intrinsic::Dlerror => {
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::Dlerror), args: Vec::new() }, Ty::String, span));
            }
            Intrinsic::IpIsIpv4 | Intrinsic::IpIsIpv6 | Intrinsic::IpIsLoopback | Intrinsic::IpIsPrivate | Intrinsic::IpIsMulticast => {
                let text = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(intrinsic), args: vec![text] }, Ty::Bool, span));
            }
            Intrinsic::DnsResolve => {
                let host = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::DnsResolve), args: vec![host] }, Ty::String, span));
            }
            Intrinsic::NetInterfaces | Intrinsic::NetInterfaceAddresses | Intrinsic::NetInterfaceMac => {
                let name = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(intrinsic), args: vec![name] }, Ty::String, span));
            }
            Intrinsic::NetInterfaceIsUp => {
                let name = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::NetInterfaceIsUp), args: vec![name] }, Ty::Bool, span));
            }
            Intrinsic::SharedCreate | Intrinsic::SharedOpen => {
                let name = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let size = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![name, size],
                    },
                    Ty::Ptr(Box::new(Ty::U8)),
                    span,
                ));
            }
            Intrinsic::SharedRead => {
                let handle = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let index = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::SharedRead),
                        args: vec![handle, index],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::SharedWrite => {
                let handle = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let index = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let value = args
                    .get(2)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::SharedWrite),
                        args: vec![handle, index, value],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::SharedClose => {
                let handle = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let size = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::SharedClose),
                        args: vec![handle, size],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::SharedUnlink => {
                let name = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::SharedUnlink),
                        args: vec![name],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::NetConnect => {
                let host = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let port = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetConnect),
                        args: vec![host, port],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::NetSend => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let data = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetSend),
                        args: vec![socket, data],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::NetRecv => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let max = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Int { value: 1024 }, Ty::I64, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetRecv),
                        args: vec![socket, max],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::NetClose => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetClose),
                        args: vec![socket],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::NetListen => {
                let host = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let port = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetListen),
                        args: vec![host, port],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::NetAccept => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetAccept),
                        args: vec![socket],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::UdpSocket => {
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::UdpSocket),
                        args: Vec::new(),
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::UdpBind => {
                let host = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let port = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::UdpBind),
                        args: vec![host, port],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::UdpSend => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let host = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let port = args
                    .get(2)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let data = args
                    .get(3)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::UdpSend),
                        args: vec![socket, host, port, data],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::UdpRecv => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let max = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Int { value: 1024 }, Ty::I64, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::UdpRecv),
                        args: vec![socket, max],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::UdpClose => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::UdpClose),
                        args: vec![socket],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::NetSetNonblocking => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let enabled = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::Bool)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Bool(false), Ty::Bool, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetSetNonblocking),
                        args: vec![socket, enabled],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::NetWaitReadable | Intrinsic::NetWaitWritable => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let timeout = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![socket, timeout],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::NetTrySend => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let data = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetTrySend),
                        args: vec![socket, data],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::NetTryRecv => {
                let socket = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let max = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Int { value: 1024 }, Ty::I64, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetTryRecv),
                        args: vec![socket, max],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::NetConnectTimeout => {
                let host = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let port = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let timeout = args
                    .get(2)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::NetConnectTimeout),
                        args: vec![host, port, timeout],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::TlsConnect | Intrinsic::TlsConnectInsecure => {
                let host = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let port = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let name = args
                    .get(2)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let timeout = args
                    .get(3)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Int { value: 5000 }, Ty::I64, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![host, port, name, timeout],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::TlsServer => {
                let host = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let port = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let path = args
                    .get(2)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let password = args
                    .get(3)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::TlsServer),
                        args: vec![host, port, path, password],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::TlsAccept => {
                let listener = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let timeout = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Int { value: 5000 }, Ty::I64, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::TlsAccept),
                        args: vec![listener, timeout],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::TlsSend => {
                let handle = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let data = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::TlsSend),
                        args: vec![handle, data],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::TlsRecv => {
                let handle = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let max = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Int { value: 1024 }, Ty::I64, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::TlsRecv),
                        args: vec![handle, max],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::TlsClose | Intrinsic::TlsListenerClose => {
                let handle = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![handle],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::FsCapability => {
                let root = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::FsCapability),
                        args: vec![root],
                    },
                    Ty::Ptr(Box::new(Ty::U8)),
                    span,
                ));
            }
            Intrinsic::FsRead | Intrinsic::FsAllowed => {
                let capability = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let path = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                if !matches!(self.resolve_ty(&capability.ty), Ty::Ptr(_) | Ty::Error) {
                    self.error("T140", "file capability expected", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![capability, path],
                    },
                    if intrinsic == Intrinsic::FsRead {
                        Ty::String
                    } else {
                        Ty::Bool
                    },
                    span,
                ));
            }
            Intrinsic::FsWrite => {
                let capability = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let path = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let contents = args
                    .get(2)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                if !matches!(self.resolve_ty(&capability.ty), Ty::Ptr(_) | Ty::Error) {
                    self.error("T140", "file capability expected", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::FsWrite),
                        args: vec![capability, path, contents],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::FsClose => {
                let capability = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::FsClose),
                        args: vec![capability],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::Panic => {
                if args.len() != 1 {
                    self.error("T082", "`panic` expects one string argument", span);
                }
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::Panic),
                        args: vec![value],
                    },
                    Ty::Never,
                    span,
                ));
            }
            Intrinsic::Exit => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I32)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 1 }, Ty::I32, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::Exit),
                        args: vec![value],
                    },
                    Ty::Never,
                    span,
                ));
            }
            Intrinsic::Assert => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::Bool)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Bool(false), Ty::Bool, span));
                let value = self.expect_bool(value, span);
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::Assert),
                        args: vec![value],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::Alloc => {
                let element = type_args
                    .first()
                    .map(|ty| self.resolve_type_ast(ty))
                    .or_else(|| match expected.map(|ty| self.resolve_ty(ty)) {
                        Some(Ty::Ptr(inner)) => Some(*inner),
                        _ => None,
                    })
                    .unwrap_or(Ty::U8);
                Ty::Ptr(Box::new(element))
            }
            Intrinsic::Free => {
                if args.len() != 1 {
                    self.error("T083", "`free` expects one pointer argument", span);
                }
                let _value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                Ty::Void
            }
            Intrinsic::PtrOffset => {
                let ptr = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let _ = ptr;
                let offset = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let _ = offset;
                Ty::Ptr(Box::new(Ty::U8))
            }
            Intrinsic::NullPtr => {
                Ty::Ptr(Box::new(Ty::U8))
            }
            Intrinsic::PtrIsNull => {
                let ptr = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let _ = ptr;
                Ty::Bool
            }
            Intrinsic::MemCopy => {
                let dst = args.first().map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let src = args.get(1).map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let size = args.get(2).map(|arg| self.check_expr(arg, Some(&Ty::I64))).unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let _ = (dst, src, size);
                Ty::Void
            }
            Intrinsic::MemSet => {
                let dst = args.first().map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let value = args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::I64))).unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let size = args.get(2).map(|arg| self.check_expr(arg, Some(&Ty::I64))).unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let _ = (dst, value, size);
                Ty::Void
            }
            Intrinsic::MemZero => {
                let dst = args.first().map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let size = args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::I64))).unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let _ = (dst, size);
                Ty::Void
            }
            Intrinsic::MemCompare => {
                let a = args.first().map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let b = args.get(1).map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let size = args.get(2).map(|arg| self.check_expr(arg, Some(&Ty::I64))).unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let _ = (a, b, size);
                Ty::I64
            }
            Intrinsic::PtrRead => {
                type_args
                    .first()
                    .map(|ty| self.resolve_type_ast(ty))
                    .unwrap_or(Ty::U8)
            }
            Intrinsic::PtrMove => {
                type_args
                    .first()
                    .map(|ty| self.resolve_type_ast(ty))
                    .unwrap_or(Ty::U8)
            }
            Intrinsic::PtrWrite => {
                Ty::Void
            }
            Intrinsic::Len => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let ty = self.resolve_ty(&value.ty);
                if !matches!(ty, Ty::Array(..) | Ty::Slice(_) | Ty::String | Ty::Error) {
                    self.error("T084", format!("`len` is not defined for `{ty}`"), span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::Len),
                        args: vec![value],
                    },
                    Ty::Usize,
                    span,
                ));
            }
            Intrinsic::SizeOf => {
                if type_args.len() != 1 {
                    self.error("T085", "`size_of<T>()` expects one type argument", span);
                }
                let ty = type_args
                    .first()
                    .map(|ty| self.resolve_type_ast(ty))
                    .unwrap_or(Ty::U8);
                return Some(HirExpr::new(HirExprKind::SizeOf(ty), Ty::Usize, span));
            }
            Intrinsic::Sin | Intrinsic::Cos | Intrinsic::Tan | Intrinsic::Exp | Intrinsic::Log => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let ty = self.resolve_ty(&value.ty);
                if !ty.is_float() && !ty.is_error() {
                    self.error("T086", format!("`{name}` expects a float, found `{ty}`"), span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![value],
                    },
                    ty,
                    span,
                ));
            }
            Intrinsic::PowF64 => {
                let base = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let exp = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::PowF64),
                        args: vec![base, exp],
                    },
                    Ty::F64,
                    span,
                ));
            }
            Intrinsic::Sqrt | Intrinsic::Floor | Intrinsic::Ceil => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let ty = self.resolve_ty(&value.ty);
                if !ty.is_float() && !ty.is_error() {
                    self.error(
                        "T086",
                        format!("`{name}` expects a float, found `{ty}`"),
                        span,
                    );
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![value],
                    },
                    ty,
                    span,
                ));
            }
            Intrinsic::Abs => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let ty = self.resolve_ty(&value.ty);
                if !ty.is_numeric() && !ty.is_error() {
                    self.error(
                        "T087",
                        format!("`abs` expects a number, found `{ty}`"),
                        span,
                    );
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![value],
                    },
                    ty,
                    span,
                ));
            }
            Intrinsic::StringEq => {
                let left = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let right = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StringEq),
                        args: vec![left, right],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::StrCmp => {
                let left = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let right = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrCmp),
                        args: vec![left, right],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::StrClone => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrClone),
                        args: vec![text],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::StrContains => {
                let haystack = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let needle = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrContains),
                        args: vec![haystack, needle],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::StrStarts => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let prefix = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrStarts),
                        args: vec![value, prefix],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::StrEnds => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let suffix = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrEnds),
                        args: vec![value, suffix],
                    },
                    Ty::Bool,
                    span,
                ));
            }
            Intrinsic::StrFromBytes => {
                let ptr = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let len = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrFromBytes),
                        args: vec![ptr, len],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::StrFindByte => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let byte = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrFindByte),
                        args: vec![text, byte],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::StrLine => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let index = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrLine),
                        args: vec![text, index],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::BufferAppend => {
                let buf = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let text = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::BufferAppend),
                        args: vec![buf, text],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::StrHash => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::StrHash),
                        args: vec![text],
                    },
                    Ty::U64,
                    span,
                ));
            }
            Intrinsic::HashBytes => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::HashBytes),
                        args: vec![text],
                    },
                    Ty::U64,
                    span,
                ));
            }
            Intrinsic::StrToUpper | Intrinsic::StrToLower | Intrinsic::StrTrim => {
                let text = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(intrinsic), args: vec![text] }, Ty::String, span));
            }
            Intrinsic::StrSubstring => {
                let text = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                let start = args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::I64))).unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let length = args.get(2).map(|arg| self.check_expr(arg, Some(&Ty::I64))).unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::StrSubstring), args: vec![text, start, length] }, Ty::String, span));
            }
            Intrinsic::StrReplace => {
                let text = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                let from = args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                let to = args.get(2).map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::StrReplace), args: vec![text, from, to] }, Ty::String, span));
            }
            Intrinsic::StrCopyTo => {
                let ptr = args.first().map(|arg| self.check_expr(arg, None)).unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let text = args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::StrCopyTo), args: vec![ptr, text] }, Ty::Void, span));
            }
            Intrinsic::StrConcat => {
                let a = args.first().map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                let b = args.get(1).map(|arg| self.check_expr(arg, Some(&Ty::String))).unwrap_or_else(|| HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span));
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::StrConcat), args: vec![a, b] }, Ty::String, span));
            }
            Intrinsic::UnameInfo => {
                return Some(HirExpr::new(HirExprKind::Call { target: CallTarget::Intrinsic(Intrinsic::UnameInfo), args: Vec::new() }, Ty::String, span));
            }
            Intrinsic::ParseI64 => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ParseI64),
                        args: vec![text],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::ParseF64 => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::ParseF64),
                        args: vec![text],
                    },
                    Ty::F64,
                    span,
                ));
            }
            Intrinsic::F64ToString => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::F64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Float { value: 0.0 }, Ty::F64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::F64ToString),
                        args: vec![value],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::I64ToString => {
                let value = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::I64ToString),
                        args: vec![value],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::Base64Encode | Intrinsic::Base64Decode | Intrinsic::HexEncode | Intrinsic::HexDecode | Intrinsic::UrlEncode | Intrinsic::UrlDecode => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![text],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::Sha256 | Intrinsic::Sha512 => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![text],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::HmacSha256 => {
                let key = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let data = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::HmacSha256),
                        args: vec![key, data],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::Compress | Intrinsic::Decompress => {
                let text = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![text],
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::HttpGet | Intrinsic::HttpPost => {
                let url = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                    .unwrap_or_else(|| {
                        HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                    });
                let body = if intrinsic == Intrinsic::HttpPost {
                    args.get(1)
                        .map(|arg| self.check_expr(arg, Some(&Ty::String)))
                        .unwrap_or_else(|| {
                            HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                        })
                } else {
                    HirExpr::new(HirExprKind::Str(String::new()), Ty::String, span)
                };
                let args = if intrinsic == Intrinsic::HttpPost {
                    vec![url, body]
                } else {
                    vec![url]
                };
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args,
                    },
                    Ty::String,
                    span,
                ));
            }
            Intrinsic::HttpServe => {
                let port = args
                    .first()
                    .map(|arg| self.check_expr(arg, Some(&Ty::I64)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Int { value: 0 }, Ty::I64, span));
                let handler = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::HttpServe),
                        args: vec![port, handler],
                    },
                    Ty::Void,
                    span,
                ));
            }
            Intrinsic::AllocBalance => {
                if !args.is_empty() {
                    self.error("T128", "`alloc_balance()` takes no arguments", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::AllocBalance),
                        args: Vec::new(),
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::TaskPoll => {
                if args.len() != 1 {
                    self.error("T128", "`task_poll` takes exactly one argument", span);
                    return Some(HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                }
                let value = self.check_expr(&args[0], None);
                let ty = self.resolve_ty(&value.ty);
                let valid = matches!(ty, Ty::Task(_))
                    || matches!(&ty, Ty::Ref { inner, .. } if matches!(inner.as_ref(), Ty::Task(_)));
                if !valid {
                    self.error(
                        "T128",
                        "`task_poll` expects a `Task<T>` or `&Task<T>`",
                        span,
                    );
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::TaskPoll),
                        args: vec![value],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::RcNew | Intrinsic::GcNew => {
                if args.len() != 1 || type_args.len() > 1 {
                    self.error(
                        "T128",
                        "`rc_new`/`gc_new` expects one value and at most one type argument",
                        span,
                    );
                    return Some(HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                }
                let explicit = type_args.first().map(|ty| self.resolve_type_ast(ty));
                let value = if let Some(expected) = &explicit {
                    self.check_expr(&args[0], Some(expected))
                } else {
                    self.check_expr(&args[0], None)
                };
                let inner = explicit.unwrap_or_else(|| self.resolve_ty(&value.ty));
                let ty = if intrinsic == Intrinsic::RcNew {
                    Ty::Rc(Box::new(inner))
                } else {
                    Ty::Gc(Box::new(inner))
                };
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![value],
                    },
                    ty,
                    span,
                ));
            }
            Intrinsic::RcClone | Intrinsic::RcGet | Intrinsic::RcCount | Intrinsic::GcGet => {
                if args.len() != 1 || type_args.len() > 1 {
                    self.error(
                        "T128",
                        "smart-pointer intrinsic expects one smart-pointer reference",
                        span,
                    );
                    return Some(HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                }
                let value = self.check_expr(&args[0], None);
                let value_ty = self.resolve_ty(&value.ty);
                let inner_ty = match &value_ty {
                    Ty::Ref { inner, .. } => match inner.as_ref() {
                        Ty::Rc(inner) if intrinsic != Intrinsic::GcGet => Some((**inner).clone()),
                        Ty::Gc(inner) if intrinsic == Intrinsic::GcGet => Some((**inner).clone()),
                        _ => None,
                    },
                    _ => None,
                };
                let Some(inner) = inner_ty else {
                    self.error(
                        "T128",
                        "smart-pointer intrinsic expects a matching `&Rc<T>` or `&Gc<T>`",
                        span,
                    );
                    return Some(HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                };
                let explicit = type_args.first().map(|ty| self.resolve_type_ast(ty));
                if let Some(expected) = &explicit {
                    self.unify(&inner, expected, span);
                }
                let result = match intrinsic {
                    Intrinsic::RcClone => Ty::Rc(Box::new(inner)),
                    Intrinsic::RcGet | Intrinsic::GcGet => Ty::Ref {
                        mutable: false,
                        lifetime: crate::ty::Lifetime::default(),
                        inner: Box::new(inner),
                    },
                    _ => Ty::I64,
                };
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![value],
                    },
                    result,
                    span,
                ));
            }
            Intrinsic::GcCollect
            | Intrinsic::GcCollectConcurrent
            | Intrinsic::GcLive
            | Intrinsic::GcMoves
            | Intrinsic::GcMarkers
            | Intrinsic::GcParallelCollections => {
                if !args.is_empty() {
                    self.error("T128", "GC intrinsic takes no arguments", span);
                }
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: Vec::new(),
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::GcStress => {
                if args.len() != 2 {
                    self.error(
                        "T128",
                        "`gc_stress` takes thread and iteration counts",
                        span,
                    );
                    return Some(HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                }
                let threads = self.check_expr(&args[0], Some(&Ty::I64));
                let iterations = self.check_expr(&args[1], Some(&Ty::I64));
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::GcStress),
                        args: vec![threads, iterations],
                    },
                    Ty::I64,
                    span,
                ));
            }
            Intrinsic::Min | Intrinsic::Max => {
                let left = args
                    .first()
                    .map(|arg| self.check_expr(arg, None))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let right = args
                    .get(1)
                    .map(|arg| self.check_expr(arg, Some(&left.ty)))
                    .unwrap_or_else(|| HirExpr::new(HirExprKind::Unit, Ty::Error, span));
                let ty = self.resolve_ty(&left.ty);
                self.unify(&left.ty, &right.ty, span);
                return Some(HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(intrinsic),
                        args: vec![left, right],
                    },
                    ty,
                    span,
                ));
            }
        };
        let mut values = Vec::new();
        for arg in args {
            values.push(self.check_expr(arg, None));
        }
        Some(HirExpr::new(
            HirExprKind::Call {
                target: CallTarget::Intrinsic(intrinsic),
                args: values,
            },
            result,
            span,
        ))
    }

    fn check_static_trait_call(
        &mut self,
        trait_id: &str,
        method_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let Some(trait_def) = self.ctx.hir.traits.get(trait_id).cloned() else {
            self.error("T088", format!("unknown trait `{trait_id}`"), span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        let Some((method_index, method)) = trait_def
            .methods
            .iter()
            .enumerate()
            .find(|(_, method)| method.name == method_name)
        else {
            self.error(
                "T089",
                format!("trait `{}` has no method `{method_name}`", trait_def.name),
                span,
            );
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        if args.is_empty() {
            self.error("T090", "trait method call needs a receiver argument", span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        }
        if args.len() != method.params.len() {
            self.error(
                "T091",
                format!(
                    "method `{method_name}` expects {} argument(s), found {}",
                    method.params.len(),
                    args.len()
                ),
                span,
            );
        }
        let first = self.check_expr(&args[0], None);
        let first_ty = self.resolve_ty(&first.ty);
        let (self_ty, receiver_is_ref) = match (&first_ty, method.params.first()) {
            (Ty::Ref { inner, .. }, Some(Ty::Ref { .. })) => ((**inner).clone(), true),
            (other, _) => (other.clone(), false),
        };
        let mut subst = Subst::default();
        subst.types.insert("Self".into(), self_ty.clone());
        if let Ty::Dyn(traits) = &first_ty {
            if let Some(dynamic_trait) = traits
                .iter()
                .find(|dynamic_trait| dynamic_trait.trait_id == trait_id)
            {
                for (generic, lifetime) in trait_def
                    .generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                    .zip(&dynamic_trait.lifetimes)
                {
                    subst.lifetimes.insert(
                        generic.name.clone(),
                        lifetime.name().map(str::to_string).unwrap_or_default(),
                    );
                }
                return self.finish_trait_method_call(
                    &trait_def,
                    method_index,
                    method,
                    &subst,
                    first,
                    &args[1..],
                    expected,
                    span,
                );
            }
        }
        if let Ty::Param(name) = &self_ty {
            if self.generic_has_bound(name, trait_id) {
                return self.finish_trait_method_call(
                    &trait_def,
                    method_index,
                    method,
                    &subst,
                    first,
                    &args[1..],
                    expected,
                    span,
                );
            }
        }
        if let Some((implementation, impl_subst)) = self.ctx.hir.find_impl(trait_id, &self_ty) {
            if let Some(id) = implementation.methods.get(method_name).cloned() {
                let mut pre = impl_subst;
                pre.types.insert("Self".into(), self_ty.clone());
                let mut all_args = vec![first];
                for (arg, param) in args[1..].iter().zip(method.params.iter().skip(1)) {
                    let expected_param = param.substitute(&pre);
                    all_args.push(self.check_expr(arg, Some(&expected_param)));
                }
                let _ = receiver_is_ref;
                return self.call_function_hir(
                    &id,
                    &pre.types,
                    &BTreeMap::new(),
                    &[],
                    &[],
                    all_args,
                    expected,
                    span,
                );
            }
        }
        self.error(
            "T092",
            format!(
                "no implementation of trait `{}` for `{self_ty}`",
                trait_def.name
            ),
            span,
        );
        HirExpr::new(HirExprKind::Unit, Ty::Error, span)
    }

    fn finish_trait_method_call(
        &mut self,
        trait_def: &HirTrait,
        method_index: usize,
        method: &HirTraitMethod,
        subst: &Subst,
        receiver: HirExpr,
        rest: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let receiver_ty = self.resolve_ty(&receiver.ty);
        let is_dyn = matches!(receiver_ty, Ty::Dyn(_));
        let mut subst = subst.clone();
        if let Some(Ty::Param(base)) = subst.types.get("Self").cloned() {
            for trait_id in trait_closure(&self.ctx.hir, &trait_def.id) {
                let Some(definition) = self.ctx.hir.traits.get(&trait_id) else {
                    continue;
                };
                for associated in definition.associated_types.keys() {
                    subst
                        .types
                        .entry(format!("Self.{associated}"))
                        .or_insert_with(|| Ty::Param(format!("{base}.{associated}")));
                }
            }
        }
        let params = method
            .params
            .iter()
            .map(|ty| ty.substitute(&subst))
            .collect::<Vec<_>>();
        let ret = method.ret.substitute(&subst);
        if ret.contains_param() || (is_dyn && params.iter().skip(1).any(Ty::contains_param)) {
            self.error(
                "T093",
                "trait methods using `Self` or associated types in their signature are not supported by dynamic dispatch",
                span,
            );
        }
        let mut args = Vec::new();
        // The receiver is included as args[0] for dynamic calls; codegen strips
        // it and passes the data pointer as the hidden receiver.
        if is_dyn {
            args.push(receiver);
        } else {
            args.push(self.coerce(receiver, &params[0], span));
        }
        for (arg, expected_param) in rest.iter().zip(params.iter().skip(1)) {
            args.push(self.check_expr(arg, Some(expected_param)));
        }
        let target = if is_dyn {
            CallTarget::Dynamic {
                trait_id: trait_def.id.clone(),
                method: method_index,
            }
        } else {
            CallTarget::TraitMethod {
                trait_id: trait_def.id.clone(),
                method: method_index,
                self_ty: params
                    .first()
                    .map(|param| match param {
                        Ty::Ref { inner, .. } => (**inner).clone(),
                        other => other.clone(),
                    })
                    .unwrap_or(Ty::Error),
            }
        };
        let mut hir = HirExpr::new(HirExprKind::Call { target, args }, ret, span);
        if let Some(expected) = expected {
            hir = self.coerce(hir, expected, span);
        }
        hir
    }

    fn check_method_call(
        &mut self,
        receiver: HirExpr,
        method_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let receiver_ty = self.resolve_ty(&receiver.ty);
        if let Ty::Dyn(traits) = &receiver_ty {
            for dynamic_trait in traits {
                let trait_id = &dynamic_trait.trait_id;
                let Some(trait_def) = self.ctx.hir.traits.get(trait_id).cloned() else {
                    continue;
                };
                if let Some((method_index, method)) = trait_def
                    .methods
                    .iter()
                    .enumerate()
                    .find(|(_, method)| method.name == method_name)
                {
                    let mut subst = Subst::default();
                    subst.types.insert("Self".into(), receiver_ty.clone());
                    for (generic, lifetime) in trait_def
                        .generics
                        .iter()
                        .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                        .zip(&dynamic_trait.lifetimes)
                    {
                        subst.lifetimes.insert(
                            generic.name.clone(),
                            lifetime.name().map(str::to_string).unwrap_or_default(),
                        );
                    }
                    for (generic, arg) in trait_def
                        .generics
                        .iter()
                        .filter(|generic| {
                            generic.name != "Self"
                                && matches!(
                                    generic.kind,
                                    GenericKind::Type | GenericKind::Constructor(_)
                                )
                        })
                        .zip(&dynamic_trait.args)
                    {
                        subst.types.insert(generic.name.clone(), arg.clone());
                    }
                    return self.finish_trait_method_call(
                        &trait_def,
                        method_index,
                        method,
                        &subst,
                        receiver,
                        args,
                        expected,
                        span,
                    );
                }
            }
        }

        if let Ty::Task(inner) = &receiver_ty {
            if method_name == "cancel" {
                if !args.is_empty() {
                    self.error("T123", "`Task.cancel()` takes no arguments", span);
                }
                let reference = HirExpr::new(
                    HirExprKind::Borrow {
                        mutable: false,
                        expr: Box::new(receiver),
                    },
                    Ty::Ref {
                        mutable: false,
                        lifetime: crate::ty::Lifetime::default(),
                        inner: Box::new(Ty::Task(inner.clone())),
                    },
                    span,
                );
                return HirExpr::new(
                    HirExprKind::Call {
                        target: CallTarget::Intrinsic(Intrinsic::TaskCancel),
                        args: vec![reference],
                    },
                    Ty::Void,
                    span,
                );
            }
        }
        let (base_ty, receiver_already_ref) = match &receiver_ty {
            Ty::Ref { inner, .. } => ((**inner).clone(), true),
            _ => (receiver_ty.clone(), false),
        };

        // A generic type parameter can only call methods from its bounds.
        if let Ty::Param(name) = &base_ty {
            let direct_bounds = if name.contains('.') {
                self.projection_bounds(name)
                    .into_iter()
                    .map(|id| (id, Vec::new()))
                    .collect::<Vec<_>>()
            } else {
                self.info
                    .generics
                    .iter()
                    .find(|generic| &generic.name == name)
                    .map(|generic| {
                        generic
                            .bounds
                            .iter()
                            .enumerate()
                            .map(|(index, bound)| {
                                (
                                    bound.clone(),
                                    generic
                                        .bound_lifetimes
                                        .get(index)
                                        .cloned()
                                        .unwrap_or_default(),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            };
            let mut bounds = Vec::new();
            for (bound, lifetimes) in direct_bounds {
                for id in trait_closure(&self.ctx.hir, &bound) {
                    if !bounds
                        .iter()
                        .any(|(existing, _): &(TraitId, Vec<_>)| existing == &id)
                    {
                        let lifetimes = if id == bound {
                            lifetimes.clone()
                        } else {
                            Vec::new()
                        };
                        bounds.push((id, lifetimes));
                    }
                }
            }
            for (trait_id, bound_lifetimes) in bounds {
                let Some(trait_def) = self.ctx.hir.traits.get(&trait_id).cloned() else {
                    continue;
                };
                if let Some((method_index, method)) = trait_def
                    .methods
                    .iter()
                    .enumerate()
                    .find(|(_, method)| method.name == method_name)
                {
                    let mut subst = Subst::default();
                    subst.types.insert("Self".into(), base_ty.clone());
                    for (generic, lifetime) in trait_def
                        .generics
                        .iter()
                        .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
                        .zip(&bound_lifetimes)
                    {
                        subst.lifetimes.insert(
                            generic.name.clone(),
                            lifetime.name().map(str::to_string).unwrap_or_default(),
                        );
                    }
                    if let Ty::Param(base) = &base_ty {
                        for closure_id in trait_closure(&self.ctx.hir, &trait_id) {
                            let Some(definition) = self.ctx.hir.traits.get(&closure_id) else {
                                continue;
                            };
                            for associated in definition.associated_types.keys() {
                                subst
                                    .types
                                    .entry(format!("Self.{associated}"))
                                    .or_insert_with(|| Ty::Param(format!("{base}.{associated}")));
                            }
                        }
                    }
                    let params = method
                        .params
                        .iter()
                        .map(|ty| ty.substitute(&subst))
                        .collect::<Vec<_>>();
                    let ret = method.ret.substitute(&subst);
                    let receiver_arg = if receiver_already_ref {
                        self.coerce(receiver, &params[0], span)
                    } else if let Some(Ty::Ref { mutable, inner, .. }) = params.first() {
                        let borrowed = HirExpr::new(
                            HirExprKind::Borrow {
                                mutable: *mutable,
                                expr: Box::new(receiver),
                            },
                            Ty::Ref {
                                mutable: *mutable,
                                lifetime: crate::ty::Lifetime::default(),
                                inner: inner.clone(),
                            },
                            span,
                        );
                        self.coerce(borrowed, &params[0], span)
                    } else {
                        self.coerce(receiver, &params[0], span)
                    };
                    let mut all_args = vec![receiver_arg];
                    for (arg, expected_param) in args.iter().zip(params.iter().skip(1)) {
                        all_args.push(self.check_expr(arg, Some(expected_param)));
                    }
                    return HirExpr::new(
                        HirExprKind::Call {
                            target: CallTarget::TraitMethod {
                                trait_id: trait_id.clone(),
                                method: method_index,
                                self_ty: base_ty.clone(),
                            },
                            args: all_args,
                        },
                        ret,
                        span,
                    );
                }
            }
        }

        // Inherent or trait impl method lookup.
        let mut found: Option<(FunctionId, Subst)> = None;
        if let Some((implementation, subst)) = self
            .ctx
            .hir
            .find_inherent_method_impl(method_name, &base_ty)
        {
            if let Some(id) = implementation.methods.get(method_name) {
                found = Some((id.clone(), subst));
            }
        }
        if found.is_none() {
            if let Some((implementation, subst)) =
                self.ctx.hir.find_method_impl(method_name, &base_ty)
            {
                if implementation.trait_id.is_some() {
                    found = Some((implementation.methods[method_name].clone(), subst));
                }
            }
        }
        let Some((function_id, pre_subst)) = found else {
            self.error(
                "T095",
                format!("type `{base_ty}` has no method `{method_name}`"),
                span,
            );
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };

        let Some(function) = self.ctx.hir.functions.get(&function_id).cloned() else {
            self.error("T096", format!("unknown method `{function_id}`"), span);
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        let first_param = function
            .params
            .first()
            .map(|param| param.ty.substitute(&pre_subst));
        let receiver_arg = match first_param {
            Some(Ty::Ref { mutable, inner, .. }) => {
                let inner = self.resolve_ty(&inner);
                let recv_ty = self.resolve_ty(&receiver.ty);
                if let Ty::Ref {
                    inner: recv_inner, ..
                } = &recv_ty
                {
                    if self.resolve_ty(recv_inner) == inner {
                        self.coerce(
                            receiver,
                            &Ty::Ref {
                                mutable,
                                lifetime: crate::ty::Lifetime::default(),
                                inner: Box::new(inner),
                            },
                            span,
                        )
                    } else {
                        self.error("T097", "receiver type mismatch", span);
                        receiver
                    }
                } else if recv_ty == inner {
                    let borrowed = HirExpr::new(
                        HirExprKind::Borrow {
                            mutable,
                            expr: Box::new(receiver),
                        },
                        Ty::Ref {
                            mutable,
                            lifetime: crate::ty::Lifetime::default(),
                            inner: Box::new(inner.clone()),
                        },
                        span,
                    );
                    borrowed
                } else {
                    self.coerce(
                        receiver,
                        &Ty::Ref {
                            mutable,
                            lifetime: crate::ty::Lifetime::default(),
                            inner: Box::new(inner),
                        },
                        span,
                    )
                }
            }
            Some(param) => self.coerce(receiver, &param, span),
            None => {
                self.error("T098", "method has no receiver parameter", span);
                receiver
            }
        };
        let mut all_args = vec![receiver_arg];
        for (arg, param) in args.iter().zip(function.params.iter().skip(1)) {
            let expected_param = param.ty.substitute(&pre_subst);
            all_args.push(self.check_expr(arg, Some(&expected_param)));
        }
        if args.len() + 1 != function.params.len() {
            self.error(
                "T099",
                format!(
                    "method `{method_name}` expects {} argument(s), found {}",
                    function.params.len().saturating_sub(1),
                    args.len()
                ),
                span,
            );
        }
        let _ = receiver_already_ref;
        self.call_function_hir(
            &function_id,
            &pre_subst.types,
            &BTreeMap::new(),
            &[],
            &[],
            all_args,
            expected,
            span,
        )
    }

    fn check_associated_call(
        &mut self,
        type_ty: &Ty,
        method_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let (implementation, subst) = self
            .ctx
            .hir
            .find_inherent_method_impl(method_name, type_ty)
            .map(|(implementation, subst)| (implementation.clone(), subst))
            .unwrap_or_else(|| {
                // Fall back to the deterministic maximal trait impl with a
                // matching associated method.
                if let Some((implementation, subst)) =
                    self.ctx.hir.find_method_impl(method_name, type_ty)
                {
                    if implementation.trait_id.is_some() {
                        return (implementation.clone(), subst);
                    }
                }
                (
                    HirImpl {
                        trait_id: None,
                        trait_lifetimes: Vec::new(),
                        trait_args: Vec::new(),
                        self_ty: type_ty.clone(),
                        generics: Vec::new(),
                        associated_types: BTreeMap::new(),
                        methods: BTreeMap::new(),
                        module: self.module().to_string(),
                        span,
                    },
                    Subst::default(),
                )
            });
        let Some(id) = implementation.methods.get(method_name).cloned() else {
            self.error(
                "T100",
                format!("type `{type_ty}` has no associated function `{method_name}`"),
                span,
            );
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        self.call_function(
            &id,
            &subst.types,
            &BTreeMap::new(),
            &[],
            &[],
            args,
            expected,
            span,
        )
    }

    fn call_function(
        &mut self,
        id: &FunctionId,
        pre_subst: &BTreeMap<String, Ty>,
        pre_consts: &BTreeMap<String, u64>,
        explicit_type_args: &[Type],
        explicit_const_args: &[u64],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let Some((function, subst, type_generics, const_generics, param_types)) = self
            .prepare_call(
                id,
                pre_subst,
                pre_consts,
                explicit_type_args,
                explicit_const_args,
                span,
            )
        else {
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        if param_types.len() != args.len() {
            self.error(
                "T103",
                format!(
                    "function `{}` expects {} argument(s), found {}",
                    function.name,
                    param_types.len(),
                    args.len()
                ),
                span,
            );
        }
        let mut hir_args = Vec::new();
        for (arg, expected_param) in args.iter().zip(&param_types) {
            let hir = self.check_expr(arg, Some(expected_param));
            hir_args.push(hir);
        }
        self.finish_call(
            function,
            subst,
            type_generics,
            const_generics,
            param_types,
            hir_args,
            expected,
            span,
        )
    }

    fn call_function_hir(
        &mut self,
        id: &FunctionId,
        pre_subst: &BTreeMap<String, Ty>,
        pre_consts: &BTreeMap<String, u64>,
        explicit_type_args: &[Type],
        explicit_const_args: &[u64],
        hir_args: Vec<HirExpr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        let Some((function, subst, type_generics, const_generics, param_types)) = self
            .prepare_call(
                id,
                pre_subst,
                pre_consts,
                explicit_type_args,
                explicit_const_args,
                span,
            )
        else {
            return HirExpr::new(HirExprKind::Unit, Ty::Error, span);
        };
        self.finish_call(
            function,
            subst,
            type_generics,
            const_generics,
            param_types,
            hir_args,
            expected,
            span,
        )
    }

    fn prepare_call(
        &mut self,
        id: &FunctionId,
        pre_subst: &BTreeMap<String, Ty>,
        pre_consts: &BTreeMap<String, u64>,
        explicit_type_args: &[Type],
        explicit_const_args: &[u64],
        span: Span,
    ) -> Option<(HirFunction, Subst, Vec<String>, Vec<String>, Vec<Ty>)> {
        let Some(function) = self.ctx.hir.functions.get(id).cloned() else {
            self.error("T101", format!("unknown function `{id}`"), span);
            return None;
        };
        let mut subst = Subst::default();
        for (name, ty) in pre_subst {
            subst.types.insert(name.clone(), ty.clone());
        }
        for (name, value) in pre_consts {
            subst.consts.insert(name.clone(), *value);
        }
        let mut type_generics = Vec::new();
        let mut type_generic_kinds = Vec::new();
        for generic in &function.generics {
            if matches!(
                generic.kind,
                GenericKind::Type | GenericKind::Constructor(_)
            ) && !subst.types.contains_key(&generic.name)
            {
                type_generics.push(generic.name.clone());
                type_generic_kinds.push(generic.kind.clone());
            }
        }
        let generic_names = function
            .generics
            .iter()
            .map(|generic| generic.name.clone())
            .collect::<Vec<_>>();
        let mut explicit = Vec::new();
        for (index, ty) in explicit_type_args.iter().enumerate() {
            match type_generic_kinds.get(index) {
                Some(GenericKind::Constructor(arity)) => {
                    let module = self.module().to_string();
                    match self
                        .ctx
                        .resolve_constructor_type(&module, ty, &generic_names)
                    {
                        Ok(Ty::Ctor { arity: actual, .. }) if actual == *arity => {
                            explicit.push(
                                self.ctx
                                    .resolve_constructor_type(&module, ty, &generic_names)
                                    .unwrap_or(Ty::Error),
                            );
                        }
                        Ok(_) => {
                            self.error(
                                "T129",
                                "type-constructor argument has the wrong kind",
                                ty.span,
                            );
                            explicit.push(Ty::Error);
                        }
                        Err(diagnostic) => {
                            self.ctx.diagnostics.push(diagnostic);
                            explicit.push(Ty::Error);
                        }
                    }
                }
                _ => explicit.push(self.resolve_type_ast(ty)),
            }
        }
        if !explicit.is_empty() && explicit.len() != type_generics.len() {
            self.error(
                "T102",
                format!(
                    "function `{}` expects {} type argument(s), found {}",
                    function.name,
                    type_generics.len(),
                    explicit.len()
                ),
                span,
            );
        }
        for (index, name) in type_generics.iter().enumerate() {
            let ty = explicit
                .get(index)
                .cloned()
                .unwrap_or_else(|| self.inference.fresh());
            subst.types.insert(name.clone(), ty);
        }
        let mut const_generics = Vec::new();
        for generic in &function.generics {
            if let GenericKind::Const(_) = generic.kind {
                if !subst.consts.contains_key(&generic.name) {
                    const_generics.push(generic.name.clone());
                }
            }
        }
        if !explicit_const_args.is_empty() {
            if explicit_const_args.len() != const_generics.len() {
                self.error(
                    "T102",
                    format!(
                        "function `{}` expects {} const argument(s), found {}",
                        function.name,
                        const_generics.len(),
                        explicit_const_args.len()
                    ),
                    span,
                );
            }
            for (name, value) in const_generics.iter().zip(explicit_const_args) {
                subst.consts.insert(name.clone(), *value);
            }
        }
        crate::hir::add_associated_type_subst(&self.ctx.hir, &function, &mut subst);
        let param_types = function
            .params
            .iter()
            .map(|param| param.ty.substitute(&subst))
            .collect::<Vec<_>>();
        Some((function, subst, type_generics, const_generics, param_types))
    }

    fn check_where_value_constraints(&mut self, function: &HirFunction, subst: &Subst) {
        for (index, constraint) in function.value_constraints.iter().enumerate() {
            match eval_where_expr(constraint, &subst.consts) {
                Some(value) if value != 0 => {}
                Some(_) => self.error(
                    "T130",
                    format!(
                        "where constraint #{} of `{}` is not satisfied",
                        index + 1,
                        function.name
                    ),
                    constraint.span,
                ),
                None => self.error(
                    "T130",
                    format!(
                        "cannot statically evaluate where constraint #{} of `{}`",
                        index + 1,
                        function.name
                    ),
                    constraint.span,
                ),
            }
        }
    }

    fn finish_call(
        &mut self,
        function: HirFunction,
        mut subst: Subst,
        _type_generics: Vec<String>,
        const_generics: Vec<String>,
        param_types: Vec<Ty>,
        hir_args: Vec<HirExpr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> HirExpr {
        if param_types.len() != hir_args.len() {
            self.error(
                "T103",
                format!(
                    "function `{}` expects {} argument(s), found {}",
                    function.name,
                    param_types.len(),
                    hir_args.len()
                ),
                span,
            );
        }
        for (arg, expected_param) in hir_args.iter().zip(&param_types) {
            self.unify_template(expected_param, &arg.ty, &mut subst.consts, arg.span);
        }
        subst.types = subst
            .types
            .iter()
            .map(|(name, ty)| (name.clone(), self.inference.resolve(ty)))
            .collect();
        crate::hir::add_associated_type_subst(&self.ctx.hir, &function, &mut subst);
        let mut ret = function.ret.substitute(&subst);
        if let Some(expected) = expected {
            self.unify_template(expected, &ret, &mut subst.consts, span);
        }
        ret = self.inference.resolve(&ret);
        if ret.contains_infer() {
            self.error(
                "T104",
                format!("cannot infer all type arguments of `{}`", function.name),
                span,
            );
            ret = Ty::Error;
        }
        for name in &const_generics {
            if !subst.consts.contains_key(name) {
                self.error(
                    "T105",
                    format!("cannot infer const generic parameter `{name}`"),
                    span,
                );
                subst.consts.insert(name.clone(), 0);
            }
        }
        self.check_where_value_constraints(&function, &subst);
        let resolved_types = subst
            .types
            .iter()
            .map(|(name, ty)| (name.clone(), self.inference.resolve(ty)))
            .collect::<BTreeMap<_, _>>();
        subst.types = resolved_types;
        self.check_lifetime_bounds(&function, &subst, &param_types, &hir_args, span);
        for generic in &function.generics {
            if let GenericKind::Type = generic.kind {
                if let Some(ty) = subst.types.get(&generic.name) {
                    for bound in &generic.bounds {
                        self.ensure_bound(ty, bound, span);
                    }
                }
            }
        }
        let type_args = function
            .generics
            .iter()
            .filter(|generic| {
                matches!(
                    generic.kind,
                    GenericKind::Type | GenericKind::Constructor(_)
                )
            })
            .filter_map(|generic| subst.types.get(&generic.name).cloned())
            .collect::<Vec<_>>();
        let const_args = function
            .generics
            .iter()
            .filter(|generic| matches!(generic.kind, GenericKind::Const(_)))
            .filter_map(|generic| subst.consts.get(&generic.name).copied())
            .collect::<Vec<_>>();
        if function.monomorphization_abi
            && !function.erased_generic
            && function.abi.is_none()
            && (!type_args.is_empty() || !const_args.is_empty())
        {
            let suffix = crate::hir::instantiation_suffix(&type_args, &const_args);
            if !function
                .monomorphizations
                .iter()
                .any(|available| available == &suffix)
            {
                self.error(
                    "B131",
                    format!(
                        "binary generic function `{}` does not export monomorphization `{suffix}`",
                        function.name
                    ),
                    span,
                );
            }
        }
        if function.is_unsafe && self.unsafe_depth == 0 {
            self.error(
                "T106",
                format!(
                    "call to unsafe function `{}` requires `unsafe`",
                    function.name
                ),
                span,
            );
        }
        if function.abi.is_some() && self.unsafe_depth == 0 {
            self.error(
                "T107",
                format!("FFI call to `{}` requires `unsafe`", function.name),
                span,
            );
        }
        let ret = if function.is_async {
            Ty::Task(Box::new(ret))
        } else {
            ret
        };
        let mut hir = HirExpr::new(
            HirExprKind::Call {
                target: CallTarget::Function {
                    id: function.id.clone(),
                    type_args,
                    const_args,
                },
                args: hir_args,
            },
            ret,
            span,
        );
        if let Some(expected) = expected {
            hir = self.coerce(hir, expected, span);
        }
        hir
    }

    fn unify_template(
        &mut self,
        expected: &Ty,
        actual: &Ty,
        consts: &mut BTreeMap<String, u64>,
        span: Span,
    ) {
        let expected = self.inference.resolve(expected);
        let actual = self.inference.resolve(actual);
        match (&expected, &actual) {
            (Ty::Array(e_elem, ArraySize::Param(name)), Ty::Array(a_elem, ArraySize::Const(n))) => {
                consts.entry(name.clone()).or_insert(*n);
                self.unify_template(e_elem, a_elem, consts, span);
            }
            (Ty::Array(e_elem, e_len), Ty::Array(a_elem, a_len)) if e_len == a_len => {
                self.unify_template(e_elem, a_elem, consts, span);
            }
            (Ty::Struct(a), Ty::Struct(b)) if a.module == b.module && a.name == b.name => {
                for (a, b) in a.args.iter().zip(&b.args) {
                    self.unify_template(a, b, consts, span);
                }
            }
            (Ty::Enum(a), Ty::Enum(b)) if a.module == b.module && a.name == b.name => {
                for (a, b) in a.args.iter().zip(&b.args) {
                    self.unify_template(a, b, consts, span);
                }
            }
            (Ty::Slice(a), Ty::Slice(b))
            | (Ty::Ptr(a), Ty::Ptr(b))
            | (Ty::Task(a), Ty::Task(b)) => self.unify_template(a, b, consts, span),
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
            ) if a_mut == b_mut => self.unify_template(a_inner, b_inner, consts, span),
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
                    self.unify_template(a, b, consts, span);
                }
                self.unify_template(a_ret, b_ret, consts, span);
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
                for (a, b) in a_params.iter().zip(b_params) {
                    self.unify_template(a, b, consts, span);
                }
                self.unify_template(a_ret, b_ret, consts, span);
            }
            _ => {
                self.unify(&expected, &actual, span);
            }
        }
    }

    fn validate_type_kinds(&mut self, ty: &Ty, span: Span) {
        let mut errors = Vec::new();
        check_type_kinds(ty, &self.info.generics, &mut errors, 0);
        for message in errors {
            self.error("T129", message, span);
        }
    }

    fn validate_type_lifetime_bounds(&mut self, ty: &Ty, span: Span) {
        let relations = lifetime_relations(&self.info.generics);
        self.validate_type_lifetime_bounds_with(ty, span, &relations);
    }

    fn validate_type_lifetime_bounds_with(
        &mut self,
        ty: &Ty,
        span: Span,
        relations: &BTreeMap<String, BTreeSet<String>>,
    ) {
        match ty {
            Ty::Struct(path) | Ty::Enum(path) => {
                let id = format!("{}::{}", path.module, path.name);
                let generics = match ty {
                    Ty::Struct(_) => self
                        .ctx
                        .hir
                        .structs
                        .get(&id)
                        .map(|definition| definition.generics.clone()),
                    Ty::Enum(_) => self
                        .ctx
                        .hir
                        .enums
                        .get(&id)
                        .map(|definition| definition.generics.clone()),
                    _ => None,
                };
                if let Some(generics) = generics {
                    let mut lifetime_map = BTreeMap::new();
                    let mut type_map = BTreeMap::new();
                    let mut lifetime_index = 0;
                    let mut type_index = 0;
                    for generic in &generics {
                        match generic.kind {
                            GenericKind::Lifetime => {
                                if let Some(lifetime) = path.lifetimes.get(lifetime_index) {
                                    if let Some(name) = lifetime.name() {
                                        lifetime_map.insert(generic.name.clone(), name.to_string());
                                    }
                                }
                                lifetime_index += 1;
                            }
                            _ => {
                                if let Some(argument) = path.args.get(type_index) {
                                    type_map.insert(generic.name.clone(), argument.clone());
                                }
                                type_index += 1;
                            }
                        }
                    }
                    for generic in &generics {
                        if generic.lifetime_bounds.is_empty() {
                            continue;
                        }
                        let actual = match generic.kind {
                            GenericKind::Type => type_map.get(&generic.name).cloned(),
                            GenericKind::Lifetime => {
                                lifetime_map.get(&generic.name).map(|name| Ty::Ref {
                                    mutable: false,
                                    lifetime: Lifetime::named(name),
                                    inner: Box::new(Ty::Void),
                                })
                            }
                            _ => None,
                        };
                        let Some(actual) = actual else {
                            continue;
                        };
                        for required in &generic.lifetime_bounds {
                            if required == "static" {
                                if !type_lifetimes_outlive(&actual, "static", relations) {
                                    self.error(
                                        "B015",
                                        format!(
                                            "type argument `{}` = `{actual}` does not satisfy lifetime bound `'static`",
                                            generic.name
                                        ),
                                        span,
                                    );
                                }
                                continue;
                            }
                            let Some(actual_lifetime) = lifetime_map.get(required) else {
                                continue;
                            };
                            if !type_lifetimes_outlive(&actual, actual_lifetime, relations) {
                                self.error(
                                    "B015",
                                    format!(
                                        "type argument `{}` = `{actual}` does not satisfy lifetime bound `'{required}`",
                                        generic.name
                                    ),
                                    span,
                                );
                            }
                        }
                    }
                }
                for argument in &path.args {
                    self.validate_type_lifetime_bounds_with(argument, span, relations);
                }
            }
            Ty::Array(element, _)
            | Ty::Slice(element)
            | Ty::Ptr(element)
            | Ty::Task(element)
            | Ty::Range(element) => {
                self.validate_type_lifetime_bounds_with(element, span, relations)
            }
            Ty::Ref { inner, .. } => {
                self.validate_type_lifetime_bounds_with(inner, span, relations)
            }
            Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
                for parameter in params {
                    self.validate_type_lifetime_bounds_with(parameter, span, relations);
                }
                self.validate_type_lifetime_bounds_with(ret, span, relations);
            }
            _ => {}
        }
    }

    fn check_lifetime_bounds(
        &mut self,
        function: &HirFunction,
        subst: &Subst,
        param_types: &[Ty],
        hir_args: &[HirExpr],
        span: Span,
    ) {
        if !function
            .generics
            .iter()
            .any(|generic| !generic.lifetime_bounds.is_empty())
        {
            return;
        }
        let mut mapping = BTreeMap::new();
        for (parameter, argument) in param_types.iter().zip(hir_args) {
            collect_lifetime_mapping(parameter, &argument.ty, &mut mapping);
        }
        let relations = lifetime_relations(&self.info.generics);
        for generic in &function.generics {
            if generic.lifetime_bounds.is_empty() {
                continue;
            }
            let actual = match generic.kind {
                GenericKind::Type => subst.types.get(&generic.name).cloned(),
                _ => None,
            };
            let Some(actual) = actual else {
                continue;
            };
            for required in &generic.lifetime_bounds {
                if required == "static" {
                    if !type_lifetimes_outlive(&actual, "static", &relations) {
                        self.error(
                            "B015",
                            format!(
                                "type argument `{}` = `{actual}` does not satisfy lifetime bound `'static`",
                                generic.name
                            ),
                            span,
                        );
                    }
                    continue;
                }
                let Some(actual_lifetimes) = mapping.get(required) else {
                    // An unconstrained callee lifetime can be shortened by the
                    // caller, so the bound is trivially satisfiable.
                    continue;
                };
                for actual_lifetime in actual_lifetimes {
                    if !type_lifetimes_outlive(&actual, actual_lifetime, &relations) {
                        self.error(
                            "B015",
                            format!(
                                "type argument `{}` = `{actual}` does not satisfy lifetime bound `'{required}`",
                                generic.name
                            ),
                            span,
                        );
                        break;
                    }
                }
            }
        }
    }

    fn ensure_bound(&mut self, ty: &Ty, trait_id: &str, span: Span) {
        let ty = self.resolve_ty(ty);
        match &ty {
            Ty::Param(name) => {
                if !self.generic_has_bound(name, trait_id) {
                    self.error(
                        "T108",
                        format!("type parameter `{name}` does not satisfy bound `{trait_id}`"),
                        span,
                    );
                }
            }
            Ty::Dyn(traits) => {
                if !traits.iter().any(|dynamic_trait| {
                    dynamic_trait.trait_id == trait_id
                        || trait_extends(&self.ctx.hir, &dynamic_trait.trait_id, trait_id)
                }) {
                    self.error(
                        "T109",
                        format!("`dyn {ty}` does not implement `{trait_id}`"),
                        span,
                    );
                }
            }
            Ty::Error => {}
            _ => {
                if self.ctx.hir.find_impl(trait_id, &ty).is_none() {
                    self.error(
                        "T110",
                        format!("`{ty}` does not implement trait `{trait_id}`"),
                        span,
                    );
                }
            }
        }
    }

    fn generic_has_bound(&self, name: &str, trait_id: &str) -> bool {
        if name.contains('.') {
            return self.projection_has_bound(name, trait_id);
        }
        self.info
            .generics
            .iter()
            .find(|generic| generic.name == name)
            .map(|generic| {
                generic
                    .bounds
                    .iter()
                    .any(|bound| bound == trait_id || trait_extends(&self.ctx.hir, bound, trait_id))
            })
            .unwrap_or(false)
    }

    /// Resolve the trait bounds attached to an associated-type projection such
    /// as `T.Item`. The bounds come from the declaration of `Item` on every
    /// trait in `T`'s bound closure.
    fn projection_bounds(&self, name: &str) -> Vec<TraitId> {
        let Some((base, associated)) = name.split_once('.') else {
            return Vec::new();
        };
        let Some(generic) = self
            .info
            .generics
            .iter()
            .find(|generic| generic.name == base)
        else {
            return Vec::new();
        };
        let mut bounds = Vec::new();
        for bound in &generic.bounds {
            for trait_id in trait_closure(&self.ctx.hir, bound) {
                let Some(trait_def) = self.ctx.hir.traits.get(&trait_id) else {
                    continue;
                };
                let Some(associated_bounds) = trait_def.associated_types.get(associated) else {
                    continue;
                };
                for associated_bound in &associated_bounds.bounds {
                    for id in trait_closure(&self.ctx.hir, associated_bound) {
                        if !bounds.contains(&id) {
                            bounds.push(id);
                        }
                    }
                }
            }
        }
        bounds
    }

    fn projection_has_bound(&self, name: &str, trait_id: &str) -> bool {
        self.projection_bounds(name)
            .iter()
            .any(|bound| bound == trait_id || trait_extends(&self.ctx.hir, bound, trait_id))
    }

    fn resolve_trait_id_path(&mut self, segments: &[String]) -> Option<TraitId> {
        if segments.is_empty() {
            return None;
        }
        if segments.len() == 1 {
            let id = format!("{}::{}", self.module(), segments[0]);
            if self.ctx.hir.traits.contains_key(&id) {
                return Some(id);
            }
            if let Some((target, _)) = self.ctx.resolve_imported_type(self.module(), &segments[0]) {
                let imported = format!("{target}::{}", segments[0]);
                if self.ctx.hir.traits.contains_key(&imported) {
                    return Some(imported);
                }
            }
        }
        let (module, name, public) = self.ctx.resolve_qualified_symbol(self.module(), segments)?;
        if !public && module != self.module() {
            return None;
        }
        let id = format!("{module}::{name}");
        self.ctx.hir.traits.contains_key(&id).then_some(id)
    }

    fn resolve_type_prefix(&mut self, segments: &[String], span: Span) -> Option<Ty> {
        let (module, name, public) = if segments.len() == 1 {
            let module = self.module().to_string();
            let name = segments[0].clone();
            (module, name, true)
        } else {
            self.ctx.resolve_qualified_symbol(self.module(), segments)?
        };
        if !public && module != self.module() {
            return None;
        }
        let struct_id = format!("{module}::{name}");
        if let Some(definition) = self.ctx.hir.structs.get(&struct_id).cloned() {
            let args = self.fresh_type_args(&definition.generics);
            let lifetimes = fresh_lifetime_args(&definition.generics);
            return Some(Ty::Struct(TypePath {
                module,
                name,
                lifetimes,
                args,
            }));
        }
        let enum_id = format!("{module}::{name}");
        if let Some(definition) = self.ctx.hir.enums.get(&enum_id).cloned() {
            let args = self.fresh_type_args(&definition.generics);
            let lifetimes = fresh_lifetime_args(&definition.generics);
            return Some(Ty::Enum(TypePath {
                module,
                name,
                lifetimes,
                args,
            }));
        }
        if segments.len() == 1 {
            if let Some((target, public)) =
                self.ctx.resolve_imported_type(self.module(), &segments[0])
            {
                if !public {
                    return None;
                }
                let struct_id = format!("{target}::{}", segments[0]);
                if let Some(definition) = self.ctx.hir.structs.get(&struct_id).cloned() {
                    let args = self.fresh_type_args(&definition.generics);
                    let lifetimes = fresh_lifetime_args(&definition.generics);
                    return Some(Ty::Struct(TypePath {
                        module: target,
                        name: segments[0].clone(),
                        lifetimes,
                        args,
                    }));
                }
                let enum_id = format!("{target}::{}", segments[0]);
                if let Some(definition) = self.ctx.hir.enums.get(&enum_id).cloned() {
                    let args = self.fresh_type_args(&definition.generics);
                    let lifetimes = fresh_lifetime_args(&definition.generics);
                    return Some(Ty::Enum(TypePath {
                        module: target,
                        name: segments[0].clone(),
                        lifetimes,
                        args,
                    }));
                }
            }
        }
        let _ = span;
        None
    }
}

// ----------------------------------------------------------------------
// constant evaluation

fn check_constants(ctx: &mut ProgramContext) {
    let ids = ctx.hir.consts.keys().cloned().collect::<Vec<_>>();
    let mut expressions = BTreeMap::new();
    for id in &ids {
        let Some(hir_const) = ctx.hir.consts.get(id).cloned() else {
            continue;
        };
        let Some(decl) = ctx.consts.get(id).cloned() else {
            continue;
        };
        let module = hir_const.module.clone();
        let info = FunctionInfo {
            id: format!("{module}::__const_{}", decl.name),
            module: module.clone(),
            ret: hir_const.ty.clone(),
            is_async: false,
            is_unsafe: false,
            is_entry: false,
            generics: Vec::new(),
            self_ty: None,
            params: Vec::new(),
            captures: Vec::new(),
            is_closure: false,
        };
        let options = CompileOptions::default();
        let mut checker = FunctionChecker::new(ctx, &options, info);
        let value_hir = checker.check_expr(&decl.value, Some(&hir_const.ty));
        drop(checker);
        expressions.insert(id.clone(), value_hir);
    }
    // Constants can refer to later constants; iterate to a fixed point.
    for _ in 0..=ids.len() {
        let mut changed = false;
        for id in &ids {
            let Some(expression) = expressions.get(id) else {
                continue;
            };
            if let Some(constant) = ctx.hir.consts.get(id) {
                if !matches!(constant.value, ConstValue::Unit) {
                    continue;
                }
            }
            if let Some(value) = eval_const_hir(expression, ctx) {
                if let Some(constant) = ctx.hir.consts.get_mut(id) {
                    constant.value = value;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    for id in ids {
        let Some(constant) = ctx.hir.consts.get(&id) else {
            continue;
        };
        if matches!(constant.value, ConstValue::Unit) {
            let name = constant.name.clone();
            let span = constant.span;
            let path = ctx
                .modules
                .get(&constant.module)
                .and_then(|module| module.path.clone());
            let mut diagnostic = Diagnostic::error(
                "T111",
                format!("constant `{name}` is not a compile-time constant"),
            )
            .at(span);
            if let Some(path) = path {
                diagnostic = diagnostic.in_file(path);
            }
            ctx.diagnostics.push(diagnostic);
        }
    }
}

fn eval_const_hir(expr: &HirExpr, ctx: &ProgramContext) -> Option<ConstValue> {
    match &expr.kind {
        HirExprKind::Int { value } => Some(match &expr.ty {
            Ty::I8 | Ty::I16 | Ty::I32 | Ty::I64 | Ty::Usize | Ty::Char => {
                ConstValue::Int(*value as i128)
            }
            _ => ConstValue::UInt(*value),
        }),
        HirExprKind::Float { value } => Some(ConstValue::Float(*value)),
        HirExprKind::Bool(value) => Some(ConstValue::Bool(*value)),
        HirExprKind::Char(value) => Some(ConstValue::Char(*value)),
        HirExprKind::Str(value) => Some(ConstValue::Str(value.clone())),
        HirExprKind::Unit => Some(ConstValue::Unit),
        HirExprKind::Unary { op, expr } => {
            let value = eval_const_hir(expr, ctx)?;
            match (op, value) {
                (UnaryOp::Neg, ConstValue::Int(value)) => Some(ConstValue::Int(-value)),
                (UnaryOp::Neg, ConstValue::Float(value)) => Some(ConstValue::Float(-value)),
                (UnaryOp::Neg, ConstValue::UInt(value)) => Some(ConstValue::Int(-(value as i128))),
                (UnaryOp::Not, ConstValue::Bool(value)) => Some(ConstValue::Bool(!value)),
                (UnaryOp::Not, ConstValue::Int(value)) => Some(ConstValue::Int(!value)),
                (UnaryOp::Not, ConstValue::UInt(value)) => Some(ConstValue::UInt(!value)),
                (UnaryOp::BitNot, ConstValue::Int(value)) => Some(ConstValue::Int(!value)),
                (UnaryOp::BitNot, ConstValue::UInt(value)) => Some(ConstValue::UInt(!value)),
                _ => None,
            }
        }
        HirExprKind::Binary { op, lhs, rhs } => {
            eval_const_binary(*op, eval_const_hir(lhs, ctx)?, eval_const_hir(rhs, ctx)?)
        }
        HirExprKind::Cast { expr } => {
            let value = eval_const_hir(expr, ctx)?;
            cast_const(value, &expr.ty, &expr.ty)
        }
        HirExprKind::Const(id) => ctx.hir.consts.get(id).and_then(|constant| {
            if matches!(constant.value, ConstValue::Unit) {
                None
            } else {
                Some(constant.value.clone())
            }
        }),
        HirExprKind::Array(values) => values
            .iter()
            .map(|value| eval_const_hir(value, ctx))
            .collect::<Option<Vec<_>>>()
            .map(ConstValue::Array),
        HirExprKind::Block(block) => block
            .tail
            .as_ref()
            .and_then(|tail| eval_const_hir(tail, ctx)),
        _ => None,
    }
}

fn eval_const_binary(op: BinaryOp, left: ConstValue, right: ConstValue) -> Option<ConstValue> {
    use ConstValue::*;
    match (left, right) {
        (Int(a), Int(b)) => Some(match op {
            BinaryOp::Add => Int(a.checked_add(b)?),
            BinaryOp::Sub => Int(a.checked_sub(b)?),
            BinaryOp::Mul => Int(a.checked_mul(b)?),
            BinaryOp::Div => Int(a.checked_div(b)?),
            BinaryOp::Rem => Int(a.checked_rem(b)?),
            BinaryOp::Eq => Bool(a == b),
            BinaryOp::Ne => Bool(a != b),
            BinaryOp::Lt => Bool(a < b),
            BinaryOp::Le => Bool(a <= b),
            BinaryOp::Gt => Bool(a > b),
            BinaryOp::Ge => Bool(a >= b),
            BinaryOp::BitAnd => Int(a & b),
            BinaryOp::BitOr => Int(a | b),
            BinaryOp::BitXor => Int(a ^ b),
            BinaryOp::Shl => Int(a << b),
            BinaryOp::Shr => Int(a >> b),
            BinaryOp::And => Bool(a != 0 && b != 0),
            BinaryOp::Or => Bool(a != 0 || b != 0),
        }),
        (UInt(a), UInt(b)) => Some(match op {
            BinaryOp::Add => UInt(a.checked_add(b)?),
            BinaryOp::Sub => UInt(a.checked_sub(b)?),
            BinaryOp::Mul => UInt(a.checked_mul(b)?),
            BinaryOp::Div => UInt(a.checked_div(b)?),
            BinaryOp::Rem => UInt(a.checked_rem(b)?),
            BinaryOp::Eq => Bool(a == b),
            BinaryOp::Ne => Bool(a != b),
            BinaryOp::Lt => Bool(a < b),
            BinaryOp::Le => Bool(a <= b),
            BinaryOp::Gt => Bool(a > b),
            BinaryOp::Ge => Bool(a >= b),
            BinaryOp::BitAnd => UInt(a & b),
            BinaryOp::BitOr => UInt(a | b),
            BinaryOp::BitXor => UInt(a ^ b),
            BinaryOp::Shl => UInt(a << b),
            BinaryOp::Shr => UInt(a >> b),
            BinaryOp::And => Bool(a != 0 && b != 0),
            BinaryOp::Or => Bool(a != 0 || b != 0),
        }),
        (Float(a), Float(b)) => Some(match op {
            BinaryOp::Add => Float(a + b),
            BinaryOp::Sub => Float(a - b),
            BinaryOp::Mul => Float(a * b),
            BinaryOp::Div => Float(a / b),
            BinaryOp::Rem => Float(a % b),
            BinaryOp::Eq => Bool(a == b),
            BinaryOp::Ne => Bool(a != b),
            BinaryOp::Lt => Bool(a < b),
            BinaryOp::Le => Bool(a <= b),
            BinaryOp::Gt => Bool(a > b),
            BinaryOp::Ge => Bool(a >= b),
            _ => return None,
        }),
        (Bool(a), Bool(b)) => Some(match op {
            BinaryOp::Eq => Bool(a == b),
            BinaryOp::Ne => Bool(a != b),
            BinaryOp::And => Bool(a && b),
            BinaryOp::Or => Bool(a || b),
            _ => return None,
        }),
        (Str(a), Str(b)) => Some(match op {
            BinaryOp::Eq => Bool(a == b),
            BinaryOp::Ne => Bool(a != b),
            BinaryOp::Lt => Bool(a < b),
            BinaryOp::Le => Bool(a <= b),
            BinaryOp::Gt => Bool(a > b),
            BinaryOp::Ge => Bool(a >= b),
            _ => return None,
        }),
        (Char(a), Char(b)) => Some(match op {
            BinaryOp::Eq => Bool(a == b),
            BinaryOp::Ne => Bool(a != b),
            BinaryOp::Lt => Bool(a < b),
            BinaryOp::Le => Bool(a <= b),
            BinaryOp::Gt => Bool(a > b),
            BinaryOp::Ge => Bool(a >= b),
            _ => return None,
        }),
        _ => None,
    }
}

fn cast_const(value: ConstValue, _from: &Ty, _to: &Ty) -> Option<ConstValue> {
    Some(value)
}

pub(crate) fn eval_const_int(ctx: &mut ProgramContext, module: &str, expr: &Expr) -> Option<i128> {
    match &expr.kind {
        ExprKind::Int { value, .. } => Some(*value as i128),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => eval_const_int(ctx, module, expr).map(|value| -value),
        ExprKind::Binary { op, lhs, rhs } => {
            let left = eval_const_int(ctx, module, lhs)?;
            let right = eval_const_int(ctx, module, rhs)?;
            Some(match op {
                BinaryOp::Add => left.checked_add(right)?,
                BinaryOp::Sub => left.checked_sub(right)?,
                BinaryOp::Mul => left.checked_mul(right)?,
                BinaryOp::Div => left.checked_div(right)?,
                BinaryOp::Rem => left.checked_rem(right)?,
                BinaryOp::Shl => left << right,
                BinaryOp::Shr => left >> right,
                _ => return None,
            })
        }
        ExprKind::Name { path, .. } => {
            let id = if path.segments.len() == 1 {
                format!("{module}::{}", path.last())
            } else {
                let (target, name, _) = ctx.resolve_qualified_symbol(module, &path.segments)?;
                format!("{target}::{name}")
            };
            let constant = ctx.hir.consts.get(&id)?;
            match constant.value {
                ConstValue::Int(value) => Some(value),
                ConstValue::UInt(value) if value <= i128::MAX as u128 => Some(value as i128),
                _ => None,
            }
        }
        _ => None,
    }
}

// ----------------------------------------------------------------------
// invariants and impl signatures

fn check_invariants(ctx: &mut ProgramContext, options: &CompileOptions) {
    let structs = ctx.hir.structs.clone();
    for (id, definition) in structs {
        let Some(decl) = ctx.structs.get(&id).cloned() else {
            continue;
        };
        if decl.invariants.is_empty() {
            continue;
        }
        let self_ty = Ty::Struct(TypePath {
            module: definition.module.clone(),
            name: definition.name.clone(),
            lifetimes: Vec::new(),
            args: definition
                .generics
                .iter()
                .map(|generic| Ty::Param(generic.name.clone()))
                .collect(),
        });
        let info = FunctionInfo {
            id: format!("{id}::__invariant"),
            module: definition.module.clone(),
            ret: Ty::Bool,
            is_async: false,
            is_unsafe: false,
            is_entry: false,
            generics: definition.generics.clone(),
            self_ty: Some(self_ty.clone()),
            params: Vec::new(),
            captures: Vec::new(),
            is_closure: false,
        };
        let mut checker = FunctionChecker::new(ctx, options, info);
        let slot = checker.fresh_local();
        let ref_ty = Ty::Ref {
            mutable: false,
            lifetime: crate::ty::Lifetime::default(),
            inner: Box::new(self_ty.clone()),
        };
        checker.declare_local(LocalInfo {
            id: slot,
            name: "self".into(),
            ty: ref_ty.clone(),
            mutable: false,
            is_self: true,
            auto_deref: false,
            span: definition.span,
        });
        checker.invariant_self = Some((slot, ref_ty.clone(), id.clone()));
        let mut invariants = Vec::new();
        for invariant in &decl.invariants {
            let hir = checker.check_expr(&invariant.expr, Some(&Ty::Bool));
            invariants.push(checker.expect_bool(hir, invariant.span));
        }
        drop(checker);
        if let Some(structure) = ctx.hir.structs.get_mut(&id) {
            structure.invariants = invariants.clone();
            structure.invariant_self = slot;
        }
        // Build a callable invariant predicate so the backend can insert
        // checks at construction sites.
        let mut tail = HirExpr::new(HirExprKind::Bool(true), Ty::Bool, definition.span);
        for invariant in invariants {
            tail = HirExpr::new(
                HirExprKind::Binary {
                    op: saq_ast::BinaryOp::And,
                    lhs: Box::new(tail),
                    rhs: Box::new(invariant),
                },
                Ty::Bool,
                definition.span,
            );
        }
        let function_id = format!("{id}::__invariant");
        let body = HirBlock {
            statements: Vec::new(),
            tail: Some(Box::new(tail)),
            span: definition.span,
        };
        ctx.hir.functions.insert(
            function_id.clone(),
            HirFunction {
                id: function_id,
                module: definition.module.clone(),
                name: "__invariant".into(),
                generics: definition.generics.clone(),
                params: vec![HirParam {
                    slot,
                    name: "self".into(),
                    ty: ref_ty,
                    is_self: true,
                    mutable: false,
                    span: definition.span,
                }],
                ret: Ty::Bool,
                effects: BTreeSet::new(),
                is_async: false,
                is_unsafe: false,
                is_public: false,
                is_closure: false,
                self_ty: Some(self_ty),
                effects_explicit: false,
                abi: None,
                captures: Vec::new(),
                body: Some(body),
                contract: HirContract {
                    requires: Vec::new(),
                    ensures: Vec::new(),
                    result_slot: None,
                    span: None,
                },
                attrs: Vec::new(),
                erased_generic: false,
                monomorphizations: Vec::new(),
                monomorphization_abi: false,
                value_constraints: Vec::new(),
                span: definition.span,
                path: ctx
                    .modules
                    .get(&definition.module)
                    .and_then(|module| module.path.clone()),
            },
        );
    }
}

fn check_impl_signatures(ctx: &mut ProgramContext) {
    let implementations = ctx.hir.impls.clone();
    for implementation in implementations {
        let Some(trait_id) = &implementation.trait_id else {
            continue;
        };
        let Some(trait_def) = ctx.hir.traits.get(trait_id).cloned() else {
            continue;
        };
        if trait_def.name == "Drop" {
            if !implementation.generics.is_empty() {
                ctx.diagnostics.push(
                    Diagnostic::error(
                        "S061",
                        "generic Drop impls are not supported; use a concrete struct",
                    )
                    .at(implementation.span),
                );
            }
            if !matches!(implementation.self_ty, Ty::Struct(_)) {
                ctx.diagnostics.push(
                    Diagnostic::error("S061", "Drop may only be implemented for structs")
                        .at(implementation.span),
                );
            }
            if !implementation.methods.contains_key("drop") {
                ctx.diagnostics.push(
                    Diagnostic::error(
                        "S061",
                        format!(
                            "impl of Drop for `{}` is missing `fn drop(self: &mut Self)`",
                            implementation.self_ty
                        ),
                    )
                    .at(implementation.span),
                );
            }
        }
        for method in &trait_def.methods {
            let Some(function_id) = implementation.methods.get(&method.name) else {
                continue;
            };
            let Some(function) = ctx.hir.functions.get(function_id).cloned() else {
                continue;
            };
            if function.params.len() != method.params.len() {
                ctx.diagnostics.push(
                    Diagnostic::error(
                        "T112",
                        format!(
                            "method `{}` has {} parameter(s), but trait `{}` declares {}",
                            method.name,
                            function.params.len(),
                            trait_def.name,
                            method.params.len()
                        ),
                    )
                    .at(function.span),
                );
                continue;
            }
            // Substitute `Self` with the impl type before comparing.
            let mut subst =
                crate::hir::match_type(&implementation.self_ty, &implementation.self_ty)
                    .unwrap_or_default();
            subst
                .types
                .insert("Self".into(), implementation.self_ty.clone());
            for (generic, arg) in trait_def
                .generics
                .iter()
                .filter(|generic| generic.name != "Self")
                .zip(&implementation.trait_args)
            {
                if matches!(
                    generic.kind,
                    GenericKind::Type | GenericKind::Constructor(_)
                ) {
                    subst.types.insert(generic.name.clone(), arg.clone());
                }
            }
            for (name, value) in &implementation.associated_types {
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
                        .insert(format!("Self.{name}"), value.ty.substitute(&subst));
                } else {
                    subst.assoc.insert(
                        format!("Self.{name}"),
                        crate::ty::AssocTemplate {
                            params,
                            lifetimes,
                            const_params,
                            value: value.ty.substitute(&subst),
                        },
                    );
                }
            }
            for (index, (actual, expected)) in
                function.params.iter().zip(&method.params).enumerate()
            {
                let expected = expected.substitute(&subst);
                let actual_ty = actual.ty.clone();
                if let UnifyResult::Error(message) = {
                    let mut inference = Inference::default();
                    inference.unify(&expected, &actual_ty)
                } {
                    ctx.diagnostics.push(
                        Diagnostic::error(
                            "T113",
                            format!(
                                "method `{}` parameter {} type mismatch: {message}",
                                method.name,
                                index + 1
                            ),
                        )
                        .at(actual.span),
                    );
                }
            }
            let expected_ret = method.ret.substitute(&subst);
            if expected_ret != function.ret && !expected_ret.is_error() && !function.ret.is_error()
            {
                ctx.diagnostics.push(
                    Diagnostic::error(
                        "T114",
                        format!(
                            "method `{}` returns `{}`, but trait declares `{}`",
                            method.name, function.ret, expected_ret
                        ),
                    )
                    .at(function.span),
                );
            }
        }
    }
}

// ----------------------------------------------------------------------
// small helpers

fn check_async_refs_across_await(
    body: &HirBlock,
    function_span: Span,
    path: Option<std::path::PathBuf>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut locals: BTreeMap<LocalId, (Ty, usize, usize)> = BTreeMap::new();
    let mut uses: Vec<(LocalId, usize)> = Vec::new();
    let mut awaits: Vec<usize> = Vec::new();
    collect_async_decls_block(body, &mut locals);
    collect_async_uses_block(body, &mut uses, &mut awaits);
    for await_start in awaits {
        for (slot, (ty, decl_start, scope_end)) in &locals {
            if !matches!(ty, Ty::Ref { mutable: true, .. }) {
                continue;
            }
            if *decl_start >= await_start || await_start >= *scope_end {
                continue;
            }
            if uses
                .iter()
                .any(|(used, use_end)| used == slot && *use_end > await_start)
                || *scope_end > await_start
            {
                let mut diagnostic = Diagnostic::error(
                    "T126",
                    "a mutable reference cannot live across an `await` in v0.1",
                )
                .at(Span::new(*decl_start, await_start))
                .note_line("drop or reborrow the mutable reference before awaiting")
                .note_line(format!("function span {function_span}"));
                if let Some(path) = &path {
                    diagnostic = diagnostic.in_file(path.clone());
                }
                diagnostics.push(diagnostic);
            }
        }
    }
}

fn collect_async_decls_block(block: &HirBlock, locals: &mut BTreeMap<LocalId, (Ty, usize, usize)>) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { slot, ty, .. } => {
                locals.insert(*slot, (ty.clone(), statement.span.start, block.span.end));
            }
            HirStmtKind::For {
                slot,
                element_ty,
                body,
                ..
            } => {
                locals.insert(
                    *slot,
                    (element_ty.clone(), statement.span.start, block.span.end),
                );
                collect_async_decls_block(body, locals);
            }
            HirStmtKind::While { body, .. } | HirStmtKind::Loop { body } => {
                collect_async_decls_block(body, locals);
            }
            HirStmtKind::Expr(expr) => collect_async_decls_expr(expr, locals),
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    collect_async_decls_expr(expr, locals);
                }
            }
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_async_decls_expr(tail, locals);
    }
}

fn collect_async_decls_expr(expr: &HirExpr, locals: &mut BTreeMap<LocalId, (Ty, usize, usize)>) {
    match &expr.kind {
        HirExprKind::If {
            then_block,
            else_branch,
            ..
        } => {
            collect_async_decls_block(then_block, locals);
            if let Some(branch) = else_branch {
                collect_async_decls_expr(branch, locals);
            }
        }
        HirExprKind::Match { arms, .. } => {
            for arm in arms {
                collect_async_pattern_decls(&arm.pattern, arm.span.end, locals);
                collect_async_decls_expr(&arm.body, locals);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            collect_async_decls_block(block, locals)
        }
        _ => {}
    }
}

fn collect_async_pattern_decls(
    pattern: &HirPattern,
    scope_end: usize,
    locals: &mut BTreeMap<LocalId, (Ty, usize, usize)>,
) {
    match &pattern.kind {
        HirPatternKind::Binding { slot, .. } => {
            locals.insert(*slot, (pattern.ty.clone(), pattern.span.start, scope_end));
        }
        HirPatternKind::Enum { payload, .. } => {
            for pattern in payload {
                collect_async_pattern_decls(pattern, scope_end, locals);
            }
        }
        HirPatternKind::Or(alternatives) => {
            for pattern in alternatives {
                collect_async_pattern_decls(pattern, scope_end, locals);
            }
        }
        _ => {}
    }
}

fn collect_async_uses_block(
    block: &HirBlock,
    uses: &mut Vec<(LocalId, usize)>,
    awaits: &mut Vec<usize>,
) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { init, .. } => {
                if let Some(init) = init {
                    collect_async_uses_expr(init, uses, awaits);
                }
            }
            HirStmtKind::Expr(expr) => collect_async_uses_expr(expr, uses, awaits),
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    collect_async_uses_expr(expr, uses, awaits);
                }
            }
            HirStmtKind::While { condition, body } => {
                collect_async_uses_expr(condition, uses, awaits);
                collect_async_uses_block(body, uses, awaits);
            }
            HirStmtKind::For { iter, body, .. } => {
                collect_async_uses_expr(iter, uses, awaits);
                collect_async_uses_block(body, uses, awaits);
            }
            HirStmtKind::Loop { body } => collect_async_uses_block(body, uses, awaits),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_async_uses_expr(tail, uses, awaits);
    }
}

fn collect_async_uses_expr(
    expr: &HirExpr,
    uses: &mut Vec<(LocalId, usize)>,
    awaits: &mut Vec<usize>,
) {
    match &expr.kind {
        HirExprKind::Local(slot) => uses.push((*slot, expr.span.end)),
        HirExprKind::Await(inner) => {
            awaits.push(expr.span.start);
            collect_async_uses_expr(inner, uses, awaits);
        }
        HirExprKind::Field { base, .. } => collect_async_uses_expr(base, uses, awaits),
        HirExprKind::Index { base, index } => {
            collect_async_uses_expr(base, uses, awaits);
            collect_async_uses_expr(index, uses, awaits);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Old(expr) => collect_async_uses_expr(expr, uses, awaits),
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_async_uses_expr(lhs, uses, awaits);
            collect_async_uses_expr(rhs, uses, awaits);
        }
        HirExprKind::Assign { target, value, .. } => {
            collect_async_place_uses(target, uses, awaits);
            collect_async_uses_expr(value, uses, awaits);
        }
        HirExprKind::Call { args, target } => {
            if let CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) = target {
                collect_async_uses_expr(callee, uses, awaits);
            }
            for arg in args {
                collect_async_uses_expr(arg, uses, awaits);
            }
        }
        HirExprKind::StructLit { fields, .. }
        | HirExprKind::EnumCtor { fields, .. }
        | HirExprKind::Array(fields) => {
            for field in fields {
                collect_async_uses_expr(field, uses, awaits);
            }
        }
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_async_uses_expr(condition, uses, awaits);
            collect_async_uses_block(then_block, uses, awaits);
            if let Some(branch) = else_branch {
                collect_async_uses_expr(branch, uses, awaits);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_async_uses_expr(scrutinee, uses, awaits);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_async_uses_expr(guard, uses, awaits);
                }
                collect_async_uses_expr(&arm.body, uses, awaits);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            collect_async_uses_block(block, uses, awaits)
        }
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                collect_async_uses_expr(&capture.source, uses, awaits);
            }
        }
        _ => {}
    }
}

fn collect_async_place_uses(
    place: &HirPlace,
    uses: &mut Vec<(LocalId, usize)>,
    awaits: &mut Vec<usize>,
) {
    match place {
        HirPlace::Local(slot) => uses.push((*slot, 0)),
        HirPlace::Field { base, .. } => collect_async_place_uses(base, uses, awaits),
        HirPlace::Index { base, index } => {
            collect_async_place_uses(base, uses, awaits);
            collect_async_uses_expr(index, uses, awaits);
        }
        HirPlace::Deref(expr) => collect_async_uses_expr(expr, uses, awaits),
    }
}

fn int_suffix_ty(suffix: &str) -> Option<Ty> {
    Some(match suffix {
        "i8" => Ty::I8,
        "i16" => Ty::I16,
        "i32" => Ty::I32,
        "i64" => Ty::I64,
        "u8" => Ty::U8,
        "u16" => Ty::U16,
        "u32" => Ty::U32,
        "u64" => Ty::U64,
        "usize" => Ty::Usize,
        "char" => Ty::Char,
        _ => return None,
    })
}

fn default_int_ty(value: u128) -> Ty {
    if value <= i32::MAX as u128 {
        Ty::I32
    } else if value <= i64::MAX as u128 {
        Ty::I64
    } else {
        Ty::U64
    }
}

fn fits_integer(value: u128, ty: &Ty) -> bool {
    match ty {
        Ty::I8 => value <= i8::MAX as u128,
        Ty::I16 => value <= i16::MAX as u128,
        Ty::I32 => value <= i32::MAX as u128,
        Ty::I64 => value <= i64::MAX as u128,
        Ty::U8 => value <= u8::MAX as u128,
        Ty::U16 => value <= u16::MAX as u128,
        Ty::U32 => value <= u32::MAX as u128,
        Ty::U64 | Ty::Usize => value <= u64::MAX as u128,
        Ty::Char => value <= char::MAX as u32 as u128,
        Ty::Error => true,
        _ => true,
    }
}

fn fits_neg_integer(value: u128, ty: &Ty) -> bool {
    match ty {
        Ty::I8 => value <= (i8::MAX as u128) + 1,
        Ty::I16 => value <= (i16::MAX as u128) + 1,
        Ty::I32 => value <= (i32::MAX as u128) + 1,
        Ty::I64 => value <= (i64::MAX as u128) + 1,
        Ty::Error => true,
        _ => false,
    }
}

fn runtime_generic_count(generics: &[GenericInfo]) -> usize {
    generics
        .iter()
        .filter(|generic| !matches!(generic.kind, GenericKind::Lifetime))
        .count()
}

fn collect_lifetime_mapping(
    parameter: &Ty,
    argument: &Ty,
    mapping: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match (parameter, argument) {
        (
            Ty::Ref {
                lifetime: parameter_lifetime,
                inner: parameter_inner,
                ..
            },
            Ty::Ref {
                lifetime: argument_lifetime,
                inner: argument_inner,
                ..
            },
        ) => {
            if let (Some(parameter), Some(argument)) =
                (parameter_lifetime.name(), argument_lifetime.name())
            {
                mapping
                    .entry(parameter.to_string())
                    .or_default()
                    .insert(argument.to_string());
            }
            collect_lifetime_mapping(parameter_inner, argument_inner, mapping);
        }
        (Ty::Array(a, _), Ty::Array(b, _))
        | (Ty::Slice(a), Ty::Slice(b))
        | (Ty::Ptr(a), Ty::Ptr(b))
        | (Ty::Task(a), Ty::Task(b))
        | (Ty::Range(a), Ty::Range(b)) => collect_lifetime_mapping(a, b, mapping),
        (Ty::Struct(a), Ty::Struct(b)) | (Ty::Enum(a), Ty::Enum(b)) => {
            for (parameter, argument) in a.lifetimes.iter().zip(&b.lifetimes) {
                if let (Some(parameter), Some(argument)) = (parameter.name(), argument.name()) {
                    mapping
                        .entry(parameter.to_string())
                        .or_default()
                        .insert(argument.to_string());
                }
            }
            for (parameter, argument) in a.args.iter().zip(&b.args) {
                collect_lifetime_mapping(parameter, argument, mapping);
            }
        }
        _ => {}
    }
}

fn lifetime_relations(generics: &[GenericInfo]) -> BTreeMap<String, BTreeSet<String>> {
    let mut direct: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for generic in generics {
        if !matches!(generic.kind, GenericKind::Lifetime) {
            continue;
        }
        let entry = direct.entry(generic.name.clone()).or_default();
        for bound in &generic.lifetime_bounds {
            entry.insert(bound.clone());
        }
    }
    let names = direct.keys().cloned().collect::<Vec<_>>();
    let mut closure = BTreeMap::new();
    for name in names {
        let mut seen = BTreeSet::new();
        let mut queue = std::collections::VecDeque::from([name.clone()]);
        while let Some(current) = queue.pop_front() {
            for bound in direct.get(&current).into_iter().flatten() {
                if seen.insert(bound.clone()) {
                    queue.push_back(bound.clone());
                }
            }
        }
        closure.insert(name, seen);
    }
    closure
}

fn type_lifetimes_outlive(
    ty: &Ty,
    required: &str,
    relations: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    match ty {
        Ty::Ref {
            lifetime, inner, ..
        } => {
            let satisfies = match lifetime.name() {
                Some(name) => {
                    name == "static"
                        || name == required
                        || relations
                            .get(name)
                            .map(|bounds| bounds.contains(required))
                            .unwrap_or(false)
                }
                None => required != "static",
            };
            satisfies && type_lifetimes_outlive(inner, required, relations)
        }
        Ty::Array(element, _)
        | Ty::Slice(element)
        | Ty::Ptr(element)
        | Ty::Task(element)
        | Ty::Range(element) => type_lifetimes_outlive(element, required, relations),
        Ty::Struct(path) | Ty::Enum(path) => {
            path.lifetimes.iter().all(|lifetime| match lifetime.name() {
                Some(name) => {
                    name == "static"
                        || name == required
                        || relations
                            .get(name)
                            .map(|bounds| bounds.contains(required))
                            .unwrap_or(false)
                }
                None => required != "static",
            }) && path
                .args
                .iter()
                .all(|argument| type_lifetimes_outlive(argument, required, relations))
        }
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            params
                .iter()
                .all(|parameter| type_lifetimes_outlive(parameter, required, relations))
                && type_lifetimes_outlive(ret, required, relations)
        }
        _ => true,
    }
}

fn fresh_lifetime_args(generics: &[GenericInfo]) -> Vec<Lifetime> {
    generics
        .iter()
        .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
        .map(|_| Lifetime::default())
        .collect()
}

fn type_and_lifetime_args_subst(
    generics: &[GenericInfo],
    args: &[Ty],
    lifetimes: &[Lifetime],
) -> Subst {
    let mut subst = type_args_subst(generics, args);
    let lifetime_generics = generics
        .iter()
        .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
        .collect::<Vec<_>>();
    let lifetimes = if lifetimes.is_empty() {
        vec![Lifetime::default(); lifetime_generics.len()]
    } else {
        lifetimes.to_vec()
    };
    for (generic, lifetime) in lifetime_generics.into_iter().zip(lifetimes) {
        subst.lifetimes.insert(
            generic.name.clone(),
            lifetime.name().map(str::to_string).unwrap_or_default(),
        );
    }
    subst
}

fn type_args_subst(generics: &[GenericInfo], args: &[Ty]) -> Subst {
    let mut subst = Subst::default();
    for (generic, arg) in generics
        .iter()
        .filter(|generic| !matches!(generic.kind, GenericKind::Lifetime))
        .zip(args)
    {
        if matches!(generic.kind, GenericKind::Type) {
            subst.types.insert(generic.name.clone(), arg.clone());
        }
    }
    subst
}

fn struct_args_subst(structure: &HirStruct, args: &[Ty], lifetimes: &[Lifetime]) -> Subst {
    type_and_lifetime_args_subst(&structure.generics, args, lifetimes)
}

fn enum_id(ty: &Ty) -> EnumId {
    match ty {
        Ty::Enum(path) => format!("{}::{}", path.module, path.name),
        _ => String::new(),
    }
}

fn variant_index(program: &HirProgram, ty: &Ty, name: &str) -> usize {
    let Ty::Enum(path) = ty else {
        return 0;
    };
    program
        .enums
        .get(&format!("{}::{}", path.module, path.name))
        .and_then(|definition| {
            definition
                .variants
                .iter()
                .position(|variant| variant.name == name)
        })
        .unwrap_or(0)
}

fn block_always_returns(block: &HirBlock) -> bool {
    if let Some(tail) = &block.tail {
        if expr_diverges(tail) {
            return true;
        }
    }
    for stmt in &block.statements {
        match &stmt.kind {
            HirStmtKind::Return(_) | HirStmtKind::Break | HirStmtKind::Continue => return true,
            HirStmtKind::Expr(expr) if expr_diverges(expr) => return true,
            HirStmtKind::Loop { .. } => return false,
            _ => {}
        }
    }
    false
}

fn expr_diverges(expr: &HirExpr) -> bool {
    match &expr.kind {
        HirExprKind::If {
            then_block,
            else_branch,
            ..
        } => {
            block_always_returns(then_block)
                && else_branch
                    .as_ref()
                    .map(|branch| expr_diverges(branch))
                    .unwrap_or(false)
        }
        HirExprKind::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|arm| expr_diverges(&arm.body))
        }
        HirExprKind::Block(block) => block_always_returns(block),
        HirExprKind::Call {
            target: CallTarget::Intrinsic(Intrinsic::Panic | Intrinsic::Exit),
            ..
        } => true,
        _ => matches!(expr.ty, Ty::Never),
    }
}

fn types_comparable(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Bool
            | Ty::I8
            | Ty::I16
            | Ty::I32
            | Ty::I64
            | Ty::U8
            | Ty::U16
            | Ty::U32
            | Ty::U64
            | Ty::Usize
            | Ty::F32
            | Ty::F64
            | Ty::Char
            | Ty::String
            | Ty::Ref { .. }
            | Ty::Ptr(_)
    ) || ty.is_error()
}

fn is_printable(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Bool
            | Ty::I8
            | Ty::I16
            | Ty::I32
            | Ty::I64
            | Ty::U8
            | Ty::U16
            | Ty::U32
            | Ty::U64
            | Ty::Usize
            | Ty::F32
            | Ty::F64
            | Ty::Char
            | Ty::String
    )
}

fn pattern_binds(pattern: &Pattern) -> bool {
    match &pattern.kind {
        PatternKind::Binding { .. } => true,
        PatternKind::Enum { payload, .. } => payload.iter().any(pattern_binds),
        PatternKind::EnumStruct { fields, .. } => {
            fields.iter().any(|(_, pattern)| pattern_binds(pattern))
        }
        PatternKind::Or(alternatives) => alternatives.iter().any(pattern_binds),
        _ => false,
    }
}

fn is_unsuffixed_numeric(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Int { suffix: None, .. } | ExprKind::Float { suffix: None, .. } => true,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => is_unsuffixed_numeric(expr),
        _ => false,
    }
}

fn binary_op_name(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Rem => "%",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::And => "&&",
        BinaryOp::Or => "||",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
    }
}

#[derive(Default)]
struct Coverage {
    variants: BTreeSet<usize>,
    bools: BTreeSet<bool>,
    has_wildcard: bool,
}

impl Coverage {
    fn record(&mut self, pattern: &HirPattern) {
        match &pattern.kind {
            HirPatternKind::Wildcard | HirPatternKind::Binding { .. } => self.has_wildcard = true,
            HirPatternKind::Literal(LiteralPattern::Bool(value)) => {
                self.bools.insert(*value);
            }
            HirPatternKind::Enum { variant, .. } => {
                self.variants.insert(*variant);
            }
            HirPatternKind::Or(alternatives) => {
                for alternative in alternatives {
                    self.record(alternative);
                }
            }
            _ => {}
        }
    }
}

fn pattern_is_catch_all(pattern: &HirPattern) -> bool {
    match &pattern.kind {
        HirPatternKind::Wildcard | HirPatternKind::Binding { .. } => true,
        HirPatternKind::Or(alternatives) => alternatives.iter().any(pattern_is_catch_all),
        _ => false,
    }
}

fn is_exhaustive(ty: &Ty, coverage: &Coverage, program: &HirProgram) -> bool {
    if coverage.has_wildcard {
        return true;
    }
    match ty {
        Ty::Bool => coverage.bools.len() == 2,
        Ty::Enum(path) => {
            if let Some(definition) = program
                .enums
                .get(&format!("{}::{}", path.module, path.name))
            {
                coverage.variants.len() >= definition.variants.len()
            } else {
                false
            }
        }
        Ty::Error => true,
        _ => false,
    }
}

fn check_type_kinds(ty: &Ty, generics: &[GenericInfo], errors: &mut Vec<String>, depth: usize) {
    if depth > 64 {
        return;
    }
    match ty {
        Ty::Apply { constructor, args } => {
            match constructor.as_ref() {
                Ty::Param(name) => {
                    if let Some(generic) = generics.iter().find(|generic| &generic.name == name) {
                        match generic.kind {
                            GenericKind::Constructor(arity) => {
                                if args.len() != arity {
                                    errors.push(format!(
                                        "type constructor `{name}` expects {arity} argument(s), found {}",
                                        args.len()
                                    ));
                                }
                            }
                            _ => errors
                                .push(format!("type parameter `{name}` is not a type constructor")),
                        }
                    }
                }
                Ty::Ctor { name, arity, .. } => {
                    if args.len() != *arity {
                        errors.push(format!(
                            "type constructor `{name}` expects {arity} argument(s), found {}",
                            args.len()
                        ));
                    }
                }
                other => check_type_kinds(other, generics, errors, depth + 1),
            }
            for arg in args {
                check_type_kinds(arg, generics, errors, depth + 1);
            }
        }
        Ty::Ctor { name, .. } => errors.push(format!(
            "type constructor `{name}` must be applied with type arguments"
        )),
        Ty::Param(name) => {
            if generics.iter().any(|generic| {
                &generic.name == name && matches!(generic.kind, GenericKind::Constructor(_))
            }) {
                errors.push(format!(
                    "type constructor `{name}` must be applied with type arguments"
                ));
            }
        }
        Ty::Struct(path) | Ty::Enum(path) => {
            for arg in &path.args {
                check_type_kinds(arg, generics, errors, depth + 1);
            }
        }
        Ty::Array(element, _)
        | Ty::Slice(element)
        | Ty::Ptr(element)
        | Ty::Rc(element)
        | Ty::Gc(element)
        | Ty::Task(element)
        | Ty::Range(element) => check_type_kinds(element, generics, errors, depth + 1),
        Ty::Ref { inner, .. } => check_type_kinds(inner, generics, errors, depth + 1),
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            for param in params {
                check_type_kinds(param, generics, errors, depth + 1);
            }
            check_type_kinds(ret, generics, errors, depth + 1);
        }
        Ty::Assoc { base, args, .. } => {
            check_type_kinds(base, generics, errors, depth + 1);
            for arg in args {
                // Constructor arguments to associated type constructors are
                // intentionally unapplied; the projection applies them through
                // the impl template.
                if matches!(arg, Ty::Ctor { .. }) {
                    continue;
                }
                if let Ty::Param(name) = arg {
                    if generics.iter().any(|generic| {
                        &generic.name == name && matches!(generic.kind, GenericKind::Constructor(_))
                    }) {
                        continue;
                    }
                }
                check_type_kinds(arg, generics, errors, depth + 1);
            }
        }
        _ => {}
    }
}

/// Evaluate a compile-time `where` value constraint. Integer expressions are
/// returned as `i128`; comparisons and boolean operators return `1`/`0`.
fn eval_where_expr(expr: &Expr, consts: &BTreeMap<String, u64>) -> Option<i128> {
    match &expr.kind {
        ExprKind::Int { value, .. } => i128::try_from(*value).ok(),
        ExprKind::Bool(value) => Some(if *value { 1 } else { 0 }),
        ExprKind::Name { path, .. } if path.segments.len() == 1 => {
            consts.get(path.last()).map(|value| *value as i128)
        }
        ExprKind::Unary { op, expr } => {
            let value = eval_where_expr(expr, consts)?;
            match op {
                UnaryOp::Neg => value.checked_neg(),
                UnaryOp::Not => Some(if value == 0 { 1 } else { 0 }),
                UnaryOp::BitNot => Some(!value),
                _ => None,
            }
        }
        ExprKind::Binary { op, lhs, rhs } => {
            let left = eval_where_expr(lhs, consts)?;
            let right = eval_where_expr(rhs, consts)?;
            match op {
                BinaryOp::Add => left.checked_add(right),
                BinaryOp::Sub => left.checked_sub(right),
                BinaryOp::Mul => left.checked_mul(right),
                BinaryOp::Div if right != 0 => left.checked_div(right),
                BinaryOp::Rem if right != 0 => left.checked_rem(right),
                BinaryOp::Eq => Some(i128::from(left == right)),
                BinaryOp::Ne => Some(i128::from(left != right)),
                BinaryOp::Lt => Some(i128::from(left < right)),
                BinaryOp::Le => Some(i128::from(left <= right)),
                BinaryOp::Gt => Some(i128::from(left > right)),
                BinaryOp::Ge => Some(i128::from(left >= right)),
                BinaryOp::And => Some(i128::from(left != 0 && right != 0)),
                BinaryOp::Or => Some(i128::from(left != 0 || right != 0)),
                BinaryOp::BitAnd => Some(left & right),
                BinaryOp::BitOr => Some(left | right),
                BinaryOp::BitXor => Some(left ^ right),
                BinaryOp::Shl => u32::try_from(right)
                    .ok()
                    .and_then(|shift| left.checked_shl(shift)),
                BinaryOp::Shr => u32::try_from(right)
                    .ok()
                    .and_then(|shift| left.checked_shr(shift)),
                _ => None,
            }
        }
        ExprKind::Cast { expr, .. } => eval_where_expr(expr, consts),
        _ => None,
    }
}

fn substitute_quantified_expr(expr: &Expr, variable: &str, value: u128) -> Expr {
    let kind = match &expr.kind {
        ExprKind::Name {
            path,
            type_args,
            const_args,
        } if path.segments.len() == 1 && path.last() == variable => ExprKind::Int {
            value,
            suffix: Some("i64".into()),
        },
        ExprKind::Int { value, suffix } => ExprKind::Int {
            value: *value,
            suffix: suffix.clone(),
        },
        ExprKind::Float { value, suffix } => ExprKind::Float {
            value: *value,
            suffix: suffix.clone(),
        },
        ExprKind::Bool(value) => ExprKind::Bool(*value),
        ExprKind::Str(value) => ExprKind::Str(value.clone()),
        ExprKind::Char(value) => ExprKind::Char(*value),
        ExprKind::Name {
            path,
            type_args,
            const_args,
        } => ExprKind::Name {
            path: path.clone(),
            type_args: type_args.clone(),
            const_args: const_args.clone(),
        },
        ExprKind::StructLit {
            path,
            type_args,
            const_args,
            fields,
        } => ExprKind::StructLit {
            path: path.clone(),
            type_args: type_args.clone(),
            const_args: const_args.clone(),
            fields: fields
                .iter()
                .map(|field| FieldInit {
                    name: field.name.clone(),
                    value: substitute_quantified_expr(&field.value, variable, value),
                    span: field.span,
                })
                .collect(),
        },
        ExprKind::Array(items) => ExprKind::Array(
            items
                .iter()
                .map(|item| substitute_quantified_expr(item, variable, value))
                .collect(),
        ),
        ExprKind::RepeatArray { value: item, count } => ExprKind::RepeatArray {
            value: Box::new(substitute_quantified_expr(item, variable, value)),
            count: Box::new(substitute_quantified_expr(count, variable, value)),
        },
        ExprKind::Unary { op, expr } => ExprKind::Unary {
            op: *op,
            expr: Box::new(substitute_quantified_expr(expr, variable, value)),
        },
        ExprKind::Binary { op, lhs, rhs } => ExprKind::Binary {
            op: *op,
            lhs: Box::new(substitute_quantified_expr(lhs, variable, value)),
            rhs: Box::new(substitute_quantified_expr(rhs, variable, value)),
        },
        ExprKind::Assign {
            op,
            target,
            value: rhs,
        } => ExprKind::Assign {
            op: *op,
            target: Box::new(substitute_quantified_expr(target, variable, value)),
            value: Box::new(substitute_quantified_expr(rhs, variable, value)),
        },
        ExprKind::Call {
            callee,
            args,
            type_args,
            const_args,
        } => ExprKind::Call {
            callee: Box::new(substitute_quantified_expr(callee, variable, value)),
            args: args
                .iter()
                .map(|arg| substitute_quantified_expr(arg, variable, value))
                .collect(),
            type_args: type_args.clone(),
            const_args: const_args.clone(),
        },
        ExprKind::Field { base, name } => ExprKind::Field {
            base: Box::new(substitute_quantified_expr(base, variable, value)),
            name: name.clone(),
        },
        ExprKind::Index { base, index } => ExprKind::Index {
            base: Box::new(substitute_quantified_expr(base, variable, value)),
            index: Box::new(substitute_quantified_expr(index, variable, value)),
        },
        ExprKind::Cast { ty, expr } => ExprKind::Cast {
            ty: ty.clone(),
            expr: Box::new(substitute_quantified_expr(expr, variable, value)),
        },
        ExprKind::If {
            condition,
            then_block,
            else_branch,
        } => ExprKind::If {
            condition: Box::new(substitute_quantified_expr(condition, variable, value)),
            then_block: substitute_quantified_block(then_block, variable, value),
            else_branch: else_branch
                .as_ref()
                .map(|branch| Box::new(substitute_quantified_expr(branch, variable, value))),
        },
        ExprKind::Match { scrutinee, arms } => ExprKind::Match {
            scrutinee: Box::new(substitute_quantified_expr(scrutinee, variable, value)),
            arms: arms
                .iter()
                .map(|arm| MatchArm {
                    pattern: arm.pattern.clone(),
                    guard: arm
                        .guard
                        .as_ref()
                        .map(|guard| substitute_quantified_expr(guard, variable, value)),
                    body: substitute_quantified_expr(&arm.body, variable, value),
                    span: arm.span,
                })
                .collect(),
        },
        ExprKind::Block(block) => {
            ExprKind::Block(substitute_quantified_block(block, variable, value))
        }
        ExprKind::FnLit {
            params,
            ret,
            captures,
            body,
            is_async,
        } => ExprKind::FnLit {
            params: params.clone(),
            ret: ret.clone(),
            captures: captures.clone(),
            body: substitute_quantified_block(body, variable, value),
            is_async: *is_async,
        },
        ExprKind::Range {
            start,
            end,
            inclusive,
        } => ExprKind::Range {
            start: start
                .as_ref()
                .map(|start| Box::new(substitute_quantified_expr(start, variable, value))),
            end: end
                .as_ref()
                .map(|end| Box::new(substitute_quantified_expr(end, variable, value))),
            inclusive: *inclusive,
        },
        ExprKind::Unsafe(block) => {
            ExprKind::Unsafe(substitute_quantified_block(block, variable, value))
        }
        ExprKind::Await(inner) => {
            ExprKind::Await(Box::new(substitute_quantified_expr(inner, variable, value)))
        }
        ExprKind::Old(inner) => {
            ExprKind::Old(Box::new(substitute_quantified_expr(inner, variable, value)))
        }
        ExprKind::Forall {
            variable: nested,
            start,
            end,
            body,
        } => ExprKind::Forall {
            variable: nested.clone(),
            start: Box::new(substitute_quantified_expr(start, variable, value)),
            end: Box::new(substitute_quantified_expr(end, variable, value)),
            body: Box::new(substitute_quantified_expr(body, variable, value)),
        },
        ExprKind::Exists {
            variable: nested,
            start,
            end,
            body,
        } => ExprKind::Exists {
            variable: nested.clone(),
            start: Box::new(substitute_quantified_expr(start, variable, value)),
            end: Box::new(substitute_quantified_expr(end, variable, value)),
            body: Box::new(substitute_quantified_expr(body, variable, value)),
        },
        ExprKind::ResultRef => ExprKind::ResultRef,
        ExprKind::Unit => ExprKind::Unit,
    };
    Expr::new(kind, expr.span)
}

fn substitute_quantified_block(block: &Block, variable: &str, value: u128) -> Block {
    Block {
        statements: block
            .statements
            .iter()
            .map(|statement| Stmt {
                kind: match &statement.kind {
                    StmtKind::Let {
                        name,
                        mutable,
                        ty,
                        init,
                    } => StmtKind::Let {
                        name: name.clone(),
                        mutable: *mutable,
                        ty: ty.clone(),
                        init: init
                            .as_ref()
                            .map(|init| substitute_quantified_expr(init, variable, value)),
                    },
                    StmtKind::Const {
                        name,
                        ty,
                        value: init,
                    } => StmtKind::Const {
                        name: name.clone(),
                        ty: ty.clone(),
                        value: substitute_quantified_expr(init, variable, value),
                    },
                    StmtKind::Expr(expr) => {
                        StmtKind::Expr(substitute_quantified_expr(expr, variable, value))
                    }
                    StmtKind::Return(returned) => StmtKind::Return(
                        returned
                            .as_ref()
                            .map(|returned| substitute_quantified_expr(returned, variable, value)),
                    ),
                    StmtKind::Break => StmtKind::Break,
                    StmtKind::Continue => StmtKind::Continue,
                    StmtKind::While { condition, body } => StmtKind::While {
                        condition: substitute_quantified_expr(condition, variable, value),
                        body: substitute_quantified_block(body, variable, value),
                    },
                    StmtKind::For { .. } => statement.kind.clone(),
                    StmtKind::Loop { body } => StmtKind::Loop {
                        body: substitute_quantified_block(body, variable, value),
                    },
                },
                span: statement.span,
            })
            .collect(),
        tail: block
            .tail
            .as_ref()
            .map(|tail| Box::new(substitute_quantified_expr(tail, variable, value))),
        span: block.span,
    }
}
