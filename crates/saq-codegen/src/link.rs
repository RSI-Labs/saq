//! Linking Saq LLVM IR with the C runtime using clang.

use saq_common::Optimization;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const RUNTIME_C: &str = include_str!("runtime.c");

pub fn write_runtime(dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("saq_runtime.c");
    std::fs::write(&path, RUNTIME_C)?;
    Ok(path)
}

pub fn compile_object(
    ir: &str,
    output: &Path,
    optimization: Optimization,
    extra_args: &[String],
) -> Result<(), String> {
    let dir = output.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let ir_path = output.with_extension("ll");
    std::fs::write(&ir_path, ir).map_err(|error| error.to_string())?;
    let mut command = Command::new(clang_binary());
    command
        .arg("-c")
        .arg(format!("-{}", optimization.as_str()))
        .arg("-Wno-override-module")
        .arg(&ir_path)
        .arg("-o")
        .arg(output);
    for arg in extra_args {
        command.arg(arg);
    }
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "clang failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

pub fn compile_runtime(dir: &Path, optimization: Optimization) -> Result<PathBuf, String> {
    // Concurrent builds share the runtime cache directory. Windows linkers and
    // virus scanners can otherwise race the temporary object rename.
    static RUNTIME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = RUNTIME_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let source = write_runtime(dir).map_err(|error| error.to_string())?;
    let object = dir.join("saq_runtime.o");
    let mut command = Command::new(clang_binary());
    command
        .arg("-c")
        .arg(format!("-{}", optimization.as_str()))
        .arg("-fno-omit-frame-pointer")
        .arg(&source)
        .arg("-o")
        .arg(&object);
    if cfg!(target_os = "macos") {
        command.arg("-fblocks").arg("-Wno-deprecated-declarations");
    }
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "clang runtime compilation failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(object)
}

pub fn link_executable(
    objects: &[PathBuf],
    output: &Path,
    optimization: Optimization,
) -> Result<(), String> {
    let dir = output.parent().unwrap_or(Path::new("."));
    let runtime = compile_runtime(dir, optimization)?;
    let mut command = Command::new(clang_binary());
    command.arg(format!("-{}", optimization.as_str()));
    for object in objects {
        command.arg(object);
    }
    command.arg(&runtime).arg("-o").arg(output);
    if cfg!(target_os = "macos") {
        command
            .args(["-framework", "Network"])
            .args(["-framework", "Security"])
            .args(["-framework", "CoreFoundation"])
            .arg("-lsandbox")
            .arg("-lz");
    }
    // pthread is part of libSystem on macOS but explicit on Linux.
    if cfg!(target_os = "linux") {
        command.arg("-lpthread").arg("-lz");
    }
    let result = command.output().map_err(|error| error.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "link failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    Ok(())
}

/// Compile a whole-program IR string directly to an executable.
pub fn build_executable(
    ir: &str,
    output: &Path,
    optimization: Optimization,
    work_dir: &Path,
) -> Result<(), String> {
    std::fs::create_dir_all(work_dir).map_err(|error| error.to_string())?;
    let object = work_dir.join("program.o");
    compile_object(ir, &object, optimization, &[])?;
    link_executable(&[object], output, optimization)
}

pub fn clang_binary() -> String {
    std::env::var("SAQ_CLANG").unwrap_or_else(|_| "clang".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_contains_expected_symbols() {
        for symbol in [
            "saq_print_i64",
            "saq_print_str",
            "saq_panic",
            "saq_task_new",
            "saq_task_poll",
            "saq_task_block_on",
            "saq_str_eq",
            "saq_process_exit",
        ] {
            assert!(RUNTIME_C.contains(symbol), "missing {symbol}");
        }
    }
}
