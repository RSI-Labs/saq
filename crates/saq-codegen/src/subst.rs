//! Type substitution over HIR, used to monomorphize generics.

use saq_semantic::hir::*;
use saq_semantic::ty::Subst;

pub fn substitute_function(function: &HirFunction, subst: &Subst) -> HirFunction {
    let mut function = function.clone();
    function.generics.clear();
    for param in &mut function.params {
        param.ty = param.ty.substitute(subst);
    }
    function.ret = function.ret.substitute(subst);
    for capture in &mut function.captures {
        capture.ty = capture.ty.substitute(subst);
    }
    if let Some(body) = &function.body {
        function.body = Some(substitute_block(body, subst));
    }
    for expression in function
        .contract
        .requires
        .iter_mut()
        .chain(function.contract.ensures.iter_mut())
    {
        *expression = substitute_expr(expression, subst);
    }
    function
}

pub fn substitute_block(block: &HirBlock, subst: &Subst) -> HirBlock {
    HirBlock {
        statements: block
            .statements
            .iter()
            .map(|statement| substitute_stmt(statement, subst))
            .collect(),
        tail: block
            .tail
            .as_ref()
            .map(|tail| Box::new(substitute_expr(tail, subst))),
        span: block.span,
    }
}

fn substitute_stmt(statement: &HirStmt, subst: &Subst) -> HirStmt {
    HirStmt {
        kind: match &statement.kind {
            HirStmtKind::Let {
                slot,
                name,
                mutable,
                ty,
                init,
            } => HirStmtKind::Let {
                slot: *slot,
                name: name.clone(),
                mutable: *mutable,
                ty: ty.substitute(subst),
                init: init.as_ref().map(|expr| substitute_expr(expr, subst)),
            },
            HirStmtKind::Expr(expr) => HirStmtKind::Expr(substitute_expr(expr, subst)),
            HirStmtKind::Return(expr) => {
                HirStmtKind::Return(expr.as_ref().map(|expr| substitute_expr(expr, subst)))
            }
            HirStmtKind::Break => HirStmtKind::Break,
            HirStmtKind::Continue => HirStmtKind::Continue,
            HirStmtKind::While { condition, body } => HirStmtKind::While {
                condition: substitute_expr(condition, subst),
                body: substitute_block(body, subst),
            },
            HirStmtKind::For {
                slot,
                name,
                mutable,
                element_ty,
                iter,
                kind,
                body,
            } => HirStmtKind::For {
                slot: *slot,
                name: name.clone(),
                mutable: *mutable,
                element_ty: element_ty.substitute(subst),
                iter: substitute_expr(iter, subst),
                kind: *kind,
                body: substitute_block(body, subst),
            },
            HirStmtKind::Loop { body } => HirStmtKind::Loop {
                body: substitute_block(body, subst),
            },
        },
        span: statement.span,
    }
}

pub fn substitute_expr(expr: &HirExpr, subst: &Subst) -> HirExpr {
    let kind = match &expr.kind {
        HirExprKind::Int { value } => HirExprKind::Int { value: *value },
        HirExprKind::Float { value } => HirExprKind::Float { value: *value },
        HirExprKind::Bool(value) => HirExprKind::Bool(*value),
        HirExprKind::Char(value) => HirExprKind::Char(*value),
        HirExprKind::Str(value) => HirExprKind::Str(value.clone()),
        HirExprKind::Unit => HirExprKind::Unit,
        HirExprKind::SizeOf(ty) => HirExprKind::SizeOf(ty.substitute(subst)),
        HirExprKind::Array(values) => HirExprKind::Array(
            values
                .iter()
                .map(|value| substitute_expr(value, subst))
                .collect(),
        ),
        HirExprKind::Local(slot) => HirExprKind::Local(*slot),
        HirExprKind::Const(id) => HirExprKind::Const(id.clone()),
        HirExprKind::Field { base, index, name } => HirExprKind::Field {
            base: Box::new(substitute_expr(base, subst)),
            index: *index,
            name: name.clone(),
        },
        HirExprKind::Index { base, index } => HirExprKind::Index {
            base: Box::new(substitute_expr(base, subst)),
            index: Box::new(substitute_expr(index, subst)),
        },
        HirExprKind::Unary { op, expr } => HirExprKind::Unary {
            op: *op,
            expr: Box::new(substitute_expr(expr, subst)),
        },
        HirExprKind::Binary { op, lhs, rhs } => HirExprKind::Binary {
            op: *op,
            lhs: Box::new(substitute_expr(lhs, subst)),
            rhs: Box::new(substitute_expr(rhs, subst)),
        },
        HirExprKind::Assign { target, op, value } => HirExprKind::Assign {
            target: substitute_place(target, subst),
            op: *op,
            value: Box::new(substitute_expr(value, subst)),
        },
        HirExprKind::Call { target, args } => HirExprKind::Call {
            target: substitute_target(target, subst),
            args: args.iter().map(|arg| substitute_expr(arg, subst)).collect(),
        },
        HirExprKind::Cast { expr } => HirExprKind::Cast {
            expr: Box::new(substitute_expr(expr, subst)),
        },
        HirExprKind::StructLit { struct_id, fields } => HirExprKind::StructLit {
            struct_id: struct_id.clone(),
            fields: fields
                .iter()
                .map(|field| substitute_expr(field, subst))
                .collect(),
        },
        HirExprKind::EnumCtor {
            enum_id,
            variant,
            fields,
        } => HirExprKind::EnumCtor {
            enum_id: enum_id.clone(),
            variant: *variant,
            fields: fields
                .iter()
                .map(|field| substitute_expr(field, subst))
                .collect(),
        },
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => HirExprKind::If {
            condition: Box::new(substitute_expr(condition, subst)),
            then_block: substitute_block(then_block, subst),
            else_branch: else_branch
                .as_ref()
                .map(|expr| Box::new(substitute_expr(expr, subst))),
        },
        HirExprKind::Match { scrutinee, arms } => HirExprKind::Match {
            scrutinee: Box::new(substitute_expr(scrutinee, subst)),
            arms: arms
                .iter()
                .map(|arm| HirArm {
                    pattern: substitute_pattern(&arm.pattern, subst),
                    guard: arm
                        .guard
                        .as_ref()
                        .map(|guard| substitute_expr(guard, subst)),
                    body: substitute_expr(&arm.body, subst),
                    span: arm.span,
                })
                .collect(),
        },
        HirExprKind::Block(block) => HirExprKind::Block(substitute_block(block, subst)),
        HirExprKind::Borrow { mutable, expr } => HirExprKind::Borrow {
            mutable: *mutable,
            expr: Box::new(substitute_expr(expr, subst)),
        },
        HirExprKind::Deref(expr) => HirExprKind::Deref(Box::new(substitute_expr(expr, subst))),
        HirExprKind::Await(expr) => HirExprKind::Await(Box::new(substitute_expr(expr, subst))),
        HirExprKind::Old(expr) => HirExprKind::Old(Box::new(substitute_expr(expr, subst))),
        HirExprKind::Unsafe(block) => HirExprKind::Unsafe(substitute_block(block, subst)),
        HirExprKind::Closure { function, captures } => HirExprKind::Closure {
            function: function.clone(),
            captures: captures
                .iter()
                .map(|capture| HirCaptureInit {
                    source: substitute_expr(&capture.source, subst),
                    by_ref: capture.by_ref,
                    mutable: capture.mutable,
                })
                .collect(),
        },
        HirExprKind::FnRef {
            function,
            type_args,
            const_args,
        } => HirExprKind::FnRef {
            function: function.clone(),
            type_args: type_args.iter().map(|ty| ty.substitute(subst)).collect(),
            const_args: const_args.clone(),
        },
        HirExprKind::Range {
            start,
            end,
            inclusive,
        } => HirExprKind::Range {
            start: start
                .as_ref()
                .map(|expr| Box::new(substitute_expr(expr, subst))),
            end: end
                .as_ref()
                .map(|expr| Box::new(substitute_expr(expr, subst))),
            inclusive: *inclusive,
        },
    };
    HirExpr {
        kind,
        ty: expr.ty.substitute(subst),
        span: expr.span,
    }
}

