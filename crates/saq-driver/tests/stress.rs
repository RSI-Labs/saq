use saq_common::CompileOptions;
use saq_driver::{build_executable, SourceUnit};
use std::fmt::Write as _;
use std::process::Command;

#[test]
fn large_generated_program_compiles_and_runs() {
    let mut source = String::new();
    source.push_str("module stress;\n");
    let structs = 40;
    let functions = 120;
    for index in 0..structs {
        let _ = writeln!(source, "struct S{index} {{ a: i64; b: i64; }}");
    }
    for index in 0..functions {
        let _ = writeln!(
            source,
            "fn f{index}(x: i64) -> i64 effect pure {{ return x + {index}; }}"
        );
    }
    let _ = writeln!(source, "fn main() -> i64 {{");
    let _ = writeln!(source, "    let mut total: i64 = 0;");
    for index in 0..functions {
        let _ = writeln!(source, "    total += f{index}({index});");
    }
    for index in 0..structs {
        let _ = writeln!(
            source,
            "    let s{index} = S{index} {{ a: {index}, b: 1 }};"
        );
        let _ = writeln!(source, "    total += s{index}.a + s{index}.b;");
    }
    let _ = writeln!(source, "    print(total);");
    let _ = writeln!(source, "    print(\"\\n\");");
    let _ = writeln!(source, "    return 0;");
    let _ = writeln!(source, "}}");

    let mut expected: i64 = 0;
    for index in 0..functions {
        expected += index as i64 + index as i64;
    }
    for index in 0..structs {
        expected += index as i64 + 1;
    }

    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("stress");
    let options = CompileOptions::default();
    let result = build_executable(
        vec![SourceUnit::new("stress.saq", source)],
        &executable,
        &options,
        directory.path(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let output = Command::new(&executable).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .replace("\r\n", "\n")
            .trim()
            .to_string(),
        expected.to_string()
    );
}

#[test]
fn deeply_nested_expressions_and_blocks() {
    let mut expression = String::from("1");
    for _ in 0..80 {
        expression = format!("({expression} + 1)");
    }
    let source = format!(
        "module nested; fn main() -> i64 {{ let x = {expression}; print(x); print(\"\\n\"); return 0; }}"
    );
    let handle = std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let directory = tempfile::tempdir().unwrap();
            let executable = directory.path().join("nested");
            let result = build_executable(
                vec![SourceUnit::new("nested.saq", source)],
                &executable,
                &CompileOptions::default(),
                directory.path(),
            );
            assert!(!result.has_errors(), "{:?}", result.diagnostics);
            let output = Command::new(&executable).output().unwrap();
            assert_eq!(
                String::from_utf8_lossy(&output.stdout)
                    .replace("\r\n", "\n")
                    .trim()
                    .to_string(),
                "81"
            );
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn many_generic_instantiations_are_monomorphized() {
    let source = r#"
module generic_stress;
struct Box<T> { value: T; }
fn identity<T>(value: T) -> T effect pure { return value; }
fn main() -> i64 {
    let a = Box<i64> { value: identity<i64>(1) };
    let b = Box<i32> { value: identity<i32>(2) };
    let c = Box<string> { value: identity<string>("x") };
    print(a.value);
    print(b.value);
    print(c.value);
    print("\n");
    return 0;
}
"#;
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("generic");
    let result = build_executable(
        vec![SourceUnit::new("generic.saq", source)],
        &executable,
        &CompileOptions::default(),
        directory.path(),
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let output = Command::new(&executable).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        "12x\n"
    );
}
