use saq_build::{BuildOptions, Project};
use std::fs;
use std::path::Path;
use std::process::Command;

fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn make_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(
        &dir.path().join("saq.toml"),
        r#"[package]
name = "demo"
version = "0.1.0"
entry = "src/main.saq"

[build]
optimization = "O2"
contracts = "runtime"
"#,
    );
    write(
        &dir.path().join("src/math.saq"),
        r#"module app.math;
export fn add(a: i64, b: i64) -> i64 effect pure { return a + b; }
"#,
    );
    write(
        &dir.path().join("src/main.saq"),
        r#"module app.main;
import app.math;
export fn main() -> i64 {
    print(app.math.add(20, 22));
    print("\n");
    return 0;
}
"#,
    );
    dir
}

fn local_options(root: &Path) -> BuildOptions {
    let mut options = BuildOptions::for_project(root);
    options.cache_dir = root.join(".saq/cache");
    options
}

fn run(path: &Path) -> String {
    let output = Command::new(path).output().unwrap();
    assert!(output.status.success(), "{:?}", output);
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn incremental_build_hits_and_invalidation() {
    let dir = make_project();
    let root = dir.path();
    let mut project = Project::load(root).unwrap();
    let mut options = local_options(root);
    let executable = root.join("demo");
    let first = project.build(Some(executable.clone()), &options);
    assert!(!first.has_errors(), "{:?}", first.diagnostics);
    assert_eq!(first.compiled, 2);
    assert_eq!(first.cache_hits, 0);
    assert_eq!(run(&executable), "42\n");
    assert!(first
        .interface_dir
        .as_ref()
        .unwrap()
        .join("app_math.json")
        .is_file());

    let second = project.build(Some(executable.clone()), &options);
    assert!(!second.has_errors());
    assert_eq!(second.compiled, 0);
    assert_eq!(second.cache_hits, 2);

    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import app.math;
export fn main() -> i64 {
    print(app.math.add(40, 2));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let third = project.build(Some(executable.clone()), &options);
    assert!(!third.has_errors(), "{:?}", third.diagnostics);
    assert_eq!(third.compiled, 1);
    assert_eq!(third.cache_hits, 1);
    assert_eq!(run(&executable), "42\n");

    write(
        &root.join("src/math.saq"),
        r#"module app.math;
export fn add(a: i64, b: i64) -> i64 effect pure { return a + b; }
export fn mul(a: i64, b: i64) -> i64 effect pure { return a * b; }
"#,
    );
    let mut project = Project::load(root).unwrap();
    let fourth = project.build(Some(executable.clone()), &options);
    assert!(!fourth.has_errors(), "{:?}", fourth.diagnostics);
    assert_eq!(fourth.compiled, 2);

    options.force = true;
    let forced = project.build(Some(executable), &options);
    assert!(!forced.has_errors());
    assert_eq!(forced.compiled, 2);
}

#[test]
fn missing_import_and_effect_policy_are_reported() {
    let dir = make_project();
    let root = dir.path();
    write(
        &root.join("src/main.saq"),
        "module app.main; import missing.lib; export fn main() -> i64 { return 0; }",
    );
    let error = match Project::load(root) {
        Ok(_) => panic!("expected load error"),
        Err(error) => error,
    };
    assert!(error
        .iter()
        .any(|diagnostic| diagnostic.code == "B108" || diagnostic.code == "B109"));

    let dir = make_project();
    let root = dir.path();
    fs::write(
        root.join("saq.toml"),
        r#"[package]
name = "demo"
entry = "src/main.saq"
[build]
denied_effects = ["io"]
"#,
    )
    .unwrap();
    let mut project = Project::load(root).unwrap();
    let result = project.build(Some(root.join("demo")), &local_options(root));
    assert!(result.has_errors());
    assert!(result
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == "E003"));
}

#[test]
fn path_dependency_is_resolved_and_linked() {
    let workspace = tempfile::tempdir().unwrap();
    let lib = workspace.path().join("lib");
    write(
        &lib.join("saq.toml"),
        r#"[package]
name = "mathlib"
version = "0.1.0"
entry = "src/lib.saq"
"#,
    );
    write(
        &lib.join("src/lib.saq"),
        r#"module lib.math;
export fn triple(x: i64) -> i64 effect pure { return x * 3; }
"#,
    );
    let app = workspace.path().join("app");
    write(
        &app.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"
[dependencies]
mathlib = { path = "../lib", version = "0.1.0" }
"#,
    );
    write(
        &app.join("src/main.saq"),
        r#"module app.main;
import lib.math;
export fn main() -> i64 {
    print(lib.math.triple(14));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(&app).unwrap();
    let executable = app.join("app");
    let result = project.build(Some(executable.clone()), &local_options(&app));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");
}

#[test]
fn concurrent_builds_share_one_action_cache() {
    let dir = make_project();
    let root = dir.path().to_path_buf();
    let mut handles = Vec::new();
    for index in 0..4 {
        let root = root.clone();
        handles.push(std::thread::spawn(move || {
            let mut project = Project::load(&root).unwrap();
            let executable = root.join(format!("demo-{index}"));
            let result = project.build(Some(executable.clone()), &local_options(&root));
            assert!(!result.has_errors(), "{:?}", result.diagnostics);
            assert_eq!(run(&executable), "42\n");
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn server_backed_cache_hit_after_local_cache_is_cleared() {
    let root = tempfile::tempdir().unwrap();
    let mut config = saq_server::ServerConfig::default();
    config.bind = "127.0.0.1:0".into();
    config.root = root.path().join("server").to_string_lossy().to_string();
    let server = saq_server::Server::bind(config).unwrap();
    let addr = server.addr;
    let handle = server.serve().unwrap();

    let project_dir = make_project();
    let project_root = project_dir.path();
    let mut options = local_options(project_root);
    options.server = Some(format!("http://{addr}"));
    let mut project = Project::load(project_root).unwrap();
    let executable = project_root.join("demo");
    let first = project.build(Some(executable.clone()), &options);
    assert!(!first.has_errors(), "{:?}", first.diagnostics);
    assert_eq!(first.remote_hits, 0);
    assert_eq!(run(&executable), "42\n");

    fs::remove_dir_all(project_root.join(".saq")).unwrap();
    let mut project = Project::load(project_root).unwrap();
    let second = project.build(Some(executable.clone()), &options);
    assert!(!second.has_errors(), "{:?}", second.diagnostics);
    assert_eq!(second.compiled, 0);
    assert_eq!(second.remote_hits, 2);
    assert_eq!(run(&executable), "42\n");
    handle.stop();
}

#[test]
fn many_module_chain_builds_and_runs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "chain"
entry = "src/m0.saq"
"#,
    );
    let count = 20;
    for index in 0..count {
        let name = format!("chain.m{index}");
        if index + 1 < count {
            write(
                &root.join(format!("src/m{index}.saq")),
                &format!(
                    "module {name};\nimport chain.m{};\nexport fn value() -> i64 effect pure {{ return chain.m{}.value(); }}\n",
                    index + 1,
                    index + 1
                ),
            );
        } else {
            write(
                &root.join(format!("src/m{index}.saq")),
                &format!("module {name};\nexport fn value() -> i64 effect pure {{ return 7; }}\n"),
            );
        }
    }
    write(
        &root.join("src/m0.saq"),
        "module chain.m0;\nimport chain.m1;\nexport fn main() -> i64 { print(chain.m1.value()); print(\"\\n\"); return 0; }\n",
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("chain");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "7\n");
}

#[test]
fn cross_module_async_state_machine_links_and_runs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "asyncproj"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/tasks.saq"),
        r#"module lib.tasks;
export async fn compute(value: i64) -> i64 effect pure {
    await yield_now();
    return value + 1;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module main;
import lib.tasks;
export async fn main() -> i64 {
    let value = await lib.tasks.compute(41);
    print(value);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("asyncproj");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");
    let ir = std::fs::read_to_string(
        result
            .modules
            .iter()
            .find(|module| module.module == "lib.tasks")
            .map(|module| {
                root.join(".saq")
                    .join("cache")
                    .join("modules")
                    .join(&module.action_key)
                    .join("module.ll")
            })
            .unwrap(),
    )
    .unwrap_or_default();
    assert!(
        ir.contains(".poll(ptr %task)"),
        "missing poll state machine"
    );
    assert!(
        !ir.contains("saq_task_spawn"),
        "stackful spawn leaked into IR"
    );
}

#[test]
fn cross_module_generic_dictionary_abi_links_and_runs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "genericproj"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/generic.saq"),
        r#"module lib.generic;
export trait Scale {
    fn scale(self: &Self, factor: i64) -> i64;
}
export struct Point { x: i64; }
impl Scale for Point {
    fn scale(self: &Point, factor: i64) -> i64 effect pure {
        return self.x * factor;
    }
}
export fn identity<T>(value: T) -> T effect pure {
    return value;
}
export fn apply<T: Scale>(value: T, factor: i64) -> i64 effect pure {
    return value.scale(factor);
}
export fn identity_contract<T>(value: T) -> T effect pure
    contract {
        ensures true;
    }
{
    return value;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module main;
import lib.generic;
export fn main() -> i64 {
    let point = lib.generic.Point { x: 6 };
    print(lib.generic.apply(point, 7));
    print("\n");
    print(lib.generic.identity<string>("opaque"));
    print("\n");
    let other = lib.generic.Point { x: 9 };
    let copy = lib.generic.identity<lib.generic.Point>(other);
    print(copy.x);
    print("\n");
    print(lib.generic.identity_contract<string>("fallback"));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("genericproj");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\nopaque\n9\nfallback\n");

    let lib_ir = std::fs::read_to_string(
        result
            .modules
            .iter()
            .find(|module| module.module == "lib.generic")
            .map(|module| {
                root.join(".saq")
                    .join("cache")
                    .join("modules")
                    .join(&module.action_key)
                    .join("module.ll")
            })
            .unwrap(),
    )
    .unwrap_or_default();
    assert!(
        lib_ir.contains("define void @saq_erased_"),
        "missing erased generic definition:\n{lib_ir}"
    );
    assert!(
        lib_ir.contains("call i64 (ptr, i64)"),
        "dictionary method call was not indirect:\n{lib_ir}"
    );

    let main_ir = std::fs::read_to_string(
        result
            .modules
            .iter()
            .find(|module| module.module == "main")
            .map(|module| {
                root.join(".saq")
                    .join("cache")
                    .join("modules")
                    .join(&module.action_key)
                    .join("module.ll")
            })
            .unwrap(),
    )
    .unwrap_or_default();
    assert!(
        main_ir.contains("@.saq_dict_") && main_ir.contains("call void @saq_erased_"),
        "cross-module call did not use the dictionary ABI:\n{main_ir}"
    );
    assert!(
        !main_ir.contains("define void @saq_erased_"),
        "caller duplicated the erased definition:\n{main_ir}"
    );
    assert!(
        !main_ir.contains("define i64 @saq_f_c38d51fe3d8fb8ee"),
        "identity was monomorphized instead of using the dictionary ABI:\n{main_ir}"
    );

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_generic.json")).unwrap();
    assert!(interface.contains("\"erased_compatible\": true"));
    assert!(interface.contains("\"erased_symbol\": \"saq_erased_"));
    assert!(interface.contains("\"method:T:Scale::scale\""));
    assert!(
        interface.contains("\"name\": \"identity_contract\"")
            && interface.contains("\"erased_compatible\": false"),
        "contract generic should fall back to monomorphization:\n{interface}"
    );
}
