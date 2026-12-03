//! Effect inference, propagation and policy checking.
//!
//! Public interfaces must declare effects; private functions may omit them and
//! have their effect set inferred from the call graph. The checker is a fixed
//! point over HIR bodies, which are already name-resolved.

use crate::hir::*;
use crate::ty::{Subst, Ty};
use saq_common::{CompileOptions, Diagnostic, Span};
use std::collections::{BTreeMap, BTreeSet};

pub fn check_effects(program: &mut HirProgram, options: &CompileOptions) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for (module, policy) in &program.effect_policies {
        for effect in policy.allow.iter().chain(&policy.deny) {
            if !saq_ast::is_builtin_effect(effect) {
                diagnostics.push(
                    Diagnostic::error(
                        "S033",
                        format!("unknown effect `{effect}` in effect_policy of `{module}`"),
                    )
                    .at(policy.span),
                );
            }
        }
    }

    // Extern functions default to `[ffi]`; all other functions start with their
    // declared set (empty when inferred).
    for function in program.functions.values_mut() {
        if !function.effects_explicit {
            function.effects.clear();
        }
        if function.is_unsafe {
            function.effects.insert("unsafe".into());
        }
    }

    // Infer trait-method effects from implementations when the trait omitted
    // them. This keeps trait signatures usable without forcing every standard
    // library method to repeat `effect [io]`.
    for _ in 0..64 {
        let mut trait_effects: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for implementation in &program.impls {
            let Some(trait_id) = &implementation.trait_id else {
                continue;
            };
            let Some(trait_def) = program.traits.get(trait_id) else {
                continue;
            };
            for method in &trait_def.methods {
                if method.effects_explicit {
                    continue;
                }
                if let Some(function_id) = implementation.methods.get(&method.name) {
                    if let Some(function) = program.functions.get(function_id) {
                        trait_effects
                            .entry(trait_id.clone())
                            .or_default()
                            .extend(function.effects.iter().cloned());
                    }
                }
            }
        }
        let mut changed = false;
        for (trait_id, effects) in trait_effects {
            if let Some(trait_def) = program.traits.get_mut(&trait_id) {
                for method in &mut trait_def.methods {
                    if !method.effects_explicit {
                        let before = method.effects.len();
                        method.effects.extend(effects.iter().cloned());
                        if method.effects.len() != before {
                            changed = true;
                        }
                    }
                }
            }
        }
        // Infer function effects from bodies.
        let ids = program.functions.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            let should_infer = program
                .functions
                .get(&id)
                .map(|function| !function.effects_explicit && function.body.is_some())
                .unwrap_or(false);
            if !should_infer {
                continue;
            }
            let mut effects = BTreeSet::new();
            let mut calls = Vec::new();
            if let Some(function) = program.functions.get(&id) {
                if let Some(body) = &function.body {
                    collect_block_effects(body, program, &mut effects, &mut calls);
                }
                for expression in function
                    .contract
                    .requires
                    .iter()
                    .chain(&function.contract.ensures)
                {
                    collect_expr_effects(expression, program, &mut effects, &mut calls);
                }
                collect_drop_effects(program, function, &mut effects, &mut Vec::new());
            }
            if let Some(function) = program.functions.get_mut(&id) {
                if function.effects != effects {
                    function.effects = effects;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Validate declared effects against the body and public policy.
    let ids = program.functions.keys().cloned().collect::<Vec<_>>();
    for id in ids {
        let Some(function) = program.functions.get(&id).cloned() else {
            continue;
        };
        if let Some(body) = &function.body {
            let mut effects = BTreeSet::new();
            let mut calls = Vec::new();
            collect_block_effects(body, program, &mut effects, &mut calls);
            for expression in function
                .contract
                .requires
                .iter()
                .chain(&function.contract.ensures)
            {
                collect_expr_effects(expression, program, &mut effects, &mut calls);
            }
            let mut drop_effects = Vec::new();
            collect_drop_effects(program, &function, &mut effects, &mut drop_effects);
            for (effect, span) in &drop_effects {
                if !function.effects.contains(effect) {
                    diagnostics.push(with_path(
                        Diagnostic::error(
                            "E008",
                            format!(
                                "function `{}` drops a value whose Drop has effect `{effect}`, but does not declare it",
                                function.name
                            ),
                        )
                        .at(*span)
                        .help(format!("add `effect [{effect}]` to the function signature")),
                        &function,
                    ));
                }
            }
            for (effect, span, callee) in &calls {
                if !function.effects.contains(effect) {
                    diagnostics.push(with_path(
                        Diagnostic::error(
                            "E001",
                            format!(
                                "function `{}` calls `{callee}` which has effect `{effect}`, but does not declare it",
                                function.name
                            ),
                        )
                        .at(*span)
                        .help(format!(
                            "add `effect [{}]` to the function signature",
                            function.effects.iter().cloned().chain(std::iter::once(effect.clone())).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", ")
                        )),
                        &function,
                    ));
                }
            }
            if function.is_public
                && !function.effects_explicit
                && !function.effects.is_empty()
                && function.name != "main"
                && function.self_ty.is_none()
                && !function.id.contains("::impl")
            {
                diagnostics.push(with_path(
                    Diagnostic::error(
                        "E002",
                        format!(
                            "public function `{}` must declare its effects `[{}]`",
                            function.name,
                            function
                                .effects
                                .iter()
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    )
                    .at(function.span)
                    .help("add an `effect [...]` clause to the public signature"),
                    &function,
                ));
            }
        }
        for effect in &function.effects {
            if options.denied_effects.iter().any(|denied| denied == effect) {
                diagnostics.push(with_path(
                    Diagnostic::error(
                        "E003",
                        format!("effect `{effect}` is denied by the effect policy"),
                    )
                    .at(function.span),
                    &function,
                ));
            }
            if !options.allowed_effects.is_empty()
                && !options
                    .allowed_effects
                    .iter()
                    .any(|allowed| allowed == effect)
            {
                diagnostics.push(with_path(
                    Diagnostic::error(
                        "E004",
                        format!("effect `{effect}` is not allowed by the effect policy"),
                    )
                    .at(function.span),
                    &function,
                ));
            }
            if let Some(policy) = program.effect_policies.get(&function.module) {
                if policy.deny.iter().any(|denied| denied == effect) {
                    diagnostics.push(with_path(
                        Diagnostic::error(
                            "E006",
                            format!("effect `{effect}` is denied by the module effect_policy"),
                        )
                        .at(function.span),
                        &function,
                    ));
                }
                if !policy.allow.is_empty() && !policy.allow.iter().any(|allowed| allowed == effect)
                {
                    diagnostics.push(with_path(
                        Diagnostic::error(
                            "E007",
                            format!("effect `{effect}` is not allowed by the module effect_policy"),
                        )
                        .at(function.span),
                        &function,
                    ));
                }
            }
            if effect == "unsafe" && !function.effects_explicit && function.is_public {
                diagnostics.push(with_path(
                    Diagnostic::error(
                        "E005",
                        format!(
                            "public unsafe function `{}` must declare `effect [unsafe]`",
                            function.name
                        ),
                    )
                    .at(function.span),
                    &function,
                ));
            }
        }
    }

    // Trait implementation effect sets must stay within the trait contract.
    for implementation in &program.impls {
        let Some(trait_id) = &implementation.trait_id else {
            continue;
        };
        let Some(trait_def) = program.traits.get(trait_id) else {
            continue;
        };
        for method in &trait_def.methods {
            let Some(function_id) = implementation.methods.get(&method.name) else {
                continue;
            };
            let Some(function) = program.functions.get(function_id) else {
                continue;
            };
            if method.effects_explicit {
                for effect in function.effects.difference(&method.effects) {
                    diagnostics.push(with_path(
                        Diagnostic::error(
                            "E006",
                            format!(
                                "implementation of `{}.{}` has effect `{effect}` not declared by the trait",
                                trait_def.name, method.name
                            ),
                        )
                        .at(function.span),
                        function,
                    ));
                }
            }
        }
    }

    diagnostics
}

fn with_path(mut diagnostic: Diagnostic, function: &HirFunction) -> Diagnostic {
    if let Some(path) = &function.path {
        diagnostic = diagnostic.in_file(path.clone());
    }
    diagnostic
}

fn candidate_effects(program: &HirProgram, ty: &Ty, closures: bool) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for function in program.functions.values() {
        if function
            .generics
            .iter()
            .any(|generic| matches!(generic.kind, GenericKind::Type | GenericKind::Const(_)))
        {
            continue;
        }
        if function.is_closure != closures {
            continue;
        }
        let binders = function
            .generics
            .iter()
            .filter(|generic| matches!(generic.kind, GenericKind::Lifetime))
            .map(|generic| crate::ty::Lifetime::named(&generic.name))
            .collect::<Vec<_>>();
        let signature = if function.is_async {
            Ty::Fn {
                binders: binders.clone(),
                params: function
                    .params
                    .iter()
                    .map(|param| param.ty.clone())
                    .collect(),
                ret: Box::new(Ty::Task(Box::new(function.ret.clone()))),
            }
        } else if function.is_closure {
            Ty::Closure {
                params: function
                    .params
                    .iter()
                    .map(|param| param.ty.clone())
                    .collect(),
                ret: Box::new(function.ret.clone()),
            }
        } else {
            Ty::Fn {
                binders,
                params: function
                    .params
                    .iter()
                    .map(|param| param.ty.clone())
                    .collect(),
                ret: Box::new(function.ret.clone()),
            }
        };
        if &signature == ty {
            for effect in &function.effects {
                out.push((function.name.clone(), effect.clone()));
            }
        }
    }
    out
}

fn collect_block_effects(
    block: &HirBlock,
    program: &HirProgram,
    effects: &mut BTreeSet<String>,
    calls: &mut Vec<(String, Span, String)>,
) {
    for statement in &block.statements {
        collect_stmt_effects(statement, program, effects, calls);
    }
    if let Some(tail) = &block.tail {
        collect_expr_effects(tail, program, effects, calls);
    }
}

fn collect_stmt_effects(
    statement: &HirStmt,
    program: &HirProgram,
    effects: &mut BTreeSet<String>,
    calls: &mut Vec<(String, Span, String)>,
) {
    match &statement.kind {
        HirStmtKind::Let { init, .. } => {
            if let Some(init) = init {
                collect_expr_effects(init, program, effects, calls);
            }
        }
        HirStmtKind::Expr(expr) => collect_expr_effects(expr, program, effects, calls),
        HirStmtKind::Return(expr) => {
            if let Some(expr) = expr {
                collect_expr_effects(expr, program, effects, calls);
            }
        }
        HirStmtKind::While { condition, body } => {
            collect_expr_effects(condition, program, effects, calls);
            collect_block_effects(body, program, effects, calls);
        }
        HirStmtKind::For { iter, body, .. } => {
            collect_expr_effects(iter, program, effects, calls);
            collect_block_effects(body, program, effects, calls);
        }
        HirStmtKind::Loop { body } => collect_block_effects(body, program, effects, calls),
        _ => {}
    }
}

fn collect_expr_effects(
    expr: &HirExpr,
    program: &HirProgram,
    effects: &mut BTreeSet<String>,
    calls: &mut Vec<(String, Span, String)>,
) {
    match &expr.kind {
        HirExprKind::Call { target, args } => {
            match target {
                CallTarget::Function { id, .. } => {
                    if let Some(function) = program.functions.get(id) {
                        for effect in &function.effects {
                            effects.insert(effect.clone());
                            calls.push((effect.clone(), expr.span, function.name.clone()));
                        }
                    }
                }
                CallTarget::Intrinsic(intrinsic) => {
                    for effect in intrinsic.effects() {
                        effects.insert((*effect).to_string());
                        calls.push(((*effect).to_string(), expr.span, format!("{intrinsic:?}")));
                    }
                }
                CallTarget::TraitMethod {
                    trait_id, method, ..
                } => {
                    if let Some(trait_def) = program.traits.get(trait_id) {
                        if let Some(method) = trait_def.methods.get(*method) {
                            for effect in &method.effects {
                                effects.insert(effect.clone());
                                calls.push((
                                    effect.clone(),
                                    expr.span,
                                    format!("{}.{}", trait_def.name, method.name),
                                ));
                            }
                        }
                    }
                }
                CallTarget::Dynamic { trait_id, method } => {
                    if let Some(trait_def) = program.traits.get(trait_id) {
                        if let Some(method) = trait_def.methods.get(*method) {
                            for effect in &method.effects {
                                effects.insert(effect.clone());
                                calls.push((
                                    effect.clone(),
                                    expr.span,
                                    format!("{}.{}", trait_def.name, method.name),
                                ));
                            }
                        }
                    }
                }
                CallTarget::ClosureValue(callee) => {
                    if let HirExprKind::Closure { function, .. } = &callee.kind {
                        if let Some(function) = program.functions.get(function) {
                            for effect in &function.effects {
                                effects.insert(effect.clone());
                                calls.push((effect.clone(), expr.span, function.name.clone()));
                            }
                        }
                    } else {
                        for (name, effect) in candidate_effects(program, &callee.ty, true) {
                            effects.insert(effect.clone());
                            calls.push((effect.clone(), expr.span, name));
                        }
                    }
                }
                CallTarget::FnValue(callee) => {
                    if let HirExprKind::FnRef { function, .. } = &callee.kind {
                        if let Some(function) = program.functions.get(function) {
                            for effect in &function.effects {
                                effects.insert(effect.clone());
                                calls.push((effect.clone(), expr.span, function.name.clone()));
                            }
                        }
                    } else {
                        for (name, effect) in candidate_effects(program, &callee.ty, false) {
                            effects.insert(effect.clone());
                            calls.push((effect.clone(), expr.span, name));
                        }
                    }
                }
            }
            for arg in args {
                collect_expr_effects(arg, program, effects, calls);
            }
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr) => collect_expr_effects(expr, program, effects, calls),
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_expr_effects(lhs, program, effects, calls);
            collect_expr_effects(rhs, program, effects, calls);
        }
        HirExprKind::Assign { target, value, .. } => {
            if let HirPlace::Index { index, .. } = target {
                collect_expr_effects(index, program, effects, calls);
            }
            if let HirPlace::Deref(inner) = target {
                collect_expr_effects(inner, program, effects, calls);
            }
            collect_expr_effects(value, program, effects, calls);
        }
        HirExprKind::Field { base, .. } => collect_expr_effects(base, program, effects, calls),
        HirExprKind::Index { base, index } => {
            collect_expr_effects(base, program, effects, calls);
            collect_expr_effects(index, program, effects, calls);
        }
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_expr_effects(condition, program, effects, calls);
            collect_block_effects(then_block, program, effects, calls);
            if let Some(branch) = else_branch {
                collect_expr_effects(branch, program, effects, calls);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_expr_effects(scrutinee, program, effects, calls);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_expr_effects(guard, program, effects, calls);
                }
                collect_expr_effects(&arm.body, program, effects, calls);
            }
        }
        HirExprKind::Block(block) => collect_block_effects(block, program, effects, calls),
        HirExprKind::Unsafe(block) => {
            effects.insert("unsafe".into());
            calls.push(("unsafe".into(), expr.span, "unsafe block".into()));
            collect_block_effects(block, program, effects, calls);
        }
        HirExprKind::StructLit { fields, .. }
        | HirExprKind::EnumCtor { fields, .. }
        | HirExprKind::Array(fields) => {
            for field in fields {
                collect_expr_effects(field, program, effects, calls);
            }
        }
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                collect_expr_effects(&capture.source, program, effects, calls);
            }
        }
        HirExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                collect_expr_effects(start, program, effects, calls);
            }
            if let Some(end) = end {
                collect_expr_effects(end, program, effects, calls);
            }
        }
        _ => {}
    }
}

