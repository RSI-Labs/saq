//! Ownership, move and borrow checking.
//!
//! The checker is deliberately conservative but NLL-flavoured: each loan is
//! attached to the reference local that carries it and expires after that
//! local's last use. Temporary borrows live for the statement. This catches
//! use-after-move, aliasing mutable borrows, mutation through shared borrows,
//! moves out of borrowed values and dangling returns of local references.

use crate::hir::*;
use crate::ty::Ty;
use saq_common::{Diagnostic, Span};
use std::collections::{BTreeSet, HashMap};

pub fn check_program(program: &HirProgram) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for function in program.functions.values() {
        if function.body.is_none() || function.is_extern() {
            continue;
        }
        let mut last_use = HashMap::new();
        if let Some(body) = &function.body {
            collect_block_uses(body, &mut last_use);
        }
        let mut checker = BorrowChecker::new(function, last_use);
        checker.check_function();
        diagnostics.extend(checker.diagnostics);
    }
    diagnostics
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Read,
    Move,
    Place,
}

#[derive(Clone, Debug)]
struct Loan {
    origin: LocalId,
    mutable: bool,
    tied_to: Option<LocalId>,
    temporary: bool,
}

#[derive(Clone, Debug, Default)]
struct Snapshot {
    moved: BTreeSet<LocalId>,
    uninitialized: BTreeSet<LocalId>,
    loans: Vec<Loan>,
}

struct BorrowChecker<'a> {
    function: &'a HirFunction,
    diagnostics: Vec<Diagnostic>,
    last_use: HashMap<LocalId, usize>,
    mutable: HashMap<LocalId, bool>,
    types: HashMap<LocalId, Ty>,
    params: BTreeSet<LocalId>,
    moved: BTreeSet<LocalId>,
    uninitialized: BTreeSet<LocalId>,
    loans: Vec<Loan>,
    scopes: Vec<Vec<LocalId>>,
    loop_depth: usize,
    current_span: Span,
}

impl<'a> BorrowChecker<'a> {
    fn new(function: &'a HirFunction, last_use: HashMap<LocalId, usize>) -> Self {
        let mut checker = Self {
            function,
            diagnostics: Vec::new(),
            last_use,
            mutable: HashMap::new(),
            types: HashMap::new(),
            params: BTreeSet::new(),
            moved: BTreeSet::new(),
            uninitialized: BTreeSet::new(),
            loans: Vec::new(),
            scopes: vec![Vec::new()],
            loop_depth: 0,
            current_span: Span::empty(0),
        };
        for param in &function.params {
            checker.params.insert(param.slot);
            checker.mutable.insert(param.slot, param.mutable);
            checker.types.insert(param.slot, param.ty.clone());
        }
        for capture in &function.captures {
            checker.mutable.insert(capture.slot, capture.mutable);
            checker.types.insert(capture.slot, capture.ty.clone());
        }
        if let Some(result_slot) = function.contract.result_slot {
            checker.mutable.insert(result_slot, false);
            checker.types.insert(result_slot, function.ret.clone());
        }
        checker
    }

    fn error(&mut self, code: &str, message: impl Into<String>, span: Span) {
        let mut diagnostic = Diagnostic::error(code, message).at(span);
        if let Some(path) = self.function.path.clone() {
            diagnostic = diagnostic.in_file(path);
        }
        self.diagnostics.push(diagnostic);
    }

    fn check_function(&mut self) {
        if let Some(body) = &self.function.body {
            self.gen_block(body);
        }
        // Contract clauses are read-only expressions.
        for expr in self
            .function
            .contract
            .requires
            .iter()
            .chain(self.function.contract.ensures.iter())
        {
            self.gen_expr(expr, Mode::Read);
        }
    }