fn substitute_target(target: &CallTarget, subst: &Subst) -> CallTarget {
    match target {
        CallTarget::Function {
            id,
            type_args,
            const_args,
        } => CallTarget::Function {
            id: id.clone(),
            type_args: type_args.iter().map(|ty| ty.substitute(subst)).collect(),
            const_args: const_args.clone(),
        },
        CallTarget::Intrinsic(intrinsic) => CallTarget::Intrinsic(*intrinsic),
        CallTarget::TraitMethod {
            trait_id,
            method,
            self_ty,
        } => CallTarget::TraitMethod {
            trait_id: trait_id.clone(),
            method: *method,
            self_ty: self_ty.substitute(subst),
        },
        CallTarget::Dynamic { trait_id, method } => CallTarget::Dynamic {
            trait_id: trait_id.clone(),
            method: *method,
        },
        CallTarget::ClosureValue(expr) => {
            CallTarget::ClosureValue(Box::new(substitute_expr(expr, subst)))
        }
        CallTarget::FnValue(expr) => CallTarget::FnValue(Box::new(substitute_expr(expr, subst))),
    }
}

fn substitute_place(place: &HirPlace, subst: &Subst) -> HirPlace {
    match place {
        HirPlace::Local(slot) => HirPlace::Local(*slot),
        HirPlace::Field { base, index } => HirPlace::Field {
            base: Box::new(substitute_place(base, subst)),
            index: *index,
        },
        HirPlace::Index { base, index } => HirPlace::Index {
            base: Box::new(substitute_place(base, subst)),
            index: Box::new(substitute_expr(index, subst)),
        },
        HirPlace::Deref(expr) => HirPlace::Deref(Box::new(substitute_expr(expr, subst))),
    }
}

fn substitute_pattern(pattern: &HirPattern, subst: &Subst) -> HirPattern {
    HirPattern {
        kind: match &pattern.kind {
            HirPatternKind::Wildcard => HirPatternKind::Wildcard,
            HirPatternKind::Binding {
                slot,
                name,
                mutable,
                by_ref,
            } => HirPatternKind::Binding {
                slot: *slot,
                name: name.clone(),
                mutable: *mutable,
                by_ref: *by_ref,
            },
            HirPatternKind::Literal(literal) => HirPatternKind::Literal(literal.clone()),
            HirPatternKind::Enum {
                enum_id,
                variant,
                payload,
            } => HirPatternKind::Enum {
                enum_id: enum_id.clone(),
                variant: *variant,
                payload: payload
                    .iter()
                    .map(|pattern| substitute_pattern(pattern, subst))
                    .collect(),
            },
            HirPatternKind::Or(alternatives) => HirPatternKind::Or(
                alternatives
                    .iter()
                    .map(|pattern| substitute_pattern(pattern, subst))
                    .collect(),
            ),
        },
        ty: pattern.ty.substitute(subst),
        span: pattern.span,
    }
}
