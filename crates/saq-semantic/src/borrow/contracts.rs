//! Static contract verification.
//!
//! This is deliberately a small abstract interpreter rather than a general
//! theorem prover. It reuses the loop solver's numeric/boolean facts to prove
//! non-constant `requires`, `ensures` and loop-exit invariants in
//! `ContractMode::Static`.

use super::{
    int_facts_compare, loop_assign_state, loop_assume, loop_eval_bool, loop_relation_holds,
    negate_compare, solve_loop_facts, InferredCompareOp, LoopValueState,
};
use crate::hir::*;
use crate::ty::Ty;
use saq_ast::{BinaryOp, UnaryOp};
use saq_common::{CompileOptions, ContractMode, Diagnostic};
use std::collections::BTreeSet;

pub(crate) fn check_program(program: &HirProgram, options: &CompileOptions) -> Vec<Diagnostic> {
    if options.contracts != ContractMode::Static {
        return Vec::new();
    }
    let mut verifier = ContractVerifier {
        program,
        diagnostics: Vec::new(),
        reported_calls: BTreeSet::new(),
    };
    let ids = program.functions.keys().cloned().collect::<Vec<_>>();
    for id in ids {
        let Some(function) = program.functions.get(&id).cloned() else {
            continue;
        };
        verifier.check_function(&function);
    }
    verifier.diagnostics
}

struct ContractVerifier<'a> {
    program: &'a HirProgram,
    diagnostics: Vec<Diagnostic>,
    reported_calls: BTreeSet<(usize, usize)>,
}

#[derive(Default)]
struct Flow {
    normal: Vec<LoopValueState>,
    returns: Vec<(LoopValueState, Option<HirExpr>)>,
}

impl<'a> ContractVerifier<'a> {
    fn check_function(&mut self, function: &HirFunction) {
        let Some(body) = &function.body else {
            return;
        };
        let mut entry = LoopValueState::default();
        for requires in &function.contract.requires {
            loop_assume(requires, true, &mut entry);
        }
        let old = entry.clone();
        let mut flow = self.walk_statements(body, vec![entry], &old);
        if let Some(tail) = &body.tail {
            for state in flow.normal.drain(..) {
                self.check_calls_in_expr(tail, &state);
                flow.returns.push((state, Some((**tail).clone())));
            }
        } else if matches!(function.ret, Ty::Void) {
            for state in flow.normal.drain(..) {
                flow.returns.push((state, None));
            }
        }
        for (state, returned) in flow.returns {
            self.check_ensures(function, state, returned.as_ref(), &old);
        }
    }

    fn check_ensures(
        &mut self,
        function: &HirFunction,
        mut state: LoopValueState,
        returned: Option<&HirExpr>,
        old: &LoopValueState,
    ) {
        if let Some(result_slot) = function.contract.result_slot {
            if let Some(returned) = returned {
                loop_assign_state(&mut state, result_slot, returned);
            }
        }
        for ensures in &function.contract.ensures {
            if eval_bool(ensures, &state, old) != Some(true) {
                self.diagnostics.push(
                    Diagnostic::error(
                        "T125",
                        format!(
                            "static contract check could not prove postcondition of `{}`",
                            function.name
                        ),
                    )
                    .at(ensures.span),
                );
            }
        }
    }

    fn walk_block(
        &mut self,
        block: &HirBlock,
        states: Vec<LoopValueState>,
        old: &LoopValueState,
    ) -> Flow {
        let mut flow = self.walk_statements(block, states, old);
        if let Some(tail) = &block.tail {
            for state in &flow.normal {
                self.check_calls_in_expr(tail, state);
            }
            let tail_flow = self.walk_expr(tail, flow.normal, old);
            flow.normal = tail_flow.normal;
            flow.returns.extend(tail_flow.returns);
        }
        flow
    }

