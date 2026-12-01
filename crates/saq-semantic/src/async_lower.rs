//! Normalize arbitrary `await` expressions into explicit local temporaries.
//!
//! The LLVM state machine only supports suspension at statement boundaries:
//! values that are live across an `await` must live in the async frame, not in
//! LLVM SSA temporaries. This pass performs a small ANF-style lowering that
//! preserves left-to-right evaluation order and `&&`/`||` short-circuiting.

use crate::hir::*;
use crate::ty::Ty;

pub fn lower_async_body(body: HirBlock, next_local: &mut LocalId) -> HirBlock {
    let mut lowerer = AwaitLowerer { next_local };
    lowerer.lower_block(body)
}

/// Lower one async contract expression without moving it out of the contract.
/// A block expression is returned when suspension/hoisting needs statements.
pub fn lower_async_contract_expr(expr: HirExpr, next_local: &mut LocalId) -> HirExpr {
    let mut lowerer = AwaitLowerer { next_local };
    lowerer.lower_branch_expr(expr)
}

struct AwaitLowerer<'a> {
    next_local: &'a mut LocalId,
}

impl AwaitLowerer<'_> {
    fn fresh_local(&mut self) -> LocalId {
        let local = *self.next_local;
        *self.next_local += 1;
        local
    }

    fn bind(&mut self, expr: HirExpr, out: &mut Vec<HirStmt>) -> HirExpr {
        if matches!(expr.ty, Ty::Void) {
            return expr;
        }
        let slot = self.fresh_local();
        let ty = expr.ty.clone();
        let span = expr.span;
        out.push(HirStmt {
            kind: HirStmtKind::Let {
                slot,
                name: format!("__await_tmp{slot}"),
                mutable: false,
                ty: ty.clone(),
                init: Some(expr),
            },
            span,
        });
        HirExpr::new(HirExprKind::Local(slot), ty, span)
    }

    fn lower_block(&mut self, block: HirBlock) -> HirBlock {
        let mut statements = Vec::new();
        for statement in block.statements {
            self.lower_statement(statement, &mut statements);
        }
        let tail = block.tail.map(|tail| {
            let mut tail_statements = Vec::new();
            let tail = self.lower_expr(*tail, &mut tail_statements);
            statements.extend(tail_statements);
            Box::new(tail)
        });
        HirBlock {
            statements,
            tail,
            span: block.span,
        }
    }

    fn lower_branch_expr(&mut self, expr: HirExpr) -> HirExpr {
        let span = expr.span;
        let ty = expr.ty.clone();
        let mut statements = Vec::new();
        let tail = self.lower_expr(expr, &mut statements);
        if statements.is_empty() {
            tail
        } else {
            HirExpr::new(
                HirExprKind::Block(HirBlock {
                    statements,
                    tail: Some(Box::new(tail)),
                    span,
                }),
                ty,
                span,
            )
        }
    }

    fn lower_statement(&mut self, statement: HirStmt, out: &mut Vec<HirStmt>) {
        let span = statement.span;
        match statement.kind {
            HirStmtKind::Let {
                slot,
                name,
                mutable,
                ty,
                init,
            } => {
                let init = init.map(|init| self.lower_expr(init, out));
                out.push(HirStmt {
                    kind: HirStmtKind::Let {
                        slot,
                        name,
                        mutable,
                        ty,
                        init,
                    },
                    span,
                });
            }
            HirStmtKind::Expr(expr) => {
                let expr = self.lower_expr(expr, out);
                out.push(HirStmt {
                    kind: HirStmtKind::Expr(expr),
                    span,
                });
            }
            HirStmtKind::Return(value) => {
                let value = value.map(|value| self.lower_expr(value, out));
                out.push(HirStmt {
                    kind: HirStmtKind::Return(value),
                    span,
                });
            }
            HirStmtKind::While { condition, body } => {
                let mut condition_statements = Vec::new();
                let condition = self.lower_expr(condition, &mut condition_statements);
                let condition = if condition_statements.is_empty() {
                    condition
                } else {
                    HirExpr::new(
                        HirExprKind::Block(HirBlock {
                            statements: condition_statements,
                            tail: Some(Box::new(condition)),
                            span,
                        }),
                        Ty::Bool,
                        span,
                    )
                };
                let body = self.lower_block(body);
                out.push(HirStmt {
                    kind: HirStmtKind::While { condition, body },
                    span,
                });
            }
            HirStmtKind::For {
                slot,
                name,
                mutable,
                element_ty,
                iter,
                kind,
                body,
            } => {
                let iter = match (&iter.kind, kind) {
                    (
                        HirExprKind::Range {
                            start,
                            end,
                            inclusive,
                        },
                        ForKind::Range { .. },
                    ) => {
                        let start = start
                            .as_deref()
                            .map(|start| Box::new(self.lower_branch_expr(start.clone())));
                        let end = end
                            .as_deref()
                            .map(|end| Box::new(self.lower_branch_expr(end.clone())));
                        HirExpr::new(
                            HirExprKind::Range {
                                start,
                                end,
                                inclusive: *inclusive,
                            },
                            iter.ty.clone(),
                            iter.span,
                        )
                    }
                    _ => self.lower_branch_expr(iter),
                };
                let body = self.lower_block(body);
                out.push(HirStmt {
                    kind: HirStmtKind::For {
                        slot,
                        name,
                        mutable,
                        element_ty,
                        iter,
                        kind,
                        body,
                    },
                    span,
                });
            }
            HirStmtKind::Loop { body } => {
                let body = self.lower_block(body);
                out.push(HirStmt {
                    kind: HirStmtKind::Loop { body },
                    span,
                });
            }
            HirStmtKind::Break => out.push(HirStmt {
                kind: HirStmtKind::Break,
                span,
            }),
            HirStmtKind::Continue => out.push(HirStmt {
                kind: HirStmtKind::Continue,
                span,
            }),
        }
    }

    fn lower_place(&mut self, place: HirPlace, out: &mut Vec<HirStmt>) -> HirPlace {
        match place {
            HirPlace::Local(slot) => HirPlace::Local(slot),
            HirPlace::Field { base, index } => HirPlace::Field {
                base: Box::new(self.lower_place(*base, out)),
                index,
            },
            HirPlace::Index { base, index } => {
                let base = self.lower_place(*base, out);
                let index = self.lower_expr(*index, out);
                HirPlace::Index {
                    base: Box::new(base),
                    index: Box::new(index),
                }
            }
            HirPlace::Deref(expr) => HirPlace::Deref(Box::new(self.lower_expr(*expr, out))),
        }
    }

    fn lower_sequence(&mut self, exprs: Vec<HirExpr>, out: &mut Vec<HirStmt>) -> Vec<HirExpr> {
        let mut lowered: Vec<HirExpr> = Vec::new();
        for expr in exprs {
            let mut statements = Vec::new();
            let expr = self.lower_expr(expr, &mut statements);
            if !statements.is_empty() || contains_await(&expr) {
                for previous in &mut lowered {
                    let old = previous.clone();
                    *previous = self.bind(old, out);
                }
            }
            out.extend(statements);
            lowered.push(expr);
        }
        lowered
    }

    fn lower_captures(
        &mut self,
        captures: Vec<HirCaptureInit>,
        out: &mut Vec<HirStmt>,
    ) -> Vec<HirCaptureInit> {
        let mut lowered: Vec<HirCaptureInit> = Vec::new();
        for mut capture in captures {
            let mut statements = Vec::new();
            capture.source = self.lower_expr(capture.source, &mut statements);
            if !statements.is_empty() || contains_await(&capture.source) {
                for previous in &mut lowered {
                    let old = previous.source.clone();
                    previous.source = self.bind(old, out);
                }
            }
            out.extend(statements);
            lowered.push(capture);
        }
        lowered
    }

    fn lower_expr(&mut self, expr: HirExpr, out: &mut Vec<HirStmt>) -> HirExpr {
        let span = expr.span;
        let ty = expr.ty.clone();
        match expr.kind {
            HirExprKind::Await(inner) => {
                let inner = self.lower_expr(*inner, out);
                let await_expr =
                    HirExpr::new(HirExprKind::Await(Box::new(inner)), ty.clone(), span);
                if matches!(ty, Ty::Void) {
                    out.push(HirStmt {
                        kind: HirStmtKind::Expr(await_expr),
                        span,
                    });
                    HirExpr::new(HirExprKind::Unit, Ty::Void, span)
                } else {
                    let slot = self.fresh_local();
                    out.push(HirStmt {
                        kind: HirStmtKind::Let {
                            slot,
                            name: format!("__await{slot}"),
                            mutable: false,
                            ty: ty.clone(),
                            init: Some(await_expr),
                        },
                        span,
                    });
                    HirExpr::new(HirExprKind::Local(slot), ty, span)
                }
            }
            HirExprKind::Int { value } => HirExpr::new(HirExprKind::Int { value }, ty, span),
            HirExprKind::Float { value } => HirExpr::new(HirExprKind::Float { value }, ty, span),
            HirExprKind::Bool(value) => HirExpr::new(HirExprKind::Bool(value), ty, span),
            HirExprKind::Char(value) => HirExpr::new(HirExprKind::Char(value), ty, span),
            HirExprKind::Str(value) => HirExpr::new(HirExprKind::Str(value), ty, span),
            HirExprKind::Unit => HirExpr::new(HirExprKind::Unit, ty, span),
            HirExprKind::SizeOf(value) => HirExpr::new(HirExprKind::SizeOf(value), ty, span),
            HirExprKind::Local(slot) => HirExpr::new(HirExprKind::Local(slot), ty, span),
            HirExprKind::Const(id) => HirExpr::new(HirExprKind::Const(id), ty, span),
            HirExprKind::Field { base, index, name } => {
                let base = self.lower_expr(*base, out);
                HirExpr::new(
                    HirExprKind::Field {
                        base: Box::new(base),
                        index,
                        name,
                    },
                    ty,
                    span,
                )
            }
            HirExprKind::Index { base, index } => {
                let base = self.lower_expr(*base, out);
                let mut index_statements = Vec::new();
                let mut index = self.lower_expr(*index, &mut index_statements);
                let base_suspends = contains_await(&base);
                let index_suspends = contains_await(&index);
                if base_suspends || index_suspends || !index_statements.is_empty() {
                    let base = self.bind(base, out);
                    out.extend(index_statements);
                    if contains_await(&index) {
                        index = self.bind(index, out);
                    }
                    HirExpr::new(
                        HirExprKind::Index {
                            base: Box::new(base),
                            index: Box::new(index),
                        },
                        ty,
                        span,
                    )
                } else {
                    HirExpr::new(
                        HirExprKind::Index {
                            base: Box::new(base),
                            index: Box::new(index),
                        },
                        ty,
                        span,
                    )
                }
            }
            HirExprKind::Unary { op, expr } => {
                let expr = self.lower_expr(*expr, out);
                HirExpr::new(
                    HirExprKind::Unary {
                        op,
                        expr: Box::new(expr),
                    },
                    ty,
                    span,
                )
            }
            HirExprKind::Binary { op, lhs, rhs } => {
                if matches!(op, saq_ast::BinaryOp::And | saq_ast::BinaryOp::Or) {
                    let lhs = self.lower_expr(*lhs, out);
                    let mut rhs_statements = Vec::new();
                    let rhs = self.lower_expr(*rhs, &mut rhs_statements);
                    let rhs_block = if rhs_statements.is_empty() {
                        rhs
                    } else {
                        HirExpr::new(
                            HirExprKind::Block(HirBlock {
                                statements: rhs_statements,
                                tail: Some(Box::new(rhs)),
                                span,
                            }),
                            Ty::Bool,
                            span,
                        )
                    };
                    let (then_block, else_branch) = if matches!(op, saq_ast::BinaryOp::And) {
                        (
                            HirBlock {
                                statements: Vec::new(),
                                tail: Some(Box::new(rhs_block)),
                                span,
                            },
                            HirExpr::new(HirExprKind::Bool(false), Ty::Bool, span),
                        )
                    } else {
                        (
                            HirBlock {
                                statements: Vec::new(),
                                tail: Some(Box::new(HirExpr::new(
                                    HirExprKind::Bool(true),
                                    Ty::Bool,
                                    span,
                                ))),
                                span,
                            },
                            rhs_block,
                        )
                    };
                    HirExpr::new(
                        HirExprKind::If {
                            condition: Box::new(lhs),
                            then_block,
                            else_branch: Some(Box::new(else_branch)),
                        },
                        ty,
                        span,
                    )
                } else {
                    let lhs = self.lower_expr(*lhs, out);
                    let mut rhs_statements = Vec::new();
                    let rhs = self.lower_expr(*rhs, &mut rhs_statements);
                    let lhs = if !rhs_statements.is_empty() || contains_await(&rhs) {
                        self.bind(lhs, out)
                    } else {
                        lhs
                    };
                    out.extend(rhs_statements);
                    HirExpr::new(
                        HirExprKind::Binary {
                            op,
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        },
                        ty,
                        span,
                    )
                }
            }
            HirExprKind::Assign { target, op, value } => {
                let target = self.lower_place(target, out);
                let mut value_statements = Vec::new();
                let value = self.lower_expr(*value, &mut value_statements);
                let needs_bind = !value_statements.is_empty() || contains_await(&value);
                out.extend(value_statements);
                let value = if needs_bind {
                    self.bind(value, out)
                } else {
                    value
                };
                HirExpr::new(
                    HirExprKind::Assign {
                        target,
                        op,
                        value: Box::new(value),
                    },
                    ty,
                    span,
                )
            }
            HirExprKind::Call { target, args } => {
                let mut target = target;
                let mut callee_needs_binding = false;
                match &mut target {
                    CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) => {
                        let lowered = self.lower_expr((**callee).clone(), out);
                        **callee = lowered;
                        callee_needs_binding = args.iter().any(contains_await);
                    }
                    _ => {}
                }
                if callee_needs_binding {
                    if let CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) =
                        &mut target
                    {
                        let old = (**callee).clone();
                        **callee = self.bind(old, out);
                    }
                }
                let args = self.lower_sequence(args, out);
                HirExpr::new(HirExprKind::Call { target, args }, ty, span)
            }
            HirExprKind::Cast { expr } => {
                let expr = self.lower_expr(*expr, out);
                HirExpr::new(
                    HirExprKind::Cast {
                        expr: Box::new(expr),
                    },
                    ty,
                    span,
                )
            }
            HirExprKind::StructLit { struct_id, fields } => {
                let fields = self.lower_sequence(fields, out);
                HirExpr::new(HirExprKind::StructLit { struct_id, fields }, ty, span)
            }
            HirExprKind::EnumCtor {
                enum_id,
                variant,
                fields,
            } => {
                let fields = self.lower_sequence(fields, out);
                HirExpr::new(
                    HirExprKind::EnumCtor {
                        enum_id,
                        variant,
                        fields,
                    },
                    ty,
                    span,
                )
            }
            HirExprKind::Array(values) => {
                let values = self.lower_sequence(values, out);
                HirExpr::new(HirExprKind::Array(values), ty, span)
            }
            HirExprKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                let condition = self.lower_expr(*condition, out);
                let then_block = self.lower_block(then_block);
                let else_branch =
                    else_branch.map(|branch| Box::new(self.lower_branch_expr(*branch)));
                HirExpr::new(
                    HirExprKind::If {
                        condition: Box::new(condition),
                        then_block,
                        else_branch,
                    },
                    ty,
                    span,
                )
            }
            HirExprKind::Match { scrutinee, arms } => {
                let scrutinee = self.lower_expr(*scrutinee, out);
                let arms = arms
                    .into_iter()
                    .map(|arm| HirArm {
                        pattern: arm.pattern,
                        guard: arm.guard.map(|guard| self.lower_branch_expr(guard)),
                        body: self.lower_branch_expr(arm.body),
                        span: arm.span,
                    })
                    .collect();
                HirExpr::new(
                    HirExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms,
                    },
                    ty,
                    span,
                )
            }
            HirExprKind::Block(block) => {
                let block = self.lower_block(block);
                HirExpr::new(HirExprKind::Block(block), ty, span)
            }
            HirExprKind::Borrow { mutable, expr } => {
                let expr = self.lower_expr(*expr, out);
                HirExpr::new(
                    HirExprKind::Borrow {
                        mutable,
                        expr: Box::new(expr),
                    },
                    ty,
                    span,
                )
            }
            HirExprKind::Deref(expr) => {
                let expr = self.lower_expr(*expr, out);
                HirExpr::new(HirExprKind::Deref(Box::new(expr)), ty, span)
            }
            HirExprKind::Old(inner) => {
                let inner = self.lower_branch_expr(*inner);
                HirExpr::new(HirExprKind::Old(Box::new(inner)), ty, span)
            }
            HirExprKind::Unsafe(block) => {
                let block = self.lower_block(block);
                HirExpr::new(HirExprKind::Unsafe(block), ty, span)
            }
            HirExprKind::Closure { function, captures } => {
                let captures = self.lower_captures(captures, out);
                HirExpr::new(HirExprKind::Closure { function, captures }, ty, span)
            }
            HirExprKind::FnRef {
                function,
                type_args,
                const_args,
            } => HirExpr::new(
                HirExprKind::FnRef {
                    function,
                    type_args,
                    const_args,
                },
                ty,
                span,
            ),
            HirExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let mut start = start.map(|start| self.lower_expr(*start, out));
                let mut end_statements = Vec::new();
                let end = end.map(|end| self.lower_expr(*end, &mut end_statements));
                if !end_statements.is_empty() || end.as_ref().map(contains_await).unwrap_or(false) {
                    if let Some(value) = start.take() {
                        start = Some(self.bind(value, out));
                    }
                }
                out.extend(end_statements);
                HirExpr::new(
                    HirExprKind::Range {
                        start: start.map(Box::new),
                        end: end.map(Box::new),
                        inclusive,
                    },
                    ty,
                    span,
                )
            }
        }
    }
}

