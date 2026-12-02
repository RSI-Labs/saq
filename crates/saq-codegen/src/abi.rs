//! Target ABI policy for the textual LLVM backend.
//!
//! The backend deliberately keeps a small, explicit policy surface: LLVM owns
//! instruction selection and register assignment, while the frontend has to
//! spell target-specific COFF calling conventions, symbol spelling, data
//! layouts and unwind metadata.

use saq_common::Target;

/// ABI facts that affect emitted LLVM IR.
#[derive(Clone, Debug)]
pub struct TargetAbi {
    pub triple: String,
    pub windows: bool,
    pub windows_msvc: bool,
    pub windows_msvc_x64: bool,
    pub data_layout: Option<&'static str>,
    /// Calling convention written on C ABI declarations and the entry wrapper.
    pub c_calling_convention: &'static str,
    /// COFF x86 symbol decoration (empty on x86-64).
    pub c_symbol_prefix: &'static str,
    /// Per-function IR attributes (currently unwind tables for MSVC).
    pub function_attributes: Option<&'static str>,
    pub module_flags: bool,
}

impl TargetAbi {
    pub fn for_target(target: &Target) -> Self {
        let triple = target.triple.clone();
        let lower = triple.to_ascii_lowercase();
        let windows = lower.contains("windows");
        let windows_msvc = windows && lower.contains("msvc");
        let x86_64 = lower.starts_with("x86_64") || lower.starts_with("amd64");
        let windows_msvc_x64 = windows_msvc && x86_64;
        if windows_msvc_x64 {
            Self {
                triple,
                windows,
                windows_msvc,
                windows_msvc_x64,
                data_layout: Some(
                    "e-m:w-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
                ),
                c_calling_convention: "win64cc ",
                c_symbol_prefix: "",
                function_attributes: Some("uwtable"),
                module_flags: true,
            }
        } else {
            Self {
                triple,
                windows,
                windows_msvc,
                windows_msvc_x64,
                data_layout: None,
                c_calling_convention: "",
                c_symbol_prefix: if windows && !x86_64 { "_" } else { "" },
                function_attributes: None,
                module_flags: false,
            }
        }
    }

    /// Apply the target's COFF/C symbol spelling to an external symbol.
    pub fn c_symbol(&self, name: &str) -> String {
        format!("{}{name}", self.c_symbol_prefix)
    }

    /// Add the target C calling convention to a runtime declaration, while
    /// leaving LLVM intrinsics untouched.
    pub fn c_declaration(&self, name: &str, declaration: &str) -> String {
        if self.c_calling_convention.is_empty() || name.starts_with("llvm.") {
            return declaration.to_string();
        }
        declaration.replacen(
            "declare ",
            &format!("declare {}", self.c_calling_convention),
            1,
        )
    }

    /// Suffix appended to every emitted `define`.
    pub fn attribute_suffix(&self) -> &'static str {
        if self.function_attributes.is_some() {
            " #0"
        } else {
            ""
        }
    }

    /// Preemption specifier used on the process entry point.
    pub fn entry_linkage(&self) -> &'static str {
        if self.windows_msvc {
            "dso_local "
        } else {
            ""
        }
    }

    pub fn attributes_group(&self) -> Option<String> {
        self.function_attributes
            .map(|attributes| format!("attributes #0 = {{ {attributes} }}"))
    }

    pub fn module_flags_ir(&self) -> Option<&'static str> {
        if !self.module_flags {
            return None;
        }
        Some(
            "!llvm.module.flags = !{!0, !1, !2}\n\n\
             !0 = !{i32 1, !\"wchar_size\", i32 2}\n\
             !1 = !{i32 8, !\"PIC Level\", i32 2}\n\
             !2 = !{i32 7, !\"uwtable\", i32 2}\n",
        )
    }
}