fn collect_drop_effects(
    program: &HirProgram,
    function: &HirFunction,
    effects: &mut BTreeSet<String>,
    sites: &mut Vec<(String, Span)>,
) {
    for param in &function.params {
        collect_drop_type(program, &param.ty, param.span, effects, sites, 0);
    }
    if let Some(body) = &function.body {
        collect_drop_block(program, body, effects, sites);
    }
}

fn collect_drop_block(
    program: &HirProgram,
    block: &HirBlock,
    effects: &mut BTreeSet<String>,
    sites: &mut Vec<(String, Span)>,
) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { ty, .. } => {
                collect_drop_type(program, ty, statement.span, effects, sites, 0);
            }
            HirStmtKind::Expr(expr) => collect_drop_expr(program, expr, effects, sites),
            HirStmtKind::Return(Some(expr)) => collect_drop_expr(program, expr, effects, sites),
            HirStmtKind::While { body, .. }
            | HirStmtKind::For { body, .. }
            | HirStmtKind::Loop { body } => collect_drop_block(program, body, effects, sites),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_drop_expr(program, tail, effects, sites);
    }
}

fn collect_drop_expr(
    program: &HirProgram,
    expr: &HirExpr,
    effects: &mut BTreeSet<String>,
    sites: &mut Vec<(String, Span)>,
) {
    match &expr.kind {
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            collect_drop_block(program, block, effects, sites)
        }
        HirExprKind::If {
            then_block,
            else_branch,
            ..
        } => {
            collect_drop_block(program, then_block, effects, sites);
            if let Some(branch) = else_branch {
                collect_drop_expr(program, branch, effects, sites);
            }
        }
        HirExprKind::Match { arms, .. } => {
            for arm in arms {
                collect_drop_expr(program, &arm.body, effects, sites);
            }
        }
        _ => {}
    }
}

