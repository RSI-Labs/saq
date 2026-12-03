use saq_common::{CompileOptions, Target};
use saq_driver::{compile_source, SourceUnit};

fn source() -> SourceUnit {
    SourceUnit::new(
        "winabi.saq",
        r#"module test.winabi;
extern "C" {
    fn labs(value: i64) -> i64;
}
fn main() -> i64 {
    let value = unsafe { labs(-42) };
    print(value);
    print("\n");
    return 0;
}
"#,
    )
}

#[test]
fn windows_msvc_x64_ir_uses_coff_abi() {
    let mut options = CompileOptions::default();
    options.target = Target::new("x86_64-pc-windows-msvc");
    let result = compile_source("winabi.saq", &source().source, &options);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let ir = result.ir.expect("ir");

    assert!(ir.contains("target triple = \"x86_64-pc-windows-msvc\""));
    assert!(ir.contains("target datalayout = \"e-m:w-"));
    assert!(ir.contains("declare win64cc i64 @labs(i64)"), "{ir}");
    assert!(ir.contains("call win64cc i64 @labs(i64 %"), "{ir}");
    assert!(
        ir.contains("declare win64cc void @saq_print_i64(i64)"),
        "{ir}"
    );
    assert!(
        ir.contains("define dso_local win64cc i32 @main() #0"),
        "{ir}"
    );
    assert!(ir.contains("attributes #0 = { uwtable }"), "{ir}");
    assert!(ir.contains("!llvm.module.flags = !{!0, !1, !2}"), "{ir}");
    assert!(ir.contains("!\"wchar_size\", i32 2"), "{ir}");
    assert!(ir.contains("!\"PIC Level\", i32 2"), "{ir}");
    assert!(ir.contains("!\"uwtable\", i32 2"), "{ir}");
    assert!(!ir.contains("@_main"), "{ir}");
    assert!(!ir.contains("@_labs"), "{ir}");
    assert!(!ir.contains("@_saq_print_i64"), "{ir}");

    let dir = tempfile::tempdir().unwrap();
    let ll = dir.path().join("program.ll");
    std::fs::write(&ll, &ir).unwrap();
    let object = dir.path().join("program.obj");
    let output = std::process::Command::new("clang")
        .arg("-target")
        .arg("x86_64-pc-windows-msvc")
        .arg("-Wno-override-module")
        .arg("-c")
        .arg(&ll)
        .arg("-o")
        .arg(&object)
        .output()
        .expect("clang");
    assert!(
        output.status.success(),
        "clang rejected windows IR:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(object
        .metadata()
        .map(|meta| meta.len() > 0)
        .unwrap_or(false));
}

#[test]
fn host_target_uses_host_abi() {
    let options = CompileOptions::default();
    let result = compile_source("winabi.saq", &source().source, &options);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let ir = result.ir.expect("ir");
    let host_is_windows_msvc = options.target.triple.contains("windows")
        && options.target.triple.contains("msvc")
        && options.target.triple.starts_with("x86_64");
    if host_is_windows_msvc {
        assert!(ir.contains("win64cc"), "{ir}");
        assert!(ir.contains("e-m:w-"), "{ir}");
        assert!(ir.contains("uwtable"), "{ir}");
    } else {
        assert!(!ir.contains("win64cc"), "{ir}");
        assert!(!ir.contains("e-m:w-"), "{ir}");
        assert!(!ir.contains("uwtable"), "{ir}");
    }
    assert!(ir.contains(&format!("target triple = \"{}\"", options.target.triple)));
}

#[test]
fn windows_msvc_complex_ir_compiles() {
    let mut options = CompileOptions::default();
    options.target = Target::new("x86_64-pc-windows-msvc");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cases");
    let dir = tempfile::tempdir().unwrap();
    for case in ["trait_gat.saq", "async_chain.saq"] {
        let result = saq_driver::compile_file(root.join(case), &options);
        assert!(!result.has_errors(), "{case}: {:?}", result.diagnostics);
        let ir = result.ir.expect("ir");
        let ll = dir.path().join(format!("{case}.ll"));
        std::fs::write(&ll, &ir).unwrap();
        let object = dir.path().join(format!("{case}.obj"));
        let output = std::process::Command::new("clang")
            .arg("-target")
            .arg("x86_64-pc-windows-msvc")
            .arg("-Wno-override-module")
            .arg("-c")
            .arg(&ll)
            .arg("-o")
            .arg(&object)
            .output()
            .expect("clang");
        assert!(
            output.status.success(),
            "{case}: clang rejected windows IR:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn windows_runtime_cross_links_pe_executable() {
    let Ok(zig_version) = std::process::Command::new("zig").arg("version").output() else {
        eprintln!("skipping: zig is not installed");
        return;
    };
    if !zig_version.status.success() {
        eprintln!("skipping: zig is not usable");
        return;
    }

    let mut options = CompileOptions::default();
    options.target = Target::new("x86_64-pc-windows-msvc");
    let result = compile_source("winabi.saq", &source().source, &options);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let ir = result.ir.expect("ir");

    let dir = tempfile::tempdir().unwrap();
    let ll = dir.path().join("program.ll");
    std::fs::write(&ll, &ir).unwrap();
    let object = dir.path().join("program.obj");
    let output = std::process::Command::new("clang")
        .arg("-target")
        .arg("x86_64-pc-windows-msvc")
        .arg("-Wno-override-module")
        .arg("-c")
        .arg(&ll)
        .arg("-o")
        .arg(&object)
        .output()
        .expect("clang");
    assert!(
        output.status.success(),
        "clang rejected windows IR:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let runtime_c = dir.path().join("saq_runtime.c");
    std::fs::write(&runtime_c, saq_codegen::link::RUNTIME_C).unwrap();
    let runtime_obj = dir.path().join("saq_runtime.obj");
    let output = std::process::Command::new("zig")
        .args(["cc", "-target", "x86_64-windows-gnu", "-O2", "-c"])
        .arg(&runtime_c)
        .arg("-o")
        .arg(&runtime_obj)
        .output()
        .expect("zig cc runtime");
    assert!(
        output.status.success(),
        "zig rejected windows runtime:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let executable = dir.path().join("program.exe");
    let output = std::process::Command::new("zig")
        .args(["cc", "-target", "x86_64-windows-gnu"])
        .arg(&object)
        .arg(&runtime_obj)
        .arg("-o")
        .arg(&executable)
        .output()
        .expect("zig link");
    assert!(
        output.status.success(),
        "zig failed to link PE executable:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(&executable).unwrap();
    assert_eq!(&bytes[..2], b"MZ", "expected PE executable");
}