    fn declare(&mut self, slot: LocalId, ty: &Ty, mutable: bool, initialized: bool) {
        self.types.insert(slot, ty.clone());
        self.mutable.insert(slot, mutable);
        if !initialized {
            self.uninitialized.insert(slot);
        }
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(slot);
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        if let Some(locals) = self.scopes.pop() {
            let set: BTreeSet<LocalId> = locals.into_iter().collect();
            self.loans.retain(|loan| {
                loan.tied_to
                    .map(|slot| !set.contains(&slot))
                    .unwrap_or(true)
            });
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            moved: self.moved.clone(),
            uninitialized: self.uninitialized.clone(),
            loans: self.loans.clone(),
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.moved = snapshot.moved;
        self.uninitialized = snapshot.uninitialized;
        self.loans = snapshot.loans;
    }

    fn merge(&mut self, other: &Snapshot) {
        self.moved.extend(other.moved.iter().cloned());
        self.uninitialized
            .extend(other.uninitialized.iter().cloned());
        for loan in &other.loans {
            if !self.loans.iter().any(|existing| {
                existing.origin == loan.origin
                    && existing.mutable == loan.mutable
                    && existing.tied_to == loan.tied_to
            }) {
                self.loans.push(loan.clone());
            }
        }
    }

    fn expire_before(&mut self, position: usize) {
        self.loans.retain(|loan| {
            if let Some(ref_local) = loan.tied_to {
                let last = self.last_use.get(&ref_local).copied().unwrap_or(0);
                last >= position
            } else {
                true
            }
        });
    }

    fn release_temporaries(&mut self) {
        self.loans.retain(|loan| !loan.temporary);
    }

    fn is_initialized(&mut self, slot: LocalId, span: Span) -> bool {
        if self.uninitialized.contains(&slot) || self.moved.contains(&slot) {
            self.error(
                "B001",
                format!(
                    "local `{}` is used after move or before initialization",
                    slot
                ),
                span,
            );
            false
        } else {
            true
        }
    }

    fn active_loans(&self, origin: LocalId) -> Vec<&Loan> {
        self.loans
            .iter()
            .filter(|loan| loan.origin == origin)
            .collect()
    }

    fn check_read(&mut self, origin: LocalId, span: Span) {
        if self.active_loans(origin).iter().any(|loan| loan.mutable) {
            self.error(
                "B002",
                format!("cannot read `{origin}` while it is mutably borrowed"),
                span,
            );
        }
        self.is_initialized(origin, span);
    }

    fn check_move(&mut self, origin: LocalId, ty: &Ty, span: Span) {
        if !self.is_initialized(origin, span) {
            return;
        }
        if !self.active_loans(origin).is_empty() {
            self.error(
                "B003",
                format!("cannot move `{origin}` while it is borrowed"),
                span,
            );
        }
        if !ty.is_copy() {
            self.moved.insert(origin);
        }
    }

    fn check_write(&mut self, origin: LocalId, span: Span) {
        if !self.active_loans(origin).is_empty() {
            self.error(
                "B004",
                format!("cannot write `{origin}` while it is borrowed"),
                span,
            );
        }
        if !self.mutable.get(&origin).copied().unwrap_or(false) {
            self.error(
                "B005",
                format!("cannot assign to immutable local `{origin}`"),
                span,
            );
        }
    }

    fn create_loan(
        &mut self,
        origin: LocalId,
        mutable: bool,
        tied_to: Option<LocalId>,
        temporary: bool,
        span: Span,
        move_check: bool,
    ) {
        if move_check && !self.is_initialized(origin, span) {
            return;
        }
        let has_any = self.active_loans(origin).len();
        let has_mutable = self.active_loans(origin).iter().any(|loan| loan.mutable);
        if mutable && has_any > 0 {
            self.error(
                "B006",
                format!("cannot mutably borrow `{origin}`: it is already borrowed"),
                span,
            );
        } else if !mutable && has_mutable {
            self.error(
                "B007",
                format!("cannot immutably borrow `{origin}`: it is mutably borrowed"),
                span,
            );
        }
        self.loans.push(Loan {
            origin,
            mutable,
            tied_to,
            temporary,
        });
    }

    fn mutable_place(&self, expr: &HirExpr) -> bool {
        match &expr.kind {
            HirExprKind::Local(slot) => self.mutable.get(slot).copied().unwrap_or(false),
            HirExprKind::Field { base, .. } => self.mutable_place(base),
            HirExprKind::Index { base, .. } => self.mutable_place(base),
            HirExprKind::Deref(inner) => match inner.ty.substitute(&Default::default()) {
                Ty::Ref { mutable, .. } => mutable,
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

    fn gen_block(&mut self, block: &HirBlock) {
        self.push_scope();
        for statement in &block.statements {
            self.gen_stmt(statement);
        }
        if let Some(tail) = &block.tail {
            self.gen_expr(tail, Mode::Move);
        }
        self.pop_scope();
    }

    fn gen_stmt(&mut self, statement: &HirStmt) {
        self.current_span = statement.span;
        let temporaries = self.loans.len();
        match &statement.kind {
            HirStmtKind::Let {
                slot,
                mutable,
                ty,
                init,
                ..
            } => {
                if let Some(init) = init {
                    if let HirExprKind::Borrow {
                        mutable: borrow_mut,
                        expr,
                    } = &init.kind
                    {
                        self.check_borrow(expr, *borrow_mut, Some(*slot), init.span);
                    } else {
                        self.gen_expr(init, Mode::Move);
                        if let HirExprKind::Cast { expr } = &init.kind {
                            if let HirExprKind::Borrow { expr, mutable } = &expr.kind {
                                if let Some(root) = Self::root_local(expr) {
                                    self.loans.retain(|loan| {
                                        !(loan.temporary
                                            && loan.origin == root
                                            && loan.mutable == *mutable)
                                    });
                                    self.create_loan(
                                        root,
                                        *mutable,
                                        Some(*slot),
                                        false,
                                        init.span,
                                        true,
                                    );
                                }
                            }
                        }
                        if let HirExprKind::Closure { captures, .. } = &init.kind {
                            for capture in captures {
                                if !capture.by_ref {
                                    continue;
                                }
                                if let HirExprKind::Borrow { expr, mutable } = &capture.source.kind
                                {
                                    if let Some(root) = Self::root_local(expr) {
                                        self.loans.retain(|loan| {
                                            !(loan.temporary
                                                && loan.origin == root
                                                && loan.mutable == *mutable)
                                        });
                                        self.create_loan(
                                            root,
                                            *mutable,
                                            Some(*slot),
                                            false,
                                            capture.source.span,
                                            true,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                self.declare(*slot, ty, *mutable, init.is_some());
            }
            HirStmtKind::Expr(expr) => {
                self.gen_expr(expr, Mode::Read);
            }
            HirStmtKind::Return(value) => {
                if let Some(value) = value {
                    self.check_return_reference(value);
                    self.gen_expr(value, Mode::Move);
                }
            }
            HirStmtKind::Break | HirStmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.error("B008", "loop control outside a loop", statement.span);
                }
            }
            HirStmtKind::While { condition, body } => {
                let before = self.snapshot();
                self.gen_expr(condition, Mode::Read);
                self.release_temporaries();
                self.loop_depth += 1;
                self.gen_block(body);
                self.loop_depth -= 1;
                let after = self.snapshot();
                self.restore(before);
                self.merge(&after);
            }
            HirStmtKind::For {
                slot,
                mutable,
                element_ty,
                iter,
                body,
                ..
            } => {
                let before = self.snapshot();
                self.gen_expr(iter, Mode::Move);
                self.release_temporaries();
                self.push_scope();
                self.declare(*slot, element_ty, *mutable, true);
                self.loop_depth += 1;
                self.gen_block(body);
                self.loop_depth -= 1;
                self.pop_scope();
                let after = self.snapshot();
                self.restore(before);
                self.merge(&after);
            }
            HirStmtKind::Loop { body } => {
                let before = self.snapshot();
                self.loop_depth += 1;
                self.gen_block(body);
                self.loop_depth -= 1;
                let after = self.snapshot();
                self.restore(before);
                self.merge(&after);
            }
        }
        // Temporaries created in this statement end here. Keep tied loans.
        let mut index = 0;
        while index < self.loans.len() {
            if self.loans[index].temporary && index >= temporaries {
                self.loans.remove(index);
            } else {
                index += 1;
            }
        }
    }

    fn check_return_reference(&mut self, expr: &HirExpr) {
        if !matches!(expr.ty, Ty::Ref { .. }) {
            return;
        }
        let origin = match &expr.kind {
            HirExprKind::Local(slot) => self
                .loans
                .iter()
                .find(|loan| loan.tied_to == Some(*slot))
                .map(|loan| loan.origin),
            HirExprKind::Borrow { expr, .. } => Self::root_local(expr),
            _ => Self::root_local(expr),
        };
        if let Some(origin) = origin {
            if !self.params.contains(&origin) {
                self.error(
                    "B009",
                    "cannot return a reference to a local value",
                    expr.span,
                );
            }
        }
    }

    fn gen_expr(&mut self, expr: &HirExpr, mode: Mode) {
        self.current_span = expr.span;
        self.expire_before(expr.span.start);
        match &expr.kind {
            HirExprKind::Local(slot) => match mode {
                Mode::Place => {}
                Mode::Read => self.check_read(*slot, expr.span),
                Mode::Move => self.check_move(*slot, &expr.ty, expr.span),
            },
            HirExprKind::Field { base, .. } => {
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
                } else {
                    self.gen_expr(base, Mode::Read);
                }
            }
            HirExprKind::Index { base, index } => {
                self.gen_expr(index, Mode::Read);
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
                } else {
                    self.gen_expr(base, Mode::Read);
                }
            }
            HirExprKind::Deref(inner) => {
                self.gen_expr(inner, Mode::Read);
                if matches!(mode, Mode::Move) && !expr.ty.is_copy() {
                    self.error("B010", "cannot move a value out of a reference", expr.span);
                }
            }
            HirExprKind::Borrow {
                mutable,
                expr: inner,
            } => {
                self.check_borrow(inner, *mutable, None, expr.span);
            }
            HirExprKind::Unary { expr: inner, .. } => {
                self.gen_expr(inner, Mode::Read);
            }
            HirExprKind::Binary { lhs, rhs, .. } => {
                self.gen_expr(lhs, Mode::Read);
                self.gen_expr(rhs, Mode::Read);
            }
            HirExprKind::Assign { target, value, .. } => {
                self.gen_place_write(target);
                self.gen_expr(value, Mode::Move);
            }
            HirExprKind::Call { target, args } => {
                match target {
                    CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) => {
                        self.gen_expr(callee, Mode::Read)
                    }
                    _ => {}
                }
                let arg_mode = if let CallTarget::Intrinsic(Intrinsic::TaskCancel) = target {
                    Mode::Move
                } else if matches!(target, CallTarget::Intrinsic(_)) {
                    Mode::Read
                } else {
                    Mode::Move
                };
                for arg in args {
                    self.gen_expr(arg, arg_mode);
                }
                self.release_temporaries();
            }
            HirExprKind::Cast { expr: inner } => self.gen_expr(inner, mode),
            HirExprKind::StructLit { fields, .. }
            | HirExprKind::EnumCtor { fields, .. }
            | HirExprKind::Array(fields) => {
                for field in fields {
                    self.gen_expr(field, Mode::Move);
                }
            }
            HirExprKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.gen_expr(condition, Mode::Read);
                self.release_temporaries();
                let before = self.snapshot();
                self.gen_block(then_block);
                let then_snapshot = self.snapshot();
                self.restore(before.clone());
                if let Some(branch) = else_branch {
                    self.gen_expr(branch, Mode::Move);
                }
                let else_snapshot = self.snapshot();
                self.restore(before);
                self.merge_three(&then_snapshot, &else_snapshot);
            }
            HirExprKind::Match { scrutinee, arms } => {
                self.gen_expr(scrutinee, Mode::Move);
                self.release_temporaries();
                let before = self.snapshot();
                let mut snapshots = Vec::new();
                for arm in arms {
                    self.restore(before.clone());
                    self.push_scope();
                    self.declare_pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.gen_expr(guard, Mode::Read);
                    }
                    self.gen_expr(&arm.body, Mode::Move);
                    snapshots.push(self.snapshot());
                    self.pop_scope();
                }
                self.restore(before);
                for snapshot in &snapshots {
                    self.merge(snapshot);
                }
            }
            HirExprKind::Block(block) => self.gen_block(block),
            HirExprKind::Await(inner) => self.gen_expr(inner, Mode::Read),
            HirExprKind::Old(inner) => self.gen_expr(inner, Mode::Read),
            HirExprKind::Unsafe(block) => self.gen_block(block),
            HirExprKind::Closure { captures, .. } => {
                for capture in captures {
                    self.gen_expr(&capture.source, Mode::Move);
                }
            }
            HirExprKind::FnRef { .. } => {}
            HirExprKind::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.gen_expr(start, Mode::Read);
                }
                if let Some(end) = end {
                    self.gen_expr(end, Mode::Read);
                }
            }
            HirExprKind::Int { .. }
            | HirExprKind::Float { .. }
            | HirExprKind::Bool(_)
            | HirExprKind::Char(_)
            | HirExprKind::Str(_)
            | HirExprKind::Unit
            | HirExprKind::SizeOf(_)
            | HirExprKind::Const(_) => {}
        }
    }

    fn check_borrow(
        &mut self,
        inner: &HirExpr,
        mutable: bool,
        tied_to: Option<LocalId>,
        span: Span,
    ) {
        if mutable && !self.mutable_place(inner) {
            self.error("B011", "cannot mutably borrow an immutable place", span);
        }
        if let Some(root) = Self::root_local(inner) {
            self.create_loan(root, mutable, tied_to, tied_to.is_none(), span, true);
        } else {
            // Borrowing through a reference does not create a local loan.
            self.gen_expr(inner, Mode::Place);
        }
    }

    fn gen_place_write(&mut self, place: &HirPlace) {
        match place {
            HirPlace::Local(slot) => {
                self.check_write(*slot, self.current_span);
                self.moved.remove(slot);
                self.uninitialized.remove(slot);
            }
            HirPlace::Field { base, .. } => {
                if let Some(root) = Self::root_place(base) {
                    self.check_write(root, self.current_span);
                }
            }
            HirPlace::Index { base, index } => {
                self.gen_expr(index, Mode::Read);
                if let Some(root) = Self::root_place(base) {
                    self.check_write(root, self.current_span);
                }
            }
            HirPlace::Deref(inner) => {
                self.gen_expr(inner, Mode::Read);
                if let Ty::Ref { mutable: false, .. } = &inner.ty {
                    self.error(
                        "B012",
                        "cannot write through a shared reference",
                        Span::empty(0),
                    );
                }
            }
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

    fn declare_pattern(&mut self, pattern: &HirPattern) {
        match &pattern.kind {
            HirPatternKind::Binding { slot, mutable, .. } => {
                self.declare(*slot, &pattern.ty, *mutable, true)
            }
            HirPatternKind::Enum { payload, .. } => {
                for pattern in payload {
                    self.declare_pattern(pattern);
                }
            }
            HirPatternKind::Or(alternatives) => {
                if let Some(first) = alternatives.first() {
                    self.declare_pattern(first);
                }
            }
            _ => {}
        }
    }

    fn merge_three(&mut self, a: &Snapshot, b: &Snapshot) {
        self.merge(a);
        self.merge(b);
    }
}

fn collect_block_uses(block: &HirBlock, uses: &mut HashMap<LocalId, usize>) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { init, .. } => {
                if let Some(init) = init {
                    collect_expr_uses(init, uses);
                }
            }
            HirStmtKind::Expr(expr) => collect_expr_uses(expr, uses),
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    collect_expr_uses(expr, uses);
                }
            }
            HirStmtKind::While { condition, body } => {
                collect_expr_uses(condition, uses);
                collect_block_uses(body, uses);
            }
            HirStmtKind::For { iter, body, .. } => {
                collect_expr_uses(iter, uses);
                collect_block_uses(body, uses);
            }
            HirStmtKind::Loop { body } => collect_block_uses(body, uses),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_expr_uses(tail, uses);
    }
}