    fn walk_statements(
        &mut self,
        block: &HirBlock,
        mut states: Vec<LoopValueState>,
        old: &LoopValueState,
    ) -> Flow {
        let mut returns = Vec::new();
        for statement in &block.statements {
            if states.is_empty() {
                break;
            }
            match &statement.kind {
                HirStmtKind::Let { slot, init, .. } => {
                    for state in &mut states {
                        state.clear(*slot);
                        if let Some(init) = init {
                            self.check_calls_in_expr(init, state);
                            loop_assign_state(state, *slot, init);
                        }
                    }
                }
                HirStmtKind::Expr(expr) => {
                    let flow = self.walk_expr(expr, states, old);
                    states = flow.normal;
                    returns.extend(flow.returns);
                }
                HirStmtKind::Return(value) => {
                    let moved = std::mem::take(&mut states);
                    for state in moved {
                        if let Some(value) = value {
                            self.check_calls_in_expr(value, &state);
                        }
                        returns.push((state, value.clone()));
                    }
                }
                HirStmtKind::Break | HirStmtKind::Continue => {
                    states.clear();
                }
                HirStmtKind::While { condition, body } => {
                    for state in &states {
                        self.check_calls_in_expr(condition, state);
                    }
                    let flow = self.walk_while(condition, body, states, old);
                    states = flow.normal;
                    returns.extend(flow.returns);
                }
                HirStmtKind::For { iter, body, .. } => {
                    for state in &states {
                        self.check_calls_in_expr(iter, state);
                    }
                    let body_flow = self.walk_block(body, states.clone(), old);
                    returns.extend(body_flow.returns);
                    states = vec![LoopValueState::default()];
                }
                HirStmtKind::Loop { body } => {
                    let body_flow = self.walk_block(body, states.clone(), old);
                    returns.extend(body_flow.returns);
                    states = vec![LoopValueState::default()];
                }
            }
        }
        Flow {
            normal: states,
            returns,
        }
    }