fn collect_drop_type(
    program: &HirProgram,
    ty: &Ty,
    span: Span,
    effects: &mut BTreeSet<String>,
    sites: &mut Vec<(String, Span)>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    match ty {
        Ty::Ref { .. } | Ty::Ptr(_) | Ty::Fn { .. } | Ty::Closure { .. } | Ty::Task(_) => {}
        Ty::Struct(path) => {
            if let Some(function) = custom_drop_function(program, ty) {
                if let Some(drop) = program.functions.get(&function) {
                    for effect in &drop.effects {
                        effects.insert(effect.clone());
                        if !sites.iter().any(|(existing, _)| existing == effect) {
                            sites.push((effect.clone(), span));
                        }
                    }
                }
            }
            if let Some(structure) = program
                .structs
                .get(&format!("{}::{}", path.module, path.name))
            {
                let inner = type_substitution(&structure.generics, &path.args);
                for field in &structure.fields {
                    collect_drop_type(
                        program,
                        &field.ty.substitute(&inner),
                        span,
                        effects,
                        sites,
                        depth + 1,
                    );
                }
            }
        }
        Ty::Enum(path) => {
            if let Some(enumeration) = program
                .enums
                .get(&format!("{}::{}", path.module, path.name))
            {
                let inner = type_substitution(&enumeration.generics, &path.args);
                for variant in &enumeration.variants {
                    for field in &variant.fields {
                        collect_drop_type(
                            program,
                            &field.ty.substitute(&inner),
                            span,
                            effects,
                            sites,
                            depth + 1,
                        );
                    }
                }
            }
        }
        Ty::Array(element, _) => {
            collect_drop_type(program, element, span, effects, sites, depth + 1)
        }
        Ty::Param(name) => {
            let _ = name;
        }
        _ => {}
    }
}

fn type_substitution(generics: &[GenericInfo], args: &[Ty]) -> Subst {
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
