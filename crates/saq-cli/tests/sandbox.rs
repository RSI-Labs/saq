#![cfg(target_os = "macos")]

use std::fs;
use std::path::Path;
use std::process::Command;

fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn project() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let allowed = root.join("allowed");
    fs::create_dir_all(&allowed).unwrap();
    write(
        &root.join("guard/saq.toml"),
        r#"[package]
name = "guard"
version = "0.1.0"
entry = "src/lib.saq"
"#,
    );
    write(
        &root.join("guard/src/lib.saq"),
        "module guard.lib;\nexport fn noop() -> i64 effect pure { return 0; }\n",
    );
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
guard = { path = "guard" }

[security]
untrusted = ["guard"]
profile = "sandbox.sb"
"#,
    );
    write(
        &root.join("sandbox.sb"),
        &format!(
            "(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write* (subpath \"{}\"))\n",
            allowed.display()
        ),
    );
    write(
        &root.join("src/main.saq"),
        &format!(
            r#"module app.main;
import std.io;
export fn main() -> i64 {{
    print(std.io.write_file("{}/ok.txt", "ok"));
    print("\n");
    print(std.io.write_file("{}/denied.txt", "no"));
    print("\n");
    return 0;
}}
"#,
            allowed.display(),
            root.display()
        ),
    );
    (dir, root, allowed)
}

#[test]
fn run_applies_manifest_sandbox_to_untrusted_dependencies() {
    let (_dir, root, allowed) = project();
    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("run")
        .arg(&root)
        .env("SAQ_CACHE_DIR", root.join(".cache"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "true\nfalse\n");
    assert_eq!(fs::read_to_string(allowed.join("ok.txt")).unwrap(), "ok");
    assert!(!root.join("denied.txt").exists());

    fs::remove_file(allowed.join("ok.txt")).unwrap();
    let executable = root.join("app-sandboxed");
    let build = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("build")
        .arg(&root)
        .arg("-o")
        .arg(&executable)
        .env("SAQ_CACHE_DIR", root.join(".cache"))
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    let direct = Command::new(&executable).output().unwrap();
    assert!(direct.status.success(), "{direct:?}");
    assert_eq!(String::from_utf8_lossy(&direct.stdout), "true\nfalse\n");
    assert_eq!(fs::read_to_string(allowed.join("ok.txt")).unwrap(), "ok");
    assert!(!root.join("denied.txt").exists());
}

#[test]
fn run_rejects_unknown_untrusted_dependency() {
    let (_dir, root, _allowed) = project();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[security]
untrusted = ["missing"]
"#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_saq"))
        .arg("run")
        .arg(&root)
        .env("SAQ_CACHE_DIR", root.join(".cache"))
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("B133"),
        "{output:?}"
    );
}
