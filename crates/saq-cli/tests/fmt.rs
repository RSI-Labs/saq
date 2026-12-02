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

#[test]
fn fmt_options_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("main.saq");
    std::fs::write(
        &file,
        "module test.options;\nfn main()->i64{let x=1;return 0;}\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("fmt")
        .arg(&file)
        .args([
            "--indent-width",
            "2",
            "--line-ending",
            "crlf",
            "--no-final-newline",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let formatted = std::fs::read_to_string(&file).unwrap();
    assert!(formatted.contains("\r\n"), "{formatted:?}");
    assert!(formatted.contains("  let x"), "{formatted:?}");
    assert!(!formatted.ends_with('\n'), "{formatted:?}");

    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("fmt")
        .arg("--check")
        .arg(&file)
        .args([
            "--indent-width",
            "2",
            "--line-ending",
            "crlf",
            "--no-final-newline",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("fmt")
        .arg(&file)
        .args(["--indent-width", "0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("indent width"));
}