    fn walk_expr(
        &mut self,
        expr: &HirExpr,
        states: Vec<LoopValueState>,
        old: &LoopValueState,
    ) -> Flow {
        for state in &states {
            self.check_calls_in_expr(expr, state);
        }
        match &expr.kind {
            HirExprKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                let mut then_states = Vec::new();
                let mut else_states = Vec::new();
                for state in states {
                    match eval_bool(condition, &state, old) {
                        Some(true) => then_states.push(state),
                        Some(false) => else_states.push(state),
                        None => {
                            let clone = state.clone();
                            then_states.push(state);
                            else_states.push(clone);
                        }
                    }
                }
                for state in &mut then_states {
                    loop_assume(condition, true, state);
                }
                for state in &mut else_states {
                    loop_assume(condition, false, state);
                }
                let then_flow = self.walk_block(then_block, then_states, old);
                let else_flow = if let Some(branch) = else_branch {
                    self.walk_expr(branch, else_states, old)
                } else {
                    Flow {
                        normal: else_states,
                        returns: Vec::new(),
                    }
                };
                let mut returns = then_flow.returns;
                returns.extend(else_flow.returns);
                Flow {
                    normal: merge_states(then_flow.normal, else_flow.normal),
                    returns,
                }
            }
            HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
                self.walk_block(block, states, old)
            }
            HirExprKind::Assign { target, value, .. } => {
                let mut states = states;
                if let HirPlace::Local(slot) = target {
                    for state in &mut states {
                        self.check_calls_in_expr(value, state);
                        loop_assign_state(state, *slot, value);
                    }
                }
                Flow {
                    normal: states,
                    returns: Vec::new(),
                }
            }
            HirExprKind::Match { scrutinee, arms } => {
                for state in &states {
                    self.check_calls_in_expr(scrutinee, state);
                }
                let mut normal = Vec::new();
                let mut returns = Vec::new();
                for state in states {
                    let mut arm_states = Vec::new();
                    for arm in arms {
                        let mut arm_state = state.clone();
                        if let Some(guard) = &arm.guard {
                            self.check_calls_in_expr(guard, &arm_state);
                            loop_assume(guard, true, &mut arm_state);
                        }
                        let flow = self.walk_expr(&arm.body, vec![arm_state], old);
                        normal.extend(flow.normal);
                        returns.extend(flow.returns);
                        if let Some(last) = normal.last() {
                            arm_states.push(last.clone());
                        }
                    }
                    if arm_states.is_empty() {
                        normal.push(state);
                    }
                }
                Flow {
                    normal: merge_all(normal),
                    returns,
                }
            }
            _ => Flow {
                normal: states,
                returns: Vec::new(),
            },
        }
    }

    fn walk_while(
        &mut self,
        condition: &HirExpr,
        body: &HirBlock,
        states: Vec<LoopValueState>,
        old: &LoopValueState,
    ) -> Flow {
        let mut normal = Vec::new();
        let mut returns = Vec::new();
        for state in states {
            let mut body_state = state.clone();
            loop_assume(condition, true, &mut body_state);
            let body_flow = self.walk_block(body, vec![body_state], old);
            returns.extend(body_flow.returns);
            normal.push(
                solve_loop_facts(&state.to_symbolic(), condition, body)
                    .map(|facts| LoopValueState::from_symbolic(&facts))
                    .unwrap_or(state),
            );
        }
        Flow { normal, returns }
    }

    fn check_calls_in_expr(&mut self, expr: &HirExpr, state: &LoopValueState) {
        match &expr.kind {
            HirExprKind::Call { target, args } => {
                if let CallTarget::Function { id, .. } = target {
                    if let Some(callee) = self.program.functions.get(id) {
                        if !callee.contract.requires.is_empty() {
                            let key = (expr.span.start, expr.span.end);
                            if self.reported_calls.insert(key) {
                                let callee_state = bind_call_params(callee, args, state);
                                for requires in &callee.contract.requires {
                                    if eval_bool(requires, &callee_state, state) != Some(true) {
                                        self.diagnostics.push(
                                            Diagnostic::error(
                                                "T124",
                                                format!(
                                                    "static contract check could not prove precondition of `{}`",
                                                    callee.name
                                                ),
                                            )
                                            .at(expr.span),
                                        );
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                for arg in args {
                    self.check_calls_in_expr(arg, state);
                }
            }
            HirExprKind::Field { base, .. } => self.check_calls_in_expr(base, state),
            HirExprKind::Index { base, index } => {
                self.check_calls_in_expr(base, state);
                self.check_calls_in_expr(index, state);
            }
            HirExprKind::Unary { expr, .. }
            | HirExprKind::Borrow { expr, .. }
            | HirExprKind::Deref(expr)
            | HirExprKind::Await(expr)
            | HirExprKind::Old(expr)
            | HirExprKind::Cast { expr } => self.check_calls_in_expr(expr, state),
            HirExprKind::Binary { lhs, rhs, .. } => {
                self.check_calls_in_expr(lhs, state);
                self.check_calls_in_expr(rhs, state);
            }
            HirExprKind::Assign { value, .. } => self.check_calls_in_expr(value, state),
            HirExprKind::Array(items) => {
                for item in items {
                    self.check_calls_in_expr(item, state);
                }
            }
            HirExprKind::StructLit { fields, .. } | HirExprKind::EnumCtor { fields, .. } => {
                for field in fields {
                    self.check_calls_in_expr(field, state);
                }
            }
            HirExprKind::If { condition, .. } => {
                self.check_calls_in_expr(condition, state);
            }
            HirExprKind::Match { scrutinee, .. } => {
                self.check_calls_in_expr(scrutinee, state);
            }
            HirExprKind::Block(_) | HirExprKind::Unsafe(_) => {}
            HirExprKind::Closure { captures, .. } => {
                for capture in captures {
                    self.check_calls_in_expr(&capture.source, state);
                }
            }
            HirExprKind::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.check_calls_in_expr(start, state);
                }
                if let Some(end) = end {
                    self.check_calls_in_expr(end, state);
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
}

fn merge_states(left: Vec<LoopValueState>, right: Vec<LoopValueState>) -> Vec<LoopValueState> {
    let mut states = left;
    states.extend(right);
    merge_all(states)
}

fn merge_all(states: Vec<LoopValueState>) -> Vec<LoopValueState> {
    if states.len() <= 1 {
        return states;
    }
    let mut merged = states[0].clone();
    for state in states.iter().skip(1) {
        merged = super::loop_intersect(&merged, state);
    }
    vec![merged]
}

fn bind_call_params(
    callee: &HirFunction,
    args: &[HirExpr],
    caller: &LoopValueState,
) -> LoopValueState {
    let mut mapping = std::collections::BTreeMap::new();
    for (param, arg) in callee.params.iter().zip(args) {
        if let HirExprKind::Local(source) = &arg.kind {
            mapping.insert(*source, param.slot);
        }
    }
    let mut state = LoopValueState::default();
    for (param, arg) in callee.params.iter().zip(args) {
        if let HirExprKind::Local(source) = &arg.kind {
            if let Some(facts) = caller.ints.get(source) {
                for (op, value) in facts {
                    super::loop_add_int_fact(&mut state, param.slot, *op, *value);
                }
            }
        }
        if let Some(value) = loop_eval_bool(arg, caller) {
            state.bools.insert(param.slot, value);
        }
        let (lower, upper) = eval_int_bounds(arg, caller, caller);
        if let (Some(lower), Some(upper)) = (lower, upper) {
            if lower == upper {
                super::loop_add_int_fact(&mut state, param.slot, InferredCompareOp::Eq, lower);
            } else if lower <= upper {
                super::loop_add_int_fact(&mut state, param.slot, InferredCompareOp::Ge, lower);
                super::loop_add_int_fact(&mut state, param.slot, InferredCompareOp::Le, upper);
            }
        } else if let Some(lower) = lower {
            super::loop_add_int_fact(&mut state, param.slot, InferredCompareOp::Ge, lower);
        } else if let Some(upper) = upper {
            super::loop_add_int_fact(&mut state, param.slot, InferredCompareOp::Le, upper);
        }
    }
    for (left, op, right) in &caller.relations {
        if let (Some(left), Some(right)) = (mapping.get(left), mapping.get(right)) {
            super::loop_add_relation(&mut state, *left, *op, *right);
        }
    }
    state
}

fn eval_bool(expr: &HirExpr, state: &LoopValueState, old: &LoopValueState) -> Option<bool> {
    if !contains_old(expr) {
        return loop_eval_bool(expr, state);
    }
    match &expr.kind {
        HirExprKind::Old(inner) => eval_bool(inner, old, old),
        HirExprKind::Bool(value) => Some(*value),
        HirExprKind::Local(slot) => state.bools.get(slot).copied(),
        HirExprKind::Unary {
            op: UnaryOp::Not,
            expr,
        } => Some(!eval_bool(expr, state, old)?),
        HirExprKind::Binary { op, lhs, rhs } => match op {
            BinaryOp::And => Some(eval_bool(lhs, state, old)? && eval_bool(rhs, state, old)?),
            BinaryOp::Or => Some(eval_bool(lhs, state, old)? || eval_bool(rhs, state, old)?),
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                let relation = match op {
                    BinaryOp::Eq => InferredCompareOp::Eq,
                    BinaryOp::Ne => InferredCompareOp::Ne,
                    BinaryOp::Lt => InferredCompareOp::Lt,
                    BinaryOp::Le => InferredCompareOp::Le,
                    BinaryOp::Gt => InferredCompareOp::Gt,
                    BinaryOp::Ge => InferredCompareOp::Ge,
                    _ => return None,
                };
                if let (HirExprKind::Local(left), HirExprKind::Local(right)) =
                    (&lhs.kind, &rhs.kind)
                {
                    if let Some(value) = loop_relation_holds(state, *left, relation, *right) {
                        return Some(value);
                    }
                }
                if let (HirExprKind::Local(slot), Some(value)) =
                    (&lhs.kind, exact_int(rhs, state, old))
                {
                    return compare_local(state, *slot, relation, value);
                }
                if let (Some(value), HirExprKind::Local(slot)) =
                    (exact_int(lhs, state, old), &rhs.kind)
                {
                    return compare_local(state, *slot, flip_relation(relation), value);
                }
                let left = eval_int_bounds(lhs, state, old);
                let right = eval_int_bounds(rhs, state, old);
                if let (Some(left), Some(right)) = (exact_bounds(left), exact_bounds(right)) {
                    return Some(compare_int_values(relation, left, right));
                }
                if let (Some(right), Some((lower, upper))) = (exact_bounds(right), Some(left)) {
                    return compare_bounds(lower, upper, relation, right);
                }
                if let (Some(left), Some((lower, upper))) = (exact_bounds(left), Some(right)) {
                    return compare_bounds(lower, upper, flip_relation(relation), left);
                }
                None
            }
            _ => None,
        },
        _ => None,
    }
}

fn contains_old(expr: &HirExpr) -> bool {
    match &expr.kind {
        HirExprKind::Old(_) => true,
        HirExprKind::Field { base, .. } => contains_old(base),
        HirExprKind::Index { base, index } => contains_old(base) || contains_old(index),
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr)
        | HirExprKind::Cast { expr } => contains_old(expr),
        HirExprKind::Binary { lhs, rhs, .. } => contains_old(lhs) || contains_old(rhs),
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            contains_old(condition)
                || contains_old_block(then_block)
                || else_branch.as_deref().is_some_and(contains_old)
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => contains_old_block(block),
        HirExprKind::Call { args, .. } | HirExprKind::Array(args) => args.iter().any(contains_old),
        _ => false,
    }
}

fn contains_old_block(block: &HirBlock) -> bool {
    block
        .statements
        .iter()
        .any(|statement| match &statement.kind {
            HirStmtKind::Let { init, .. } => init.as_ref().is_some_and(contains_old),
            HirStmtKind::Expr(expr) => contains_old(expr),
            HirStmtKind::Return(value) => value.as_ref().is_some_and(contains_old),
            HirStmtKind::While { condition, body } => {
                contains_old(condition) || contains_old_block(body)
            }
            HirStmtKind::For { iter, body, .. } => contains_old(iter) || contains_old_block(body),
            HirStmtKind::Loop { body } => contains_old_block(body),
            HirStmtKind::Break | HirStmtKind::Continue => false,
        })
        || block.tail.as_deref().is_some_and(contains_old)
}

fn eval_int_bounds(
    expr: &HirExpr,
    state: &LoopValueState,
    old: &LoopValueState,
) -> (Option<i128>, Option<i128>) {
    match &expr.kind {
        HirExprKind::Int { value, .. } => {
            let value = *value as i128;
            (Some(value), Some(value))
        }
        HirExprKind::Local(slot) => state
            .ints
            .get(slot)
            .map(|facts| super::int_facts_bounds(facts))
            .unwrap_or((None, None)),
        HirExprKind::Old(inner) => eval_int_bounds(inner, old, old),
        HirExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => {
            let (lower, upper) = eval_int_bounds(expr, state, old);
            (
                upper.and_then(i128::checked_neg),
                lower.and_then(i128::checked_neg),
            )
        }
        HirExprKind::Binary { op, lhs, rhs } => {
            let (left_lower, left_upper) = eval_int_bounds(lhs, state, old);
            let (right_lower, right_upper) = eval_int_bounds(rhs, state, old);
            match op {
                BinaryOp::Add => (
                    add_bounds(left_lower, right_lower),
                    add_bounds(left_upper, right_upper),
                ),
                BinaryOp::Sub => (
                    sub_bounds(left_lower, right_upper),
                    sub_bounds(left_upper, right_lower),
                ),
                _ => (None, None),
            }
        }
        _ => (None, None),
    }
}

fn add_bounds(left: Option<i128>, right: Option<i128>) -> Option<i128> {
    left.and_then(|left| right.and_then(|right| left.checked_add(right)))
}

fn sub_bounds(left: Option<i128>, right: Option<i128>) -> Option<i128> {
    left.and_then(|left| right.and_then(|right| left.checked_sub(right)))
}

fn exact_int(expr: &HirExpr, state: &LoopValueState, old: &LoopValueState) -> Option<i128> {
    exact_bounds(eval_int_bounds(expr, state, old))
}

fn exact_bounds(bounds: (Option<i128>, Option<i128>)) -> Option<i128> {
    match bounds {
        (Some(lower), Some(upper)) if lower == upper => Some(lower),
        _ => None,
    }
}

fn compare_local(
    state: &LoopValueState,
    slot: LocalId,
    op: InferredCompareOp,
    value: i128,
) -> Option<bool> {
    let facts = state.ints.get(&slot)?;
    if facts
        .iter()
        .any(|(fact, candidate)| *fact == op && *candidate == value)
    {
        return Some(true);
    }
    if facts
        .iter()
        .any(|(fact, candidate)| *fact == negate_compare(op) && *candidate == value)
    {
        return Some(false);
    }
    compare_bounds(
        facts
            .iter()
            .fold(None, |bound, (fact, candidate)| match fact {
                InferredCompareOp::Eq => Some(candidate),
                InferredCompareOp::Ge => bound.or(Some(candidate)),
                _ => bound,
            })
            .copied(),
        facts
            .iter()
            .fold(None, |bound, (fact, candidate)| match fact {
                InferredCompareOp::Eq => Some(candidate),
                InferredCompareOp::Le => bound.or(Some(candidate)),
                _ => bound,
            })
            .copied(),
        op,
        value,
    )
}

fn compare_bounds(
    lower: Option<i128>,
    upper: Option<i128>,
    op: InferredCompareOp,
    value: i128,
) -> Option<bool> {
    let mut facts = Vec::new();
    if let (Some(lower), Some(upper)) = (lower, upper) {
        if lower == upper {
            facts.push((InferredCompareOp::Eq, lower));
        } else {
            facts.push((InferredCompareOp::Ge, lower));
            facts.push((InferredCompareOp::Le, upper));
        }
    } else if let Some(lower) = lower {
        facts.push((InferredCompareOp::Ge, lower));
    } else if let Some(upper) = upper {
        facts.push((InferredCompareOp::Le, upper));
    }
    int_facts_compare(&facts, op, value)
}

fn flip_relation(op: InferredCompareOp) -> InferredCompareOp {
    match op {
        InferredCompareOp::Eq => InferredCompareOp::Eq,
        InferredCompareOp::Ne => InferredCompareOp::Ne,
        InferredCompareOp::Lt => InferredCompareOp::Gt,
        InferredCompareOp::Le => InferredCompareOp::Ge,
        InferredCompareOp::Gt => InferredCompareOp::Lt,
        InferredCompareOp::Ge => InferredCompareOp::Le,
    }
}

fn compare_int_values(op: InferredCompareOp, left: i128, right: i128) -> bool {
    match op {
        InferredCompareOp::Eq => left == right,
        InferredCompareOp::Ne => left != right,
        InferredCompareOp::Lt => left < right,
        InferredCompareOp::Le => left <= right,
        InferredCompareOp::Gt => left > right,
        InferredCompareOp::Ge => left >= right,
    }
}
