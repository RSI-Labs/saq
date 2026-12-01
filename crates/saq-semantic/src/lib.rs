//! Saq semantic analysis: name resolution, type checking, effects, contracts
//! and ownership/borrow checking.
//!
//! The public entry point is [`analyze`], which turns parsed modules into a
//! checked [`hir::HirProgram`] suitable for LLVM lowering.

pub mod async_lower;
pub mod borrow;
pub mod checker;
pub mod effects;
pub mod hir;
pub mod interface;
pub mod program;
pub mod ty;

pub use hir::*;
pub use program::ProgramContext;
pub use ty::*;

use saq_ast::Module;
use saq_common::{CompileOptions, Diagnostic};

#[derive(Clone, Debug)]
pub struct Analysis {
    pub program: HirProgram,
    pub diagnostics: Vec<Diagnostic>,
}

impl Analysis {
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.is_error())
    }
}

/// Analyze a set of parsed modules. Errors are collected; the returned HIR is
/// always structurally valid (erroneous nodes use `Ty::Error`).
pub fn analyze(modules: Vec<Module>, options: &CompileOptions) -> Analysis {
    let mut context = ProgramContext::build(modules);
    checker::check_program(&mut context, options);
    context.hir.entry = context.entry.clone();
    Analysis {
        program: context.hir,
        diagnostics: context.diagnostics,
    }
}
