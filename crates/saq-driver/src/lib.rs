//! Compiler driver: source loading, diagnostics, LLVM generation and linking.

use saq_codegen::llvm::{self, CodegenOutput};
use saq_common::{CompileOptions, Diagnostic, SourceFile, Span};
use saq_parser::parse_file;
use saq_semantic::{analyze, HirProgram};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct SourceUnit {
    pub path: PathBuf,
    pub source: String,
}

impl SourceUnit {
    pub fn new(path: impl Into<PathBuf>, source: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            source: source.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CompileResult {
    pub program: Option<HirProgram>,
    pub diagnostics: Vec<Diagnostic>,
    pub ir: Option<String>,
}

impl CompileResult {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }
}

pub fn std_sources() -> Vec<(String, SourceUnit)> {
    vec![
        (
            "std.io".into(),
            SourceUnit::new("<std>/io.saq", include_str!("../../../libs/std/src/io.saq")),
        ),
        (
            "std.iter".into(),
            SourceUnit::new("<std>/iter.saq", include_str!("../../../libs/std/src/iter.saq")),
        ),
        (
            "std.thread".into(),
            SourceUnit::new(
                "<std>/thread.saq",
                include_str!("../../../libs/std/src/thread.saq"),
            ),
        ),
        (
            "std.sync".into(),
            SourceUnit::new(
                "<std>/sync.saq",
                include_str!("../../../libs/std/src/sync.saq"),
            ),
        ),
        (
            "std.atomic".into(),
            SourceUnit::new(
                "<std>/atomic.saq",
                include_str!("../../../libs/std/src/atomic.saq"),
            ),
        ),
        (
            "std.asyncio".into(),
            SourceUnit::new(
                "<std>/async.saq",
                include_str!("../../../libs/std/src/async.saq"),
            ),
        ),
        (
            "std.process".into(),
            SourceUnit::new(
                "<std>/process.saq",
                include_str!("../../../libs/std/src/process.saq"),
            ),
        ),
        (
            "std.shared".into(),
            SourceUnit::new(
                "<std>/shared.saq",
                include_str!("../../../libs/std/src/shared.saq"),
            ),
        ),
        (
            "std.net".into(),
            SourceUnit::new(
                "<std>/net.saq",
                include_str!("../../../libs/std/src/net.saq"),
            ),
        ),
        (
            "std.sandbox".into(),
            SourceUnit::new(
                "<std>/sandbox.saq",
                include_str!("../../../libs/std/src/sandbox.saq"),
            ),
        ),
        (
            "std.fs".into(),
            SourceUnit::new("<std>/fs.saq", include_str!("../../../libs/std/src/fs.saq")),
        ),
        (
            "std.http".into(),
            SourceUnit::new(
                "<std>/http.saq",
                include_str!("../../../libs/std/src/http.saq"),
            ),
        ),
        (
            "std.math".into(),
            SourceUnit::new(
                "<std>/math.saq",
                include_str!("../../../libs/std/src/math.saq"),
            ),
        ),
        (
            "std.memory".into(),
            SourceUnit::new(
                "<std>/memory.saq",
                include_str!("../../../libs/std/src/memory.saq"),
            ),
        ),
        (
            "std.ptr".into(),
            SourceUnit::new(
                "<std>/ptr.saq",
                include_str!("../../../libs/std/src/ptr.saq"),
            ),
        ),
        (
            "std.slice".into(),
            SourceUnit::new(
                "<std>/slice.saq",
                include_str!("../../../libs/std/src/slice.saq"),
            ),
        ),
        (
            "std.option".into(),
            SourceUnit::new(
                "<std>/option.saq",
                include_str!("../../../libs/std/src/option.saq"),
            ),
        ),
        (
            "std.result".into(),
            SourceUnit::new(
                "<std>/result.saq",
                include_str!("../../../libs/std/src/result.saq"),
            ),
        ),
        (
            "std.string".into(),
            SourceUnit::new(
                "<std>/string.saq",
                include_str!("../../../libs/std/src/string.saq"),
            ),
        ),
        (
            "std.convert".into(),
            SourceUnit::new(
                "<std>/convert.saq",
                include_str!("../../../libs/std/src/convert.saq"),
            ),
        ),
        (
            "std.encoding".into(),
            SourceUnit::new(
                "<std>/encoding.saq",
                include_str!("../../../libs/std/src/encoding.saq"),
            ),
        ),
        (
            "std.panic".into(),
            SourceUnit::new(
                "<std>/panic.saq",
                include_str!("../../../libs/std/src/panic.saq"),
            ),
        ),
        (
            "std.fmt".into(),
            SourceUnit::new(
                "<std>/fmt.saq",
                include_str!("../../../libs/std/src/fmt.saq"),
            ),
        ),
        (
            "std.hash".into(),
            SourceUnit::new(
                "<std>/hash.saq",
                include_str!("../../../libs/std/src/hash.saq"),
            ),
        ),
        (
            "std.collections".into(),
            SourceUnit::new(
                "<std>/collections.saq",
                include_str!("../../../libs/std/src/collections.saq"),
            ),
        ),
        (
            "std.time".into(),
            SourceUnit::new(
                "<std>/time.saq",
                include_str!("../../../libs/std/src/time.saq"),
            ),
        ),
        (
            "std.compare".into(),
            SourceUnit::new(
                "<std>/compare.saq",
                include_str!("../../../libs/std/src/compare.saq"),
            ),
        ),
        (
            "std.crypto".into(),
            SourceUnit::new(
                "<std>/crypto.saq",
                include_str!("../../../libs/std/src/crypto.saq"),
            ),
        ),
        (
            "std.types".into(),
            SourceUnit::new(
                "<std>/types.saq",
                include_str!("../../../libs/std/src/types.saq"),
            ),
        ),
        (
            "std.clone".into(),
            SourceUnit::new(
                "<std>/clone.saq",
                include_str!("../../../libs/std/src/clone.saq"),
            ),
        ),
        (
            "std.compress".into(),
            SourceUnit::new(
                "<std>/compress.saq",
                include_str!("../../../libs/std/src/compress.saq"),
            ),
        ),
        (
            "std.assert".into(),
            SourceUnit::new(
                "<std>/assert.saq",
                include_str!("../../../libs/std/src/assert.saq"),
            ),
        ),
        (
            "std.cli".into(),
            SourceUnit::new(
                "<std>/cli.saq",
                include_str!("../../../libs/std/src/cli.saq"),
            ),
        ),
        (
            "std.os".into(),
            SourceUnit::new(
                "<std>/os.saq",
                include_str!("../../../libs/std/src/os.saq"),
            ),
        ),
        (
            "std.random".into(),
            SourceUnit::new(
                "<std>/random.saq",
                include_str!("../../../libs/std/src/random.saq"),
            ),
        ),
        (
            "std.test".into(),
            SourceUnit::new(
                "<std>/test.saq",
                include_str!("../../../libs/std/src/test.saq"),
            ),
        ),
        (
            "std.log".into(),
            SourceUnit::new(
                "<std>/log.saq",
                include_str!("../../../libs/std/src/log.saq"),
            ),
        ),
        (
            "std.debug".into(),
            SourceUnit::new(
                "<std>/debug.saq",
                include_str!("../../../libs/std/src/debug.saq"),
            ),
        ),
    ]
}

pub fn compile_units(units: Vec<SourceUnit>, options: &CompileOptions) -> CompileResult {
    let mut diagnostics = Vec::new();
    let mut modules = Vec::new();
    let mut parsed_ok = true;
    let mut present = std::collections::BTreeSet::new();
    for unit in &units {
        let output = parse_file(unit.path.clone(), &unit.source);
        if let Some(module) = &output.module {
            present.insert(module.name.display());
        }
        diagnostics.extend(output.errors);
        match output.module {
            Some(module) => modules.push(module),
            None => parsed_ok = false,
        }
    }
    let mut std_modules = std::collections::BTreeMap::new();
    for (module, unit) in std_sources() {
        let output = parse_file(unit.path.clone(), &unit.source);
        diagnostics.extend(output.errors);
        match output.module {
            Some(parsed) => {
                std_modules.insert(module, parsed);
            }
            None => parsed_ok = false,
        }
    }
    // Only include standard-library modules reachable through explicit
    // `import` edges. This keeps unused platform-specific APIs out of the
    // generated program and its link closure.
    let mut wanted = std::collections::BTreeSet::new();
    let mut queue = modules
        .iter()
        .flat_map(|module| module.items.iter())
        .filter_map(|item| match item {
            saq_ast::Item::Import(import) => Some(import.path.display()),
            _ => None,
        })
        .collect::<Vec<_>>();
    while let Some(name) = queue.pop() {
        if present.contains(&name) || !wanted.insert(name.clone()) {
            continue;
        }
        let Some(module) = std_modules.get(&name) else {
            continue;
        };
        for item in &module.items {
            if let saq_ast::Item::Import(import) = item {
                queue.push(import.path.display());
            }
        }
    }
    for name in wanted {
        if present.contains(&name) {
            continue;
        }
        if let Some(module) = std_modules.remove(&name) {
            modules.push(module);
        }
    }
    if !parsed_ok || diagnostics.iter().any(Diagnostic::is_error) {
        return CompileResult {
            program: None,
            diagnostics,
            ir: None,
        };
    }

    let analysis = analyze(modules, options);
    diagnostics.extend(analysis.diagnostics);
    if diagnostics.iter().any(Diagnostic::is_error) {
        return CompileResult {
            program: Some(analysis.program),
            diagnostics,
            ir: None,
        };
    }

    let codegen: CodegenOutput = llvm::generate(&analysis.program, options);
    diagnostics.extend(codegen.diagnostics);
    if diagnostics.iter().any(Diagnostic::is_error) {
        return CompileResult {
            program: Some(analysis.program),
            diagnostics,
            ir: None,
        };
    }
    CompileResult {
        program: Some(analysis.program),
        diagnostics,
        ir: Some(codegen.ir),
    }
}

pub fn compile_source(name: &str, source: &str, options: &CompileOptions) -> CompileResult {
    compile_units(vec![SourceUnit::new(name, source)], options)
}

pub fn compile_file(path: impl AsRef<Path>, options: &CompileOptions) -> CompileResult {
    let path = path.as_ref();
    match std::fs::read_to_string(path) {
        Ok(source) => compile_units(vec![SourceUnit::new(path, source)], options),
        Err(error) => CompileResult {
            program: None,
            diagnostics: vec![Diagnostic::error(
                "D001",
                format!("cannot read `{}`: {error}", path.display()),
            )
            .in_file(path)],
            ir: None,
        },
    }
}

pub fn build_executable(
    units: Vec<SourceUnit>,
    output: &Path,
    options: &CompileOptions,
    work_dir: &Path,
) -> CompileResult {
    let result = compile_units(units, options);
    if result.has_errors() {
        return result;
    }
    let Some(ir) = result.ir.clone() else {
        return CompileResult {
            program: result.program,
            diagnostics: vec![Diagnostic::error("D002", "no IR was generated")],
            ir: None,
        };
    };
    if let Err(message) = saq_codegen::build_executable(&ir, output, options.optimization, work_dir)
    {
        let mut result = result;
        result.diagnostics.push(Diagnostic::error("D003", message));
        result.ir = None;
        return result;
    }
    result
}

pub fn render_diagnostics(units: &[SourceUnit], diagnostics: &[Diagnostic]) -> String {
    let files = units
        .iter()
        .map(|unit| SourceFile::new(&unit.path, &unit.source))
        .collect::<Vec<_>>();
    let mut out = String::new();
    for diagnostic in diagnostics {
        let source = diagnostic
            .path
            .as_ref()
            .and_then(|path| files.iter().find(|file| file.path == *path));
        out.push_str(&diagnostic.render(source));
    }
    out
}

pub fn span_is_empty(span: Span) -> bool {
    span.is_empty()
}
