use std::process::Command;

#[test]
fn fmt_command_formats_and_checks() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("main.saq");
    let messy = "module test.cli_fmt;\nfn main()->i64{return 0;}\n";
    std::fs::write(&file, messy).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("fmt")
        .arg(&file)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let formatted = std::fs::read_to_string(&file).unwrap();
    assert_ne!(formatted, messy);
    assert!(formatted.contains("fn main() -> i64 {"));

    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .args(["fmt", "--check"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    std::fs::write(&file, messy).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .args(["fmt", "--check"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(!output.status.success());
}
