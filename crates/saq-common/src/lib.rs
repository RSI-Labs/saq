//! Shared primitives for the Saq toolchain.
//!
//! Everything in this crate is deliberately dependency-light so that every
//! compiler stage can share spans, diagnostics, hashes and target metadata.

pub mod protocol;

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// A half-open byte range in one source file.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub const fn empty(at: usize) -> Self {
        Self { start: at, end: at }
    }

    pub fn merge(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    pub fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(self) -> bool {
        self.end <= self.start
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

/// A compiled source file with pre-computed line starts.
#[derive(Clone, Debug)]
pub struct SourceFile {
    pub path: PathBuf,
    pub module: Option<String>,
    pub text: String,
    line_starts: Vec<usize>,
}

impl SourceFile {
    pub fn new(path: impl Into<PathBuf>, text: impl Into<String>) -> Self {
        let text = text.into();
        let mut line_starts = vec![0];
        for (i, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self {
            path: path.into(),
            module: None,
            text,
            line_starts,
        }
    }

    /// One-based (line, column) for a byte offset. Columns count bytes.
    pub fn line_col(&self, offset: usize) -> (usize, usize) {
        let offset = offset.min(self.text.len());
        let line = match self.line_starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        (line + 1, offset - self.line_starts[line] + 1)
    }

    pub fn line_text(&self, line: usize) -> &str {
        let start = *self.line_starts.get(line.saturating_sub(1)).unwrap_or(&0);
        let end = self
            .line_starts
            .get(line)
            .map(|e| e.saturating_sub(1))
            .unwrap_or(self.text.len());
        &self.text[start..end.min(self.text.len())]
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Severity of a compiler diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Severity::Error => f.write_str("error"),
            Severity::Warning => f.write_str("warning"),
            Severity::Note => f.write_str("note"),
        }
    }
}

/// A stable machine-readable diagnostic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub helps: Vec<String>,
}

impl Diagnostic {
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code: code.into(),
            message: message.into(),
            span: None,
            path: None,
            notes: Vec::new(),
            helps: Vec::new(),
        }
    }

    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            ..Self::error(code, message)
        }
    }

    pub fn note(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Note,
            ..Self::error(code, message)
        }
    }

    pub fn at(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }

    pub fn in_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn note_line(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.helps.push(help.into());
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    pub fn render(&self, source: Option<&SourceFile>) -> String {
        let mut out = String::new();
        let location = match (source, self.span) {
            (Some(file), Some(span)) => {
                let (line, col) = file.line_col(span.start);
                format!("{}:{}:{}", file.path.display(), line, col)
            }
            (Some(file), None) => file.path.display().to_string(),
            (None, _) => self
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<unknown>".into()),
        };
        out.push_str(&format!(
            "{}: {}[{}]: {}\n",
            location, self.severity, self.code, self.message
        ));
        if let (Some(file), Some(span)) = (source, self.span) {
            let (line, col) = file.line_col(span.start);
            let text = file.line_text(line);
            let width = span.end.saturating_sub(span.start).max(1);
            out.push_str(&format!(
                "  |\n{:>2} | {}\n   | {}^\n",
                line,
                text,
                " ".repeat(col.saturating_sub(1))
            ));
            if width > 1 {
                out.push_str(&format!("   | {}\n", "_".repeat(width.saturating_sub(1))));
            }
        }
        for note in &self.notes {
            out.push_str(&format!("  = note: {note}\n"));
        }
        for help in &self.helps {
            out.push_str(&format!("  = help: {help}\n"));
        }
        out
    }
}

/// Convenience result for compiler stages.
pub type Result<T> = std::result::Result<T, Vec<Diagnostic>>;

/// Hash arbitrary bytes with BLAKE3 and return a lowercase hex digest.
pub fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Deterministic hash of a sequence of pieces, length-prefixed to avoid
/// concatenation ambiguity.
pub fn hash_parts(parts: impl IntoIterator<Item = impl AsRef<[u8]>>) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        let part = part.as_ref();
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().to_hex().to_string()
}

/// Shorten a hash for display.
pub fn short_hash(hash: &str) -> &str {
    &hash[..hash.len().min(12)]
}

/// Stable module ABI version. Objects with the same interface hash and ABI
/// version can be shared across compiler releases when cross-version sharing is
/// explicitly enabled.
pub const ABI_VERSION: u32 = 19;

/// Compiler version string used in cache keys and ABI metadata.
pub fn compiler_version() -> &'static str {
    option_env!("CARGO_PKG_VERSION").unwrap_or("0.1.0")
}

/// A conservative, platform-aware target description.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub triple: String,
    pub arch: String,
    pub os: String,
}

impl Target {
    pub fn host() -> Self {
        Self::new(host_triple())
    }

    pub fn new(triple: impl Into<String>) -> Self {
        let triple = triple.into();
        let arch = triple.split('-').next().unwrap_or(&triple).to_string();
        let os = triple_os(&triple).to_string();
        Self { arch, os, triple }
    }
}

fn triple_os(triple: &str) -> &str {
    const OS_COMPONENTS: &[&str] = &[
        "windows",
        "darwin",
        "macos",
        "linux",
        "android",
        "freebsd",
        "netbsd",
        "openbsd",
        "dragonfly",
        "ios",
        "tvos",
        "watchos",
        "wasi",
        "fuchsia",
        "haiku",
        "none",
    ];
    triple
        .split('-')
        .skip(1)
        .find(|component| OS_COMPONENTS.contains(component))
        .unwrap_or("unknown")
}