fn collect_expr_uses(expr: &HirExpr, uses: &mut HashMap<LocalId, usize>) {
    match &expr.kind {
        HirExprKind::Local(slot) => {
            let entry = uses.entry(*slot).or_insert(0);
            *entry = (*entry).max(expr.span.end);
        }
        HirExprKind::Field { base, .. } => collect_expr_uses(base, uses),
        HirExprKind::Index { base, index } => {
            collect_expr_uses(base, uses);
            collect_expr_uses(index, uses);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr)
        | HirExprKind::Old(expr) => collect_expr_uses(expr, uses),
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_expr_uses(lhs, uses);
            collect_expr_uses(rhs, uses);
        }
        HirExprKind::Assign { target, value, .. } => {
            collect_place_uses(target, uses);
            collect_expr_uses(value, uses);
        }
        HirExprKind::Call { args, target } => {
            if let CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) = target {
                collect_expr_uses(callee, uses);
            }
            for arg in args {
                collect_expr_uses(arg, uses);
            }
        }
        HirExprKind::StructLit { fields, .. }
        | HirExprKind::EnumCtor { fields, .. }
        | HirExprKind::Array(fields) => {
            for field in fields {
                collect_expr_uses(field, uses);
            }
        }
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_expr_uses(condition, uses);
            collect_block_uses(then_block, uses);
            if let Some(branch) = else_branch {
                collect_expr_uses(branch, uses);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_expr_uses(scrutinee, uses);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_expr_uses(guard, uses);
                }
                collect_expr_uses(&arm.body, uses);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => collect_block_uses(block, uses),
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                collect_expr_uses(&capture.source, uses);
            }
        }
        HirExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                collect_expr_uses(start, uses);
            }
            if let Some(end) = end {
                collect_expr_uses(end, uses);
            }
        }
        _ => {}
    }
}

fn collect_place_uses(place: &HirPlace, uses: &mut HashMap<LocalId, usize>) {
    match place {
        HirPlace::Local(slot) => {
            let entry = uses.entry(*slot).or_insert(0);
            *entry = (*entry).max(0);
        }
        HirPlace::Field { base, .. } => collect_place_uses(base, uses),
        HirPlace::Index { base, index } => {
            collect_place_uses(base, uses);
            collect_expr_uses(index, uses);
        }
        HirPlace::Deref(expr) => collect_expr_uses(expr, uses),
    }
}
