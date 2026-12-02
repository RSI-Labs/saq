use saq_common::CompileOptions;
use saq_driver::{build_executable, SourceUnit};

#[test]
fn process_exit_intrinsic_terminates_with_code() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("exit-code");
    let source = SourceUnit::new(
        "exit.saq",
        "module test.exit;\nfn main() -> i64 {\n    exit(7);\n}\n",
    );
    let result = build_executable(
        vec![source],
        &executable,
        &CompileOptions::default(),
        directory.path(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let status = std::process::Command::new(&executable)
        .status()
        .expect("run executable");
    assert_eq!(status.code(), Some(7));
}