fn host_triple() -> String {
    let arch = if cfg!(target_arch = "aarch64") {
        if cfg!(target_os = "macos") {
            "arm64"
        } else {
            "aarch64"
        }
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "riscv64") {
        "riscv64"
    } else {
        std::env::consts::ARCH
    };
    let os = if cfg!(target_os = "macos") {
        "apple-darwin"
    } else if cfg!(target_os = "linux") {
        "unknown-linux-gnu"
    } else if cfg!(target_os = "windows") {
        "pc-windows-msvc"
    } else {
        "unknown"
    };
    format!("{arch}-{os}")
}

/// Optimization level used by both the compiler and the build cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Optimization {
    O0,
    O1,
    O2,
    O3,
}

impl Optimization {
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "0" | "o0" | "debug" => Some(Self::O0),
            "1" | "o1" => Some(Self::O1),
            "2" | "o2" | "release" => Some(Self::O2),
            "3" | "o3" => Some(Self::O3),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::O0 => "O0",
            Self::O1 => "O1",
            Self::O2 => "O2",
            Self::O3 => "O3",
        }
    }
}

impl Default for Optimization {
    fn default() -> Self {
        Self::O2
    }
}

/// Runtime contract checking mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContractMode {
    /// Prove what can be folded; emit runtime checks for the rest.
    Runtime,
    /// Only statically check constant contracts.
    Static,
    /// Emit no contract checks.
    Off,
}

impl ContractMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "runtime" | "on" => Some(Self::Runtime),
            "static" => Some(Self::Static),
            "off" | "none" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Static => "static",
            Self::Off => "off",
        }
    }
}

impl Default for ContractMode {
    fn default() -> Self {
        Self::Runtime
    }
}

/// Compiler configuration shared by the driver, backend and build system.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompileOptions {
    pub optimization: Optimization,
    pub target: Target,
    pub contracts: ContractMode,
    pub debug_info: bool,
    pub emit_ir: bool,
    /// Additional module search roots, in priority order.
    pub module_roots: Vec<PathBuf>,
    /// Effect policy. Empty means every effect is allowed.
    pub allowed_effects: Vec<String>,
    pub denied_effects: Vec<String>,
    /// When true, cache/remote keys use `ABI_VERSION` instead of the compiler
    /// version, allowing ABI-compatible artifacts to be shared across releases.
    #[serde(default)]
    pub shared_abi: bool,
    /// Seatbelt profile embedded into the generated entry wrapper. Applied at
    /// process start before `main` runs.
    #[serde(default)]
    pub sandbox_profile: Option<String>,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            optimization: Optimization::default(),
            target: Target::host(),
            contracts: ContractMode::default(),
            debug_info: false,
            emit_ir: false,
            module_roots: Vec::new(),
            allowed_effects: Vec::new(),
            denied_effects: Vec::new(),
            shared_abi: false,
            sandbox_profile: None,
        }
    }
}

/// Canonical path used in interfaces and cache keys.
pub fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Simple wrapper around `std::fs::create_dir_all` that avoids noisy errors.
pub fn ensure_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_merge() {
        let a = Span::new(2, 5);
        let b = Span::new(4, 9);
        assert_eq!(a.merge(b), Span::new(2, 9));
    }

    #[test]
    fn line_cols() {
        let file = SourceFile::new("x.saq", "abc\ndef\n");
        assert_eq!(file.line_col(0), (1, 1));
        assert_eq!(file.line_col(2), (1, 3));
        assert_eq!(file.line_col(4), (2, 1));
        assert_eq!(file.line_col(6), (2, 3));
        assert_eq!(file.line_text(2), "def");
    }

    #[test]
    fn hash_is_deterministic_and_order_sensitive() {
        assert_eq!(hash_parts(["a", "b"]), hash_parts(["a", "b"]));
        assert_ne!(hash_parts(["a", "b"]), hash_parts(["ab", ""]));
    }

    #[test]
    fn diagnostic_render_contains_location() {
        let file = SourceFile::new("x.saq", "let x = 1;\n");
        let d = Diagnostic::error("E001", "bad").at(Span::new(4, 5));
        let text = d.render(Some(&file));
        assert!(text.contains("x.saq:1:5"));
        assert!(text.contains("error[E001]"));
    }

    #[test]
    fn optimization_roundtrip() {
        for level in [
            Optimization::O0,
            Optimization::O1,
            Optimization::O2,
            Optimization::O3,
        ] {
            assert_eq!(Optimization::parse(level.as_str()), Some(level));
        }
    }

    #[test]
    fn target_host_is_nonempty() {
        let target = Target::host();
        assert!(!target.triple.is_empty());
        assert!(!target.arch.is_empty());
    }

    #[test]
    fn target_parses_windows_msvc_os() {
        let target = Target::new("x86_64-pc-windows-msvc");
        assert_eq!(target.arch, "x86_64");
        assert_eq!(target.os, "windows");
        assert_eq!(target.triple, "x86_64-pc-windows-msvc");
    }
}
