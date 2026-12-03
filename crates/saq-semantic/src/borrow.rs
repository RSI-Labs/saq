//! Ownership, move and NLL borrow checking.
//!
//! The checker builds a small control-flow graph while it walks the HIR. A
//! borrow creates a loan with a place (root local plus field/index projections)
//! and, for reborrows, a parent loan. Reference values are tracked as sets of
//! possible loans; branches and loops merge those sets.
//!
//! After the graph is built, every loan gets a non-lexical region: the points
//! that are both reachable from the loan's creation and can reach one of its
//! uses. Conflicts are checked only against loans whose regions contain the
//! current point. This is what lets a borrow end at its last use instead of at
//! the end of the enclosing lexical scope, and it lets a mutable borrow be
//! reborrowed without treating the parent loan as a simultaneous conflicting
//! loan.
//!
//! Disjoint field/index places do not overlap, so `&mut value.left` and
//! `&mut value.right` are accepted. Dynamic indices are conservatively treated
//! as overlapping all indices of the same array.

use crate::hir::*;
use crate::ty::Ty;
use saq_ast::{BinaryOp, UnaryOp};
use saq_common::{Diagnostic, Span};

mod contracts;

pub(crate) use contracts::check_program as check_contracts;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

pub fn check_program(program: &HirProgram) -> Vec<Diagnostic> {
    let mut summaries = RefSummaries::default();
    summaries.build(program);
    let mut diagnostics = Vec::new();
    for function in program.functions.values() {
        if function.body.is_none() || function.is_extern() {
            continue;
        }
        let mut checker = BorrowChecker::new(program, function, &summaries);
        checker.check_function();
        diagnostics.extend(checker.diagnostics);
    }
    diagnostics
}

