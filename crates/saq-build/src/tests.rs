//! Test discovery and execution for `saq test`.

use saq_common::CompileOptions;
use saq_driver::SourceUnit;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct TestCase {
    pub name: String,
    pub path: PathBuf,
    pub expected_stdout: String,
    pub expected_exit: i32,
}

#[derive(Clone, Debug)]
pub struct TestOutcome {
    pub name: String,
    pub passed: bool,
    pub stdout: String,
    pub stderr: String,
    pub exit: Option<i32>,
    pub duration: Duration,
    pub message: String,
}

pub fn discover(root: &Path) -> Vec<TestCase> {
    let mut cases = Vec::new();
    for directory in [root.join("tests")] {
        collect(&directory, &mut cases);
    }
    cases.sort_by(|a, b| a.path.cmp(&b.path));
    cases
}

fn collect(directory: &Path, cases: &mut Vec<TestCase>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, cases);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("saq") {
            if let Some(case) = load_case(&path) {
                cases.push(case);
            }
        }
    }
}

fn load_case(path: &Path) -> Option<TestCase> {
    let source = fs::read_to_string(path).ok()?;
    let mut expected_stdout = String::new();
    let mut expected_exit = 0;
    for line in source.lines() {
        if let Some(value) = line.trim().strip_prefix("// expect:") {
            expected_stdout.push_str(value.strip_prefix(' ').unwrap_or(value));
            expected_stdout.push('\n');
        } else if let Some(value) = line.trim().strip_prefix("// exit:") {
            expected_exit = value.trim().parse().unwrap_or(0);
        }
    }
    Some(TestCase {
        name: path
            .file_stem()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "test".into()),
        path: path.to_path_buf(),
        expected_stdout,
        expected_exit,
    })
}

pub fn run_case(case: &TestCase, options: &CompileOptions) -> TestOutcome {
    let start = Instant::now();
    let source = match fs::read_to_string(&case.path) {
        Ok(source) => inject_test_main(source),
        Err(error) => {
            return TestOutcome {
                name: case.name.clone(),
                passed: false,
                stdout: String::new(),
                stderr: String::new(),
                exit: None,
                duration: start.elapsed(),
                message: format!("cannot read test: {error}"),
            }
        }
    };
    let directory = std::env::temp_dir().join(format!(
        "saq-test-{}-{}",
        std::process::id(),
        case.path
            .to_string_lossy()
            .bytes()
            .fold(0u64, |hash, byte| hash
                .wrapping_mul(131)
                .wrapping_add(byte as u64))
    ));
    let _ = fs::remove_dir_all(&directory);
    let _ = fs::create_dir_all(&directory);
    let executable = directory.join("test-program");
    let units = vec![SourceUnit::new(&case.path, source)];
    let result = saq_driver::build_executable(units, &executable, options, &directory);
    if result.has_errors() {
        return TestOutcome {
            name: case.name.clone(),
            passed: false,
            stdout: String::new(),
            stderr: result
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.render(None))
                .collect::<String>(),
            exit: None,
            duration: start.elapsed(),
            message: "compilation failed".into(),
        };
    }
    #[cfg(unix)]
    let output = Command::new("sh")
        .arg("-c")
        .arg("ulimit -c 0; exec \"$0\"")
        .arg(&executable)
        .output();
    #[cfg(not(unix))]
    let output = Command::new(&executable).output();
    let _ = fs::remove_dir_all(&directory);
    match output {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            let exit = exit_code(&output.status);
            let mut passed = true;
            let mut message = String::new();
            let expected_exit = Some(case.expected_exit);
            let exit_matches = exit == expected_exit
                || (cfg!(windows) && case.expected_exit == 134 && exit == Some(-1073740791));
            if !exit_matches {
                passed = false;
                message = format!("expected exit {}, got {:?}", case.expected_exit, exit);
            } else if !case.expected_stdout.trim_end().is_empty()
                && stdout.trim_end() != case.expected_stdout.trim_end()
            {
                passed = false;
                message = format!(
                    "expected stdout {:?}, got {:?}",
                    case.expected_stdout, stdout
                );
            }
            TestOutcome {
                name: case.name.clone(),
                passed,
                stdout,
                stderr,
                exit,
                duration: start.elapsed(),
                message,
            }
        }
        Err(error) => TestOutcome {
            name: case.name.clone(),
            passed: false,
            stdout: String::new(),
            stderr: String::new(),
            exit: None,
            duration: start.elapsed(),
            message: format!("cannot execute test: {error}"),
        },
    }
}

fn inject_test_main(source: String) -> String {
    if source.contains("fn main(") {
        return source;
    }
    let mut tests = Vec::new();
    let lines = source.lines().collect::<Vec<_>>();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let candidate = if trimmed.starts_with("@test") {
            if let Some(rest) = trimmed.strip_prefix("@test") {
                if rest.trim_start().starts_with("fn ") {
                    Some(rest.trim_start())
                } else {
                    lines
                        .iter()
                        .skip(index + 1)
                        .map(|line| line.trim())
                        .find(|line| line.starts_with("fn "))
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(candidate) = candidate {
            if let Some(rest) = candidate.strip_prefix("fn ") {
                if let Some(name) = rest.split('(').next() {
                    let name = name.trim();
                    if !name.is_empty() {
                        tests.push(name.to_string());
                    }
                }
            }
        }
    }
    if tests.is_empty() {
        return source;
    }
    let mut generated = source;
    generated.push_str("\nexport fn main() -> i64 {\n");
    for test in tests {
        generated.push_str(&format!("    {test}();\n"));
    }
    generated.push_str("    return 0;\n}\n");
    generated
}

fn exit_code(status: &std::process::ExitStatus) -> Option<i32> {
    if let Some(code) = status.code() {
        return Some(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        return status.signal().map(|signal| 128 + signal);
    }
    #[allow(unreachable_code)]
    None
}

pub fn run_all(root: &Path, filter: Option<&str>, options: &CompileOptions) -> Vec<TestOutcome> {
    discover(root)
        .into_iter()
        .filter(|case| {
            filter
                .map(|filter| case.name.contains(filter))
                .unwrap_or(true)
        })
        .map(|case| run_case(&case, options))
        .collect()
}
