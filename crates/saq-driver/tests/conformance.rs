use saq_common::CompileOptions;
use saq_driver::{build_executable, SourceUnit};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn cases() -> Vec<PathBuf> {
    let directory = workspace_root().join("tests/cases");
    let mut paths = fs::read_dir(directory)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("saq"))
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

fn run_with_timeout(executable: &Path, directory: &Path) -> Option<(String, String, Option<i32>)> {
    let stdout_path = directory.join("stdout.txt");
    let stderr_path = directory.join("stderr.txt");
    let stdout = std::fs::File::create(&stdout_path).ok()?;
    let stderr = std::fs::File::create(&stderr_path).ok()?;
    #[cfg(unix)]
    let mut command = {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("ulimit -c 0; exec \"$0\"")
            .arg(executable);
        command
    };
    #[cfg(not(unix))]
    let mut command = Command::new(executable);
    command
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    let mut child = command.spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
                let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                let mut exit = status.code();
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    if exit.is_none() {
                        exit = status.signal().map(|signal| 128 + signal);
                    }
                }
                return Some((stdout, stderr, exit));
            }
            Ok(None) if start.elapsed() < Duration::from_secs(30) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn expected(path: &Path) -> (String, i32) {
    let source = fs::read_to_string(path).unwrap();
    let mut stdout = String::new();
    let mut exit = 0;
    for line in source.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("// expect:") {
            stdout.push_str(value.strip_prefix(' ').unwrap_or(value));
            stdout.push('\n');
        } else if let Some(value) = line.strip_prefix("// exit:") {
            exit = value.trim().parse().unwrap_or(0);
        }
    }
    (stdout, exit)
}

#[test]
#[ignore = "native conformance programs are executed by `saq test .` / scripts/check.sh"]
fn conformance_programs_compile_and_produce_expected_output() {
    let mut failures = Vec::new();
    for path in cases() {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let source = fs::read_to_string(&path).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("program");
        let options = CompileOptions::default();
        let result = build_executable(
            vec![SourceUnit::new(&path, source)],
            &executable,
            &options,
            directory.path(),
        );
        if result.has_errors() {
            failures.push(format!(
                "{name}: compile failed:\n{}",
                saq_driver::render_diagnostics(&[], &result.diagnostics)
            ));
            continue;
        }
        let (stdout, stderr, exit) = match run_with_timeout(&executable, directory.path()) {
            Some(result) => result,
            None => {
                failures.push(format!("{name}: execution timed out"));
                continue;
            }
        };
        let (expected_stdout, expected_exit) = expected(&path);
        let _ = stderr;
        if exit != Some(expected_exit) {
            failures.push(format!("{name}: exit {exit:?}, expected {expected_exit}"));
        }
        if !expected_stdout.trim_end().is_empty() && stdout.trim_end() != expected_stdout.trim_end()
        {
            failures.push(format!(
                "{name}: stdout {stdout:?}, expected {expected_stdout:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn every_example_file_parses() {
    let examples = workspace_root().join("examples");
    let mut stack = vec![examples];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|name| name.to_str()) != Some("target") {
                    stack.push(path);
                }
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("saq") {
                let source = fs::read_to_string(&path).unwrap();
                let parsed = saq_parser::parse(&source);
                assert!(
                    parsed.errors.is_empty(),
                    "{}: {:#?}",
                    path.display(),
                    parsed.errors
                );
            }
        }
    }
}