/// Body-inferred return-source sets for every function. These are the same
/// flow-sensitive summaries the NLL checker uses at call sites, exposed so
/// module interfaces can publish precise elided-lifetime metadata instead of
/// conservatively tying every reference parameter.
#[derive(Clone, Debug, Default)]
pub struct InferredReturnSources {
    pub params: BTreeSet<usize>,
    /// Predicate-sensitive alternatives keyed by a boolean parameter index.
    pub conditionals: Vec<InferredConditionalSources>,
    /// For bool-returning functions: the parameter predicate equivalent to
    /// the returned boolean, when it can be inferred.
    pub return_predicate: Option<InferredPredicate>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InferredPredicate {
    BoolParam {
        index: usize,
    },
    Compare {
        index: usize,
        op: InferredCompareOp,
        value: i64,
    },
    CompareParams {
        left: usize,
        right: usize,
        op: InferredCompareOp,
    },
    Not {
        expr: Box<InferredPredicate>,
    },
    And {
        left: Box<InferredPredicate>,
        right: Box<InferredPredicate>,
    },
    Or {
        left: Box<InferredPredicate>,
        right: Box<InferredPredicate>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferredCompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Debug)]
pub struct InferredConditionalSources {
    pub predicate: InferredPredicate,
    pub when_true: BTreeSet<usize>,
    pub when_false: BTreeSet<usize>,
}

pub fn inferred_return_sources(
    program: &HirProgram,
) -> BTreeMap<FunctionId, InferredReturnSources> {
    let mut summaries = RefSummaries::default();
    summaries.build(program);
    summaries
        .by_id
        .into_iter()
        .map(|(id, summary)| {
            (
                id,
                InferredReturnSources {
                    params: summary.params,
                    conditionals: summary
                        .conditionals
                        .into_iter()
                        .map(|conditional| InferredConditionalSources {
                            predicate: conditional.predicate,
                            when_true: conditional.when_true,
                            when_false: conditional.when_false,
                        })
                        .collect(),
                    return_predicate: summary.return_predicate,
                },
            )
        })
        .collect()
}

type NodeId = usize;
type LoanId = usize;
type RefSet = BTreeSet<LoanId>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum PlaceRoot {
    Local(LocalId),
    /// The value behind a reference parameter or capture. Two references to the
    /// same external parameter share this root, which is enough to enforce
    /// reborrow rules inside a function.
    Referent(LocalId),
    /// A temporary whose identity is only needed to keep unrelated temporary
    /// borrows separate.
    Temp(usize),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Projection {
    Field(usize),
    Index(Option<u64>),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Place {
    root: PlaceRoot,
    projections: Vec<Projection>,
}

impl Place {
    fn local(slot: LocalId) -> Self {
        Self {
            root: PlaceRoot::Local(slot),
            projections: Vec::new(),
        }
    }

    fn referent(slot: LocalId) -> Self {
        Self {
            root: PlaceRoot::Referent(slot),
            projections: Vec::new(),
        }
    }

    fn temp(at: usize) -> Self {
        Self {
            root: PlaceRoot::Temp(at),
            projections: Vec::new(),
        }
    }

    fn field(mut self, index: usize) -> Self {
        self.projections.push(Projection::Field(index));
        self
    }

    fn index(mut self, index: Option<u64>) -> Self {
        self.projections.push(Projection::Index(index));
        self
    }

    fn overlaps(&self, other: &Self) -> bool {
        if self.root != other.root {
            return false;
        }
        for (a, b) in self.projections.iter().zip(&other.projections) {
            match (a, b) {
                (Projection::Field(a), Projection::Field(b)) if a == b => {}
                (Projection::Index(Some(a)), Projection::Index(Some(b))) if a == b => {}
                (Projection::Index(None), _) | (_, Projection::Index(None)) => {}
                (Projection::Index(Some(_)), Projection::Index(Some(_))) => return false,
                // Different projection kinds are rare; assume they can alias.
                (Projection::Field(_), Projection::Index(_))
                | (Projection::Index(_), Projection::Field(_)) => {}
                _ => return false,
            }
        }
        true
    }

    fn describe(&self) -> String {
        let mut text = match self.root {
            PlaceRoot::Local(slot) => format!("local {slot}"),
            PlaceRoot::Referent(slot) => format!("*local {slot}"),
            PlaceRoot::Temp(at) => format!("temporary@{at}"),
        };
        for projection in &self.projections {
            match projection {
                Projection::Field(index) => text.push_str(&format!(".{index}")),
                Projection::Index(Some(index)) => text.push_str(&format!("[{index}]")),
                Projection::Index(None) => text.push_str("[..]"),
            }
        }
        text
    }
}

#[derive(Clone, Debug)]
struct Loan {
    place: Place,
    mutable: bool,
    created: NodeId,
    parents: RefSet,
    span: Span,
}

impl Loan {
    fn has_ancestor(&self, loan: LoanId, loans: &[Loan]) -> bool {
        let mut pending = self.parents.iter().copied().collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        while let Some(parent) = pending.pop() {
            if parent == loan {
                return true;
            }
            if !seen.insert(parent) {
                continue;
            }
            if let Some(parent) = loans.get(parent) {
                pending.extend(parent.parents.iter().copied());
            }
        }
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessMode {
    Read,
    Write,
    Move,
}

#[derive(Clone, Debug)]
enum EventKind {
    Nop,
    Borrow {
        loans: Vec<LoanId>,
    },
    Use {
        refs: RefSet,
    },
    Access {
        places: Vec<Place>,
        mode: AccessMode,
        carriers: RefSet,
    },
    Return {
        refs: RefSet,
    },
}

#[derive(Clone, Debug)]
struct Event {
    kind: EventKind,
    span: Span,
}

type Difference = (LocalId, InferredCompareOp, LocalId, i128);
// (left_positive, left_negative, op, right_positive, right_negative, offset)
// means `(left_positive - left_negative) op (right_positive - right_negative) + offset`.
type DifferenceOfDifferences = (LocalId, LocalId, InferredCompareOp, LocalId, LocalId, i128);

#[derive(Clone, Debug, PartialEq, Eq)]
struct AffineFact {
    coeffs: BTreeMap<LocalId, i128>,
    op: InferredCompareOp,
    rhs: i128,
}

#[derive(Clone, Debug, Default)]
struct SymbolicFacts {
    bools: BTreeMap<LocalId, bool>,
    ints: BTreeMap<LocalId, Vec<(InferredCompareOp, i128)>>,
    relations: Vec<(LocalId, InferredCompareOp, LocalId)>,
    differences: Vec<Difference>,
    diff2s: Vec<DifferenceOfDifferences>,
    affines: Vec<AffineFact>,
}

impl SymbolicFacts {
    fn intersect(&mut self, other: &Self) {
        self.bools
            .retain(|slot, value| other.bools.get(slot) == Some(value));
        self.ints.retain(|slot, facts| {
            let Some(other_facts) = other.ints.get(slot) else {
                return false;
            };
            facts.retain(|fact| other_facts.contains(fact));
            !facts.is_empty()
        });
        self.relations.retain(|relation| {
            other
                .relations
                .iter()
                .any(|other| relation_equiv(relation, other))
        });
        self.differences.retain(|difference| {
            other
                .differences
                .iter()
                .any(|other| difference_equiv(difference, other))
        });
        self.diff2s.retain(|difference| {
            other
                .diff2s
                .iter()
                .any(|other| diff2_equiv(difference, other))
        });
        self.affines
            .retain(|fact| other.affines.iter().any(|other| affine_equiv(fact, other)));
    }

    fn add_relation(&mut self, left: LocalId, op: InferredCompareOp, right: LocalId) {
        if !self
            .relations
            .iter()
            .any(|relation| relation_equiv(relation, &(left, op, right)))
        {
            self.relations.push((left, op, right));
        }
        self.add_difference(left, op, right, 0);
    }

    fn add_difference(
        &mut self,
        left: LocalId,
        op: InferredCompareOp,
        right: LocalId,
        offset: i128,
    ) {
        if !self
            .differences
            .iter()
            .any(|difference| difference_equiv(difference, &(left, op, right, offset)))
        {
            self.differences.push((left, op, right, offset));
        }
    }

    fn add_diff2(
        &mut self,
        left_positive: LocalId,
        left_negative: LocalId,
        op: InferredCompareOp,
        right_positive: LocalId,
        right_negative: LocalId,
        offset: i128,
    ) {
        let value = (
            left_positive,
            left_negative,
            op,
            right_positive,
            right_negative,
            offset,
        );
        if !self
            .diff2s
            .iter()
            .any(|existing| diff2_equiv(existing, &value))
        {
            self.diff2s.push(value);
        }
    }

    fn diff2_holds(
        &self,
        left_positive: LocalId,
        left_negative: LocalId,
        op: InferredCompareOp,
        right_positive: LocalId,
        right_negative: LocalId,
        offset: i128,
    ) -> Option<bool> {
        let query = (
            left_positive,
            left_negative,
            op,
            right_positive,
            right_negative,
            offset,
        );
        if self.diff2s.iter().any(|fact| diff2_equiv(fact, &query)) {
            return Some(true);
        }
        let mut negated = query;
        negated.2 = negate_compare(op);
        if self.diff2s.iter().any(|fact| diff2_equiv(fact, &negated)) {
            return Some(false);
        }
        None
    }

    fn add_affine(&mut self, fact: AffineFact) {
        if !self
            .affines
            .iter()
            .any(|existing| affine_equiv(existing, &fact))
        {
            self.affines.push(fact);
        }
    }

    fn affine_holds(&self, fact: &AffineFact) -> Option<bool> {
        if self
            .affines
            .iter()
            .any(|existing| affine_equiv(existing, fact))
        {
            return Some(true);
        }
        let mut negated = fact.clone();
        negated.op = negate_compare(fact.op);
        if self
            .affines
            .iter()
            .any(|existing| affine_equiv(existing, &negated))
        {
            return Some(false);
        }
        affine_implies(&self.affines, fact)
    }

    fn relation_holds(&self, left: LocalId, op: InferredCompareOp, right: LocalId) -> Option<bool> {
        if self
            .relations
            .iter()
            .any(|relation| relation_equiv(relation, &(left, op, right)))
        {
            return Some(true);
        }
        if self
            .relations
            .iter()
            .any(|relation| relation_equiv(relation, &(left, negate_compare(op), right)))
        {
            return Some(false);
        }
        self.difference_holds(left, op, right, 0)
    }

    fn difference_holds(
        &self,
        left: LocalId,
        op: InferredCompareOp,
        right: LocalId,
        offset: i128,
    ) -> Option<bool> {
        let differences = difference_closure(&self.differences);
        if differences
            .iter()
            .any(|difference| difference_equiv(difference, &(left, op, right, offset)))
        {
            return Some(true);
        }
        if differences.iter().any(|difference| {
            difference_equiv(difference, &(left, negate_compare(op), right, offset))
        }) {
            return Some(false);
        }
        None
    }

    fn merge_proven(&mut self, other: &Self) {
        for (slot, value) in &other.bools {
            match self.bools.get(slot) {
                Some(existing) if existing != value => {
                    self.bools.remove(slot);
                }
                None => {
                    self.bools.insert(*slot, *value);
                }
                _ => {}
            }
        }
        for (slot, facts) in &other.ints {
            let entry = self.ints.entry(*slot).or_default();
            for fact in facts {
                if fact.0 == InferredCompareOp::Eq
                    && entry
                        .iter()
                        .any(|(op, value)| *op == InferredCompareOp::Eq && value != &fact.1)
                {
                    entry.clear();
                    break;
                }
                if !entry.contains(fact) {
                    entry.push(*fact);
                }
            }
        }
        for relation in &other.relations {
            self.add_relation(relation.0, relation.1, relation.2);
        }
        for difference in &other.differences {
            self.add_difference(difference.0, difference.1, difference.2, difference.3);
        }
        for difference in &other.diff2s {
            self.add_diff2(
                difference.0,
                difference.1,
                difference.2,
                difference.3,
                difference.4,
                difference.5,
            );
        }
        for fact in &other.affines {
            self.add_affine(fact.clone());
        }
    }

    fn clear_local(&mut self, slot: LocalId) {
        self.bools.remove(&slot);
        self.ints.remove(&slot);
        self.relations
            .retain(|(left, _, right)| *left != slot && *right != slot);
        self.differences
            .retain(|(left, _, right, _)| *left != slot && *right != slot);
        self.diff2s.retain(|difference| {
            difference.0 != slot
                && difference.1 != slot
                && difference.3 != slot
                && difference.4 != slot
        });
        self.affines.retain(|fact| !fact.coeffs.contains_key(&slot));
    }
}

fn relation_equiv(
    left: &(LocalId, InferredCompareOp, LocalId),
    right: &(LocalId, InferredCompareOp, LocalId),
) -> bool {
    if left == right {
        return true;
    }
    match left.1 {
        InferredCompareOp::Eq | InferredCompareOp::Ne => {
            right.0 == left.2 && right.1 == left.1 && right.2 == left.0
        }
        InferredCompareOp::Lt => {
            right.0 == left.2 && right.1 == InferredCompareOp::Gt && right.2 == left.0
        }
        InferredCompareOp::Le => {
            right.0 == left.2 && right.1 == InferredCompareOp::Ge && right.2 == left.0
        }
        InferredCompareOp::Gt => {
            right.0 == left.2 && right.1 == InferredCompareOp::Lt && right.2 == left.0
        }
        InferredCompareOp::Ge => {
            right.0 == left.2 && right.1 == InferredCompareOp::Le && right.2 == left.0
        }
    }
}

fn difference_equiv(left: &Difference, right: &Difference) -> bool {
    if left == right {
        return true;
    }
    let reverse = match left.1 {
        InferredCompareOp::Eq | InferredCompareOp::Ne => left.1,
        InferredCompareOp::Lt => InferredCompareOp::Gt,
        InferredCompareOp::Le => InferredCompareOp::Ge,
        InferredCompareOp::Gt => InferredCompareOp::Lt,
        InferredCompareOp::Ge => InferredCompareOp::Le,
    };
    right.0 == left.2
        && right.1 == reverse
        && right.2 == left.0
        && right.3 == left.3.checked_neg().unwrap_or(left.3)
}

fn difference_closure(differences: &[Difference]) -> Vec<Difference> {
    let mut nodes = BTreeSet::new();
    let mut bounds: BTreeMap<(LocalId, LocalId), i128> = BTreeMap::new();
    for (left, op, right, offset) in differences {
        nodes.insert(*left);
        nodes.insert(*right);
        let mut insert = |left: LocalId, right: LocalId, bound: i128| {
            let entry = bounds.entry((left, right)).or_insert(bound);
            if bound < *entry {
                *entry = bound;
            }
        };
        match op {
            InferredCompareOp::Le => insert(*left, *right, *offset),
            InferredCompareOp::Lt => {
                insert(*left, *right, offset.saturating_sub(1));
            }
            InferredCompareOp::Eq => {
                insert(*left, *right, *offset);
                if let Some(reverse) = offset.checked_neg() {
                    insert(*right, *left, reverse);
                }
            }
            InferredCompareOp::Ge => {
                if let Some(reverse) = offset.checked_neg() {
                    insert(*right, *left, reverse);
                }
            }
            InferredCompareOp::Gt => {
                if let Some(reverse) = offset.checked_add(1).and_then(|value| value.checked_neg()) {
                    insert(*right, *left, reverse);
                }
            }
            InferredCompareOp::Ne => {}
        }
    }
    let nodes = nodes.into_iter().collect::<Vec<_>>();
    for node in &nodes {
        bounds.entry((*node, *node)).or_insert(0);
    }
    for middle in &nodes {
        for left in &nodes {
            let Some(left_middle) = bounds.get(&(*left, *middle)).copied() else {
                continue;
            };
            for right in &nodes {
                let Some(middle_right) = bounds.get(&(*middle, *right)).copied() else {
                    continue;
                };
                let Some(candidate) = left_middle.checked_add(middle_right) else {
                    continue;
                };
                let entry = bounds.entry((*left, *right)).or_insert(candidate);
                if candidate < *entry {
                    *entry = candidate;
                }
            }
        }
    }
    let mut result = differences.to_vec();
    for ((left, right), bound) in bounds {
        if left == right {
            continue;
        }
        if !result.iter().any(|difference| {
            difference_equiv(difference, &(left, InferredCompareOp::Le, right, bound))
        }) {
            result.push((left, InferredCompareOp::Le, right, bound));
        }
    }
    result
}

fn diff2_equiv(left: &DifferenceOfDifferences, right: &DifferenceOfDifferences) -> bool {
    if left == right {
        return true;
    }
    let reverse = match left.2 {
        InferredCompareOp::Eq | InferredCompareOp::Ne => left.2,
        InferredCompareOp::Lt => InferredCompareOp::Gt,
        InferredCompareOp::Le => InferredCompareOp::Ge,
        InferredCompareOp::Gt => InferredCompareOp::Lt,
        InferredCompareOp::Ge => InferredCompareOp::Le,
    };
    right.0 == left.3
        && right.1 == left.4
        && right.2 == reverse
        && right.3 == left.0
        && right.4 == left.1
        && right.5 == left.5.checked_neg().unwrap_or(left.5)
}

fn affine_equiv(left: &AffineFact, right: &AffineFact) -> bool {
    if left == right {
        return true;
    }
    if left.op != right.op {
        return false;
    }
    let negated = right
        .coeffs
        .iter()
        .map(|(slot, value)| (*slot, -*value))
        .collect::<BTreeMap<_, _>>();
    left.coeffs == negated && left.rhs == -right.rhs
}

fn affine_normalize(
    mut coeffs: BTreeMap<LocalId, i128>,
    op: InferredCompareOp,
    rhs: i128,
) -> AffineFact {
    coeffs.retain(|_, value| *value != 0);
    AffineFact { coeffs, op, rhs }
}

fn affine_scale(
    coeffs: BTreeMap<LocalId, i128>,
    constant: i128,
    factor: i128,
) -> Option<(BTreeMap<LocalId, i128>, i128)> {
    let mut scaled = BTreeMap::new();
    for (slot, value) in coeffs {
        scaled.insert(slot, value.checked_mul(factor)?);
    }
    Some((scaled, constant.checked_mul(factor)?))
}

fn affine_expr(
    expr: &HirExpr,
    state: Option<&LoopValueState>,
) -> Option<(BTreeMap<LocalId, i128>, i128)> {
    match &expr.kind {
        HirExprKind::Int { value, .. } => Some((BTreeMap::new(), *value as i128)),
        HirExprKind::Local(slot) => {
            let mut coeffs = BTreeMap::new();
            coeffs.insert(*slot, 1);
            Some((coeffs, 0))
        }
        HirExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => {
            let (coeffs, constant) = affine_expr(expr, state)?;
            Some((
                coeffs
                    .into_iter()
                    .map(|(slot, value)| (slot, -value))
                    .collect(),
                -constant,
            ))
        }
        HirExprKind::Binary { op, lhs, rhs } => {
            if *op == BinaryOp::Mul {
                let left_constant = affine_constant(lhs, state);
                let right_constant = affine_constant(rhs, state);
                if let Some(factor) = left_constant {
                    let (coeffs, constant) = affine_expr(rhs, state)?;
                    return affine_scale(coeffs, constant, factor);
                }
                if let Some(factor) = right_constant {
                    let (coeffs, constant) = affine_expr(lhs, state)?;
                    return affine_scale(coeffs, constant, factor);
                }
                return None;
            }
            let (left_coeffs, left_constant) = affine_expr(lhs, state)?;
            let (right_coeffs, right_constant) = affine_expr(rhs, state)?;
            let mut coeffs = left_coeffs;
            match op {
                BinaryOp::Add => {
                    for (slot, value) in right_coeffs {
                        *coeffs.entry(slot).or_insert(0) += value;
                    }
                    Some((coeffs, left_constant.checked_add(right_constant)?))
                }
                BinaryOp::Sub => {
                    for (slot, value) in right_coeffs {
                        *coeffs.entry(slot).or_insert(0) -= value;
                    }
                    Some((coeffs, left_constant.checked_sub(right_constant)?))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn affine_constant(expr: &HirExpr, state: Option<&LoopValueState>) -> Option<i128> {
    match &expr.kind {
        HirExprKind::Int { value, .. } => Some(*value as i128),
        HirExprKind::Local(slot) => state.and_then(|state| loop_int_value(state, *slot)),
        _ => None,
    }
}

fn loop_affine_fact(
    lhs: &HirExpr,
    rhs: &HirExpr,
    op: InferredCompareOp,
    state: Option<&LoopValueState>,
) -> Option<AffineFact> {
    let (left_coeffs, left_constant) = affine_expr(lhs, state)?;
    let (right_coeffs, right_constant) = affine_expr(rhs, state)?;
    let mut coeffs = left_coeffs;
    for (slot, value) in right_coeffs {
        *coeffs.entry(slot).or_insert(0) -= value;
    }
    let constant = left_constant.checked_sub(right_constant)?;
    Some(affine_normalize(coeffs, op, constant.checked_neg()?))
}

/// A linear inequality over integer locals: `sum(coeff * local) <= rhs`.
///
/// The static contract checker uses this as a tiny SMT-style decision
/// procedure. It is intentionally not a general theorem prover: it decides
/// conjunctions of linear inequalities with Fourier-Motzkin elimination and
/// returns `None` as soon as the query leaves that fragment (disjunctions,
/// disequalities, overflow, or too many derived constraints).
#[derive(Clone, Debug, PartialEq, Eq)]
struct LinearInequality {
    coeffs: BTreeMap<LocalId, i128>,
    rhs: i128,
}

fn affine_to_inequalities(fact: &AffineFact, out: &mut Vec<LinearInequality>) -> Option<()> {
    let negated =
        |coeffs: &BTreeMap<LocalId, i128>, rhs: i128| -> Option<(BTreeMap<LocalId, i128>, i128)> {
            let coeffs = coeffs
                .iter()
                .map(|(slot, value)| Some((*slot, value.checked_neg()?)))
                .collect::<Option<BTreeMap<_, _>>>()?;
            Some((coeffs, rhs.checked_neg()?))
        };
    let push = |coeffs: BTreeMap<LocalId, i128>, rhs: i128, out: &mut Vec<LinearInequality>| {
        out.push(LinearInequality { coeffs, rhs });
    };
    match fact.op {
        InferredCompareOp::Le => push(fact.coeffs.clone(), fact.rhs, out),
        InferredCompareOp::Lt => {
            push(fact.coeffs.clone(), fact.rhs.checked_sub(1)?, out);
        }
        InferredCompareOp::Ge => {
            let (coeffs, rhs) = negated(&fact.coeffs, fact.rhs)?;
            push(coeffs, rhs, out);
        }
        InferredCompareOp::Gt => {
            let (coeffs, rhs) = negated(&fact.coeffs, fact.rhs.checked_add(1)?)?;
            push(coeffs, rhs, out);
        }
        InferredCompareOp::Eq => {
            push(fact.coeffs.clone(), fact.rhs, out);
            let (coeffs, rhs) = negated(&fact.coeffs, fact.rhs)?;
            push(coeffs, rhs, out);
        }
        InferredCompareOp::Ne => return None,
    }
    Some(())
}

fn linear_normalize(mut inequality: LinearInequality) -> LinearInequality {
    inequality.coeffs.retain(|_, value| *value != 0);
    inequality
}

fn linear_feasible(mut constraints: Vec<LinearInequality>) -> Option<bool> {
    let mut rounds = 0usize;
    loop {
        rounds += 1;
        if rounds > 64 {
            return None;
        }
        let mut simplified = Vec::with_capacity(constraints.len());
        for constraint in constraints {
            let constraint = linear_normalize(constraint);
            if constraint.coeffs.is_empty() {
                if constraint.rhs < 0 {
                    return Some(false);
                }
                continue;
            }
            if !simplified.iter().any(|existing| existing == &constraint) {
                simplified.push(constraint);
            }
        }
        constraints = simplified;
        if constraints.is_empty() {
            return Some(true);
        }
        if constraints.len() > 512 {
            return None;
        }

        let variables = constraints
            .iter()
            .flat_map(|constraint| constraint.coeffs.keys().copied())
            .collect::<BTreeSet<_>>();
        let mut one_sided = BTreeSet::new();
        let mut candidates = Vec::new();
        for variable in variables {
            let mut positive = Vec::new();
            let mut negative = Vec::new();
            for (index, constraint) in constraints.iter().enumerate() {
                match constraint.coeffs.get(&variable).copied().unwrap_or(0) {
                    value if value > 0 => positive.push(index),
                    value if value < 0 => negative.push(index),
                    _ => {}
                }
            }
            if positive.is_empty() || negative.is_empty() {
                one_sided.insert(variable);
            } else {
                candidates.push((
                    positive.len() * negative.len(),
                    variable,
                    positive,
                    negative,
                ));
            }
        }
        if !one_sided.is_empty() {
            // A variable that occurs with only one sign can always be chosen
            // far enough in the opposite direction, regardless of the other
            // variables, so its constraints are existentially satisfied.
            constraints.retain(|constraint| {
                !constraint
                    .coeffs
                    .keys()
                    .any(|variable| one_sided.contains(variable))
            });
            continue;
        }
        candidates.sort_by_key(|(cost, variable, _, _)| (*cost, *variable));
        let Some((_, variable, positive, negative)) = candidates.into_iter().next() else {
            return Some(true);
        };

        let mut next = Vec::new();
        for constraint in &constraints {
            if !constraint.coeffs.contains_key(&variable) {
                next.push(constraint.clone());
            }
        }
        for positive_index in positive {
            let left = &constraints[positive_index];
            let positive_coefficient = left.coeffs[&variable];
            for negative_index in &negative {
                let right = &constraints[*negative_index];
                let negative_coefficient = -right.coeffs[&variable];
                let mut coeffs: BTreeMap<LocalId, i128> = BTreeMap::new();
                for (slot, value) in &left.coeffs {
                    let scaled = value.checked_mul(negative_coefficient)?;
                    *coeffs.entry(*slot).or_insert(0i128) = coeffs
                        .get(slot)
                        .copied()
                        .unwrap_or(0i128)
                        .checked_add(scaled)?;
                }
                for (slot, value) in &right.coeffs {
                    let scaled = value.checked_mul(positive_coefficient)?;
                    *coeffs.entry(*slot).or_insert(0i128) = coeffs
                        .get(slot)
                        .copied()
                        .unwrap_or(0i128)
                        .checked_add(scaled)?;
                }
                let rhs = left
                    .rhs
                    .checked_mul(negative_coefficient)?
                    .checked_add(right.rhs.checked_mul(positive_coefficient)?)?;
                coeffs.remove(&variable);
                next.push(linear_normalize(LinearInequality { coeffs, rhs }));
                if next.len() > 512 {
                    return None;
                }
            }
        }
        constraints = next;
    }
}

fn affine_implies(assumptions: &[AffineFact], query: &AffineFact) -> Option<bool> {
    let with_op = |op: InferredCompareOp| AffineFact {
        coeffs: query.coeffs.clone(),
        op,
        rhs: query.rhs,
    };
    match query.op {
        InferredCompareOp::Eq => {
            // Both directions prove equality; either strict direction refutes
            // it. Anything else stays unknown instead of guessing.
            let le = affine_implies(assumptions, &with_op(InferredCompareOp::Le));
            let ge = affine_implies(assumptions, &with_op(InferredCompareOp::Ge));
            if le == Some(true) && ge == Some(true) {
                return Some(true);
            }
            let lt = affine_implies(assumptions, &with_op(InferredCompareOp::Lt));
            let gt = affine_implies(assumptions, &with_op(InferredCompareOp::Gt));
            if lt == Some(true) || gt == Some(true) {
                return Some(false);
            }
            None
        }
        InferredCompareOp::Ne => {
            if affine_implies(assumptions, &with_op(InferredCompareOp::Eq)) == Some(true) {
                return Some(false);
            }
            let lt = affine_implies(assumptions, &with_op(InferredCompareOp::Lt));
            let gt = affine_implies(assumptions, &with_op(InferredCompareOp::Gt));
            if lt == Some(true) || gt == Some(true) {
                return Some(true);
            }
            None
        }
        _ => {
            let mut base = Vec::new();
            for fact in assumptions {
                // Disequalities are disjunctive, outside the linear
                // conjunction fragment. Dropping them is sound: it can only
                // weaken the assumptions and cause an `unknown` result.
                if fact.op == InferredCompareOp::Ne {
                    continue;
                }
                affine_to_inequalities(fact, &mut base)?;
            }
            let negated = AffineFact {
                coeffs: query.coeffs.clone(),
                op: negate_compare(query.op.clone()),
                rhs: query.rhs,
            };
            let mut with_negation = base.clone();
            affine_to_inequalities(&negated, &mut with_negation)?;
            if linear_feasible(with_negation)? == false {
                return Some(true);
            }
            let mut with_query = base;
            affine_to_inequalities(query, &mut with_query)?;
            if linear_feasible(with_query)? == false {
                return Some(false);
            }
            None
        }
    }
}

fn affine_add(state: &mut LoopValueState, fact: AffineFact) {
    if !state
        .affines
        .iter()
        .any(|existing| affine_equiv(existing, &fact))
    {
        state.affines.push(fact);
    }
}

fn affine_holds(state: &LoopValueState, fact: &AffineFact) -> Option<bool> {
    if state
        .affines
        .iter()
        .any(|existing| affine_equiv(existing, fact))
    {
        return Some(true);
    }
    let mut negated = fact.clone();
    negated.op = negate_compare(fact.op);
    if state
        .affines
        .iter()
        .any(|existing| affine_equiv(existing, &negated))
    {
        return Some(false);
    }
    affine_implies(&state.affines, fact)
}

fn affine_substitute(
    fact: &AffineFact,
    slot: LocalId,
    value: &(BTreeMap<LocalId, i128>, i128),
) -> Option<AffineFact> {
    let Some(coefficient) = fact.coeffs.get(&slot).copied() else {
        return Some(fact.clone());
    };
    let mut coeffs = fact.coeffs.clone();
    coeffs.remove(&slot);
    let rhs = if let Some(value_slot_coefficient) = value.0.get(&slot).copied() {
        if value_slot_coefficient != 1 {
            return None;
        }
        coeffs.insert(slot, coefficient);
        for (local, value_coefficient) in &value.0 {
            if *local == slot {
                continue;
            }
            *coeffs.entry(*local).or_insert(0) -= coefficient.checked_mul(*value_coefficient)?;
        }
        fact.rhs.checked_add(coefficient.checked_mul(value.1)?)?
    } else {
        for (local, value_coefficient) in &value.0 {
            *coeffs.entry(*local).or_insert(0) += coefficient.checked_mul(*value_coefficient)?;
        }
        fact.rhs.checked_sub(coefficient.checked_mul(value.1)?)?
    };
    Some(affine_normalize(coeffs, fact.op, rhs))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LoopValueState {
    bools: BTreeMap<LocalId, bool>,
    ints: BTreeMap<LocalId, Vec<(InferredCompareOp, i128)>>,
    relations: Vec<(LocalId, InferredCompareOp, LocalId)>,
    differences: Vec<Difference>,
    diff2s: Vec<DifferenceOfDifferences>,
    affines: Vec<AffineFact>,
}

impl LoopValueState {
    fn from_symbolic(facts: &SymbolicFacts) -> Self {
        let mut differences = facts.differences.clone();
        let mut exact = facts
            .ints
            .iter()
            .filter_map(|(slot, facts)| loop_int_eq(facts).map(|value| (*slot, value)))
            .collect::<Vec<_>>();
        exact.sort();
        for (index, (left, left_value)) in exact.iter().enumerate() {
            for (right, right_value) in exact.iter().skip(index + 1) {
                let difference = (left_value - right_value) as i128;
                if !differences.iter().any(|existing| {
                    difference_equiv(
                        existing,
                        &(*left, InferredCompareOp::Eq, *right, difference),
                    )
                }) {
                    differences.push((*left, InferredCompareOp::Eq, *right, difference));
                }
            }
        }
        Self {
            bools: facts.bools.clone(),
            ints: facts.ints.clone(),
            relations: facts.relations.clone(),
            differences,
            diff2s: facts.diff2s.clone(),
            affines: facts.affines.clone(),
        }
    }

    fn to_symbolic(&self) -> SymbolicFacts {
        let mut facts = SymbolicFacts {
            bools: self.bools.clone(),
            ints: self.ints.clone(),
            relations: Vec::new(),
            differences: Vec::new(),
            diff2s: Vec::new(),
            affines: Vec::new(),
        };
        for (left, op, right) in &self.relations {
            facts.add_relation(*left, *op, *right);
        }
        for (left, op, right) in &self.relations {
            if (*op == InferredCompareOp::Le || *op == InferredCompareOp::Lt)
                && self.relations.iter().any(|(l, o, r)| {
                    *l == *left
                        && (*o == InferredCompareOp::Ge || *o == InferredCompareOp::Gt)
                        && *r == *right
                })
            {
                facts.add_relation(*left, InferredCompareOp::Eq, *right);
            }
        }
        for (left, op, right, offset) in &self.differences {
            facts.add_difference(*left, *op, *right, *offset);
        }
        for (left_positive, left_negative, op, right_positive, right_negative, offset) in
            &self.diff2s
        {
            facts.add_diff2(
                *left_positive,
                *left_negative,
                *op,
                *right_positive,
                *right_negative,
                *offset,
            );
        }
        facts.affines = self.affines.clone();
        facts
    }

    fn clear(&mut self, slot: LocalId) {
        self.bools.remove(&slot);
        self.ints.remove(&slot);
        self.relations
            .retain(|(left, _, right)| *left != slot && *right != slot);
        self.differences
            .retain(|(left, _, right, _)| *left != slot && *right != slot);
        self.diff2s.retain(|difference| {
            difference.0 != slot
                && difference.1 != slot
                && difference.3 != slot
                && difference.4 != slot
        });
        self.affines.retain(|fact| !fact.coeffs.contains_key(&slot));
    }
}

#[derive(Clone, Debug, Default)]
struct LoopFlow {
    normal: Vec<LoopValueState>,
    breaks: Vec<LoopValueState>,
}

fn loop_eval_block(block: &HirBlock, mut states: Vec<LoopValueState>) -> LoopFlow {
    let mut breaks = Vec::new();
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { slot, init, .. } => {
                for state in &mut states {
                    state.clear(*slot);
                    if let Some(init) = init {
                        loop_assign_state(state, *slot, init);
                    }
                }
            }
            HirStmtKind::Expr(expr) => {
                let flow = loop_eval_expr(expr, states);
                states = flow.normal;
                breaks.extend(flow.breaks);
            }
            HirStmtKind::Return(_) => {
                states.clear();
            }
            HirStmtKind::Break => {
                breaks.append(&mut states);
            }
            HirStmtKind::Continue
            | HirStmtKind::While { .. }
            | HirStmtKind::For { .. }
            | HirStmtKind::Loop { .. } => {}
        }
    }
    if let Some(tail) = &block.tail {
        let flow = loop_eval_expr(tail, states);
        states = flow.normal;
        breaks.extend(flow.breaks);
    }
    LoopFlow {
        normal: states,
        breaks,
    }
}

fn loop_eval_expr(expr: &HirExpr, states: Vec<LoopValueState>) -> LoopFlow {
    match &expr.kind {
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            let mut then_states = Vec::new();
            let mut else_states = Vec::new();
            for state in states {
                match loop_eval_bool(condition, &state) {
                    Some(true) => then_states.push(state),
                    Some(false) => else_states.push(state),
                    None => {
                        then_states.push(state.clone());
                        else_states.push(state);
                    }
                }
            }
            let mut then_flow = loop_eval_block(then_block, then_states);
            let else_flow = if let Some(branch) = else_branch {
                loop_eval_expr(branch, else_states)
            } else {
                LoopFlow {
                    normal: else_states,
                    breaks: Vec::new(),
                }
            };
            then_flow.normal.extend(else_flow.normal);
            then_flow.breaks.extend(else_flow.breaks);
            then_flow
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => loop_eval_block(block, states),
        HirExprKind::Assign { target, value, .. } => {
            let mut states = states;
            if let HirPlace::Local(slot) = target {
                for state in &mut states {
                    loop_assign_state(state, *slot, value);
                }
            } else {
                for state in &mut states {
                    if let HirPlace::Deref(inner) = target {
                        if let HirExprKind::Local(slot) = &inner.kind {
                            state.clear(*slot);
                        }
                    }
                }
            }
            LoopFlow {
                normal: states,
                breaks: Vec::new(),
            }
        }
        HirExprKind::Match { .. } => {
            let mut states = states;
            for state in &mut states {
                state.bools.clear();
                state.ints.clear();
            }
            LoopFlow {
                normal: states,
                breaks: Vec::new(),
            }
        }
        HirExprKind::Call { args, .. } => {
            let mut states = states;
            for state in &mut states {
                for arg in args {
                    if let HirExprKind::Borrow {
                        mutable: true,
                        expr,
                    } = &arg.kind
                    {
                        if let HirExprKind::Local(slot) = &expr.kind {
                            state.clear(*slot);
                        }
                    }
                }
            }
            LoopFlow {
                normal: states,
                breaks: Vec::new(),
            }
        }
        _ => LoopFlow {
            normal: states,
            breaks: Vec::new(),
        },
    }
}

fn loop_assign_state(state: &mut LoopValueState, slot: LocalId, value: &HirExpr) {
    let bool_value = loop_eval_bool(value, state);
    let int_value = loop_eval_int(value, state);
    let int_bounds = loop_eval_int_bounds(value, state);
    let copied_ints = match &value.kind {
        HirExprKind::Local(source) => state.ints.get(source).cloned(),
        _ => None,
    };
    let value_affine = affine_expr(value, Some(state));
    if !state.affines.is_empty() {}
    let mut derived_affines = Vec::new();
    // An assignment can only be propagated through facts that mention the
    // assigned slot when the right-hand side is invertible for that slot
    // (`slot = slot + k`). Arbitrary overwrites (`slot = other`) invalidate
    // those facts; keeping them by substitution would incorrectly constrain
    // the new value.
    let invertible = value_affine
        .as_ref()
        .is_some_and(|(coeffs, _)| coeffs.get(&slot).copied() == Some(1));
    for fact in &state.affines {
        if !fact.coeffs.contains_key(&slot) {
            derived_affines.push(fact.clone());
        } else if invertible {
            if let Some(value_affine) = &value_affine {
                if let Some(fact) = affine_substitute(fact, slot, value_affine) {
                    derived_affines.push(fact);
                }
            }
        }
    }
    if let Some((coeffs, constant)) = &value_affine {
        // Record `slot == rhs` so later postconditions can relate the assigned
        // local to the expression. Self-referential assignments (`i = i + 1`)
        // are already propagated by `affine_substitute` above; adding an
        // unsubstituted equality for them would be unsound.
        if !coeffs.contains_key(&slot) {
            let mut equality = BTreeMap::new();
            equality.insert(slot, 1i128);
            for (local, coefficient) in coeffs {
                *equality.entry(*local).or_insert(0i128) -= coefficient;
            }
            derived_affines.push(affine_normalize(equality, InferredCompareOp::Eq, *constant));
        }
    }
    let mut derived = Vec::new();
    let mut derived_differences = Vec::new();
    let mut derived_diff2s = Vec::new();
    match &value.kind {
        HirExprKind::Binary { op, lhs, rhs } => {
            let delta = if matches!(lhs.kind, HirExprKind::Local(left) if left == slot) {
                match op {
                    BinaryOp::Add => loop_eval_int(rhs, state),
                    BinaryOp::Sub => loop_eval_int(rhs, state).map(|value| -value),
                    _ => None,
                }
            } else if matches!(rhs.kind, HirExprKind::Local(right) if right == slot)
                && *op == BinaryOp::Add
            {
                loop_eval_int(lhs, state)
            } else {
                None
            };
            if let Some(delta) = delta {
                for (left, relation, right) in &state.relations {
                    if *left == slot {
                        if let Some(relation) = loop_shift_left(*relation, delta) {
                            derived.push((slot, relation, *right));
                        }
                    } else if *right == slot {
                        if let Some(relation) = loop_shift_right(*relation, delta) {
                            derived.push((*left, relation, slot));
                        }
                    } else {
                        derived.push((*left, *relation, *right));
                    }
                }
            } else {
                derived.extend(
                    state
                        .relations
                        .iter()
                        .filter(|(left, _, right)| *left != slot && *right != slot)
                        .cloned(),
                );
            }
            if let Some(delta) = delta {
                for (left, relation, right, offset) in &state.differences {
                    if *left == slot {
                        if let Some(offset) = offset.checked_add(delta) {
                            derived_differences.push((slot, *relation, *right, offset));
                        }
                    } else if *right == slot {
                        if let Some(offset) = offset.checked_sub(delta) {
                            derived_differences.push((*left, *relation, slot, offset));
                        }
                    } else {
                        derived_differences.push((*left, *relation, *right, *offset));
                    }
                }
            } else {
                derived_differences.extend(
                    state
                        .differences
                        .iter()
                        .filter(|(left, _, right, _)| *left != slot && *right != slot)
                        .cloned(),
                );
            }
            if let Some(delta) = delta {
                for difference in &state.diff2s {
                    if let Some(difference) = loop_shift_diff2(difference, slot, delta) {
                        derived_diff2s.push(difference);
                    }
                }
            } else {
                derived_diff2s.extend(
                    state
                        .diff2s
                        .iter()
                        .filter(|difference| {
                            difference.0 != slot
                                && difference.1 != slot
                                && difference.3 != slot
                                && difference.4 != slot
                        })
                        .cloned(),
                );
            }
        }
        HirExprKind::Local(source) => {
            if *source == slot {
                derived.extend(state.relations.iter().cloned());
                derived_differences.extend(state.differences.iter().cloned());
                derived_diff2s.extend(state.diff2s.iter().cloned());
            } else {
                for (left, relation, right) in &state.relations {
                    if *left == *source {
                        if *right != slot {
                            derived.push((slot, *relation, *right));
                        }
                    } else if *right == *source {
                        if *left != slot {
                            derived.push((*left, *relation, slot));
                        }
                    } else if *left != slot && *right != slot {
                        derived.push((*left, *relation, *right));
                    }
                }
                for (left, relation, right, offset) in &state.differences {
                    if *left == *source {
                        if *right != slot {
                            derived_differences.push((slot, *relation, *right, *offset));
                        }
                    } else if *right == *source {
                        if *left != slot {
                            derived_differences.push((*left, *relation, slot, *offset));
                        }
                    } else if *left != slot && *right != slot {
                        derived_differences.push((*left, *relation, *right, *offset));
                    }
                }
                for difference in &state.diff2s {
                    if difference.0 == slot
                        || difference.1 == slot
                        || difference.3 == slot
                        || difference.4 == slot
                    {
                        continue;
                    }
                    let mut translated = *difference;
                    if translated.0 == *source {
                        translated.0 = slot;
                    }
                    if translated.1 == *source {
                        translated.1 = slot;
                    }
                    if translated.3 == *source {
                        translated.3 = slot;
                    }
                    if translated.4 == *source {
                        translated.4 = slot;
                    }
                    derived_diff2s.push(translated);
                }
            }
        }
        _ => {
            derived.extend(
                state
                    .relations
                    .iter()
                    .filter(|(left, _, right)| *left != slot && *right != slot)
                    .cloned(),
            );
            derived_differences.extend(
                state
                    .differences
                    .iter()
                    .filter(|(left, _, right, _)| *left != slot && *right != slot)
                    .cloned(),
            );
            derived_diff2s.extend(
                state
                    .diff2s
                    .iter()
                    .filter(|difference| {
                        difference.0 != slot
                            && difference.1 != slot
                            && difference.3 != slot
                            && difference.4 != slot
                    })
                    .cloned(),
            );
        }
    }
    state.clear(slot);
    if let Some(value) = bool_value {
        state.bools.insert(slot, value);
    } else if let Some(int_value) = int_value {
        state
            .ints
            .insert(slot, vec![(InferredCompareOp::Eq, int_value)]);
    } else {
        let (lower, upper) = int_bounds;
        if let (Some(lower), Some(upper)) = (lower, upper) {
            if lower == upper {
                state
                    .ints
                    .insert(slot, vec![(InferredCompareOp::Eq, lower)]);
            } else if lower <= upper {
                state.ints.insert(
                    slot,
                    vec![
                        (InferredCompareOp::Ge, lower),
                        (InferredCompareOp::Le, upper),
                    ],
                );
            }
        } else if let Some(lower) = lower {
            state
                .ints
                .insert(slot, vec![(InferredCompareOp::Ge, lower)]);
        } else if let Some(upper) = upper {
            state
                .ints
                .insert(slot, vec![(InferredCompareOp::Le, upper)]);
        }
    }
    if let Some(facts) = copied_ints {
        for (op, value) in facts {
            loop_add_int_fact(state, slot, op, value);
        }
    }
    for relation in derived {
        loop_add_relation(state, relation.0, relation.1, relation.2);
    }
    for (left, relation, right, offset) in derived_differences {
        loop_add_difference(state, left, relation, right, offset);
    }
    for (left_positive, left_negative, op, right_positive, right_negative, offset) in derived_diff2s
    {
        loop_add_diff2(
            state,
            left_positive,
            left_negative,
            op,
            right_positive,
            right_negative,
            offset,
        );
    }
    for fact in derived_affines {
        affine_add(state, fact);
    }
}

fn loop_shift_diff2(
    difference: &DifferenceOfDifferences,
    slot: LocalId,
    delta: i128,
) -> Option<DifferenceOfDifferences> {
    let mut offset = difference.5;
    for (local, sign) in [
        (difference.0, -1i128),
        (difference.1, 1i128),
        (difference.3, -1i128),
        (difference.4, 1i128),
    ] {
        if local == slot {
            offset = offset.checked_add(sign.checked_mul(delta)?)?;
        }
    }
    Some((
        difference.0,
        difference.1,
        difference.2,
        difference.3,
        difference.4,
        offset,
    ))
}

fn loop_shift_left(op: InferredCompareOp, delta: i128) -> Option<InferredCompareOp> {
    use InferredCompareOp::*;
    match delta.cmp(&0) {
        std::cmp::Ordering::Equal => Some(op),
        std::cmp::Ordering::Greater => match op {
            Gt | Ge => Some(op),
            Lt if delta == 1 => Some(Le),
            _ => None,
        },
        std::cmp::Ordering::Less => match op {
            Lt | Le => Some(op),
            Gt if delta == -1 => Some(Ge),
            _ => None,
        },
    }
}

fn loop_shift_right(op: InferredCompareOp, delta: i128) -> Option<InferredCompareOp> {
    use InferredCompareOp::*;
    match delta.cmp(&0) {
        std::cmp::Ordering::Equal => Some(op),
        std::cmp::Ordering::Greater => match op {
            Lt | Le => Some(op),
            Gt if delta == 1 => Some(Ge),
            _ => None,
        },
        std::cmp::Ordering::Less => match op {
            Gt | Ge => Some(op),
            Lt if delta == -1 => Some(Le),
            _ => None,
        },
    }
}

fn loop_add_relation(
    state: &mut LoopValueState,
    left: LocalId,
    op: InferredCompareOp,
    right: LocalId,
) {
    if !state
        .relations
        .iter()
        .any(|relation| relation_equiv(relation, &(left, op, right)))
    {
        state.relations.push((left, op, right));
    }
}

fn loop_int_value(state: &LoopValueState, slot: LocalId) -> Option<i128> {
    loop_int_eq(state.ints.get(&slot)?)
}

fn loop_int_eq(facts: &[(InferredCompareOp, i128)]) -> Option<i128> {
    let (lower, upper) = int_facts_bounds(facts);
    match (lower, upper) {
        (Some(lower), Some(upper)) if lower == upper => Some(lower),
        _ => None,
    }
}

fn loop_int_compare(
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
    int_facts_compare(facts, op, value)
}

fn loop_bounds_compare(
    op: InferredCompareOp,
    left: (Option<i128>, Option<i128>),
    right: (Option<i128>, Option<i128>),
) -> Option<bool> {
    use InferredCompareOp::*;
    let (left_lower, left_upper) = left;
    let (right_lower, right_upper) = right;
    match op {
        Eq => {
            if let (Some(left), Some(right)) = (left_lower, right_lower) {
                if left == right && left_upper == Some(left) && right_upper == Some(right) {
                    return Some(true);
                }
            }
            if left_upper.is_some_and(|upper| right_lower.is_some_and(|lower| upper < lower))
                || right_upper.is_some_and(|upper| left_lower.is_some_and(|lower| upper < lower))
            {
                Some(false)
            } else {
                None
            }
        }
        Ne => {
            if left_upper.is_some_and(|upper| right_lower.is_some_and(|lower| upper < lower))
                || right_upper.is_some_and(|upper| left_lower.is_some_and(|lower| upper < lower))
            {
                Some(true)
            } else if let (Some(left), Some(right)) = (left_lower, right_lower) {
                if left == right && left_upper == Some(left) && right_upper == Some(right) {
                    Some(false)
                } else {
                    None
                }
            } else {
                None
            }
        }
        Lt => {
            if left_upper.is_some_and(|upper| right_lower.is_some_and(|lower| upper < lower)) {
                Some(true)
            } else if left_lower
                .is_some_and(|lower| right_upper.is_some_and(|upper| lower >= upper))
            {
                Some(false)
            } else {
                None
            }
        }
        Le => {
            if left_upper.is_some_and(|upper| right_lower.is_some_and(|lower| upper <= lower)) {
                Some(true)
            } else if left_lower.is_some_and(|lower| right_upper.is_some_and(|upper| lower > upper))
            {
                Some(false)
            } else {
                None
            }
        }
        Gt => {
            if left_lower.is_some_and(|lower| right_upper.is_some_and(|upper| lower > upper)) {
                Some(true)
            } else if left_upper
                .is_some_and(|upper| right_lower.is_some_and(|lower| upper <= lower))
            {
                Some(false)
            } else {
                None
            }
        }
        Ge => {
            if left_lower.is_some_and(|lower| right_upper.is_some_and(|upper| lower >= upper)) {
                Some(true)
            } else if left_upper.is_some_and(|upper| right_lower.is_some_and(|lower| upper < lower))
            {
                Some(false)
            } else {
                None
            }
        }
    }
}

fn loop_eval_int_bounds(expr: &HirExpr, state: &LoopValueState) -> (Option<i128>, Option<i128>) {
    match &expr.kind {
        HirExprKind::Int { value, .. } => {
            let value = *value as i128;
            (Some(value), Some(value))
        }
        HirExprKind::Local(slot) => state
            .ints
            .get(slot)
            .map(|facts| int_facts_bounds(facts))
            .unwrap_or((None, None)),
        HirExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => {
            let (lower, upper) = loop_eval_int_bounds(expr, state);
            (
                upper.and_then(i128::checked_neg),
                lower.and_then(i128::checked_neg),
            )
        }
        HirExprKind::Binary { op, lhs, rhs } => {
            let (left_lower, left_upper) = loop_eval_int_bounds(lhs, state);
            let (right_lower, right_upper) = loop_eval_int_bounds(rhs, state);
            match op {
                BinaryOp::Add => (
                    loop_bound_add(left_lower, right_lower),
                    loop_bound_add(left_upper, right_upper),
                ),
                BinaryOp::Sub => (
                    loop_bound_sub(left_lower, right_upper),
                    loop_bound_sub(left_upper, right_lower),
                ),
                BinaryOp::Mul => loop_bound_mul(left_lower, left_upper, right_lower, right_upper),
                _ => (None, None),
            }
        }
        _ => (None, None),
    }
}

/// Interval multiplication. Every corner is considered, so the result is
/// sound for mixed-sign intervals; overflow makes the whole product unknown
/// rather than silently wrapping.
fn loop_bound_mul(
    left_lower: Option<i128>,
    left_upper: Option<i128>,
    right_lower: Option<i128>,
    right_upper: Option<i128>,
) -> (Option<i128>, Option<i128>) {
    let (Some(left_lower), Some(left_upper), Some(right_lower), Some(right_upper)) =
        (left_lower, left_upper, right_lower, right_upper)
    else {
        return (None, None);
    };
    let mut lower = i128::MAX;
    let mut upper = i128::MIN;
    for (left, right) in [
        (left_lower, right_lower),
        (left_lower, right_upper),
        (left_upper, right_lower),
        (left_upper, right_upper),
    ] {
        let Some(product) = left.checked_mul(right) else {
            return (None, None);
        };
        lower = lower.min(product);
        upper = upper.max(product);
    }
    (Some(lower), Some(upper))
}

fn loop_bound_add(left: Option<i128>, right: Option<i128>) -> Option<i128> {
    left.and_then(|left| right.and_then(|right| left.checked_add(right)))
}

fn loop_bound_sub(left: Option<i128>, right: Option<i128>) -> Option<i128> {
    left.and_then(|left| right.and_then(|right| left.checked_sub(right)))
}

fn loop_add_int_fact(
    state: &mut LoopValueState,
    slot: LocalId,
    op: InferredCompareOp,
    value: i128,
) {
    let facts = state.ints.entry(slot).or_default();
    if !facts.contains(&(op, value)) {
        facts.push((op, value));
    }
    if !facts.iter().any(|(op, _)| *op == InferredCompareOp::Eq) {
        if let Some(value) = loop_int_eq(facts) {
            facts.push((InferredCompareOp::Eq, value));
        }
    }
}

fn loop_relation_holds(
    state: &LoopValueState,
    left: LocalId,
    op: InferredCompareOp,
    right: LocalId,
) -> Option<bool> {
    if state
        .relations
        .iter()
        .any(|relation| relation_equiv(relation, &(left, op, right)))
    {
        return Some(true);
    }
    if state
        .relations
        .iter()
        .any(|relation| relation_equiv(relation, &(left, negate_compare(op), right)))
    {
        return Some(false);
    }
    if let Some(value) = loop_difference_holds(state, left, op, right, 0) {
        return Some(value);
    }
    if op == InferredCompareOp::Eq
        && state.relations.iter().any(|relation| {
            relation.0 == left
                && (relation.1 == InferredCompareOp::Le || relation.1 == InferredCompareOp::Lt)
                && relation.2 == right
        })
        && state.relations.iter().any(|relation| {
            relation.0 == left
                && (relation.1 == InferredCompareOp::Ge || relation.1 == InferredCompareOp::Gt)
                && relation.2 == right
        })
    {
        return Some(true);
    }
    None
}

fn loop_offset_value(expr: &HirExpr, state: Option<&LoopValueState>) -> Option<i128> {
    match &expr.kind {
        HirExprKind::Int { value, .. } => Some(*value as i128),
        HirExprKind::Local(slot) => state.and_then(|state| loop_int_value(state, *slot)),
        _ => None,
    }
}

fn loop_offset_bound(expr: &HirExpr, state: Option<&LoopValueState>, upper: bool) -> Option<i128> {
    let state = state?;
    let bounds = loop_eval_int_bounds(expr, state);
    if upper {
        bounds.1
    } else {
        bounds.0
    }
}

fn loop_linear_side(expr: &HirExpr, state: Option<&LoopValueState>) -> Option<(LocalId, i128)> {
    match &expr.kind {
        HirExprKind::Local(slot) => Some((*slot, 0)),
        HirExprKind::Binary {
            op: BinaryOp::Add,
            lhs,
            rhs,
        } => {
            if let HirExprKind::Local(slot) = &lhs.kind {
                if let Some(offset) = loop_offset_value(rhs, state) {
                    return Some((*slot, offset));
                }
            }
            if let HirExprKind::Local(slot) = &rhs.kind {
                if let Some(offset) = loop_offset_value(lhs, state) {
                    return Some((*slot, offset));
                }
            }
            None
        }
        HirExprKind::Binary {
            op: BinaryOp::Sub,
            lhs,
            rhs,
        } => {
            if let (HirExprKind::Local(slot), HirExprKind::Int { value, .. }) =
                (&lhs.kind, &rhs.kind)
            {
                return Some((*slot, -(*value as i128)));
            }
            None
        }
        _ => None,
    }
}

fn loop_difference_fact(
    lhs: &HirExpr,
    rhs: &HirExpr,
    _op: InferredCompareOp,
    state: Option<&LoopValueState>,
) -> Option<(LocalId, LocalId, i128)> {
    if let (Some((left, left_offset)), Some((right, right_offset))) =
        (loop_linear_side(lhs, state), loop_linear_side(rhs, state))
    {
        return Some((left, right, right_offset.checked_sub(left_offset)?));
    }
    if let HirExprKind::Binary {
        op: BinaryOp::Sub,
        lhs: left,
        rhs: right,
    } = &lhs.kind
    {
        if let (HirExprKind::Local(left), HirExprKind::Local(right)) = (&left.kind, &right.kind) {
            let offset = match _op {
                InferredCompareOp::Eq => loop_offset_value(rhs, state)?,
                InferredCompareOp::Le | InferredCompareOp::Lt => {
                    loop_offset_bound(rhs, state, true)?
                }
                InferredCompareOp::Ge | InferredCompareOp::Gt => {
                    loop_offset_bound(rhs, state, false)?
                }
                InferredCompareOp::Ne => return None,
            };
            return Some((*left, *right, offset));
        }
    }
    None
}

fn loop_diff_term(
    expr: &HirExpr,
    state: Option<&LoopValueState>,
) -> Option<(LocalId, Option<LocalId>, i128)> {
    match &expr.kind {
        HirExprKind::Local(slot) => Some((*slot, None, 0)),
        HirExprKind::Binary {
            op: BinaryOp::Sub,
            lhs,
            rhs,
        } => {
            if let (HirExprKind::Local(left), HirExprKind::Local(right)) = (&lhs.kind, &rhs.kind) {
                Some((*left, Some(*right), 0))
            } else if let Some((positive, negative, offset)) = loop_diff_term(lhs, state) {
                if let Some(right) = loop_offset_value(rhs, state) {
                    Some((positive, negative, offset.checked_sub(right)?))
                } else {
                    None
                }
            } else {
                None
            }
        }
        HirExprKind::Binary {
            op: BinaryOp::Add,
            lhs,
            rhs,
        } => {
            if let Some((positive, negative, offset)) = loop_diff_term(lhs, state) {
                if let Some(right) = loop_offset_value(rhs, state) {
                    return Some((positive, negative, offset.checked_add(right)?));
                }
            }
            if let Some((positive, negative, offset)) = loop_diff_term(rhs, state) {
                if let Some(left) = loop_offset_value(lhs, state) {
                    return Some((positive, negative, offset.checked_add(left)?));
                }
            }
            None
        }
        _ => None,
    }
}

fn loop_diff2_fact(
    lhs: &HirExpr,
    rhs: &HirExpr,
    _op: InferredCompareOp,
    state: Option<&LoopValueState>,
) -> Option<(LocalId, LocalId, LocalId, LocalId, i128)> {
    let (left_positive, left_negative, left_offset) = loop_diff_term(lhs, state)?;
    let (right_positive, right_negative, right_offset) = loop_diff_term(rhs, state)?;
    let left_negative = left_negative?;
    let right_negative = right_negative?;
    Some((
        left_positive,
        left_negative,
        right_positive,
        right_negative,
        right_offset.checked_sub(left_offset)?,
    ))
}

fn loop_add_diff2(
    state: &mut LoopValueState,
    left_positive: LocalId,
    left_negative: LocalId,
    op: InferredCompareOp,
    right_positive: LocalId,
    right_negative: LocalId,
    offset: i128,
) {
    let value = (
        left_positive,
        left_negative,
        op,
        right_positive,
        right_negative,
        offset,
    );
    if !state
        .diff2s
        .iter()
        .any(|existing| diff2_equiv(existing, &value))
    {
        state.diff2s.push(value);
    }
}

fn loop_add_difference(
    state: &mut LoopValueState,
    left: LocalId,
    op: InferredCompareOp,
    right: LocalId,
    offset: i128,
) {
    if !state
        .differences
        .iter()
        .any(|difference| difference_equiv(difference, &(left, op, right, offset)))
    {
        state.differences.push((left, op, right, offset));
    }
}

fn loop_difference_holds(
    state: &LoopValueState,
    left: LocalId,
    op: InferredCompareOp,
    right: LocalId,
    offset: i128,
) -> Option<bool> {
    let differences = difference_closure(&state.differences);
    if differences
        .iter()
        .any(|difference| difference_equiv(difference, &(left, op, right, offset)))
    {
        return Some(true);
    }
    if differences
        .iter()
        .any(|difference| difference_equiv(difference, &(left, negate_compare(op), right, offset)))
    {
        return Some(false);
    }
    None
}

fn loop_diff2_holds(
    state: &LoopValueState,
    left_positive: LocalId,
    left_negative: LocalId,
    op: InferredCompareOp,
    right_positive: LocalId,
    right_negative: LocalId,
    offset: i128,
) -> Option<bool> {
    let query = (
        left_positive,
        left_negative,
        op,
        right_positive,
        right_negative,
        offset,
    );
    if state.diff2s.iter().any(|fact| diff2_equiv(fact, &query)) {
        return Some(true);
    }
    let mut negated = query;
    negated.2 = negate_compare(op);
    if state.diff2s.iter().any(|fact| diff2_equiv(fact, &negated)) {
        return Some(false);
    }
    None
}

fn loop_assume(condition: &HirExpr, truth: bool, state: &mut LoopValueState) {
    match &condition.kind {
        HirExprKind::Local(slot) => {
            state.bools.insert(*slot, truth);
        }
        HirExprKind::Unary {
            op: UnaryOp::Not,
            expr,
        } => loop_assume(expr, !truth, state),
        HirExprKind::Binary { op, lhs, rhs } => match op {
            BinaryOp::And if truth => {
                loop_assume(lhs, true, state);
                loop_assume(rhs, true, state);
            }
            BinaryOp::Or if !truth => {
                loop_assume(lhs, false, state);
                loop_assume(rhs, false, state);
            }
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
                    _ => return,
                };
                let relation = if truth {
                    relation
                } else {
                    negate_compare(relation)
                };
                if let Some((left, right, offset)) =
                    loop_difference_fact(lhs, rhs, relation, Some(state))
                {
                    loop_add_difference(state, left, relation, right, offset);
                }
                if let Some((
                    left_positive,
                    left_negative,
                    right_positive,
                    right_negative,
                    offset,
                )) = loop_diff2_fact(lhs, rhs, relation, Some(state))
                {
                    loop_add_diff2(
                        state,
                        left_positive,
                        left_negative,
                        relation,
                        right_positive,
                        right_negative,
                        offset,
                    );
                }
                if let Some(fact) = loop_affine_fact(lhs, rhs, relation, Some(state)) {
                    affine_add(state, fact);
                }
                if let (HirExprKind::Local(left), HirExprKind::Local(right)) =
                    (&lhs.kind, &rhs.kind)
                {
                    loop_add_relation(state, *left, relation, *right);
                } else if let HirExprKind::Local(slot) = &lhs.kind {
                    if let Some(value) = loop_eval_int(rhs, state) {
                        loop_add_int_fact(state, *slot, relation, value);
                    }
                } else if let HirExprKind::Local(slot) = &rhs.kind {
                    if let Some(value) = loop_eval_int(lhs, state) {
                        loop_add_int_fact(state, *slot, flip_compare(relation), value);
                    }
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn loop_eval_bool(expr: &HirExpr, state: &LoopValueState) -> Option<bool> {
    match &expr.kind {
        HirExprKind::Bool(value) => Some(*value),
        HirExprKind::Local(slot) => state.bools.get(slot).copied(),
        HirExprKind::Unary {
            op: UnaryOp::Not,
            expr,
        } => Some(!loop_eval_bool(expr, state)?),
        HirExprKind::Binary { op, lhs, rhs } => match op {
            BinaryOp::And => Some(loop_eval_bool(lhs, state)? && loop_eval_bool(rhs, state)?),
            BinaryOp::Or => Some(loop_eval_bool(lhs, state)? || loop_eval_bool(rhs, state)?),
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                let left = loop_eval_int(lhs, state);
                let right = loop_eval_int(rhs, state);
                if let (Some(left), Some(right)) = (left, right) {
                    return Some(match op {
                        BinaryOp::Eq => left == right,
                        BinaryOp::Ne => left != right,
                        BinaryOp::Lt => left < right,
                        BinaryOp::Le => left <= right,
                        BinaryOp::Gt => left > right,
                        BinaryOp::Ge => left >= right,
                        _ => return None,
                    });
                }
                let relation = match op {
                    BinaryOp::Eq => InferredCompareOp::Eq,
                    BinaryOp::Ne => InferredCompareOp::Ne,
                    BinaryOp::Lt => InferredCompareOp::Lt,
                    BinaryOp::Le => InferredCompareOp::Le,
                    BinaryOp::Gt => InferredCompareOp::Gt,
                    BinaryOp::Ge => InferredCompareOp::Ge,
                    _ => return None,
                };
                if let Some((left, right, offset)) =
                    loop_difference_fact(lhs, rhs, relation, Some(state))
                {
                    if let Some(value) = loop_difference_holds(state, left, relation, right, offset)
                    {
                        return Some(value);
                    }
                }
                if let Some((
                    left_positive,
                    left_negative,
                    right_positive,
                    right_negative,
                    offset,
                )) = loop_diff2_fact(lhs, rhs, relation, Some(state))
                {
                    if let Some(value) = loop_diff2_holds(
                        state,
                        left_positive,
                        left_negative,
                        relation,
                        right_positive,
                        right_negative,
                        offset,
                    ) {
                        return Some(value);
                    }
                }
                if let Some(fact) = loop_affine_fact(lhs, rhs, relation, Some(state)) {
                    if let Some(value) = affine_holds(state, &fact) {
                        return Some(value);
                    }
                }
                if let (HirExprKind::Local(left), HirExprKind::Local(right)) =
                    (&lhs.kind, &rhs.kind)
                {
                    if let Some(value) = loop_relation_holds(state, *left, relation, *right) {
                        return Some(value);
                    }
                    return loop_bounds_compare(
                        relation,
                        loop_eval_int_bounds(lhs, state),
                        loop_eval_int_bounds(rhs, state),
                    );
                }
                if let HirExprKind::Local(slot) = &lhs.kind {
                    if let Some(value) = loop_eval_int(rhs, state) {
                        return loop_int_compare(state, *slot, relation, value);
                    }
                }
                if let HirExprKind::Local(slot) = &rhs.kind {
                    if let Some(value) = loop_eval_int(lhs, state) {
                        return loop_int_compare(state, *slot, flip_compare(relation), value);
                    }
                }
                loop_bounds_compare(
                    relation,
                    loop_eval_int_bounds(lhs, state),
                    loop_eval_int_bounds(rhs, state),
                )
            }
            _ => None,
        },
        _ => None,
    }
}

fn loop_eval_int(expr: &HirExpr, state: &LoopValueState) -> Option<i128> {
    match &expr.kind {
        HirExprKind::Int { value, .. } => Some(*value as i128),
        HirExprKind::Local(slot) => loop_int_value(state, *slot),
        HirExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => Some(-loop_eval_int(expr, state)?),
        HirExprKind::Binary { op, lhs, rhs } => {
            let left = loop_eval_int(lhs, state)?;
            let right = loop_eval_int(rhs, state)?;
            match op {
                BinaryOp::Add => Some(left + right),
                BinaryOp::Sub => Some(left - right),
                BinaryOp::Mul => Some(left * right),
                BinaryOp::Div if right != 0 => Some(left / right),
                BinaryOp::Rem if right != 0 => Some(left % right),
                _ => None,
            }
        }
        _ => None,
    }
}

fn loop_intersect(left: &LoopValueState, right: &LoopValueState) -> LoopValueState {
    LoopValueState {
        bools: left
            .bools
            .iter()
            .filter_map(|(slot, value)| {
                (right.bools.get(slot) == Some(value)).then_some((*slot, *value))
            })
            .collect(),
        ints: left
            .ints
            .iter()
            .filter_map(|(slot, facts)| {
                let other = right.ints.get(slot)?;
                let (left_lower, left_upper) = int_facts_bounds(facts);
                let (right_lower, right_upper) = int_facts_bounds(other);
                let lower = match (left_lower, right_lower) {
                    (Some(left), Some(right)) => Some(left.min(right)),
                    _ => None,
                };
                let upper = match (left_upper, right_upper) {
                    (Some(left), Some(right)) => Some(left.max(right)),
                    _ => None,
                };
                let mut merged = Vec::new();
                if let (Some(lower), Some(upper)) = (lower, upper) {
                    if lower == upper {
                        merged.push((InferredCompareOp::Eq, lower));
                    } else if lower <= upper {
                        merged.push((InferredCompareOp::Ge, lower));
                        merged.push((InferredCompareOp::Le, upper));
                    }
                } else if let Some(lower) = lower {
                    merged.push((InferredCompareOp::Ge, lower));
                } else if let Some(upper) = upper {
                    merged.push((InferredCompareOp::Le, upper));
                }
                (!merged.is_empty()).then_some((*slot, merged))
            })
            .collect(),
        relations: left
            .relations
            .iter()
            .filter(|relation| {
                right
                    .relations
                    .iter()
                    .any(|other| relation_equiv(relation, other))
            })
            .cloned()
            .collect(),
        differences: left
            .differences
            .iter()
            .filter(|difference| {
                right
                    .differences
                    .iter()
                    .any(|other| difference_equiv(difference, other))
            })
            .cloned()
            .collect(),
        diff2s: left
            .diff2s
            .iter()
            .filter(|difference| {
                right
                    .diff2s
                    .iter()
                    .any(|other| diff2_equiv(difference, other))
            })
            .cloned()
            .collect(),
        affines: left
            .affines
            .iter()
            .filter(|fact| right.affines.iter().any(|other| affine_equiv(fact, other)))
            .cloned()
            .collect(),
    }
}

fn loop_dedup(states: Vec<LoopValueState>) -> Vec<LoopValueState> {
    let mut result = Vec::new();
    for state in states {
        if !result.contains(&state) {
            result.push(state);
        }
    }
    result
}

fn solve_loop_facts(
    entry: &SymbolicFacts,
    condition: &HirExpr,
    body: &HirBlock,
) -> Option<SymbolicFacts> {
    let mut heads = vec![LoopValueState::from_symbolic(entry)];
    let mut exits = Vec::new();
    for _ in 0..64 {
        let current = std::mem::take(&mut heads);
        if current.is_empty() {
            break;
        }
        let current_for_compare = current.clone();
        let mut next = Vec::new();
        for state in current {
            match loop_eval_bool(condition, &state) {
                Some(false) => {
                    let mut exit = state;
                    loop_assume(condition, false, &mut exit);
                    exits.push(exit);
                }
                Some(true) => {
                    let mut body_state = state;
                    loop_assume(condition, true, &mut body_state);
                    let flow = loop_eval_block(body, vec![body_state]);
                    next.extend(flow.normal);
                    exits.extend(flow.breaks);
                }
                None => {
                    let mut exit = state.clone();
                    loop_assume(condition, false, &mut exit);
                    exits.push(exit);
                    let mut body_state = state;
                    loop_assume(condition, true, &mut body_state);
                    let flow = loop_eval_block(body, vec![body_state]);
                    next.extend(flow.normal);
                    exits.extend(flow.breaks);
                }
            }
        }
        next = loop_dedup(next);
        if next.is_empty() {
            break;
        }
        if next == current_for_compare {
            break;
        }
        heads = next;
    }
    let first = exits.first()?;
    let mut result = first.clone();
    for state in exits.iter().skip(1) {
        result = loop_intersect(&result, state);
    }
    Some(result.to_symbolic())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CallerPredicate {
    Const(bool),
    BoolLocal(LocalId),
    CompareLocal(LocalId, InferredCompareOp, i128),
    CompareLocals(LocalId, InferredCompareOp, LocalId),
    CompareDifference(LocalId, InferredCompareOp, LocalId, i128),
    CompareDiff2(LocalId, LocalId, InferredCompareOp, LocalId, LocalId, i128),
    CompareAffine(AffineFact),
    Not(Box<CallerPredicate>),
    And(Box<CallerPredicate>, Box<CallerPredicate>),
    Or(Box<CallerPredicate>, Box<CallerPredicate>),
}

#[derive(Clone, Debug, Default)]
struct Snapshot {
    moved: BTreeSet<LocalId>,
    uninitialized: BTreeSet<LocalId>,
    refs: HashMap<LocalId, RefSet>,
    symbolic: SymbolicFacts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Read,
    Move,
    Place,
}

impl Mode {
    fn access(self) -> AccessMode {
        match self {
            Mode::Read | Mode::Place => AccessMode::Read,
            Mode::Move => AccessMode::Move,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LoopTargets {
    break_to: NodeId,
    continue_to: NodeId,
}

struct BorrowChecker<'a> {
    #[allow(dead_code)]
    program: &'a HirProgram,
    function: &'a HirFunction,
    summaries: &'a RefSummaries,
    diagnostics: Vec<Diagnostic>,
    reported: BTreeSet<(String, usize, usize, String)>,
    mutable: HashMap<LocalId, bool>,
    types: HashMap<LocalId, Ty>,
    params: BTreeSet<LocalId>,
    lifetime_outlives: BTreeMap<String, BTreeSet<String>>,
    moved: BTreeSet<LocalId>,
    uninitialized: BTreeSet<LocalId>,
    refs: HashMap<LocalId, RefSet>,
    symbolic: SymbolicFacts,
    storage_end: HashMap<LocalId, NodeId>,
    loans: Vec<Loan>,
    events: Vec<Event>,
    successors: Vec<Vec<NodeId>>,
    predecessors: Vec<Vec<NodeId>>,
    current: Option<NodeId>,
    start: NodeId,
    scopes: Vec<Vec<LocalId>>,
    loop_stack: Vec<LoopTargets>,
    break_facts: Vec<Vec<SymbolicFacts>>,
    current_span: Span,
}

impl<'a> BorrowChecker<'a> {
    fn new(
        program: &'a HirProgram,
        function: &'a HirFunction,
        summaries: &'a RefSummaries,
    ) -> Self {
        let mut checker = Self {
            program,
            function,
            summaries,
            diagnostics: Vec::new(),
            reported: BTreeSet::new(),
            mutable: HashMap::new(),
            types: HashMap::new(),
            params: BTreeSet::new(),
            lifetime_outlives: build_lifetime_outlives(&function.generics),
            moved: BTreeSet::new(),
            uninitialized: BTreeSet::new(),
            refs: HashMap::new(),
            symbolic: SymbolicFacts::default(),
            storage_end: HashMap::new(),
            loans: Vec::new(),
            events: Vec::new(),
            successors: Vec::new(),
            predecessors: Vec::new(),
            current: None,
            start: 0,
            scopes: vec![Vec::new()],
            loop_stack: Vec::new(),
            break_facts: Vec::new(),
            current_span: function.span,
        };
        for param in &function.params {
            checker.params.insert(param.slot);
            checker.mutable.insert(param.slot, param.mutable);
            checker.types.insert(param.slot, param.ty.clone());
        }
        for capture in &function.captures {
            checker.mutable.insert(capture.slot, capture.mutable);
            checker.types.insert(capture.slot, capture.ty.clone());
            if matches!(capture.ty, Ty::Ref { .. }) {
                checker.params.insert(capture.slot);
            }
        }
        if let Some(result_slot) = function.contract.result_slot {
            checker.mutable.insert(result_slot, false);
            checker.types.insert(result_slot, function.ret.clone());
        }

        checker.start = checker.push_isolated_node(function.span);
        checker.current = Some(checker.start);
        // Reference parameters enter the function with an already-live loan
        // behind them. Reborrows attach to this loan, and returning the
        // parameter is allowed because this root is external.
        let external: Vec<(LocalId, Ty)> = function
            .params
            .iter()
            .map(|param| (param.slot, param.ty.clone()))
            .chain(
                function
                    .captures
                    .iter()
                    .map(|capture| (capture.slot, capture.ty.clone())),
            )
            .collect();
        for (slot, ty) in external {
            let Ty::Ref { mutable, .. } = ty else {
                continue;
            };
            let loan = checker.loans.len();
            checker.loans.push(Loan {
                place: Place::referent(slot),
                mutable,
                created: checker.start,
                parents: BTreeSet::new(),
                span: function.span,
            });
            checker.refs.entry(slot).or_default().insert(loan);
        }
        checker
    }

    fn error(&mut self, code: &str, message: impl Into<String>, span: Span) {
        let message = message.into();
        let key = (code.to_string(), span.start, span.end, message.clone());
        if !self.reported.insert(key) {
            return;
        }
        let mut diagnostic = Diagnostic::error(code, message).at(span);
        if let Some(path) = self.function.path.clone() {
            diagnostic = diagnostic.in_file(path);
        }
        self.diagnostics.push(diagnostic);
    }

    fn push_isolated_node(&mut self, span: Span) -> NodeId {
        let id = self.events.len();
        self.events.push(Event {
            kind: EventKind::Nop,
            span,
        });
        self.successors.push(Vec::new());
        self.predecessors.push(Vec::new());
        id
    }

    fn link(&mut self, from: NodeId, to: NodeId) {
        if from == to {
            return;
        }
        if !self.successors[from].contains(&to) {
            self.successors[from].push(to);
            self.predecessors[to].push(from);
        }
    }

    fn node(&mut self, kind: EventKind, span: Span) -> NodeId {
        let id = self.push_isolated_node(span);
        self.events[id].kind = kind;
        if let Some(current) = self.current {
            self.link(current, id);
        }
        self.current = Some(id);
        id
    }

    fn record_use(&mut self, refs: &RefSet, span: Span) {
        if refs.is_empty() {
            return;
        }
        self.node(EventKind::Use { refs: refs.clone() }, span);
    }

    fn record_access(
        &mut self,
        places: Vec<Place>,
        mode: AccessMode,
        carriers: RefSet,
        span: Span,
    ) {
        let places = dedup_places(places);
        if places.is_empty() {
            return;
        }
        self.node(
            EventKind::Access {
                places,
                mode,
                carriers,
            },
            span,
        );
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            moved: self.moved.clone(),
            uninitialized: self.uninitialized.clone(),
            refs: self.refs.clone(),
            symbolic: self.symbolic.clone(),
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.moved = snapshot.moved;
        self.uninitialized = snapshot.uninitialized;
        self.refs = snapshot.refs;
        self.symbolic = snapshot.symbolic;
    }

    fn merge(&mut self, snapshot: &Snapshot) {
        self.moved.extend(snapshot.moved.iter().copied());
        self.uninitialized
            .extend(snapshot.uninitialized.iter().copied());
        for (slot, refs) in &snapshot.refs {
            self.refs
                .entry(*slot)
                .or_default()
                .extend(refs.iter().copied());
        }
        self.symbolic.intersect(&snapshot.symbolic);
    }

    /// Merge states of paths that all reach a join point. Moves and reference
    /// loans are merged by union (may-analysis), while definite initialization
    /// is the intersection of the reachable paths.
    fn merge_branch_states(&mut self, branches: &[Snapshot]) {
        let Some(first) = branches.first() else {
            return;
        };
        let mut moved = first.moved.clone();
        let mut uninitialized = first.uninitialized.clone();
        let mut refs = first.refs.clone();
        let mut symbolic = first.symbolic.clone();
        for branch in branches.iter().skip(1) {
            moved.extend(branch.moved.iter().copied());
            uninitialized.retain(|slot| branch.uninitialized.contains(slot));
            for (slot, loans) in &branch.refs {
                refs.entry(*slot).or_default().extend(loans.iter().copied());
            }
            symbolic.intersect(&branch.symbolic);
        }
        self.moved = moved;
        self.uninitialized = uninitialized;
        self.refs = refs;
        self.symbolic = symbolic;
    }

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        if let Some(locals) = self.scopes.pop() {
            if !locals.is_empty() && self.current.is_some() {
                let end = self.node(EventKind::Nop, self.current_span);
                for slot in &locals {
                    self.storage_end.insert(*slot, end);
                }
            }
            for slot in locals {
                self.refs.remove(&slot);
                self.moved.remove(&slot);
                self.uninitialized.remove(&slot);
            }
        }
    }

    fn declare(&mut self, slot: LocalId, ty: &Ty, mutable: bool, initialized: bool) {
        self.types.insert(slot, ty.clone());
        self.mutable.insert(slot, mutable);
        if initialized {
            self.uninitialized.remove(&slot);
        } else {
            self.uninitialized.insert(slot);
        }
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(slot);
        }
    }

    fn is_initialized(&mut self, slot: LocalId, span: Span) -> bool {
        if self.uninitialized.contains(&slot) || self.moved.contains(&slot) {
            self.error(
                "B001",
                format!("local `{slot}` is used after move or before initialization"),
                span,
            );
            false
        } else {
            true
        }
    }

    fn check_read(&mut self, slot: LocalId, span: Span) {
        self.is_initialized(slot, span);
    }

    fn check_move(&mut self, slot: LocalId, ty: &Ty, span: Span) {
        if !self.is_initialized(slot, span) {
            return;
        }
        if !ty.is_copy() {
            self.moved.insert(slot);
        }
    }

    fn check_write(&mut self, slot: LocalId, span: Span) {
        if !self.mutable.get(&slot).copied().unwrap_or(false) {
            self.error(
                "B005",
                format!("cannot assign to immutable local `{slot}`"),
                span,
            );
        }
    }

    fn mutable_place(&self, expr: &HirExpr) -> bool {
        match &expr.kind {
            HirExprKind::Local(slot) => self.mutable.get(slot).copied().unwrap_or(false),
            HirExprKind::Field { base, .. } => self.mutable_place(base),
            HirExprKind::Index { base, .. } => self.mutable_place(base),
            HirExprKind::Deref(inner) => match &inner.ty {
                Ty::Ref { mutable, .. } => *mutable,
                Ty::Ptr(_) => true,
                _ => false,
            },
            _ => false,
        }
    }

    fn root_local(expr: &HirExpr) -> Option<LocalId> {
        match &expr.kind {
            HirExprKind::Local(slot) => Some(*slot),
            HirExprKind::Field { base, .. } => Self::root_local(base),
            HirExprKind::Index { base, .. } => Self::root_local(base),
            _ => None,
        }
    }

    fn root_place(place: &HirPlace) -> Option<LocalId> {
        match place {
            HirPlace::Local(slot) => Some(*slot),
            HirPlace::Field { base, .. } => Self::root_place(base),
            HirPlace::Index { base, .. } => Self::root_place(base),
            HirPlace::Deref(_) => None,
        }
    }

    fn check_function(&mut self) {
        if let Some(body) = self.function.body.clone() {
            let tail = body.tail.clone();
            let tail_refs = self.gen_block(&body);
            if self.current.is_some() {
                if let Some(tail) = tail {
                    self.check_return_reference(&tail, &tail_refs);
                }
            }
        }
        let contract_exprs = self
            .function
            .contract
            .requires
            .iter()
            .chain(self.function.contract.ensures.iter())
            .cloned()
            .collect::<Vec<_>>();
        for expr in &contract_exprs {
            self.gen_expr(expr, Mode::Read);
        }
        self.check_regions();
    }

    fn gen_block(&mut self, block: &HirBlock) -> RefSet {
        self.push_scope();
        for statement in &block.statements {
            if self.current.is_none() {
                break;
            }
            self.gen_stmt(statement);
        }
        let refs = if self.current.is_some() {
            block
                .tail
                .as_ref()
                .map(|tail| self.gen_expr(tail, Mode::Move))
                .unwrap_or_default()
        } else {
            RefSet::new()
        };
        self.pop_scope();
        refs
    }

    fn gen_stmt(&mut self, statement: &HirStmt) {
        self.current_span = statement.span;
        match &statement.kind {
            HirStmtKind::Let {
                slot,
                mutable,
                ty,
                init,
                ..
            } => {
                let refs = init
                    .as_ref()
                    .map(|expr| self.gen_expr(expr, Mode::Move))
                    .unwrap_or_default();
                self.declare(*slot, ty, *mutable, init.is_some());
                self.refs.insert(*slot, refs);
                self.symbolic.clear_local(*slot);
                if let Some(init) = init {
                    self.record_local_const(*slot, init);
                }
            }
            HirStmtKind::Expr(expr) => {
                self.gen_expr(expr, Mode::Read);
            }
            HirStmtKind::Return(value) => {
                let refs = if let Some(value) = value {
                    let refs = self.gen_expr(value, Mode::Move);
                    self.check_return_reference(value, &refs);
                    refs
                } else {
                    RefSet::new()
                };
                self.node(EventKind::Return { refs }, statement.span);
                self.current = None;
            }
            HirStmtKind::Break => {
                if let Some(facts) = self.break_facts.last_mut() {
                    facts.push(self.symbolic.clone());
                }
                if let Some(target) = self.loop_stack.last().copied() {
                    if let Some(current) = self.current {
                        self.link(current, target.break_to);
                    }
                    self.current = None;
                } else {
                    self.error("B008", "loop control outside a loop", statement.span);
                }
            }
            HirStmtKind::Continue => {
                if let Some(target) = self.loop_stack.last().copied() {
                    if let Some(current) = self.current {
                        self.link(current, target.continue_to);
                    }
                    self.current = None;
                } else {
                    self.error("B008", "loop control outside a loop", statement.span);
                }
            }
            HirStmtKind::While { condition, body } => {
                let header = self.node(EventKind::Nop, condition.span);
                let before = self.snapshot();
                self.gen_expr(condition, Mode::Read);
                let condition_initial = self
                    .caller_predicate(condition)
                    .and_then(|predicate| self.caller_predicate_value(&predicate));
                let condition_end = self.current.unwrap_or(header);
                let exit = self.push_isolated_node(statement.span);
                let body_start = self.push_isolated_node(body.span);
                self.link(condition_end, body_start);
                self.link(condition_end, exit);
                self.current = Some(body_start);
                let solved_exit = self.solve_loop_values(condition, body);
                self.assume(condition, true);
                self.break_facts.push(Vec::new());
                self.loop_stack.push(LoopTargets {
                    break_to: exit,
                    continue_to: header,
                });
                self.gen_block(body);
                if let Some(end) = self.current {
                    self.link(end, header);
                }
                self.loop_stack.pop();
                let breaks = self.break_facts.pop().unwrap_or_default();
                let after_body = self.snapshot();
                let entry_symbolic = before.symbolic.clone();
                let body_symbolic = after_body.symbolic.clone();
                self.restore(before);
                self.merge(&after_body);
                let entry_false = self.facts_assuming(entry_symbolic, condition, false);
                let body_false = self.facts_assuming(body_symbolic, condition, false);
                let mut exit_facts = match condition_initial {
                    Some(true) => body_false,
                    Some(false) => entry_false,
                    None => {
                        let mut facts = entry_false;
                        facts.intersect(&body_false);
                        facts
                    }
                };
                for break_facts in breaks {
                    exit_facts.intersect(&break_facts);
                }
                if let Some(solved) = solved_exit {
                    exit_facts.merge_proven(&solved);
                }
                self.symbolic = exit_facts;
                self.current = Some(exit);
            }
            HirStmtKind::For {
                slot,
                mutable,
                element_ty,
                iter,
                body,
                ..
            } => {
                let iter_refs = self.gen_expr(iter, Mode::Move);
                let header = self.node(EventKind::Nop, iter.span);
                self.record_use(&iter_refs, iter.span);
                let before = self.snapshot();
                let exit = self.push_isolated_node(statement.span);
                let body_start = self.push_isolated_node(body.span);
                self.link(self.current.unwrap_or(header), body_start);
                self.current = Some(body_start);
                self.push_scope();
                self.declare(*slot, element_ty, *mutable, true);
                let element_refs = if matches!(element_ty, Ty::Ref { .. }) {
                    iter_refs
                } else {
                    RefSet::new()
                };
                self.refs.insert(*slot, element_refs);
                self.break_facts.push(Vec::new());
                self.loop_stack.push(LoopTargets {
                    break_to: exit,
                    continue_to: header,
                });
                self.gen_block(body);
                if let Some(end) = self.current {
                    self.link(end, header);
                }
                self.loop_stack.pop();
                let breaks = self.break_facts.pop().unwrap_or_default();
                let after_body = self.snapshot();
                self.pop_scope();
                let exit_seed = before.symbolic.clone();
                self.restore(before);
                self.merge(&after_body);
                let mut exit_facts = exit_seed;
                for break_facts in breaks {
                    exit_facts.intersect(&break_facts);
                }
                self.symbolic = exit_facts;
                self.current = Some(exit);
            }
            HirStmtKind::Loop { body } => {
                let header = self.node(EventKind::Nop, body.span);
                let before = self.snapshot();
                let exit = self.push_isolated_node(statement.span);
                let body_start = self.push_isolated_node(body.span);
                self.link(header, body_start);
                self.current = Some(body_start);
                self.break_facts.push(Vec::new());
                self.loop_stack.push(LoopTargets {
                    break_to: exit,
                    continue_to: header,
                });
                self.gen_block(body);
                if let Some(end) = self.current {
                    self.link(end, header);
                }
                self.loop_stack.pop();
                let breaks = self.break_facts.pop().unwrap_or_default();
                let after_body = self.snapshot();
                let exit_seed = before.symbolic.clone();
                self.restore(before);
                self.merge(&after_body);
                self.symbolic = if breaks.is_empty() {
                    exit_seed
                } else {
                    let mut facts = breaks[0].clone();
                    for break_facts in breaks.iter().skip(1) {
                        facts.intersect(break_facts);
                    }
                    facts
                };
                self.current = Some(exit);
            }
        }
    }

    fn check_return_reference(&mut self, expr: &HirExpr, refs: &RefSet) {
        let required_lifetimes = required_return_lifetimes(&self.function.ret);
        let needs_check =
            ty_is_reference_like(&expr.ty) || !required_lifetimes.is_empty() || !refs.is_empty();
        if !needs_check {
            return;
        }
        if refs.is_empty() {
            if let Some(root) = Self::root_local(expr) {
                if !self.params.contains(&root) {
                    self.error(
                        "B009",
                        format!("cannot return a reference to local `{root}`"),
                        expr.span,
                    );
                } else {
                    let source_ty = self.types.get(&root).cloned().unwrap_or(Ty::Error);
                    for required in &required_lifetimes {
                        if !ty_satisfies_lifetime(&source_ty, required, &self.lifetime_outlives) {
                            self.error(
                                "B014",
                                format!(
                                    "returned reference requires lifetime `'{required}`, but parameter `{root}` has type `{source_ty}`"
                                ),
                                expr.span,
                            );
                            return;
                        }
                    }
                }
            }
            return;
        }
        for loan in refs {
            let Some(loan) = self.loans.get(*loan) else {
                continue;
            };
            let local_root = match loan.place.root {
                PlaceRoot::Local(root) => Some(root),
                PlaceRoot::Referent(root) => Some(root),
                PlaceRoot::Temp(_) => None,
            };
            if let Some(root) = local_root {
                if !self.params.contains(&root) {
                    self.error(
                        "B009",
                        format!("cannot return a reference to local `{root}`"),
                        expr.span,
                    );
                    return;
                }
                let source_ty = self.types.get(&root).cloned().unwrap_or(Ty::Error);
                for required in &required_lifetimes {
                    if !ty_satisfies_lifetime(&source_ty, required, &self.lifetime_outlives) {
                        self.error(
                            "B014",
                            format!(
                                "returned reference requires lifetime `'{required}`, but parameter `{root}` has type `{source_ty}`"
                            ),
                            expr.span,
                        );
                        return;
                    }
                }
            }
        }
    }

    fn gen_expr(&mut self, expr: &HirExpr, mode: Mode) -> RefSet {
        self.current_span = expr.span;
        match &expr.kind {
            HirExprKind::Local(slot) => {
                let refs = self.refs.get(slot).cloned().unwrap_or_default();
                self.record_use(&refs, expr.span);
                match mode {
                    Mode::Read | Mode::Place => self.check_read(*slot, expr.span),
                    Mode::Move => self.check_move(*slot, &expr.ty, expr.span),
                }
                if mode != Mode::Place {
                    self.record_access(
                        vec![Place::local(*slot)],
                        mode.access(),
                        RefSet::new(),
                        expr.span,
                    );
                }
                if mode == Mode::Move && !expr.ty.is_copy() {
                    self.refs.remove(slot);
                }
                refs
            }
            HirExprKind::Field { base, .. } | HirExprKind::Index { base, .. } => {
                let (places, carriers) = self.gen_place(expr);
                if let Some(root) = Self::root_local(expr) {
                    match mode {
                        Mode::Place => {}
                        Mode::Read => self.check_read(root, expr.span),
                        Mode::Move => {
                            if !expr.ty.is_copy() {
                                self.check_move(root, &expr.ty, expr.span);
                            } else {
                                self.check_read(root, expr.span);
                            }
                        }
                    }
                }
                if mode != Mode::Place {
                    self.record_access(places, mode.access(), carriers.clone(), expr.span);
                }
                if ty_may_carry_loans(&expr.ty) {
                    Self::root_local(base)
                        .and_then(|root| self.refs.get(&root).cloned())
                        .unwrap_or_default()
                } else {
                    RefSet::new()
                }
            }
            HirExprKind::Deref(inner) => {
                let refs = self.gen_expr(inner, Mode::Read);
                if mode == Mode::Move && !expr.ty.is_copy() {
                    self.error("B010", "cannot move a value out of a reference", expr.span);
                }
                if mode != Mode::Place {
                    let places = self.places_for_refs(&refs, inner);
                    self.record_access(places, mode.access(), refs.clone(), expr.span);
                }
                if ty_may_carry_loans(&expr.ty) {
                    refs
                } else {
                    RefSet::new()
                }
            }
            HirExprKind::Borrow {
                mutable,
                expr: inner,
            } => self.create_borrow(inner, *mutable, expr.span),
            HirExprKind::Unary { expr: inner, .. } => {
                let refs = self.gen_expr(inner, Mode::Read);
                if matches!(expr.ty, Ty::Ref { .. }) {
                    refs
                } else {
                    RefSet::new()
                }
            }
            HirExprKind::Binary { op, lhs, rhs } => {
                if matches!(op, BinaryOp::And | BinaryOp::Or) {
                    self.gen_expr(lhs, Mode::Read);
                    let before_rhs = self.snapshot();
                    let short_circuit_end = self.current;
                    let rhs_start = self.push_isolated_node(rhs.span);
                    if let Some(current) = self.current {
                        self.link(current, rhs_start);
                    }
                    self.current = Some(rhs_start);
                    self.gen_expr(rhs, Mode::Read);
                    let rhs_end = self.current;
                    let join = self.push_isolated_node(expr.span);
                    if let Some(end) = rhs_end {
                        self.link(end, join);
                    }
                    if let Some(end) = short_circuit_end {
                        self.link(end, join);
                    }
                    let rhs_state = self.snapshot();
                    self.restore(before_rhs);
                    self.merge(&rhs_state);
                    self.current = Some(join);
                    RefSet::new()
                } else {
                    self.gen_expr(lhs, Mode::Read);
                    self.gen_expr(rhs, Mode::Read);
                    RefSet::new()
                }
            }
            HirExprKind::Assign { target, value, .. } => {
                self.gen_place_write(target);
                let refs = self.gen_expr(value, Mode::Move);
                if let HirPlace::Local(slot) = target {
                    self.refs.insert(*slot, refs.clone());
                    self.moved.remove(slot);
                    self.uninitialized.remove(slot);
                    self.symbolic.clear_local(*slot);
                    self.record_local_const(*slot, value);
                }
                RefSet::new()
            }
            HirExprKind::Call { target, args } => self.gen_call(target, args, expr),
            HirExprKind::Cast { expr: inner } => {
                let refs = self.gen_expr(inner, mode);
                if ty_may_carry_loans(&expr.ty) {
                    refs
                } else {
                    RefSet::new()
                }
            }
            HirExprKind::StructLit { fields, .. }
            | HirExprKind::EnumCtor { fields, .. }
            | HirExprKind::Array(fields) => {
                let mut refs = RefSet::new();
                for field in fields {
                    refs.extend(self.gen_expr(field, Mode::Move));
                }
                refs
            }
            HirExprKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.gen_expr(condition, Mode::Read);
                let condition_end = self.current;
                let before = self.snapshot();
                let then_start = self.push_isolated_node(then_block.span);
                if let Some(end) = condition_end {
                    self.link(end, then_start);
                }
                self.current = Some(then_start);
                self.assume(condition, true);
                let then_refs = self.gen_block(then_block);
                let then_end = self.current;
                let then_state = self.snapshot();
                self.restore(before.clone());
                let else_start = self.push_isolated_node(
                    else_branch
                        .as_ref()
                        .map(|branch| branch.span)
                        .unwrap_or(expr.span),
                );
                if let Some(end) = condition_end {
                    self.link(end, else_start);
                }
                self.current = Some(else_start);
                self.assume(condition, false);
                let else_refs = if let Some(branch) = else_branch {
                    self.gen_expr(branch, Mode::Move)
                } else {
                    RefSet::new()
                };
                let else_end = self.current;
                let else_state = self.snapshot();
                let join = self.push_isolated_node(expr.span);
                let mut has_pred = false;
                if let Some(end) = then_end {
                    self.link(end, join);
                    has_pred = true;
                }
                if let Some(end) = else_end {
                    self.link(end, join);
                    has_pred = true;
                }
                self.restore(before);
                let mut branch_states = Vec::new();
                if then_end.is_some() {
                    branch_states.push(then_state);
                }
                if else_end.is_some() {
                    branch_states.push(else_state);
                }
                self.merge_branch_states(&branch_states);
                self.current = has_pred.then_some(join);
                let mut refs = then_refs;
                refs.extend(else_refs);
                refs
            }
            HirExprKind::Match { scrutinee, arms } => {
                let scrutinee_refs = self.gen_expr(scrutinee, Mode::Move);
                self.record_use(&scrutinee_refs, scrutinee.span);
                let scrutinee_end = self.current;
                let before = self.snapshot();
                let join = self.push_isolated_node(expr.span);
                let mut snapshots = Vec::new();
                let mut result = RefSet::new();
                let mut has_pred = false;
                for arm in arms {
                    self.restore(before.clone());
                    let start = self.push_isolated_node(arm.span);
                    if let Some(end) = scrutinee_end {
                        self.link(end, start);
                    }
                    self.current = Some(start);
                    self.push_scope();
                    self.declare_pattern(&arm.pattern, &scrutinee_refs, scrutinee);
                    if let Some(guard) = &arm.guard {
                        self.gen_expr(guard, Mode::Read);
                    }
                    result.extend(self.gen_expr(&arm.body, Mode::Move));
                    self.pop_scope();
                    if let Some(end) = self.current {
                        self.link(end, join);
                        has_pred = true;
                        snapshots.push(self.snapshot());
                    }
                }
                self.restore(before);
                self.merge_branch_states(&snapshots);
                self.current = has_pred.then_some(join);
                result
            }
            HirExprKind::Block(block) => self.gen_block(block),
            HirExprKind::Await(inner) => {
                let refs = self.gen_expr(inner, Mode::Read);
                if matches!(expr.ty, Ty::Ref { .. }) {
                    refs
                } else {
                    RefSet::new()
                }
            }
            HirExprKind::Old(inner) => self.gen_expr(inner, Mode::Read),
            HirExprKind::Unsafe(block) => self.gen_block(block),
            HirExprKind::Closure { captures, .. } => {
                let mut refs = RefSet::new();
                for capture in captures {
                    refs.extend(self.gen_expr(&capture.source, Mode::Move));
                }
                refs
            }
            HirExprKind::FnRef { .. } => RefSet::new(),
            HirExprKind::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.gen_expr(start, Mode::Read);
                }
                if let Some(end) = end {
                    self.gen_expr(end, Mode::Read);
                }
                RefSet::new()
            }
            HirExprKind::Int { .. }
            | HirExprKind::Float { .. }
            | HirExprKind::Bool(_)
            | HirExprKind::Char(_)
            | HirExprKind::Str(_)
            | HirExprKind::Unit
            | HirExprKind::SizeOf(_)
            | HirExprKind::Const(_) => RefSet::new(),
        }
    }

    fn create_borrow(&mut self, inner: &HirExpr, mutable: bool, span: Span) -> RefSet {
        if mutable && !self.mutable_place(inner) {
            self.error("B011", "cannot mutably borrow an immutable place", span);
        }
        if let Some(root) = Self::root_local(inner) {
            if !self.is_initialized(root, span) {
                return RefSet::new();
            }
        }
        let (places, carriers) = self.gen_place(inner);
        let id = self.push_isolated_node(span);
        if let Some(current) = self.current {
            self.link(current, id);
        }
        self.current = Some(id);
        let mut loans = Vec::new();
        for place in dedup_places(places) {
            let loan = self.loans.len();
            self.loans.push(Loan {
                place,
                mutable,
                created: id,
                parents: carriers.clone(),
                span,
            });
            loans.push(loan);
        }
        self.events[id].kind = EventKind::Borrow {
            loans: loans.clone(),
        };
        loans.into_iter().collect()
    }

    /// Evaluate a place expression: indices are evaluated, dereferences read the
    /// reference value, and the returned set is the loan set used to reach the
    /// place. The actual access event is recorded by the caller so borrow
    /// creation and access can use different conflict rules.
    fn gen_place(&mut self, expr: &HirExpr) -> (Vec<Place>, RefSet) {
        match &expr.kind {
            HirExprKind::Local(slot) => (vec![Place::local(*slot)], RefSet::new()),
            HirExprKind::Field { base, index, .. } => {
                let (places, carriers) = self.gen_place(base);
                (
                    places
                        .into_iter()
                        .map(|place| place.field(*index))
                        .collect(),
                    carriers,
                )
            }
            HirExprKind::Index { base, index } => {
                self.gen_expr(index, Mode::Read);
                let index = match &index.kind {
                    HirExprKind::Int { value } => Some(*value as u64),
                    _ => None,
                };
                let (places, carriers) = self.gen_place(base);
                (
                    places.into_iter().map(|place| place.index(index)).collect(),
                    carriers,
                )
            }
            HirExprKind::Deref(inner) => {
                let refs = self.gen_expr(inner, Mode::Read);
                let places = self.places_for_refs(&refs, inner);
                (places, refs)
            }
            _ => {
                let (places, carriers) = (vec![Place::temp(expr.span.start)], RefSet::new());
                self.gen_expr(expr, Mode::Read);
                (places, carriers)
            }
        }
    }

    fn places_for_refs(&self, refs: &RefSet, inner: &HirExpr) -> Vec<Place> {
        if !refs.is_empty() {
            return refs
                .iter()
                .filter_map(|loan| self.loans.get(*loan))
                .map(|loan| loan.place.clone())
                .collect();
        }
        if let Some(root) = Self::root_local(inner) {
            return vec![Place::referent(root)];
        }
        vec![Place::temp(inner.span.start)]
    }

    fn record_local_const(&mut self, slot: LocalId, expr: &HirExpr) {
        if let Some(value) = const_bool_expr(expr, &HashMap::new(), &HashMap::new()) {
            self.symbolic.bools.insert(slot, value);
            return;
        }
        if let Some(value) = const_int_expr(expr, &HashMap::new()) {
            self.symbolic
                .ints
                .insert(slot, vec![(InferredCompareOp::Eq, value)]);
        }
    }

    fn solve_loop_values(&self, condition: &HirExpr, body: &HirBlock) -> Option<SymbolicFacts> {
        solve_loop_facts(&self.symbolic, condition, body)
    }

    fn facts_assuming(
        &mut self,
        facts: SymbolicFacts,
        condition: &HirExpr,
        truth: bool,
    ) -> SymbolicFacts {
        let saved = std::mem::take(&mut self.symbolic);
        self.symbolic = facts;
        self.assume(condition, truth);
        let result = std::mem::take(&mut self.symbolic);
        self.symbolic = saved;
        result
    }

    fn assume(&mut self, condition: &HirExpr, truth: bool) {
        match &condition.kind {
            HirExprKind::Binary {
                op: BinaryOp::And,
                lhs,
                rhs,
            } if truth => {
                self.assume(lhs, true);
                self.assume(rhs, true);
            }
            HirExprKind::Binary {
                op: BinaryOp::Or,
                lhs,
                rhs,
            } if !truth => {
                self.assume(lhs, false);
                self.assume(rhs, false);
            }
            HirExprKind::Unary {
                op: UnaryOp::Not,
                expr,
            } => self.assume(expr, !truth),
            _ => {
                if let Some(predicate) = self.caller_predicate(condition) {
                    self.assume_predicate(&predicate, truth);
                }
            }
        }
    }

    fn caller_predicate(&self, expr: &HirExpr) -> Option<CallerPredicate> {
        match &expr.kind {
            HirExprKind::Bool(value) => Some(CallerPredicate::Const(*value)),
            HirExprKind::Local(slot) => Some(CallerPredicate::BoolLocal(*slot)),
            HirExprKind::Unary {
                op: UnaryOp::Not,
                expr,
            } => Some(CallerPredicate::Not(Box::new(self.caller_predicate(expr)?))),
            HirExprKind::Binary { op, lhs, rhs } => match op {
                BinaryOp::And => Some(CallerPredicate::And(
                    Box::new(self.caller_predicate(lhs)?),
                    Box::new(self.caller_predicate(rhs)?),
                )),
                BinaryOp::Or => Some(CallerPredicate::Or(
                    Box::new(self.caller_predicate(lhs)?),
                    Box::new(self.caller_predicate(rhs)?),
                )),
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => {
                    if let Some((slot, op, value)) = local_compare_fact(expr) {
                        Some(CallerPredicate::CompareLocal(slot, op, value))
                    } else if let (HirExprKind::Local(left), HirExprKind::Local(right)) =
                        (&lhs.kind, &rhs.kind)
                    {
                        let op = match op {
                            BinaryOp::Eq => InferredCompareOp::Eq,
                            BinaryOp::Ne => InferredCompareOp::Ne,
                            BinaryOp::Lt => InferredCompareOp::Lt,
                            BinaryOp::Le => InferredCompareOp::Le,
                            BinaryOp::Gt => InferredCompareOp::Gt,
                            BinaryOp::Ge => InferredCompareOp::Ge,
                            _ => return None,
                        };
                        Some(CallerPredicate::CompareLocals(*left, op, *right))
                    } else if let (Some(left), Some(right)) = (
                        const_int_expr(lhs, &HashMap::new()),
                        const_int_expr(rhs, &HashMap::new()),
                    ) {
                        let op = match op {
                            BinaryOp::Eq => InferredCompareOp::Eq,
                            BinaryOp::Ne => InferredCompareOp::Ne,
                            BinaryOp::Lt => InferredCompareOp::Lt,
                            BinaryOp::Le => InferredCompareOp::Le,
                            BinaryOp::Gt => InferredCompareOp::Gt,
                            BinaryOp::Ge => InferredCompareOp::Ge,
                            _ => return None,
                        };
                        Some(CallerPredicate::Const(compare_values(op, left, right)))
                    } else {
                        let op = match op {
                            BinaryOp::Eq => InferredCompareOp::Eq,
                            BinaryOp::Ne => InferredCompareOp::Ne,
                            BinaryOp::Lt => InferredCompareOp::Lt,
                            BinaryOp::Le => InferredCompareOp::Le,
                            BinaryOp::Gt => InferredCompareOp::Gt,
                            BinaryOp::Ge => InferredCompareOp::Ge,
                            _ => return None,
                        };
                        let symbolic_state = LoopValueState::from_symbolic(&self.symbolic);
                        if let Some((left, right, offset)) =
                            loop_difference_fact(lhs, rhs, op, Some(&symbolic_state))
                        {
                            return Some(CallerPredicate::CompareDifference(
                                left, op, right, offset,
                            ));
                        }
                        if let Some((
                            left_positive,
                            left_negative,
                            right_positive,
                            right_negative,
                            offset,
                        )) = loop_diff2_fact(lhs, rhs, op, Some(&symbolic_state))
                        {
                            return Some(CallerPredicate::CompareDiff2(
                                left_positive,
                                left_negative,
                                op,
                                right_positive,
                                right_negative,
                                offset,
                            ));
                        }
                        loop_affine_fact(lhs, rhs, op, Some(&symbolic_state))
                            .map(CallerPredicate::CompareAffine)
                    }
                }
                _ => None,
            },
            HirExprKind::Call { target, args } => match target {
                CallTarget::Function { id, .. } => {
                    let predicate = self.summaries.predicate(id)?;
                    self.caller_predicate_from_formal(predicate, args)
                }
                CallTarget::TraitMethod {
                    trait_id,
                    method,
                    self_ty,
                } => {
                    let implementor = self.program.find_impl(trait_id, self_ty);
                    if let Some((implementation, _)) = implementor {
                        let method_name = self
                            .program
                            .traits
                            .get(trait_id)?
                            .methods
                            .get(*method)?
                            .name
                            .clone();
                        if let Some(function_id) = implementation.methods.get(&method_name) {
                            if let Some(predicate) = self.summaries.predicate(function_id) {
                                return self.caller_predicate_from_formal(predicate, args);
                            }
                        }
                    }
                    let predicate = self.summaries.trait_predicate(trait_id, *method)?;
                    self.caller_predicate_from_formal(predicate, args)
                }
                CallTarget::Dynamic { trait_id, method } => {
                    let predicate = self.summaries.trait_predicate(trait_id, *method)?;
                    self.caller_predicate_from_formal(predicate, args)
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn caller_predicate_from_formal(
        &self,
        predicate: &InferredPredicate,
        args: &[HirExpr],
    ) -> Option<CallerPredicate> {
        match predicate {
            InferredPredicate::BoolParam { index } => self.caller_predicate(args.get(*index)?),
            InferredPredicate::Compare { index, op, value } => {
                let argument = args.get(*index)?;
                if let HirExprKind::Local(slot) = &argument.kind {
                    Some(CallerPredicate::CompareLocal(*slot, *op, *value as i128))
                } else {
                    Some(CallerPredicate::Const(compare_values(
                        *op,
                        const_int_expr(argument, &HashMap::new())?,
                        *value as i128,
                    )))
                }
            }
            InferredPredicate::CompareParams { left, right, op } => {
                let left_arg = args.get(*left)?;
                let right_arg = args.get(*right)?;
                match (&left_arg.kind, &right_arg.kind) {
                    (HirExprKind::Local(a), HirExprKind::Local(b)) => {
                        Some(CallerPredicate::CompareLocals(*a, *op, *b))
                    }
                    (HirExprKind::Local(a), _) => Some(CallerPredicate::CompareLocal(
                        *a,
                        *op,
                        const_int_expr(right_arg, &HashMap::new())?,
                    )),
                    (_, HirExprKind::Local(b)) => Some(CallerPredicate::CompareLocal(
                        *b,
                        flip_compare(*op),
                        const_int_expr(left_arg, &HashMap::new())?,
                    )),
                    _ => Some(CallerPredicate::Const(compare_values(
                        *op,
                        const_int_expr(left_arg, &HashMap::new())?,
                        const_int_expr(right_arg, &HashMap::new())?,
                    ))),
                }
            }
            InferredPredicate::Not { expr } => Some(CallerPredicate::Not(Box::new(
                self.caller_predicate_from_formal(expr, args)?,
            ))),
            InferredPredicate::And { left, right } => Some(CallerPredicate::And(
                Box::new(self.caller_predicate_from_formal(left, args)?),
                Box::new(self.caller_predicate_from_formal(right, args)?),
            )),
            InferredPredicate::Or { left, right } => Some(CallerPredicate::Or(
                Box::new(self.caller_predicate_from_formal(left, args)?),
                Box::new(self.caller_predicate_from_formal(right, args)?),
            )),
        }
    }

    fn caller_predicate_value(&self, predicate: &CallerPredicate) -> Option<bool> {
        match predicate {
            CallerPredicate::Const(value) => Some(*value),
            CallerPredicate::BoolLocal(slot) => self.symbolic.bools.get(slot).copied(),
            CallerPredicate::CompareLocals(left, op, right) => self
                .symbolic
                .relation_holds(*left, *op, *right)
                .or_else(|| {
                    let left_value = self
                        .symbolic
                        .ints
                        .get(left)?
                        .iter()
                        .find(|(fact, _)| *fact == InferredCompareOp::Eq)
                        .map(|(_, value)| *value)?;
                    let right_value = self
                        .symbolic
                        .ints
                        .get(right)?
                        .iter()
                        .find(|(fact, _)| *fact == InferredCompareOp::Eq)
                        .map(|(_, value)| *value)?;
                    Some(compare_values(*op, left_value, right_value))
                }),
            CallerPredicate::CompareLocal(slot, op, value) => {
                let facts = self.symbolic.ints.get(slot)?;
                if facts.iter().any(|(fact, v)| fact == op && v == value) {
                    return Some(true);
                }
                if facts
                    .iter()
                    .any(|(fact, v)| *fact == negate_compare(*op) && *v == *value)
                {
                    return Some(false);
                }
                int_facts_compare(facts, *op, *value)
            }
            CallerPredicate::CompareDifference(left, op, right, offset) => {
                self.symbolic.difference_holds(*left, *op, *right, *offset)
            }
            CallerPredicate::CompareDiff2(
                left_positive,
                left_negative,
                op,
                right_positive,
                right_negative,
                offset,
            ) => self.symbolic.diff2_holds(
                *left_positive,
                *left_negative,
                *op,
                *right_positive,
                *right_negative,
                *offset,
            ),
            CallerPredicate::CompareAffine(fact) => self.symbolic.affine_holds(fact),
            CallerPredicate::Not(expr) => Some(!self.caller_predicate_value(expr)?),
            CallerPredicate::And(left, right) => {
                Some(self.caller_predicate_value(left)? && self.caller_predicate_value(right)?)
            }
            CallerPredicate::Or(left, right) => {
                Some(self.caller_predicate_value(left)? || self.caller_predicate_value(right)?)
            }
        }
    }

    fn assume_predicate(&mut self, predicate: &CallerPredicate, truth: bool) {
        match predicate {
            CallerPredicate::Const(_) => {}
            CallerPredicate::BoolLocal(slot) => {
                self.symbolic.bools.insert(*slot, truth);
            }
            CallerPredicate::CompareLocal(slot, op, value) => {
                let fact = if truth { *op } else { negate_compare(*op) };
                let facts = self.symbolic.ints.entry(*slot).or_default();
                if !facts.contains(&(fact, *value)) {
                    facts.push((fact, *value));
                }
            }
            CallerPredicate::CompareLocals(left, op, right) => {
                let relation = if truth { *op } else { negate_compare(*op) };
                self.symbolic.add_relation(*left, relation, *right);
            }
            CallerPredicate::CompareDifference(left, op, right, offset) => {
                let relation = if truth { *op } else { negate_compare(*op) };
                self.symbolic
                    .add_difference(*left, relation, *right, *offset);
            }
            CallerPredicate::CompareDiff2(
                left_positive,
                left_negative,
                op,
                right_positive,
                right_negative,
                offset,
            ) => {
                let relation = if truth { *op } else { negate_compare(*op) };
                self.symbolic.add_diff2(
                    *left_positive,
                    *left_negative,
                    relation,
                    *right_positive,
                    *right_negative,
                    *offset,
                );
            }
            CallerPredicate::CompareAffine(fact) => {
                let mut fact = fact.clone();
                if !truth {
                    fact.op = negate_compare(fact.op);
                }
                self.symbolic.add_affine(fact);
            }
            CallerPredicate::Not(expr) => self.assume_predicate(expr, !truth),
            CallerPredicate::And(left, right) if truth => {
                self.assume_predicate(left, true);
                self.assume_predicate(right, true);
            }
            CallerPredicate::Or(left, right) if !truth => {
                self.assume_predicate(left, false);
                self.assume_predicate(right, false);
            }
            _ => {}
        }
    }

    fn symbolic_predicate_value(
        &self,
        predicate: &InferredPredicate,
        args: &[HirExpr],
    ) -> Option<bool> {
        match predicate {
            InferredPredicate::BoolParam { index } => self.symbolic_bool_expr(args.get(*index)?),
            InferredPredicate::Compare { index, op, value } => {
                self.symbolic_compare_expr(args.get(*index)?, *op, *value as i128)
            }
            InferredPredicate::CompareParams { left, right, op } => {
                let left = args.get(*left)?;
                let right = args.get(*right)?;
                if let (HirExprKind::Local(a), HirExprKind::Local(b)) = (&left.kind, &right.kind) {
                    self.caller_predicate_value(&CallerPredicate::CompareLocals(*a, *op, *b))
                } else {
                    let left = const_int_expr(left, &HashMap::new())?;
                    let right = const_int_expr(right, &HashMap::new())?;
                    Some(compare_values(*op, left, right))
                }
            }
            InferredPredicate::Not { expr } => Some(!self.symbolic_predicate_value(expr, args)?),
            InferredPredicate::And { left, right } => Some(
                self.symbolic_predicate_value(left, args)?
                    && self.symbolic_predicate_value(right, args)?,
            ),
            InferredPredicate::Or { left, right } => Some(
                self.symbolic_predicate_value(left, args)?
                    || self.symbolic_predicate_value(right, args)?,
            ),
        }
    }

    fn symbolic_bool_expr(&self, expr: &HirExpr) -> Option<bool> {
        if matches!(&expr.kind, HirExprKind::Call { .. }) {
            return self
                .caller_predicate(expr)
                .and_then(|predicate| self.caller_predicate_value(&predicate));
        }
        match &expr.kind {
            HirExprKind::Bool(value) => Some(*value),
            HirExprKind::Local(slot) => self.symbolic.bools.get(slot).copied(),
            HirExprKind::Unary {
                op: UnaryOp::Not,
                expr,
            } => Some(!self.symbolic_bool_expr(expr)?),
            HirExprKind::Binary { op, lhs, rhs } => match op {
                BinaryOp::And => {
                    Some(self.symbolic_bool_expr(lhs)? && self.symbolic_bool_expr(rhs)?)
                }
                BinaryOp::Or => {
                    Some(self.symbolic_bool_expr(lhs)? || self.symbolic_bool_expr(rhs)?)
                }
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => {
                    let op = match op {
                        BinaryOp::Eq => InferredCompareOp::Eq,
                        BinaryOp::Ne => InferredCompareOp::Ne,
                        BinaryOp::Lt => InferredCompareOp::Lt,
                        BinaryOp::Le => InferredCompareOp::Le,
                        BinaryOp::Gt => InferredCompareOp::Gt,
                        BinaryOp::Ge => InferredCompareOp::Ge,
                        _ => return None,
                    };
                    let symbolic_state = LoopValueState::from_symbolic(&self.symbolic);
                    if let Some((left, right, offset)) =
                        loop_difference_fact(lhs, rhs, op, Some(&symbolic_state))
                    {
                        if let Some(value) = self.symbolic.difference_holds(left, op, right, offset)
                        {
                            return Some(value);
                        }
                    }
                    if let Some((
                        left_positive,
                        left_negative,
                        right_positive,
                        right_negative,
                        offset,
                    )) = loop_diff2_fact(lhs, rhs, op, Some(&symbolic_state))
                    {
                        if let Some(value) = self.symbolic.diff2_holds(
                            left_positive,
                            left_negative,
                            op,
                            right_positive,
                            right_negative,
                            offset,
                        ) {
                            return Some(value);
                        }
                    }
                    if let Some(fact) = loop_affine_fact(lhs, rhs, op, Some(&symbolic_state)) {
                        if let Some(value) = self.symbolic.affine_holds(&fact) {
                            return Some(value);
                        }
                    }
                    if let (HirExprKind::Local(left), HirExprKind::Local(right)) =
                        (&lhs.kind, &rhs.kind)
                    {
                        self.caller_predicate_value(&CallerPredicate::CompareLocals(
                            *left, op, *right,
                        ))
                    } else if let Some(value) = const_int_expr(rhs, &HashMap::new()) {
                        self.symbolic_compare_expr(lhs, op, value)
                    } else if let Some(value) = const_int_expr(lhs, &HashMap::new()) {
                        self.symbolic_compare_expr(rhs, flip_compare(op), value)
                    } else {
                        None
                    }
                }
                _ => None,
            },
            _ => const_bool_expr(expr, &HashMap::new(), &HashMap::new()),
        }
    }

    fn symbolic_compare_expr(
        &self,
        expr: &HirExpr,
        op: InferredCompareOp,
        value: i128,
    ) -> Option<bool> {
        if let Some(actual) = const_int_expr(expr, &HashMap::new()) {
            return Some(compare_values(op, actual, value));
        }
        let HirExprKind::Local(slot) = &expr.kind else {
            return None;
        };
        let facts = self.symbolic.ints.get(slot)?;
        if facts.iter().any(|(fact, v)| *fact == op && *v == value) {
            return Some(true);
        }
        if facts
            .iter()
            .any(|(fact, v)| *fact == negate_compare(op) && *v == value)
        {
            return Some(false);
        }
        int_facts_compare(facts, op, value)
    }

    fn gen_call(&mut self, target: &CallTarget, args: &[HirExpr], expr: &HirExpr) -> RefSet {
        let mut callee_refs = RefSet::new();
        match target {
            CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) => {
                callee_refs = self.gen_expr(callee, Mode::Read);
            }
            _ => {}
        }
        let arg_mode = if matches!(target, CallTarget::Intrinsic(_)) {
            Mode::Read
        } else {
            Mode::Move
        };
        let mut argument_refs = Vec::new();
        let mut all_refs = callee_refs.clone();
        for arg in args {
            let refs = self.gen_expr(arg, arg_mode);
            all_refs.extend(refs.iter().copied());
            argument_refs.push(refs);
        }
        self.record_use(&all_refs, expr.span);
        // A call may read or write through reference arguments. Recording those
        // accesses here makes calls visible to the region solver even when the
        // callee body is in another module.
        for (arg, refs) in args.iter().zip(&argument_refs) {
            if refs.is_empty() {
                continue;
            }
            let Ty::Ref { mutable, .. } = arg.ty else {
                continue;
            };
            let places = if let Some(root) = Self::root_local(arg) {
                let loan_places = refs
                    .iter()
                    .filter_map(|loan| self.loans.get(*loan))
                    .map(|loan| loan.place.clone())
                    .collect::<Vec<_>>();
                if loan_places.is_empty() {
                    vec![Place::referent(root)]
                } else {
                    loan_places
                }
            } else {
                self.places_for_refs(refs, arg)
            };
            self.record_access(
                places,
                if mutable {
                    AccessMode::Write
                } else {
                    AccessMode::Read
                },
                refs.clone(),
                expr.span,
            );
        }
        if matches!(target, CallTarget::ClosureValue(_)) && !callee_refs.is_empty() {
            for loan in callee_refs.iter().copied() {
                if let Some(definition) = self.loans.get(loan) {
                    self.record_access(
                        vec![definition.place.clone()],
                        if definition.mutable {
                            AccessMode::Write
                        } else {
                            AccessMode::Read
                        },
                        callee_refs.clone(),
                        expr.span,
                    );
                }
            }
        }
        if !ty_may_carry_loans(&expr.ty) {
            return RefSet::new();
        }
        match target {
            CallTarget::Intrinsic(_) => RefSet::new(),
            CallTarget::Function { id, .. } => {
                if let Some(summary) = self.summaries.get(id) {
                    let conditional = summary.conditionals.iter().find_map(|conditional| {
                        let value = predicate_value_from_args(
                            &conditional.predicate,
                            args,
                            &HashMap::new(),
                            &HashMap::new(),
                        )
                        .or_else(|| self.symbolic_predicate_value(&conditional.predicate, args))?;
                        let sources = if value {
                            &conditional.when_true
                        } else {
                            &conditional.when_false
                        };
                        (!sources.is_empty()).then_some(sources)
                    });
                    let sources = conditional.unwrap_or(&summary.params);
                    let mut result = RefSet::new();
                    for index in sources {
                        if let Some(refs) = argument_refs.get(*index) {
                            result.extend(refs.iter().copied());
                        }
                    }
                    if !result.is_empty() || !sources.is_empty() {
                        return result;
                    }
                }
                argument_refs.into_iter().flatten().collect()
            }
            CallTarget::TraitMethod {
                trait_id,
                method,
                self_ty,
            } => {
                let function_id =
                    self.program
                        .traits
                        .get(trait_id)
                        .and_then(|trait_def| trait_def.methods.get(*method))
                        .and_then(|method_def| {
                            self.program.find_impl(trait_id, self_ty).and_then(
                                |(implementation, _)| implementation.methods.get(&method_def.name),
                            )
                        });
                if let Some(summary) = function_id.and_then(|id| self.summaries.get(id)) {
                    let mut result = RefSet::new();
                    for index in &summary.params {
                        if let Some(refs) = argument_refs.get(*index) {
                            result.extend(refs.iter().copied());
                        }
                    }
                    if !result.is_empty() || !summary.params.is_empty() {
                        return result;
                    }
                }
                argument_refs.into_iter().flatten().collect()
            }
            CallTarget::Dynamic { .. } => argument_refs.into_iter().flatten().collect(),
            CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) => {
                if let Some(result) = hrtb_result_refs(&callee.ty, &argument_refs) {
                    return result;
                }
                let mut result = callee_refs;
                for refs in argument_refs {
                    result.extend(refs);
                }
                result
            }
        }
    }

    fn gen_place_write(&mut self, place: &HirPlace) {
        match place {
            HirPlace::Local(slot) => {
                self.check_write(*slot, self.current_span);
                self.record_access(
                    vec![Place::local(*slot)],
                    AccessMode::Write,
                    RefSet::new(),
                    self.current_span,
                );
                self.moved.remove(slot);
                self.uninitialized.remove(slot);
            }
            HirPlace::Field { .. } | HirPlace::Index { .. } => {
                let (places, carriers) = self.gen_hir_place(place);
                if let Some(root) = Self::root_place(place) {
                    self.check_write(root, self.current_span);
                }
                self.record_access(places, AccessMode::Write, carriers, self.current_span);
            }
            HirPlace::Deref(inner) => {
                if let Ty::Ref { mutable: false, .. } = &inner.ty {
                    self.error(
                        "B012",
                        "cannot write through a shared reference",
                        self.current_span,
                    );
                }
                let refs = self.gen_expr(inner, Mode::Read);
                let places = self.places_for_refs(&refs, inner);
                self.record_access(places, AccessMode::Write, refs, self.current_span);
            }
        }
    }

    fn gen_hir_place(&mut self, place: &HirPlace) -> (Vec<Place>, RefSet) {
        match place {
            HirPlace::Local(slot) => (vec![Place::local(*slot)], RefSet::new()),
            HirPlace::Field { base, index } => {
                let (places, carriers) = self.gen_hir_place(base);
                (
                    places
                        .into_iter()
                        .map(|place| place.field(*index))
                        .collect(),
                    carriers,
                )
            }
            HirPlace::Index { base, index } => {
                self.gen_expr(index, Mode::Read);
                let index = match &index.kind {
                    HirExprKind::Int { value } => Some(*value as u64),
                    _ => None,
                };
                let (places, carriers) = self.gen_hir_place(base);
                (
                    places.into_iter().map(|place| place.index(index)).collect(),
                    carriers,
                )
            }
            HirPlace::Deref(inner) => {
                let refs = self.gen_expr(inner, Mode::Read);
                let places = self.places_for_refs(&refs, inner);
                (places, refs)
            }
        }
    }

    fn declare_pattern(
        &mut self,
        pattern: &HirPattern,
        scrutinee_refs: &RefSet,
        scrutinee: &HirExpr,
    ) {
        match &pattern.kind {
            HirPatternKind::Binding {
                slot,
                mutable,
                by_ref,
                ..
            } => {
                self.declare(*slot, &pattern.ty, *mutable, true);
                let refs = if matches!(pattern.ty, Ty::Ref { .. }) {
                    if !scrutinee_refs.is_empty() {
                        scrutinee_refs.clone()
                    } else if *by_ref {
                        let (places, _) = self.gen_place(scrutinee);
                        let id = self.push_isolated_node(pattern.span);
                        if let Some(current) = self.current {
                            self.link(current, id);
                        }
                        self.current = Some(id);
                        let Ty::Ref { mutable, .. } = pattern.ty else {
                            return;
                        };
                        let mut loans = Vec::new();
                        for place in dedup_places(places) {
                            let loan = self.loans.len();
                            self.loans.push(Loan {
                                place,
                                mutable,
                                created: id,
                                parents: RefSet::new(),
                                span: pattern.span,
                            });
                            loans.push(loan);
                        }
                        self.events[id].kind = EventKind::Borrow {
                            loans: loans.clone(),
                        };
                        loans.into_iter().collect()
                    } else {
                        RefSet::new()
                    }
                } else {
                    RefSet::new()
                };
                self.refs.insert(*slot, refs);
            }
            HirPatternKind::Enum { payload, .. } => {
                for pattern in payload {
                    self.declare_pattern(pattern, scrutinee_refs, scrutinee);
                }
            }
            HirPatternKind::Or(alternatives) => {
                if let Some(first) = alternatives.first() {
                    self.declare_pattern(first, scrutinee_refs, scrutinee);
                }
            }
            _ => {}
        }
    }

    fn check_regions(&mut self) {
        let count = self.events.len();
        let loan_uses = self.collect_loan_uses();
        let mut live: Vec<BTreeSet<NodeId>> = Vec::with_capacity(self.loans.len());
        for (loan_id, loan) in self.loans.iter().enumerate() {
            let forward = reachable(loan.created, count, &self.successors);
            let mut backward = BTreeSet::new();
            let mut queue = VecDeque::new();
            for node in loan_uses
                .get(loan_id)
                .into_iter()
                .flatten()
                .filter(|node| forward.contains(node))
                .copied()
            {
                if backward.insert(node) {
                    queue.push_back(node);
                }
            }
            while let Some(node) = queue.pop_front() {
                for predecessor in &self.predecessors[node] {
                    if forward.contains(predecessor) && backward.insert(*predecessor) {
                        queue.push_back(*predecessor);
                    }
                }
            }
            backward.insert(loan.created);
            live.push(backward);
        }

        let mut diagnostics = Vec::new();
        // A reference derived from a local must not be used after that local's
        // storage scope ends. NLL allows the loan itself to end earlier, so we
        // only report uses that are still live after the storage-end point.
        for (loan_id, loan) in self.loans.iter().enumerate() {
            let PlaceRoot::Local(root) = loan.place.root else {
                continue;
            };
            if self.params.contains(&root) {
                continue;
            }
            let Some(end) = self.storage_end.get(&root).copied() else {
                continue;
            };
            let after_end = reachable(end, count, &self.successors);
            if live[loan_id]
                .iter()
                .any(|node| *node != end && after_end.contains(node))
            {
                diagnostics.push(borrow_diagnostic(
                    "B013",
                    format!(
                        "borrowed value `{}` does not live long enough",
                        loan.place.describe()
                    ),
                    loan.span,
                    self.function,
                ));
            }
        }
        for node in 0..count {
            match &self.events[node].kind {
                EventKind::Borrow { loans } => {
                    for new_loan in loans {
                        let Some(definition) = self.loans.get(*new_loan) else {
                            continue;
                        };
                        let mut saw_shared = false;
                        for other in 0..self.loans.len() {
                            if other == *new_loan
                                || self.loans[other].created == node
                                || !live[other].contains(&node)
                            {
                                continue;
                            }
                            let existing = &self.loans[other];
                            if definition.has_ancestor(other, &self.loans) {
                                continue;
                            }
                            if !definition.place.overlaps(&existing.place) {
                                continue;
                            }
                            if definition.mutable {
                                diagnostics.push(borrow_diagnostic(
                                    "B006",
                                    format!(
                                        "cannot mutably borrow `{}`: it is already borrowed as `{}`",
                                        definition.place.describe(),
                                        existing.place.describe()
                                    ),
                                    definition.span,
                                    self.function,
                                ));
                                break;
                            } else if existing.mutable {
                                saw_shared = true;
                            }
                        }
                        if saw_shared {
                            diagnostics.push(borrow_diagnostic(
                                "B007",
                                format!(
                                    "cannot immutably borrow `{}`: it is mutably borrowed",
                                    definition.place.describe()
                                ),
                                definition.span,
                                self.function,
                            ));
                        }
                    }
                }
                EventKind::Access {
                    places,
                    mode,
                    carriers,
                } => {
                    for place in places {
                        for other in 0..self.loans.len() {
                            if !live[other].contains(&node) {
                                continue;
                            }
                            let definition = &self.loans[other];
                            if carriers.contains(&other)
                                || carriers.iter().any(|carrier| {
                                    self.loans
                                        .get(*carrier)
                                        .map(|carrier| carrier.has_ancestor(other, &self.loans))
                                        .unwrap_or(false)
                                })
                            {
                                continue;
                            }
                            if !place.overlaps(&definition.place) {
                                continue;
                            }
                            let (code, message) = match mode {
                                AccessMode::Read if definition.mutable => (
                                    "B002",
                                    format!(
                                        "cannot read `{}` while it is mutably borrowed",
                                        place.describe()
                                    ),
                                ),
                                AccessMode::Write => (
                                    "B004",
                                    format!(
                                        "cannot write `{}` while it is borrowed",
                                        place.describe()
                                    ),
                                ),
                                AccessMode::Move => (
                                    "B003",
                                    format!(
                                        "cannot move `{}` while it is borrowed",
                                        place.describe()
                                    ),
                                ),
                                AccessMode::Read => continue,
                            };
                            diagnostics.push(borrow_diagnostic(
                                code,
                                message,
                                self.events[node].span,
                                self.function,
                            ));
                            break;
                        }
                    }
                }
                EventKind::Nop | EventKind::Use { .. } | EventKind::Return { .. } => {}
            }
        }
        for diagnostic in diagnostics {
            let key = (
                diagnostic.code.clone(),
                diagnostic.span.map(|span| span.start).unwrap_or(0),
                diagnostic.span.map(|span| span.end).unwrap_or(0),
                diagnostic.message.clone(),
            );
            if self.reported.insert(key) {
                self.diagnostics.push(diagnostic);
            }
        }
    }

    fn collect_loan_uses(&self) -> Vec<BTreeSet<NodeId>> {
        let mut uses = vec![BTreeSet::new(); self.loans.len()];
        for (node, event) in self.events.iter().enumerate() {
            match &event.kind {
                EventKind::Use { refs } | EventKind::Return { refs } => {
                    for loan in refs {
                        if let Some(entries) = uses.get_mut(*loan) {
                            entries.insert(node);
                        }
                    }
                }
                EventKind::Access { carriers, .. } => {
                    for loan in carriers {
                        if let Some(entries) = uses.get_mut(*loan) {
                            entries.insert(node);
                        }
                    }
                }
                _ => {}
            }
        }
        uses
    }
}

fn borrow_diagnostic(
    code: &str,
    message: String,
    span: Span,
    function: &HirFunction,
) -> Diagnostic {
    let mut diagnostic = Diagnostic::error(code, message).at(span);
    if let Some(path) = function.path.clone() {
        diagnostic = diagnostic.in_file(path);
    }
    diagnostic
}

fn dedup_places(places: Vec<Place>) -> Vec<Place> {
    let mut seen = BTreeSet::new();
    places
        .into_iter()
        .filter(|place| seen.insert(place.clone()))
        .collect()
}

fn reachable(start: NodeId, count: usize, successors: &[Vec<NodeId>]) -> BTreeSet<NodeId> {
    let mut result = BTreeSet::new();
    let mut queue = VecDeque::new();
    if start < count {
        result.insert(start);
        queue.push_back(start);
    }
    while let Some(node) = queue.pop_front() {
        for successor in &successors[node] {
            if *successor < count && result.insert(*successor) {
                queue.push_back(*successor);
            }
        }
    }
    result
}

fn build_lifetime_outlives(generics: &[GenericInfo]) -> BTreeMap<String, BTreeSet<String>> {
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
        let mut queue = VecDeque::from([name.clone()]);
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

fn lifetime_outlives(
    relations: &BTreeMap<String, BTreeSet<String>>,
    source: &str,
    required: &str,
) -> bool {
    source == "static"
        || source == required
        || relations
            .get(source)
            .map(|bounds| bounds.contains(required))
            .unwrap_or(false)
}

fn lifetime_satisfies(
    lifetime: &crate::ty::Lifetime,
    required: &str,
    relations: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    match lifetime.name() {
        Some(name) => lifetime_outlives(relations, name, required),
        None => false,
    }
}

fn ty_satisfies_lifetime(
    ty: &Ty,
    required: &str,
    relations: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    match ty {
        Ty::Ref {
            lifetime, inner, ..
        } => {
            lifetime_satisfies(lifetime, required, relations)
                || ty_satisfies_lifetime(inner, required, relations)
        }
        Ty::Array(element, _)
        | Ty::Slice(element)
        | Ty::Ptr(element)
        | Ty::Task(element)
        | Ty::Range(element) => ty_satisfies_lifetime(element, required, relations),
        Ty::Struct(path) | Ty::Enum(path) => {
            path.lifetimes
                .iter()
                .any(|lifetime| lifetime_satisfies(lifetime, required, relations))
                || path
                    .args
                    .iter()
                    .any(|argument| ty_satisfies_lifetime(argument, required, relations))
        }
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            params
                .iter()
                .any(|parameter| ty_satisfies_lifetime(parameter, required, relations))
                || ty_satisfies_lifetime(ret, required, relations)
        }
        _ => false,
    }
}

fn ty_contains_lifetime(ty: &Ty, required: &str) -> bool {
    match ty {
        Ty::Ref {
            lifetime, inner, ..
        } => lifetime.name() == Some(required) || ty_contains_lifetime(inner, required),
        Ty::Array(element, _)
        | Ty::Slice(element)
        | Ty::Ptr(element)
        | Ty::Task(element)
        | Ty::Range(element) => ty_contains_lifetime(element, required),
        Ty::Struct(path) | Ty::Enum(path) => {
            path.lifetimes
                .iter()
                .any(|lifetime| lifetime.name() == Some(required))
                || path
                    .args
                    .iter()
                    .any(|argument| ty_contains_lifetime(argument, required))
        }
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            params
                .iter()
                .any(|parameter| ty_contains_lifetime(parameter, required))
                || ty_contains_lifetime(ret, required)
        }
        _ => false,
    }
}

fn hrtb_result_refs(ty: &Ty, argument_refs: &[RefSet]) -> Option<RefSet> {
    let Ty::Fn {
        binders,
        params,
        ret,
    } = ty
    else {
        return None;
    };
    if binders.is_empty() {
        return None;
    }
    let binder_names = binders
        .iter()
        .filter_map(|binder| binder.name().map(str::to_string))
        .collect::<BTreeSet<_>>();
    let required = required_return_lifetimes(ret)
        .into_iter()
        .filter(|lifetime| binder_names.contains(lifetime))
        .collect::<BTreeSet<_>>();
    if required.is_empty() {
        return Some(RefSet::new());
    }
    let mut result = RefSet::new();
    let mut matched = false;
    for (index, parameter) in params.iter().enumerate() {
        if required
            .iter()
            .any(|lifetime| ty_contains_lifetime(parameter, lifetime))
        {
            if let Some(refs) = argument_refs.get(index) {
                result.extend(refs.iter().copied());
                matched = true;
            }
        }
    }
    matched.then_some(result)
}

fn required_return_lifetimes(ty: &Ty) -> BTreeSet<String> {
    let mut lifetimes = BTreeSet::new();
    collect_return_lifetimes(ty, &mut lifetimes);
    lifetimes
}

fn collect_return_lifetimes(ty: &Ty, lifetimes: &mut BTreeSet<String>) {
    match ty {
        Ty::Ref {
            lifetime, inner, ..
        } => {
            if let Some(name) = lifetime.name() {
                lifetimes.insert(name.to_string());
            }
            collect_return_lifetimes(inner, lifetimes);
        }
        Ty::Array(element, _)
        | Ty::Slice(element)
        | Ty::Ptr(element)
        | Ty::Task(element)
        | Ty::Range(element) => collect_return_lifetimes(element, lifetimes),
        Ty::Struct(path) | Ty::Enum(path) => {
            for lifetime in &path.lifetimes {
                if let Some(name) = lifetime.name() {
                    lifetimes.insert(name.to_string());
                }
            }
            for argument in &path.args {
                collect_return_lifetimes(argument, lifetimes);
            }
        }
        Ty::Fn { params, ret, .. } | Ty::Closure { params, ret } => {
            for parameter in params {
                collect_return_lifetimes(parameter, lifetimes);
            }
            collect_return_lifetimes(ret, lifetimes);
        }
        _ => {}
    }
}

fn ty_is_reference_like(ty: &Ty) -> bool {
    matches!(ty, Ty::Ref { .. } | Ty::Dyn(_) | Ty::Slice(_))
}

fn ty_may_carry_loans(ty: &Ty) -> bool {
    match ty {
        Ty::Ref { .. } | Ty::Dyn(_) | Ty::Slice(_) | Ty::Closure { .. } => true,
        Ty::Array(element, _) | Ty::Task(element) | Ty::Range(element) => {
            ty_may_carry_loans(element)
        }
        Ty::Struct(path) | Ty::Enum(path) => {
            !path.lifetimes.is_empty() || path.args.iter().any(ty_may_carry_loans)
        }
        Ty::Fn { params, ret, .. } => {
            params.iter().any(ty_may_carry_loans) || ty_may_carry_loans(ret)
        }
        _ => false,
    }
}

/// A conservative summary of which parameters a returned reference can derive
/// from. It is used to propagate loans through calls such as
/// `fn identity(x: &mut i64) -> &mut i64`.
#[derive(Clone, Debug, Default)]
struct RefSummary {
    params: BTreeSet<usize>,
    conditionals: Vec<ConditionalSummary>,
    return_predicate: Option<InferredPredicate>,
}

#[derive(Clone, Debug)]
struct ConditionalSummary {
    predicate: InferredPredicate,
    when_true: BTreeSet<usize>,
    when_false: BTreeSet<usize>,
}

#[derive(Default)]
struct RefSummaries {
    by_id: HashMap<FunctionId, RefSummary>,
    trait_predicates: HashMap<(TraitId, usize), InferredPredicate>,
}

impl RefSummaries {
    fn build(&mut self, program: &HirProgram) {
        let ids = program.functions.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            let mut visiting = BTreeSet::new();
            let summary = self.summary(program, &id, &mut visiting);
            self.by_id.insert(id, summary);
        }
        for (trait_id, trait_def) in &program.traits {
            for (method_index, method) in trait_def.methods.iter().enumerate() {
                let mut predicate: Option<InferredPredicate> = None;
                let mut valid = true;
                for implementation in &program.impls {
                    if implementation.trait_id.as_deref() != Some(trait_id) {
                        continue;
                    }
                    let Some(function_id) = implementation.methods.get(&method.name) else {
                        continue;
                    };
                    let Some(candidate) = self
                        .by_id
                        .get(function_id)
                        .and_then(|summary| summary.return_predicate.clone())
                    else {
                        valid = false;
                        break;
                    };
                    match &predicate {
                        Some(existing) if existing != &candidate => {
                            valid = false;
                            break;
                        }
                        Some(_) => {}
                        None => predicate = Some(candidate),
                    }
                }
                if valid {
                    if let Some(predicate) = predicate {
                        self.trait_predicates
                            .insert((trait_id.clone(), method_index), predicate);
                    }
                }
            }
        }
    }

    fn get(&self, id: &str) -> Option<&RefSummary> {
        self.by_id.get(id)
    }

    fn predicate(&self, id: &str) -> Option<&InferredPredicate> {
        self.by_id.get(id)?.return_predicate.as_ref()
    }

    fn trait_predicate(&self, trait_id: &str, method: usize) -> Option<&InferredPredicate> {
        self.trait_predicates.get(&(trait_id.to_string(), method))
    }

    fn summary(
        &self,
        program: &HirProgram,
        id: &str,
        visiting: &mut BTreeSet<FunctionId>,
    ) -> RefSummary {
        if let Some(summary) = self.by_id.get(id) {
            return summary.clone();
        }
        let Some(function) = program.functions.get(id) else {
            return RefSummary::default();
        };
        let return_predicate = predicate_summary(program, function);
        if !ty_may_carry_loans(&function.ret) {
            return RefSummary {
                return_predicate,
                ..RefSummary::default()
            };
        }
        let required_lifetimes = required_return_lifetimes(&function.ret);
        let relations = build_lifetime_outlives(&function.generics);
        let reference_params = function
            .params
            .iter()
            .enumerate()
            .filter(|(_, param)| matches!(param.ty, Ty::Ref { .. }))
            .filter(|(_, param)| {
                required_lifetimes
                    .iter()
                    .all(|required| ty_satisfies_lifetime(&param.ty, required, &relations))
            })
            .map(|(index, _)| index)
            .collect::<BTreeSet<_>>();
        if !visiting.insert(id.to_string()) {
            return RefSummary {
                params: reference_params,
                conditionals: Vec::new(),
                return_predicate: predicate_summary(program, function),
            };
        }
        let (mut params, conditions) = match &function.body {
            Some(body) => self.trace_returned(program, function, body, visiting, &BTreeMap::new()),
            None => (BTreeSet::new(), Vec::new()),
        };
        if params.is_empty() && reference_params.len() == 1 {
            params = reference_params;
        }
        let mut conditionals = Vec::new();
        if let Some(body) = &function.body {
            if !params.is_empty() {
                // Use one shared value grid for every predicate in the body:
                // a nested condition may depend on a value tested by another
                // predicate, and evaluating each predicate in isolation could
                // miss that interaction.
                if let Some(assignments) = predicate_assignments(&conditions) {
                    for predicate in conditions {
                        let Some((when_true, when_false)) = self.predicate_sources(
                            program,
                            function,
                            body,
                            visiting,
                            &predicate,
                            &assignments,
                        ) else {
                            continue;
                        };
                        if when_true != params || when_false != params {
                            conditionals.push(ConditionalSummary {
                                predicate,
                                when_true,
                                when_false,
                            });
                        }
                    }
                }
            }
        }
        visiting.remove(id);
        RefSummary {
            params,
            conditionals,
            return_predicate,
        }
    }

    fn predicate_sources(
        &self,
        program: &HirProgram,
        function: &HirFunction,
        body: &HirBlock,
        visiting: &mut BTreeSet<FunctionId>,
        predicate: &InferredPredicate,
        assignments: &[BTreeMap<usize, SeedValue>],
    ) -> Option<(BTreeSet<usize>, BTreeSet<usize>)> {
        let mut when_true = BTreeSet::new();
        let mut when_false = BTreeSet::new();
        for assignment in assignments {
            let (sources, _) = self.trace_returned(program, function, body, visiting, assignment);
            match predicate_value(predicate, assignment)? {
                true => when_true.extend(sources),
                false => when_false.extend(sources),
            }
        }
        if when_true.is_empty() || when_false.is_empty() {
            None
        } else {
            Some((when_true, when_false))
        }
    }

    fn trace_returned(
        &self,
        program: &HirProgram,
        function: &HirFunction,
        body: &HirBlock,
        visiting: &mut BTreeSet<FunctionId>,
        seeds: &BTreeMap<usize, SeedValue>,
    ) -> (BTreeSet<usize>, Vec<InferredPredicate>) {
        let mut const_env = HashMap::new();
        let mut const_ints = HashMap::new();
        for (index, value) in seeds {
            let Some(param) = function.params.get(*index) else {
                continue;
            };
            match value {
                SeedValue::Bool(value) => {
                    const_env.insert(param.slot, *value);
                }
                SeedValue::Int(value) => {
                    const_ints.insert(param.slot, *value);
                }
            }
        }
        let mut tracer = SummaryTracer {
            program,
            summaries: self,
            visiting,
            params: function
                .params
                .iter()
                .enumerate()
                .map(|(index, param)| (param.slot, index))
                .collect(),
            env: function
                .params
                .iter()
                .enumerate()
                .map(|(index, param)| (param.slot, AliasValue::Whole(BTreeSet::from([index]))))
                .collect(),
            const_env,
            const_ints,
            conditions: Vec::new(),
            returned: BTreeSet::new(),
            terminated: false,
        };
        let tail = tracer.block(body);
        tracer.returned.extend(tail);
        (tracer.returned, tracer.conditions)
    }
}

struct SummaryTracer<'a> {
    program: &'a HirProgram,
    summaries: &'a RefSummaries,
    visiting: &'a mut BTreeSet<FunctionId>,
    params: HashMap<LocalId, usize>,
    env: SummaryEnv,
    const_env: HashMap<LocalId, bool>,
    const_ints: HashMap<LocalId, i128>,
    conditions: Vec<InferredPredicate>,
    returned: BTreeSet<usize>,
    terminated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum AliasValue {
    #[default]
    Empty,
    Whole(BTreeSet<usize>),
    Fields(BTreeMap<usize, AliasValue>),
}

impl AliasValue {
    fn from_origins(origins: BTreeSet<usize>) -> Self {
        if origins.is_empty() {
            Self::Empty
        } else {
            Self::Whole(origins)
        }
    }

    fn summarize(&self) -> BTreeSet<usize> {
        match self {
            Self::Empty => BTreeSet::new(),
            Self::Whole(origins) => origins.clone(),
            Self::Fields(fields) => fields.values().flat_map(Self::summarize).collect(),
        }
    }

    fn field(&self, index: usize) -> Self {
        match self {
            Self::Fields(fields) => fields.get(&index).cloned().unwrap_or_default(),
            Self::Whole(origins) => Self::Whole(origins.clone()),
            Self::Empty => Self::Empty,
        }
    }

    fn merge(&mut self, other: &Self) {
        if let (Self::Fields(left), Self::Fields(right)) = (&mut *self, other) {
            for (index, value) in right {
                match left.get_mut(index) {
                    Some(existing) => existing.merge(value),
                    None => {
                        left.insert(*index, value.clone());
                    }
                }
            }
            return;
        }
        let merged = match (&*self, other) {
            (Self::Empty, Self::Fields(right)) => Self::Fields(right.clone()),
            (Self::Fields(_), Self::Empty) => return,
            _ => Self::from_origins(
                self.summarize()
                    .union(&other.summarize())
                    .copied()
                    .collect(),
            ),
        };
        *self = merged;
    }
}

impl SummaryTracer<'_> {
    fn origins(&mut self, expr: &HirExpr) -> BTreeSet<usize> {
        match &expr.kind {
            HirExprKind::Local(_)
            | HirExprKind::Field { .. }
            | HirExprKind::Index { .. }
            | HirExprKind::StructLit { .. }
            | HirExprKind::EnumCtor { .. }
            | HirExprKind::Array(_)
            | HirExprKind::Borrow { .. } => self.alias(expr).summarize(),
            HirExprKind::Deref(inner)
            | HirExprKind::Cast { expr: inner }
            | HirExprKind::Await(inner)
            | HirExprKind::Old(inner) => self.alias(inner).summarize(),
            HirExprKind::Call { target, args } => {
                if let CallTarget::FnValue(callee) | CallTarget::ClosureValue(callee) = target {
                    if let Ty::Fn {
                        binders,
                        params,
                        ret,
                    } = &callee.ty
                    {
                        if !binders.is_empty() {
                            let binder_names = binders
                                .iter()
                                .filter_map(|binder| binder.name().map(str::to_string))
                                .collect::<BTreeSet<_>>();
                            let required = required_return_lifetimes(ret)
                                .into_iter()
                                .filter(|lifetime| binder_names.contains(lifetime))
                                .collect::<BTreeSet<_>>();
                            if required.is_empty() {
                                return BTreeSet::new();
                            }
                            let mut mapped = BTreeSet::new();
                            let mut matched = false;
                            for (index, parameter) in params.iter().enumerate() {
                                if required
                                    .iter()
                                    .any(|lifetime| ty_contains_lifetime(parameter, lifetime))
                                {
                                    if let Some(arg) = args.get(index) {
                                        mapped.extend(self.origins(arg));
                                        matched = true;
                                    }
                                }
                            }
                            if matched {
                                return mapped;
                            }
                        }
                    }
                }
                let mut result = BTreeSet::new();
                for arg in args {
                    result.extend(self.origins(arg));
                }
                if let CallTarget::Function { id, .. } = target {
                    let summary = self.summaries.summary(self.program, id, self.visiting);
                    if !summary.params.is_empty() {
                        let conditional = summary.conditionals.iter().find_map(|conditional| {
                            let value = predicate_value_from_args(
                                &conditional.predicate,
                                args,
                                &self.const_env,
                                &self.const_ints,
                            )?;
                            let sources = if value {
                                &conditional.when_true
                            } else {
                                &conditional.when_false
                            };
                            (!sources.is_empty()).then_some(sources)
                        });
                        let sources = conditional.unwrap_or(&summary.params);
                        let mut mapped = BTreeSet::new();
                        for index in sources {
                            if let Some(arg) = args.get(*index) {
                                mapped.extend(self.origins(arg));
                            }
                        }
                        return mapped;
                    }
                }
                result
            }
            HirExprKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                let known = self.const_bool(condition);
                if known.is_none() {
                    if let Some(predicate) = predicate_from_expr(condition, &self.params) {
                        if !self.conditions.contains(&predicate) {
                            self.conditions.push(predicate);
                        }
                    }
                }
                self.origins(condition);
                match known {
                    Some(true) => self.block(then_block),
                    Some(false) => else_branch
                        .as_ref()
                        .map(|branch| self.origins(branch))
                        .unwrap_or_default(),
                    None => {
                        let entry_env = self.env.clone();
                        let entry_const = self.const_env.clone();
                        self.env = entry_env.clone();
                        self.const_env = entry_const.clone();
                        self.terminated = false;
                        let mut result = self.block(then_block);
                        let then_terminated = self.terminated;
                        let then_env = self.env.clone();
                        let then_const = self.const_env.clone();
                        self.env = entry_env.clone();
                        self.const_env = entry_const.clone();
                        self.terminated = false;
                        if let Some(branch) = else_branch {
                            result.extend(self.origins(branch));
                        }
                        let else_terminated = self.terminated;
                        let else_env = self.env.clone();
                        let else_const = self.const_env.clone();
                        match (then_terminated, else_terminated) {
                            (true, true) => {
                                self.env = entry_env;
                                self.const_env = entry_const;
                                self.terminated = true;
                            }
                            (true, false) => {
                                self.env = else_env;
                                self.const_env = else_const;
                                self.terminated = false;
                            }
                            (false, true) => {
                                self.env = then_env;
                                self.const_env = then_const;
                                self.terminated = false;
                            }
                            (false, false) => {
                                self.env = merge_envs(&then_env, &else_env);
                                self.const_env = merge_const_envs(&then_const, &else_const);
                                self.terminated = false;
                            }
                        }
                        result
                    }
                }
            }
            HirExprKind::Block(block) | HirExprKind::Unsafe(block) => self.block(block),
            HirExprKind::Match { scrutinee, arms } => {
                self.origins(scrutinee);
                let entry_env = self.env.clone();
                let entry_const = self.const_env.clone();
                let mut result = BTreeSet::new();
                let mut merged_env: Option<SummaryEnv> = None;
                let mut merged_const: Option<HashMap<LocalId, bool>> = None;
                let mut all_terminated = !arms.is_empty();
                for arm in arms {
                    self.env = entry_env.clone();
                    self.const_env = entry_const.clone();
                    self.terminated = false;
                    if let Some(guard) = &arm.guard {
                        self.origins(guard);
                    }
                    result.extend(self.origins(&arm.body));
                    if !self.terminated {
                        all_terminated = false;
                        merged_env = Some(match merged_env {
                            Some(previous) => merge_envs(&previous, &self.env),
                            None => self.env.clone(),
                        });
                        merged_const = Some(match merged_const {
                            Some(previous) => merge_const_envs(&previous, &self.const_env),
                            None => self.const_env.clone(),
                        });
                    }
                }
                if all_terminated {
                    self.env = entry_env;
                    self.const_env = entry_const;
                    self.terminated = true;
                } else {
                    self.env = merged_env.unwrap_or(entry_env);
                    self.const_env = merged_const.unwrap_or(entry_const);
                    self.terminated = false;
                }
                result
            }
            _ => BTreeSet::new(),
        }
    }

    fn alias(&mut self, expr: &HirExpr) -> AliasValue {
        match &expr.kind {
            HirExprKind::Local(slot) => self.env.get(slot).cloned().unwrap_or_default(),
            HirExprKind::Field { base, index, .. } => self.alias(base).field(*index),
            HirExprKind::Index { base, index } => {
                let base = self.alias(base);
                match const_index_expr(index) {
                    Some(index) => base.field(index),
                    None => AliasValue::from_origins(base.summarize()),
                }
            }
            HirExprKind::StructLit { fields, .. } | HirExprKind::EnumCtor { fields, .. } => {
                AliasValue::Fields(
                    fields
                        .iter()
                        .enumerate()
                        .map(|(index, field)| (index, self.alias(field)))
                        .collect(),
                )
            }
            HirExprKind::Array(fields) => AliasValue::Fields(
                fields
                    .iter()
                    .enumerate()
                    .map(|(index, field)| (index, self.alias(field)))
                    .collect(),
            ),
            HirExprKind::Borrow { expr, .. } => self.alias(expr),
            _ => AliasValue::from_origins(self.origins(expr)),
        }
    }

    fn const_bool(&self, expr: &HirExpr) -> Option<bool> {
        const_bool_expr(expr, &self.const_env, &self.const_ints)
    }

    fn block(&mut self, block: &HirBlock) -> BTreeSet<usize> {
        for statement in &block.statements {
            match &statement.kind {
                HirStmtKind::Let { slot, init, .. } => {
                    let alias = init
                        .as_ref()
                        .map(|init| self.alias(init))
                        .unwrap_or_default();
                    if self.terminated {
                        return BTreeSet::new();
                    }
                    self.env.insert(*slot, alias);
                    match init.as_ref().and_then(|init| self.const_bool(init)) {
                        Some(value) => {
                            self.const_env.insert(*slot, value);
                        }
                        None => {
                            self.const_env.remove(slot);
                        }
                    }
                }
                HirStmtKind::Expr(expr) => {
                    if let HirExprKind::Assign { target, value, .. } = &expr.kind {
                        let alias = self.alias(value);
                        if self.terminated {
                            return BTreeSet::new();
                        }
                        self.assign_place(target, alias);
                        if let HirPlace::Local(slot) = target {
                            match self.const_bool(value) {
                                Some(value) => {
                                    self.const_env.insert(*slot, value);
                                }
                                None => {
                                    self.const_env.remove(slot);
                                }
                            }
                        }
                    } else {
                        self.origins(expr);
                    }
                    if self.terminated {
                        return BTreeSet::new();
                    }
                }
                HirStmtKind::Return(value) => {
                    if let Some(value) = value {
                        let origins = self.origins(value);
                        self.returned.extend(origins);
                    }
                    self.terminated = true;
                    return BTreeSet::new();
                }
                HirStmtKind::While { condition, body } => {
                    self.loop_body(Some(condition), body);
                }
                HirStmtKind::For { iter, body, .. } => {
                    self.origins(iter);
                    self.loop_body(None, body);
                }
                HirStmtKind::Loop { body } => {
                    self.loop_body(None, body);
                }
                HirStmtKind::Break | HirStmtKind::Continue => {
                    self.terminated = true;
                    return BTreeSet::new();
                }
            }
        }
        if self.terminated {
            BTreeSet::new()
        } else {
            block
                .tail
                .as_ref()
                .map(|tail| self.origins(tail))
                .unwrap_or_default()
        }
    }

    fn assign_place(&mut self, place: &HirPlace, value: AliasValue) {
        if let Some((root, path)) = place_path(place) {
            if path.is_empty() {
                self.env.insert(root, value);
                return;
            }
            let entry = self.env.entry(root).or_default();
            match entry {
                AliasValue::Fields(fields) => insert_alias_path(fields, &path, value),
                AliasValue::Whole(origins) => origins.extend(value.summarize()),
                AliasValue::Empty => {
                    let mut fields = BTreeMap::new();
                    insert_alias_path(&mut fields, &path, value);
                    *entry = AliasValue::Fields(fields);
                }
            }
        } else if let Some(root) = place_root_local(place) {
            union_alias(&mut self.env.entry(root).or_default(), &value.summarize());
        }
    }

    /// Fixed-point loop analysis. The loop-exit environment includes the
    /// zero-iteration path and every body assignment that reaches the back
    /// edge, so a value assigned inside a loop is not assumed to alias only
    /// the final iteration's source.
    fn loop_body(&mut self, condition: Option<&HirExpr>, body: &HirBlock) {
        if condition.and_then(|condition| self.const_bool(condition)) == Some(false) {
            return;
        }
        let entry = self.env.clone();
        let mut head = entry.clone();
        for _ in 0..64 {
            self.env = head.clone();
            self.terminated = false;
            if let Some(condition) = condition {
                self.origins(condition);
            }
            self.block(body);
            self.terminated = false;
            let mut merged = entry.clone();
            merge_into(&mut merged, &self.env);
            if merged == head {
                break;
            }
            head = merged;
        }
        self.env = head;
        self.const_env.clear();
        self.terminated = false;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SeedValue {
    Bool(bool),
    Int(i128),
}

fn projection_parts(ty: &Ty) -> Option<(String, String)> {
    match ty {
        Ty::Param(name) => name
            .split_once('.')
            .map(|(base, associated)| (base.to_string(), associated.to_string())),
        Ty::Assoc {
            base,
            name,
            args,
            lifetimes,
            const_args,
        } if args.is_empty() && lifetimes.is_empty() && const_args.is_empty() => {
            if let Ty::Param(base) = base.as_ref() {
                Some((base.clone(), name.clone()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn projection_is_bool(
    program: &HirProgram,
    function: &HirFunction,
    base: &str,
    associated: &str,
) -> bool {
    let Some(generic) = function
        .generics
        .iter()
        .find(|generic| generic.name == base)
    else {
        return false;
    };
    let mut found = false;
    for bound in &generic.bounds {
        for trait_id in trait_closure(program, bound) {
            let Some(trait_def) = program.traits.get(&trait_id) else {
                continue;
            };
            if !trait_def.associated_types.contains_key(associated) {
                continue;
            }
            found = true;
            let mut saw_impl = false;
            for implementation in &program.impls {
                if implementation.trait_id.as_deref() != Some(trait_id.as_str()) {
                    continue;
                }
                let Some(value) = implementation.associated_types.get(associated) else {
                    return false;
                };
                if value.ty != Ty::Bool {
                    return false;
                }
                saw_impl = true;
            }
            if !saw_impl {
                return false;
            }
        }
    }
    found
}

fn predicate_summary(program: &HirProgram, function: &HirFunction) -> Option<InferredPredicate> {
    let mut visiting = BTreeSet::new();
    predicate_summary_rec(program, function, &mut visiting)
}

fn predicate_summary_rec(
    program: &HirProgram,
    function: &HirFunction,
    visiting: &mut BTreeSet<FunctionId>,
) -> Option<InferredPredicate> {
    let returns_bool = function.ret == Ty::Bool;
    let returns_projected_bool = projection_parts(&function.ret)
        .map(|(base, associated)| projection_is_bool(program, function, &base, &associated))
        .unwrap_or(false);
    if !returns_bool && !returns_projected_bool {
        return None;
    }
    if !visiting.insert(function.id.clone()) {
        return None;
    }
    let Some(body) = function.body.as_ref() else {
        visiting.remove(&function.id);
        return None;
    };
    let params = function
        .params
        .iter()
        .enumerate()
        .map(|(index, param)| (param.slot, index))
        .collect::<HashMap<_, _>>();
    let mut returns = Vec::new();
    let mut complete = true;
    collect_predicate_returns(
        program,
        body,
        &params,
        visiting,
        &mut returns,
        &mut complete,
    );
    visiting.remove(&function.id);
    if !complete || returns.is_empty() {
        return None;
    }
    let first = returns.first()?.clone();
    if returns.iter().all(|predicate| predicate == &first) {
        Some(first)
    } else {
        None
    }
}

fn collect_predicate_returns(
    program: &HirProgram,
    block: &HirBlock,
    params: &HashMap<LocalId, usize>,
    visiting: &mut BTreeSet<FunctionId>,
    returns: &mut Vec<InferredPredicate>,
    complete: &mut bool,
) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Return(Some(expr)) => {
                match predicate_from_expr_with_calls(program, expr, params, visiting) {
                    Some(predicate) => returns.push(predicate),
                    None => *complete = false,
                }
            }
            HirStmtKind::Return(None) => *complete = false,
            HirStmtKind::Expr(HirExpr {
                kind:
                    HirExprKind::If {
                        then_block,
                        else_branch,
                        ..
                    },
                ..
            }) => {
                collect_predicate_returns(program, then_block, params, visiting, returns, complete);
                if let Some(branch) = else_branch {
                    match &branch.kind {
                        HirExprKind::Block(block) => collect_predicate_returns(
                            program, block, params, visiting, returns, complete,
                        ),
                        _ => {
                            match predicate_from_expr_with_calls(program, branch, params, visiting)
                            {
                                Some(predicate) => returns.push(predicate),
                                None => *complete = false,
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        match predicate_from_expr_with_calls(program, tail, params, visiting) {
            Some(predicate) => returns.push(predicate),
            None => *complete = false,
        }
    }
}

fn predicate_from_expr_with_calls(
    program: &HirProgram,
    expr: &HirExpr,
    params: &HashMap<LocalId, usize>,
    visiting: &mut BTreeSet<FunctionId>,
) -> Option<InferredPredicate> {
    match &expr.kind {
        HirExprKind::Local(slot) => params
            .get(slot)
            .map(|index| InferredPredicate::BoolParam { index: *index }),
        HirExprKind::Unary {
            op: UnaryOp::Not,
            expr,
        } => Some(InferredPredicate::Not {
            expr: Box::new(predicate_from_expr_with_calls(
                program, expr, params, visiting,
            )?),
        }),
        HirExprKind::Binary { op, lhs, rhs } => match op {
            BinaryOp::And => Some(InferredPredicate::And {
                left: Box::new(predicate_from_expr_with_calls(
                    program, lhs, params, visiting,
                )?),
                right: Box::new(predicate_from_expr_with_calls(
                    program, rhs, params, visiting,
                )?),
            }),
            BinaryOp::Or => Some(InferredPredicate::Or {
                left: Box::new(predicate_from_expr_with_calls(
                    program, lhs, params, visiting,
                )?),
                right: Box::new(predicate_from_expr_with_calls(
                    program, rhs, params, visiting,
                )?),
            }),
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => predicate_compare(lhs, rhs, *op, params),
            _ => None,
        },
        HirExprKind::Call { target, args } => match target {
            CallTarget::Function { id, .. } => {
                let callee = program.functions.get(id)?;
                let predicate = predicate_summary_rec(program, callee, visiting)?;
                predicate_with_args(program, &predicate, args, params, visiting)
            }
            CallTarget::TraitMethod {
                trait_id, method, ..
            }
            | CallTarget::Dynamic { trait_id, method } => {
                let predicate =
                    inferred_trait_method_predicate(program, trait_id, *method, visiting)?;
                predicate_with_args(program, &predicate, args, params, visiting)
            }
            _ => None,
        },
        _ => None,
    }
}

fn inferred_trait_method_predicate(
    program: &HirProgram,
    trait_id: &str,
    method_index: usize,
    visiting: &mut BTreeSet<FunctionId>,
) -> Option<InferredPredicate> {
    let trait_def = program.traits.get(trait_id)?;
    let method = trait_def.methods.get(method_index)?;
    let mut predicate: Option<InferredPredicate> = None;
    let mut saw_impl = false;
    for implementation in &program.impls {
        if implementation.trait_id.as_deref() != Some(trait_id) {
            continue;
        }
        let Some(function_id) = implementation.methods.get(&method.name) else {
            continue;
        };
        saw_impl = true;
        let function = program.functions.get(function_id)?;
        let candidate = predicate_summary_rec(program, function, visiting)?;
        match &predicate {
            Some(existing) if existing != &candidate => return None,
            Some(_) => {}
            None => predicate = Some(candidate),
        }
    }
    if saw_impl {
        predicate
    } else {
        None
    }
}

fn predicate_with_args(
    program: &HirProgram,
    predicate: &InferredPredicate,
    args: &[HirExpr],
    params: &HashMap<LocalId, usize>,
    visiting: &mut BTreeSet<FunctionId>,
) -> Option<InferredPredicate> {
    match predicate {
        InferredPredicate::BoolParam { index } => {
            predicate_from_expr_with_calls(program, args.get(*index)?, params, visiting)
        }
        InferredPredicate::Compare { index, op, value } => {
            let argument = args.get(*index)?;
            if let HirExprKind::Local(slot) = &argument.kind {
                params.get(slot).map(|index| InferredPredicate::Compare {
                    index: *index,
                    op: *op,
                    value: *value,
                })
            } else {
                None
            }
        }
        InferredPredicate::CompareParams { left, right, op } => {
            let left_arg = args.get(*left)?;
            let right_arg = args.get(*right)?;
            match (&left_arg.kind, &right_arg.kind) {
                (HirExprKind::Local(a), HirExprKind::Local(b)) => {
                    Some(InferredPredicate::CompareParams {
                        left: *params.get(a)?,
                        right: *params.get(b)?,
                        op: *op,
                    })
                }
                (HirExprKind::Local(a), HirExprKind::Int { value, .. }) => {
                    params.get(a).map(|index| InferredPredicate::Compare {
                        index: *index,
                        op: *op,
                        value: *value as i64,
                    })
                }
                (HirExprKind::Int { value, .. }, HirExprKind::Local(b)) => {
                    params.get(b).map(|index| InferredPredicate::Compare {
                        index: *index,
                        op: flip_compare(*op),
                        value: *value as i64,
                    })
                }
                _ => None,
            }
        }
        InferredPredicate::Not { expr } => Some(InferredPredicate::Not {
            expr: Box::new(predicate_with_args(program, expr, args, params, visiting)?),
        }),
        InferredPredicate::And { left, right } => Some(InferredPredicate::And {
            left: Box::new(predicate_with_args(program, left, args, params, visiting)?),
            right: Box::new(predicate_with_args(program, right, args, params, visiting)?),
        }),
        InferredPredicate::Or { left, right } => Some(InferredPredicate::Or {
            left: Box::new(predicate_with_args(program, left, args, params, visiting)?),
            right: Box::new(predicate_with_args(program, right, args, params, visiting)?),
        }),
    }
}

fn const_bool_expr(
    expr: &HirExpr,
    const_env: &HashMap<LocalId, bool>,
    const_ints: &HashMap<LocalId, i128>,
) -> Option<bool> {
    match &expr.kind {
        HirExprKind::Bool(value) => Some(*value),
        HirExprKind::Local(slot) => const_env.get(slot).copied(),
        HirExprKind::Unary {
            op: UnaryOp::Not,
            expr,
        } => const_bool_expr(expr, const_env, const_ints).map(|value| !value),
        HirExprKind::Binary { op, lhs, rhs } => match op {
            BinaryOp::And => {
                let left = const_bool_expr(lhs, const_env, const_ints)?;
                if !left {
                    Some(false)
                } else {
                    const_bool_expr(rhs, const_env, const_ints)
                }
            }
            BinaryOp::Or => {
                let left = const_bool_expr(lhs, const_env, const_ints)?;
                if left {
                    Some(true)
                } else {
                    const_bool_expr(rhs, const_env, const_ints)
                }
            }
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                let left = const_int_expr(lhs, const_ints)?;
                let right = const_int_expr(rhs, const_ints)?;
                Some(match op {
                    BinaryOp::Eq => left == right,
                    BinaryOp::Ne => left != right,
                    BinaryOp::Lt => left < right,
                    BinaryOp::Le => left <= right,
                    BinaryOp::Gt => left > right,
                    BinaryOp::Ge => left >= right,
                    _ => unreachable!(),
                })
            }
            _ => None,
        },
        _ => None,
    }
}

fn const_int_expr(expr: &HirExpr, const_ints: &HashMap<LocalId, i128>) -> Option<i128> {
    match &expr.kind {
        HirExprKind::Int { value, .. } => Some(*value as i128),
        HirExprKind::Local(slot) => const_ints.get(slot).copied(),
        HirExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => Some(-const_int_expr(expr, const_ints)?),
        _ => None,
    }
}

fn predicate_from_expr(
    expr: &HirExpr,
    params: &HashMap<LocalId, usize>,
) -> Option<InferredPredicate> {
    match &expr.kind {
        HirExprKind::Local(slot) => params
            .get(slot)
            .map(|index| InferredPredicate::BoolParam { index: *index }),
        HirExprKind::Unary {
            op: UnaryOp::Not,
            expr,
        } => Some(InferredPredicate::Not {
            expr: Box::new(predicate_from_expr(expr, params)?),
        }),
        HirExprKind::Binary { op, lhs, rhs } => match op {
            BinaryOp::And => Some(InferredPredicate::And {
                left: Box::new(predicate_from_expr(lhs, params)?),
                right: Box::new(predicate_from_expr(rhs, params)?),
            }),
            BinaryOp::Or => Some(InferredPredicate::Or {
                left: Box::new(predicate_from_expr(lhs, params)?),
                right: Box::new(predicate_from_expr(rhs, params)?),
            }),
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => predicate_compare(lhs, rhs, *op, params),
            _ => None,
        },
        _ => None,
    }
}

fn predicate_compare(
    lhs: &HirExpr,
    rhs: &HirExpr,
    op: BinaryOp,
    params: &HashMap<LocalId, usize>,
) -> Option<InferredPredicate> {
    let op = match op {
        BinaryOp::Eq => InferredCompareOp::Eq,
        BinaryOp::Ne => InferredCompareOp::Ne,
        BinaryOp::Lt => InferredCompareOp::Lt,
        BinaryOp::Le => InferredCompareOp::Le,
        BinaryOp::Gt => InferredCompareOp::Gt,
        BinaryOp::Ge => InferredCompareOp::Ge,
        _ => return None,
    };
    match (&lhs.kind, &rhs.kind) {
        (HirExprKind::Local(slot), HirExprKind::Int { value, .. }) => {
            params.get(slot).map(|index| InferredPredicate::Compare {
                index: *index,
                op,
                value: *value as i64,
            })
        }
        (HirExprKind::Int { value, .. }, HirExprKind::Local(slot)) => {
            params.get(slot).map(|index| InferredPredicate::Compare {
                index: *index,
                op: flip_compare(op),
                value: *value as i64,
            })
        }
        (HirExprKind::Local(left), HirExprKind::Local(right)) => {
            Some(InferredPredicate::CompareParams {
                left: *params.get(left)?,
                right: *params.get(right)?,
                op,
            })
        }
        _ => None,
    }
}

fn flip_compare(op: InferredCompareOp) -> InferredCompareOp {
    match op {
        InferredCompareOp::Eq => InferredCompareOp::Eq,
        InferredCompareOp::Ne => InferredCompareOp::Ne,
        InferredCompareOp::Lt => InferredCompareOp::Gt,
        InferredCompareOp::Le => InferredCompareOp::Ge,
        InferredCompareOp::Gt => InferredCompareOp::Lt,
        InferredCompareOp::Ge => InferredCompareOp::Le,
    }
}

fn negate_compare(op: InferredCompareOp) -> InferredCompareOp {
    match op {
        InferredCompareOp::Eq => InferredCompareOp::Ne,
        InferredCompareOp::Ne => InferredCompareOp::Eq,
        InferredCompareOp::Lt => InferredCompareOp::Ge,
        InferredCompareOp::Le => InferredCompareOp::Gt,
        InferredCompareOp::Gt => InferredCompareOp::Le,
        InferredCompareOp::Ge => InferredCompareOp::Lt,
    }
}

fn local_compare_fact(expr: &HirExpr) -> Option<(LocalId, InferredCompareOp, i128)> {
    let HirExprKind::Binary { op, lhs, rhs } = &expr.kind else {
        return None;
    };
    let op = match op {
        BinaryOp::Eq => InferredCompareOp::Eq,
        BinaryOp::Ne => InferredCompareOp::Ne,
        BinaryOp::Lt => InferredCompareOp::Lt,
        BinaryOp::Le => InferredCompareOp::Le,
        BinaryOp::Gt => InferredCompareOp::Gt,
        BinaryOp::Ge => InferredCompareOp::Ge,
        _ => return None,
    };
    match (&lhs.kind, &rhs.kind) {
        (HirExprKind::Local(slot), HirExprKind::Int { value, .. }) => {
            Some((*slot, op, *value as i128))
        }
        (HirExprKind::Int { value, .. }, HirExprKind::Local(slot)) => {
            Some((*slot, flip_compare(op), *value as i128))
        }
        _ => None,
    }
}

fn int_facts_bounds(facts: &[(InferredCompareOp, i128)]) -> (Option<i128>, Option<i128>) {
    let mut lower: Option<i128> = None;
    let mut upper: Option<i128> = None;
    for (op, value) in facts {
        match op {
            InferredCompareOp::Eq => {
                lower = Some(lower.map_or(*value, |current| current.max(*value)));
                upper = Some(upper.map_or(*value, |current| current.min(*value)));
            }
            InferredCompareOp::Ge => {
                lower = Some(lower.map_or(*value, |current| current.max(*value)));
            }
            InferredCompareOp::Gt => {
                let value = value.saturating_add(1);
                lower = Some(lower.map_or(value, |current| current.max(value)));
            }
            InferredCompareOp::Le => {
                upper = Some(upper.map_or(*value, |current| current.min(*value)));
            }
            InferredCompareOp::Lt => {
                let value = value.saturating_sub(1);
                upper = Some(upper.map_or(value, |current| current.min(value)));
            }
            InferredCompareOp::Ne => {}
        }
    }
    (lower, upper)
}

fn int_facts_compare(
    facts: &[(InferredCompareOp, i128)],
    op: InferredCompareOp,
    value: i128,
) -> Option<bool> {
    let (lower, upper) = int_facts_bounds(facts);
    if let (Some(lower), Some(upper)) = (lower, upper) {
        if lower > upper {
            return None;
        }
    }
    match op {
        InferredCompareOp::Eq => {
            if lower == Some(value) && upper == Some(value) {
                Some(true)
            } else if lower.is_some_and(|lower| lower > value)
                || upper.is_some_and(|upper| upper < value)
            {
                Some(false)
            } else {
                None
            }
        }
        InferredCompareOp::Ne => {
            if lower == Some(value) && upper == Some(value) {
                Some(false)
            } else if lower.is_some_and(|lower| lower > value)
                || upper.is_some_and(|upper| upper < value)
            {
                Some(true)
            } else {
                None
            }
        }
        InferredCompareOp::Ge => {
            if lower.is_some_and(|lower| lower >= value) {
                Some(true)
            } else if upper.is_some_and(|upper| upper < value) {
                Some(false)
            } else {
                None
            }
        }
        InferredCompareOp::Gt => {
            if lower.is_some_and(|lower| lower > value) {
                Some(true)
            } else if upper.is_some_and(|upper| upper <= value) {
                Some(false)
            } else {
                None
            }
        }
        InferredCompareOp::Le => {
            if upper.is_some_and(|upper| upper <= value) {
                Some(true)
            } else if lower.is_some_and(|lower| lower > value) {
                Some(false)
            } else {
                None
            }
        }
        InferredCompareOp::Lt => {
            if upper.is_some_and(|upper| upper < value) {
                Some(true)
            } else if lower.is_some_and(|lower| lower >= value) {
                Some(false)
            } else {
                None
            }
        }
    }
}

fn compare_values(op: InferredCompareOp, left: i128, right: i128) -> bool {
    match op {
        InferredCompareOp::Eq => left == right,
        InferredCompareOp::Ne => left != right,
        InferredCompareOp::Lt => left < right,
        InferredCompareOp::Le => left <= right,
        InferredCompareOp::Gt => left > right,
        InferredCompareOp::Ge => left >= right,
    }
}

fn predicate_assignments(
    predicates: &[InferredPredicate],
) -> Option<Vec<BTreeMap<usize, SeedValue>>> {
    let mut variables: BTreeMap<usize, Vec<SeedValue>> = BTreeMap::new();
    for predicate in predicates {
        collect_predicate_values(predicate, &mut variables);
    }
    let mut assignments = vec![BTreeMap::new()];
    for (index, values) in variables {
        let mut next = Vec::new();
        for assignment in &assignments {
            for value in &values {
                let mut copy = assignment.clone();
                copy.insert(index, value.clone());
                next.push(copy);
                if next.len() > 64 {
                    return None;
                }
            }
        }
        assignments = next;
    }
    Some(assignments)
}

fn collect_predicate_values(
    predicate: &InferredPredicate,
    variables: &mut BTreeMap<usize, Vec<SeedValue>>,
) {
    match predicate {
        InferredPredicate::BoolParam { index } => {
            let values = variables.entry(*index).or_default();
            for value in [SeedValue::Bool(false), SeedValue::Bool(true)] {
                if !values.contains(&value) {
                    values.push(value);
                }
            }
        }
        InferredPredicate::Compare { index, value, .. } => {
            let base = *value as i128;
            let values = variables.entry(*index).or_default();
            for candidate in [base - 1, base, base + 1, 0, 1] {
                let value = SeedValue::Int(candidate);
                if !values.contains(&value) {
                    values.push(value);
                }
            }
        }
        InferredPredicate::CompareParams { left, right, .. } => {
            for index in [left, right] {
                let values = variables.entry(*index).or_default();
                for candidate in [0i128, 1, -1] {
                    let value = SeedValue::Int(candidate);
                    if !values.contains(&value) {
                        values.push(value);
                    }
                }
            }
        }
        InferredPredicate::Not { expr } => collect_predicate_values(expr, variables),
        InferredPredicate::And { left, right } | InferredPredicate::Or { left, right } => {
            collect_predicate_values(left, variables);
            collect_predicate_values(right, variables);
        }
    }
}

fn predicate_value(
    predicate: &InferredPredicate,
    values: &BTreeMap<usize, SeedValue>,
) -> Option<bool> {
    match predicate {
        InferredPredicate::BoolParam { index } => match values.get(index)? {
            SeedValue::Bool(value) => Some(*value),
            SeedValue::Int(_) => None,
        },
        InferredPredicate::Compare { index, op, value } => match values.get(index)? {
            SeedValue::Int(actual) => Some(compare_values(*op, *actual, *value as i128)),
            SeedValue::Bool(_) => None,
        },
        InferredPredicate::CompareParams { left, right, op } => {
            let left = match values.get(left)? {
                SeedValue::Int(value) => *value,
                SeedValue::Bool(_) => return None,
            };
            let right = match values.get(right)? {
                SeedValue::Int(value) => *value,
                SeedValue::Bool(_) => return None,
            };
            Some(compare_values(*op, left, right))
        }
        InferredPredicate::Not { expr } => Some(!predicate_value(expr, values)?),
        InferredPredicate::And { left, right } => {
            Some(predicate_value(left, values)? && predicate_value(right, values)?)
        }
        InferredPredicate::Or { left, right } => {
            Some(predicate_value(left, values)? || predicate_value(right, values)?)
        }
    }
}

fn predicate_value_from_args(
    predicate: &InferredPredicate,
    args: &[HirExpr],
    const_env: &HashMap<LocalId, bool>,
    const_ints: &HashMap<LocalId, i128>,
) -> Option<bool> {
    match predicate {
        InferredPredicate::BoolParam { index } => {
            const_bool_expr(args.get(*index)?, const_env, const_ints)
        }
        InferredPredicate::Compare { index, op, value } => {
            let actual = const_int_expr(args.get(*index)?, const_ints)?;
            Some(compare_values(*op, actual, *value as i128))
        }
        InferredPredicate::CompareParams { left, right, op } => {
            let left = const_int_expr(args.get(*left)?, const_ints)?;
            let right = const_int_expr(args.get(*right)?, const_ints)?;
            Some(compare_values(*op, left, right))
        }
        InferredPredicate::Not { expr } => Some(!predicate_value_from_args(
            expr, args, const_env, const_ints,
        )?),
        InferredPredicate::And { left, right } => Some(
            predicate_value_from_args(left, args, const_env, const_ints)?
                && predicate_value_from_args(right, args, const_env, const_ints)?,
        ),
        InferredPredicate::Or { left, right } => Some(
            predicate_value_from_args(left, args, const_env, const_ints)?
                || predicate_value_from_args(right, args, const_env, const_ints)?,
        ),
    }
}

type SummaryEnv = HashMap<LocalId, AliasValue>;

fn merge_into(into: &mut SummaryEnv, other: &SummaryEnv) {
    for (slot, value) in other {
        match into.get_mut(slot) {
            Some(existing) => existing.merge(value),
            None => {
                into.insert(*slot, value.clone());
            }
        }
    }
}

fn merge_envs(left: &SummaryEnv, right: &SummaryEnv) -> SummaryEnv {
    let mut merged = left.clone();
    merge_into(&mut merged, right);
    merged
}

fn merge_const_envs(
    left: &HashMap<LocalId, bool>,
    right: &HashMap<LocalId, bool>,
) -> HashMap<LocalId, bool> {
    left.iter()
        .filter_map(|(slot, value)| {
            right
                .get(slot)
                .filter(|other| *other == value)
                .map(|_| (*slot, *value))
        })
        .collect()
}

fn const_index_expr(expr: &HirExpr) -> Option<usize> {
    match &expr.kind {
        HirExprKind::Int { value, .. } => usize::try_from(*value).ok(),
        _ => None,
    }
}

fn place_path(place: &HirPlace) -> Option<(LocalId, Vec<usize>)> {
    match place {
        HirPlace::Local(slot) => Some((*slot, Vec::new())),
        HirPlace::Field { base, index } => {
            let (root, mut path) = place_path(base)?;
            path.push(*index);
            Some((root, path))
        }
        HirPlace::Index { base, index } => {
            let index = const_index_expr(index)?;
            let (root, mut path) = place_path(base)?;
            path.push(index);
            Some((root, path))
        }
        HirPlace::Deref(_) => None,
    }
}

fn place_root_local(place: &HirPlace) -> Option<LocalId> {
    match place {
        HirPlace::Local(slot) => Some(*slot),
        HirPlace::Field { base, .. } | HirPlace::Index { base, .. } => place_root_local(base),
        HirPlace::Deref(_) => None,
    }
}

fn insert_alias_path(fields: &mut BTreeMap<usize, AliasValue>, path: &[usize], value: AliasValue) {
    let Some((index, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        fields.insert(*index, value);
        return;
    }
    let entry = fields.entry(*index).or_default();
    match entry {
        AliasValue::Fields(nested) => insert_alias_path(nested, rest, value),
        AliasValue::Whole(origins) => origins.extend(value.summarize()),
        AliasValue::Empty => {
            let mut nested = BTreeMap::new();
            insert_alias_path(&mut nested, rest, value);
            *entry = AliasValue::Fields(nested);
        }
    }
}

fn union_alias(value: &mut AliasValue, origins: &BTreeSet<usize>) {
    match value {
        AliasValue::Empty => {
            *value = AliasValue::from_origins(origins.clone());
        }
        AliasValue::Whole(set) => set.extend(origins.iter().copied()),
        AliasValue::Fields(fields) => {
            if fields.is_empty() {
                *value = AliasValue::from_origins(origins.clone());
            } else {
                for field in fields.values_mut() {
                    union_alias(field, origins);
                }
            }
        }
    }
}

#[cfg(test)]
mod linear_solver_tests {
    use super::*;

    fn fact(coeffs: &[(LocalId, i128)], op: InferredCompareOp, rhs: i128) -> AffineFact {
        AffineFact {
            coeffs: coeffs.iter().copied().collect(),
            op,
            rhs,
        }
    }

    #[test]
    fn proves_transitive_inequalities() {
        let assumptions = vec![
            fact(&[(1, 1), (2, -1)], InferredCompareOp::Le, 0),
            fact(&[(2, 1), (3, -1)], InferredCompareOp::Le, -1),
        ];
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(1, 1), (3, -1)], InferredCompareOp::Le, -1)
            ),
            Some(true)
        );
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(1, 1), (3, -1)], InferredCompareOp::Le, 0)
            ),
            Some(true)
        );
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(3, 1), (1, -1)], InferredCompareOp::Le, 0)
            ),
            Some(false)
        );
    }

    #[test]
    fn proves_equality_from_opposite_inequalities() {
        let assumptions = vec![
            fact(&[(1, 1), (2, -1)], InferredCompareOp::Le, 0),
            fact(&[(2, 1), (1, -1)], InferredCompareOp::Le, 0),
        ];
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(1, 1), (2, -1)], InferredCompareOp::Eq, 0)
            ),
            Some(true)
        );
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(1, 1), (2, -1)], InferredCompareOp::Ne, 0)
            ),
            Some(false)
        );
    }

    #[test]
    fn derives_equality_through_two_inequalities() {
        let assumptions = vec![
            fact(&[(1, 1), (2, -1)], InferredCompareOp::Le, 0),
            fact(&[(2, 1), (1, -1)], InferredCompareOp::Le, 0),
            fact(&[(2, 1), (3, -1)], InferredCompareOp::Le, 0),
            fact(&[(3, 1), (2, -1)], InferredCompareOp::Le, 0),
        ];
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(1, 1), (3, -1)], InferredCompareOp::Eq, 0)
            ),
            Some(true)
        );
    }

    #[test]
    fn proves_chain_with_seven_plus_locals() {
        let mut assumptions = Vec::new();
        for slot in 0..8u32 {
            assumptions.push(fact(&[(slot, 1), (slot + 1, -1)], InferredCompareOp::Le, 0));
        }
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(0, 1), (8, -1)], InferredCompareOp::Le, 0)
            ),
            Some(true)
        );
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(8, 1), (0, -1)], InferredCompareOp::Ge, 0)
            ),
            Some(true)
        );
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(0, 1), (8, -1)], InferredCompareOp::Lt, 0)
            ),
            None
        );
    }

    #[test]
    fn leaves_satisfiable_queries_unknown() {
        assert_eq!(
            affine_implies(&[], &fact(&[(1, 1)], InferredCompareOp::Le, 5)),
            None
        );
        let assumptions = vec![fact(&[(1, 1), (2, -1)], InferredCompareOp::Le, 0)];
        assert_eq!(
            affine_implies(
                &assumptions,
                &fact(&[(1, 1), (2, -1)], InferredCompareOp::Lt, 0)
            ),
            None
        );
    }
}
