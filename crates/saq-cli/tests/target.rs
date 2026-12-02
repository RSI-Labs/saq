use std::process::Command;

#[test]
fn build_emit_ir_accepts_windows_target() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("win.saq");
    std::fs::write(
        &source,
        "module test.winabi;\nextern \"C\" { fn labs(value: i64) -> i64; }\nfn main() -> i64 {\n    let value = unsafe { labs(-42) };\n    print(value);\n    return 0;\n}\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("build")
        .arg(&source)
        .arg("--emit-ir")
        .arg("--target")
        .arg("x86_64-pc-windows-msvc")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ir = std::fs::read_to_string(dir.path().join("win.ll")).unwrap();
    assert!(
        ir.contains("target triple = \"x86_64-pc-windows-msvc\""),
        "{ir}"
    );
    assert!(ir.contains("declare win64cc i64 @labs(i64)"), "{ir}");
    assert!(
        ir.contains("define dso_local win64cc i32 @main() #0"),
        "{ir}"
    );
}