pub fn contains_await(expr: &HirExpr) -> bool {
    match &expr.kind {
        HirExprKind::Await(_) => true,
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            contains_await(condition)
                || block_contains_await(then_block)
                || else_branch.as_deref().map(contains_await).unwrap_or(false)
        }
        HirExprKind::Match { scrutinee, arms } => {
            contains_await(scrutinee)
                || arms.iter().any(|arm| {
                    arm.guard.as_ref().map(contains_await).unwrap_or(false)
                        || contains_await(&arm.body)
                })
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => block_contains_await(block),
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Old(expr) => contains_await(expr),
        HirExprKind::Binary { lhs, rhs, .. } => contains_await(lhs) || contains_await(rhs),
        HirExprKind::Assign { target, value, .. } => {
            place_contains_await(target) || contains_await(value)
        }
        HirExprKind::Call { target, args } => {
            let target_await = match target {
                CallTarget::ClosureValue(expr) | CallTarget::FnValue(expr) => contains_await(expr),
                _ => false,
            };
            target_await || args.iter().any(contains_await)
        }
        HirExprKind::StructLit { fields, .. }
        | HirExprKind::EnumCtor { fields, .. }
        | HirExprKind::Array(fields) => fields.iter().any(contains_await),
        HirExprKind::Field { base, .. } => contains_await(base),
        HirExprKind::Index { base, index } => contains_await(base) || contains_await(index),
        HirExprKind::Closure { captures, .. } => captures
            .iter()
            .any(|capture| contains_await(&capture.source)),
        HirExprKind::Range { start, end, .. } => {
            start.as_deref().map(contains_await).unwrap_or(false)
                || end.as_deref().map(contains_await).unwrap_or(false)
        }
        _ => false,
    }
}

fn place_contains_await(place: &HirPlace) -> bool {
    match place {
        HirPlace::Local(_) => false,
        HirPlace::Field { base, .. } => place_contains_await(base),
        HirPlace::Index { base, index } => place_contains_await(base) || contains_await(index),
        HirPlace::Deref(expr) => contains_await(expr),
    }
}

fn block_contains_await(block: &HirBlock) -> bool {
    block
        .statements
        .iter()
        .any(|statement| match &statement.kind {
            HirStmtKind::Let { init, .. } => init.as_ref().map(contains_await).unwrap_or(false),
            HirStmtKind::Expr(expr) => contains_await(expr),
            HirStmtKind::Return(expr) => expr.as_ref().map(contains_await).unwrap_or(false),
            HirStmtKind::While { condition, body } => {
                contains_await(condition) || block_contains_await(body)
            }
            HirStmtKind::For { iter, body, .. } => {
                contains_await(iter) || block_contains_await(body)
            }
            HirStmtKind::Loop { body } => block_contains_await(body),
            HirStmtKind::Break | HirStmtKind::Continue => false,
        })
        || block.tail.as_deref().map(contains_await).unwrap_or(false)
}
