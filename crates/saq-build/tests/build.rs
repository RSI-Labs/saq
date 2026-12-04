use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use saq_build::registry::{hex_encode, PackageBundle};
use saq_build::server_client::ServerClient;
use saq_build::{BuildOptions, Project};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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

fn run_with_env(path: &Path, key: &str, value: &str) -> String {
    let output = Command::new(path).env(key, value).output().unwrap();
    assert!(output.status.success(), "{:?}", output);
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn local_options(root: &Path) -> BuildOptions {
    let mut options = BuildOptions::for_project(root);
    options.cache_dir = root.join(".saq/cache");
    options
}

fn run(path: &Path) -> String {
    let output = Command::new(path).output().unwrap();
    assert!(output.status.success(), "{:?}", output);
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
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
fn client_reports_removed_module_dependencies() {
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
    let first = project.build(Some(project_root.join("demo")), &options);
    assert!(!first.has_errors(), "{:?}", first.diagnostics);

    let client = ServerClient::new(format!("http://{addr}"));
    let references = client.references().unwrap();
    let clients = references["clients"].as_object().unwrap();
    let (client_id, info) = clients.iter().next().expect("registered client");
    let dependencies = info["dependencies"].as_object().unwrap();
    assert!(dependencies.contains_key("app.main"), "{dependencies:?}");
    assert!(dependencies.contains_key("app.math"), "{dependencies:?}");

    fs::remove_file(project_root.join("src/math.saq")).unwrap();
    write(
        &project_root.join("src/main.saq"),
        "module app.main;\nexport fn main() -> i64 { print(42); print(\"\\n\"); return 0; }\n",
    );
    let mut project = Project::load(project_root).unwrap();
    let second = project.build(Some(project_root.join("demo")), &options);
    assert!(!second.has_errors(), "{:?}", second.diagnostics);

    let references = client.references().unwrap();
    let dependencies = references["clients"][client_id.as_str()]["dependencies"]
        .as_object()
        .unwrap();
    assert!(dependencies.contains_key("app.main"), "{dependencies:?}");
    assert!(
        !dependencies.contains_key("app.math"),
        "stale dependency survived: {dependencies:?}"
    );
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
fn parallel_gc_markers_and_concurrent_mutator_stress() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "parallelgc"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
export fn main() -> i64 {
    print(gc_markers());
    print("\n");
    print(gc_parallel_collections() > 0);
    print("\n");
    {
        let stable: Gc<i64> = gc_new(42i64);
        let moves_before = gc_moves();
        print(gc_stress(4i64, 500i64) > 0);
        print("\n");
        print(*gc_get(&stable));
        print("\n");
        print(gc_moves() > moves_before);
        print("\n");
        print(gc_parallel_collections() > 0);
        print("\n");
    }
    print(gc_collect() >= 0);
    print("\n");
    print(gc_live());
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("parallelgc");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(
        run_with_env(&executable, "SAQ_GC_MARKERS", "4"),
        "4\nfalse\ntrue\n42\ntrue\ntrue\ntrue\n0\n"
    );
    assert_eq!(
        run_with_env(&executable, "SAQ_GC_MARKERS", "1"),
        "1\nfalse\ntrue\n42\ntrue\nfalse\ntrue\n0\n"
    );

    let ir = result
        .modules
        .iter()
        .find(|module| module.module == "app.main")
        .map(|module| {
            root.join(".saq")
                .join("cache")
                .join("modules")
                .join(&module.action_key)
                .join("module.ll")
        })
        .map(|path| std::fs::read_to_string(path).unwrap_or_default())
        .unwrap_or_default();
    assert!(
        ir.contains("@saq_gc_stress") && ir.contains("@saq_gc_parallel_collections"),
        "parallel GC entry points missing from generated IR:\n{ir}"
    );
}

#[test]
fn non_contiguous_trait_upcast_remaps_vtable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "upcast"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
trait Base { fn base(self: &Self) -> i64; }
trait Child: Base { fn child(self: &Self) -> i64; }
trait Extra { fn extra(self: &Self) -> i64; }
struct Sample { value: i64; }
impl Base for Sample {
    fn base(self: &Sample) -> i64 effect pure { return self.value; }
}
impl Child for Sample {
    fn child(self: &Sample) -> i64 effect pure { return self.value + 1; }
}
impl Extra for Sample {
    fn extra(self: &Sample) -> i64 effect pure { return self.value + 2; }
}
export fn main() -> i64 {
    let sample = Sample { value: 40 };
    let source: dyn Child + Extra = cast<dyn Child + Extra>(&sample);
    let target: dyn Extra + Child = cast<dyn Extra + Child>(source);
    print(target.extra());
    print("\n");
    print(target.child());
    print("\n");
    print(target.base());
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("upcast");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n41\n40\n");

    let ir = result
        .modules
        .iter()
        .find(|module| module.module == "app.main")
        .map(|module| {
            root.join(".saq")
                .join("cache")
                .join("modules")
                .join(&module.action_key)
                .join("module.ll")
        })
        .map(|path| std::fs::read_to_string(path).unwrap_or_default())
        .unwrap_or_default();
    assert!(
        ir.contains("@.saq_vtable_map_") && ir.contains("@saq_vtable_remap"),
        "non-contiguous upcast did not generate a vtable remap adapter:\n{ir}"
    );
}

#[test]
fn cross_module_partial_hkt_and_supertrait_kinds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "hktpartial"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.hktpartial;
export struct Box<T> { value: T; }
export struct Pair<A, B> { first: A, second: B; }
export trait Nested {
    type Apply<F<_>, G<_>>;
}
export struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
export fn passthrough<T: Nested, F<_>, G<_>>(
    value: T.Apply<F, G>,
) -> T.Apply<F, G> effect pure {
    return value;
}
export trait Parent { type Apply<F<_>>; }
export trait Child: Parent {}
export struct ChildIdentity {}
impl Parent for ChildIdentity {
    type Apply<F<_>> = F<i64>;
}
impl Child for ChildIdentity {}
export fn child_apply<T: Child>(value: T.Apply<Box>) -> i64 effect pure {
    return 0;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.hktpartial;
export fn main() -> i64 {
    let value = lib.hktpartial.Pair {
        first: 5i64,
        second: lib.hktpartial.Box { value: 7i64 }
    };
    let passed = lib.hktpartial.passthrough<lib.hktpartial.Identity, lib.hktpartial.Pair<i64>, lib.hktpartial.Box>(value);
    print(passed.first);
    print("\n");
    print(passed.second.value);
    print("\n");
    print(lib.hktpartial.child_apply<lib.hktpartial.ChildIdentity>(
        lib.hktpartial.Box { value: 3i64 }
    ));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("hktpartial");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "5\n7\n0\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_hktpartial.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let parent = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Parent")
        .expect("Parent interface");
    assert_eq!(
        parent["associated_type_constructors"],
        serde_json::json!([["Apply", [["F", 1]]]])
    );
    let child = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Child")
        .expect("Child interface");
    assert_eq!(child["supertraits"], serde_json::json!(["Parent"]));
}

#[test]
fn cross_module_higher_rank_hkt_projections() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "hkthigherrank"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.hkthigher;
export struct Box<T> { value: T; }
export trait Nested {
    type Apply<F<_>, G<_>>;
    fn make(self: &Self) -> Self.Apply<Box, Box>;
}
export struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
    fn make(self: &Identity) -> Box<Box<i64>> effect pure {
        return Box { value: Box { value: 9 } };
    }
}
export fn use_it<T: Nested>(value: &T) -> T.Apply<Box, Box> effect pure {
    return value.make();
}
export fn passthrough<T: Nested, F<_>, G<_>>(
    value: T.Apply<F, G>,
) -> T.Apply<F, G> effect pure {
    return value;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.hkthigher;
export fn main() -> i64 {
    let identity = lib.hkthigher.Identity {};
    let boxed = lib.hkthigher.use_it(&identity);
    print(boxed.value.value);
    print("\n");
    let direct = lib.hkthigher.Box {
        value: lib.hkthigher.Box { value: 11i64 }
    };
    let passed = lib.hkthigher.passthrough<lib.hkthigher.Identity, lib.hkthigher.Box, lib.hkthigher.Box>(direct);
    print(passed.value.value);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("hkthigherrank");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "9\n11\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_hkthigher.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let nested = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Nested")
        .expect("Nested interface");
    assert_eq!(
        nested["associated_type_constructors"],
        serde_json::json!([["Apply", [["F", 1], ["G", 1]]]])
    );
    let passthrough = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "passthrough")
        .expect("passthrough interface");
    assert_eq!(
        passthrough["generics"],
        serde_json::json!(["T", "F<_>", "G<_>"])
    );
    assert_eq!(
        passthrough["trait_bounds"],
        serde_json::json!([["T", [], "Nested"]])
    );
    assert_eq!(passthrough["params"], serde_json::json!(["T.Apply<F, G>"]));
    assert_eq!(passthrough["ret"], "T.Apply<F, G>");
}

#[test]
fn cross_module_associated_type_constructors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "hktassociated"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.hktassoc;
export struct Box<T> { value: T; }
export trait Nested {
    type Apply<F<_>, G<_>>;
    fn make(self: &Self) -> Self.Apply<Box, Box>;
}
export struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
    fn make(self: &Identity) -> Box<Box<i64>> effect pure {
        return Box { value: Box { value: 9 } };
    }
}
export fn use_it<T: Nested>(value: &T) -> T.Apply<Box, Box> effect pure {
    return value.make();
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.hktassoc;
export fn main() -> i64 {
    let identity = lib.hktassoc.Identity {};
    let boxed = lib.hktassoc.use_it(&identity);
    print(boxed.value.value);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("hktassociated");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "9\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_hktassoc.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let nested = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Nested")
        .expect("Nested interface");
    assert_eq!(
        nested["associated_type_constructors"],
        serde_json::json!([["Apply", [["F", 1], ["G", 1]]]])
    );
    let use_it = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "use_it")
        .expect("use_it interface");
    assert_eq!(use_it["ret"], "T.Apply<Box, Box>");
}

#[test]
fn cross_module_higher_kinded_type_constructors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "hktproj"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.hkt;
export struct Box<T> { value: T; }
export trait Mapper<F<_>> {
    fn map_i64(self: &Self, value: F<i64>) -> F<i64>;
}
export struct Identity {}
impl Mapper<Box> for Identity {
    fn map_i64(self: &Identity, value: Box<i64>) -> Box<i64> effect pure {
        return value;
    }
}
export fn pass<F<_>, T>(value: F<T>) -> F<T> effect pure {
    return value;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.hkt;
export fn main() -> i64 {
    let boxed = lib.hkt.pass<lib.hkt.Box, i64>(lib.hkt.Box { value: 9i64 });
    print(boxed.value);
    print("\n");
    let identity = lib.hkt.Identity {};
    let mapped = identity.map_i64(lib.hkt.Box { value: 8i64 });
    print(mapped.value);
    print("\n");
    let dynamic: dyn lib.hkt.Mapper<lib.hkt.Box> =
        cast<dyn lib.hkt.Mapper<lib.hkt.Box>>(&identity);
    let dynamic_boxed = dynamic.map_i64(lib.hkt.Box { value: 6i64 });
    print(dynamic_boxed.value);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("hktproj");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "9\n8\n6\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_hkt.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let pass = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "pass")
        .expect("pass interface");
    assert_eq!(pass["constructor_params"], serde_json::json!([["F", 1]]));
    assert_eq!(pass["generics"], serde_json::json!(["F<_>", "T"]));
    let mapper = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Mapper")
        .expect("Mapper interface");
    assert_eq!(mapper["generics"], serde_json::json!(["F<_>"]));
    assert_eq!(mapper["constructor_params"], serde_json::json!([["F", 1]]));
}

#[test]
fn cross_module_elided_and_higher_ranked_lifetimes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "lifetimeelided"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.elided;
export fn borrow<'a>(value: &'a i64) -> &'a i64 effect pure {
    return value;
}
export fn identity_hr<'a>(value: &'a i64) -> &'a i64 effect pure {
    return value;
}
export fn apply_hr(callback: for<'a> fn(&'a i64) -> &'a i64, value: &i64) -> i64 effect pure {
    return *callback(value);
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.elided;
fn use_it(value: &i64) -> i64 {
    let reference = lib.elided.borrow(value);
    let higher = lib.elided.apply_hr(lib.elided.identity_hr, value);
    return *reference + higher;
}
export fn main() -> i64 {
    let value: i64 = 21;
    print(use_it(&value));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("lifetimeelided");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_elided.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let borrow = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "borrow")
        .expect("borrow interface");
    assert_eq!(borrow["return_lifetimes"], serde_json::json!(["'a"]));
    assert_eq!(
        borrow["return_from_params"],
        serde_json::json!([["'a", [0]]])
    );
    let apply_hr = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "apply_hr")
        .expect("apply_hr interface");
    assert_eq!(
        apply_hr["higher_ranked_params"],
        serde_json::json!([[0, 1]])
    );
}

#[test]
fn cross_module_compound_predicate_return_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "compoundpredicate"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.compound;
export fn pick_and(
    flag: bool,
    other: bool,
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    if flag && other {
        return first;
    }
    return second;
}
export fn pick_int(
    count: i64,
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
export fn pick_compound(
    count: i64,
    flag: bool,
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    if count >= 10 && flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.compound;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let a = lib.compound.pick_int(1, &mut first, &mut second);
    *a = 40;
    second = 42;
    print(second);
    print("\n");
    print(*a);
    print("\n");
    let b = lib.compound.pick_int(0, &mut first, &mut second);
    *b = 41;
    first = 43;
    print(first);
    print("\n");
    print(*b);
    print("\n");
    let c = lib.compound.pick_and(true, true, &mut first, &mut second);
    *c = 44;
    second = 45;
    print(second);
    print("\n");
    print(*c);
    print("\n");
    let d = lib.compound.pick_compound(10, true, &mut first, &mut second);
    *d = 46;
    second = 47;
    print(second);
    print("\n");
    print(*d);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("compoundpredicate");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n40\n43\n41\n45\n44\n47\n46\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_compound.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let function = |name: &str| {
        interface["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|function| function["name"] == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("pick_and")["conditional_return_from_params"],
        serde_json::json!([{
            "lifetime": "_",
            "predicate": {
                "kind": "and",
                "left": {"kind": "bool_param", "index": 0},
                "right": {"kind": "bool_param", "index": 1}
            },
            "when_true": [2],
            "when_false": [3]
        }])
    );
    assert_eq!(
        function("pick_int")["conditional_return_from_params"],
        serde_json::json!([{
            "lifetime": "_",
            "predicate": {"kind": "compare", "index": 0, "op": "gt", "value": 0},
            "when_true": [1],
            "when_false": [2]
        }])
    );
    assert_eq!(
        function("pick_compound")["conditional_return_from_params"],
        serde_json::json!([{
            "lifetime": "_",
            "predicate": {
                "kind": "and",
                "left": {"kind": "compare", "index": 0, "op": "ge", "value": 10},
                "right": {"kind": "bool_param", "index": 1}
            },
            "when_true": [2],
            "when_false": [3]
        }])
    );
}

#[test]
fn cross_module_predicate_sensitive_return_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "predicatelifetime"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.pred;
export fn pick(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn chosen(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut selected = first;
    if flag {
        selected = second;
    }
    return selected;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.pred;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let a = lib.pred.pick(true, &mut first, &mut second);
    *a = 40;
    second = 42;
    print(second);
    print("\n");
    print(*a);
    print("\n");
    let b = lib.pred.pick(false, &mut first, &mut second);
    *b = 41;
    first = 43;
    print(first);
    print("\n");
    print(*b);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("predicatelifetime");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n40\n43\n41\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_pred.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let pick = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "pick")
        .expect("pick interface");
    assert_eq!(
        pick["return_from_params"],
        serde_json::json!([["_", [1, 2]]])
    );
    assert_eq!(
        pick["conditional_return_from_params"],
        serde_json::json!([{
            "lifetime": "_",
            "predicate": {"kind": "bool_param", "index": 0},
            "when_true": [1],
            "when_false": [2]
        }])
    );
    let chosen = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "chosen")
        .expect("chosen interface");
    assert_eq!(
        chosen["conditional_return_from_params"],
        serde_json::json!([{
            "lifetime": "_",
            "predicate": {"kind": "bool_param", "index": 0},
            "when_true": [2],
            "when_false": [1]
        }])
    );
}

#[test]
fn cross_module_field_and_condition_sensitive_return_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "fieldlifetime"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.fields;
export struct Pair { left: &i64, right: &i64 }
export struct PairMut<'a> { left: &'a mut i64, right: &'a mut i64 }
export struct Inner { value: &i64 }
export struct Outer { inner: Inner }
export fn left_of_pair(left: &i64, right: &i64) -> &i64 effect pure {
    let pair = Pair { left: left, right: right };
    return pair.left;
}
export fn updated_pair(left: &i64, right: &i64) -> &i64 effect pure {
    let mut pair = Pair { left: left, right: right };
    pair.left = right;
    return pair.left;
}
export fn updated_pair_mut(first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut pair = PairMut { left: first, right: second };
    pair.left = second;
    return pair.left;
}
export fn nested_second(first: &i64, second: &i64) -> &i64 effect pure {
    let outer = Outer { inner: Inner { value: second } };
    return outer.inner.value;
}
export fn true_branch(first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut selected = first;
    if true {
        selected = second;
    }
    return selected;
}
export fn folded_condition(first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut selected = first;
    if 1 < 2 {
        selected = second;
    }
    return selected;
}
export fn flag_branch(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    let mut selected = first;
    if flag {
        selected = second;
    }
    return selected;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.fields;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.fields.updated_pair_mut(&mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    let selected2 = lib.fields.true_branch(&mut first, &mut second);
    *selected2 = 41;
    first = 43;
    print(first);
    print("\n");
    print(*selected2);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("fieldlifetime");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n40\n43\n41\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_fields.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let function = |name: &str| {
        interface["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|function| function["name"] == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("left_of_pair")["return_from_params"],
        serde_json::json!([["_", [0]]])
    );
    assert_eq!(
        function("updated_pair")["return_from_params"],
        serde_json::json!([["_", [1]]])
    );
    assert_eq!(
        function("updated_pair_mut")["return_from_params"],
        serde_json::json!([["_", [1]]])
    );
    assert_eq!(
        function("nested_second")["return_from_params"],
        serde_json::json!([["_", [1]]])
    );
    assert_eq!(
        function("true_branch")["return_from_params"],
        serde_json::json!([["_", [1]]])
    );
    assert_eq!(
        function("folded_condition")["return_from_params"],
        serde_json::json!([["_", [1]]])
    );
    assert_eq!(
        function("flag_branch")["return_from_params"],
        serde_json::json!([["_", [1, 2]]])
    );
}

#[test]
fn cross_module_projected_bool_predicates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "projectedbool"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.projectedbool;
export trait Flagged {
    type Output;
    fn ready(self: &Self, flag: bool) -> Self.Output;
}
export struct Widget {}
impl Flagged for Widget {
    type Output = bool;
    fn ready(self: &Widget, flag: bool) -> bool effect pure {
        return flag;
    }
}
export fn is_ready<T: Flagged>(value: &T, flag: bool) -> T.Output effect pure {
    return value.ready(flag);
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.projectedbool;
fn use_it(flag: bool) -> i64 {
    let widget = lib.projectedbool.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.projectedbool.is_ready(&widget, flag) {
        let selected = lib.projectedbool.choose(flag, &mut first, &mut second);
        *selected = 84;
        second = 85;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(use_it(true));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("projectedbool");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "85\n84\n0\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_projectedbool.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let is_ready = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "is_ready")
        .expect("is_ready interface");
    assert_eq!(is_ready["ret"], "T.Output");
    assert_eq!(
        is_ready["return_predicate"],
        serde_json::json!({"kind": "bool_param", "index": 1})
    );
}

#[test]
fn cross_module_associated_predicate_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "assocpred"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.assocpred;
export trait Judge {
    type Input;
    fn positive(self: &Self, value: Self.Input) -> bool;
}
export struct JudgeI64 {}
impl Judge for JudgeI64 {
    type Input = i64;
    fn positive(self: &JudgeI64, value: i64) -> bool effect pure {
        return value > 0;
    }
}
export fn judge<T: Judge>(value: &T, input: T.Input) -> bool effect pure {
    return value.positive(input);
}
export trait Flagged {
    type Output;
    fn ready(self: &Self, flag: bool) -> Self.Output;
}
export struct Widget {}
impl Flagged for Widget {
    type Output = bool;
    fn ready(self: &Widget, flag: bool) -> bool effect pure {
        return flag;
    }
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.assocpred;
fn use_judge(input: i64) -> i64 {
    let judge = lib.assocpred.JudgeI64 {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.assocpred.judge<lib.assocpred.JudgeI64>(&judge, input) {
        let selected = lib.assocpred.choose(input > 0, &mut first, &mut second);
        *selected = 80;
        second = 81;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_flagged(flag: bool) -> i64 {
    let widget = lib.assocpred.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if widget.ready(flag) {
        let selected = lib.assocpred.choose(flag, &mut first, &mut second);
        *selected = 82;
        second = 83;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(use_judge(1));
    print("\n");
    print(use_flagged(true));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("assocpred");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "81\n80\n0\n83\n82\n0\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_assocpred.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let judge_trait = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Judge")
        .expect("Judge interface");
    assert_eq!(
        judge_trait["method_predicates"],
        serde_json::json!([["positive", {"kind": "compare", "index": 1, "op": "gt", "value": 0}]])
    );
    let flagged = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Flagged")
        .expect("Flagged interface");
    assert_eq!(
        flagged["method_predicates"],
        serde_json::json!([["ready", {"kind": "bool_param", "index": 1}]])
    );
    let judge_fn = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "judge")
        .expect("judge interface");
    assert_eq!(
        judge_fn["return_predicate"],
        serde_json::json!({"kind": "compare", "index": 1, "op": "gt", "value": 0})
    );
}

#[test]
fn cross_module_relational_fixed_point() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "relationalfp"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.relfp;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.relfp;
fn run(bound: i64) -> i64 {
    let mut i: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i <= bound {
        while i < bound {
            i = i + 1;
        }
        let selected = lib.relfp.choose(i == bound, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(3));
    print("\n");
    print(run(0));
    print("\n");
    print(run(-1));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("relationalfp");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n0\n");
}

#[test]
fn cross_module_non_affine_step_fixed_point() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "stepfp"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.stepfp;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.stepfp;
fn run(bound: i64, step: i64) -> i64 {
    let mut i: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if step >= 1 && step <= 1 && i <= bound {
        while i < bound {
            i = i + step;
        }
        let selected = lib.stepfp.choose(i == bound, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(3, 1));
    print("\n");
    print(run(0, 1));
    print("\n");
    print(run(3, 2));
    print("\n");
    print(run(-1, 1));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("stepfp");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n0\n0\n");
}

#[test]
fn cross_module_symbolic_step_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "symbolicstep"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.symstep;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.symstep;
fn run(bound: i64, step: i64) -> i64 {
    let mut i: i64 = 10;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if step >= 1 && i <= bound {
        while i < bound {
            i = i + step;
        }
        let selected = lib.symstep.choose(i >= 10, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(10, 3));
    print("\n");
    print(run(13, 2));
    print("\n");
    print(run(9, 1));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("symbolicstep");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n0\n");
}

#[test]
fn cross_module_difference_bound_invariants() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "diffbounds"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.diffbounds;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.diffbounds;
fn run(bound: i64) -> i64 {
    let mut i: i64 = 0;
    let mut j: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i - j <= 5 && i <= bound {
        while i < bound {
            i = i + 1;
            j = j + 1;
        }
        let selected = lib.diffbounds.choose(i - j <= 5, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(3));
    print("\n");
    print(run(0));
    print("\n");
    print(run(-1));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("diffbounds");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n0\n");
}

#[test]
fn cross_module_three_local_difference_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "diffmatrix"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.diffmatrix;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.diffmatrix;
fn run(a: i64, b: i64, c: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i <= j && j <= k {
        while i < bound {
            i = i + 1;
            j = j + 1;
            k = k + 1;
        }
        let selected = lib.diffmatrix.choose(i <= k, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(0, 0, 0, 3));
    print("\n");
    print(run(0, 0, 0, 0));
    print("\n");
    print(run(2, 1, 0, 3));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("diffmatrix");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n0\n");
}

#[test]
fn cross_module_symbolic_offset_difference_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "symbolicoffset"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.symbolicoffset;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.symbolicoffset;
fn run(a: i64, b: i64, c: i64, d: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let mut l: i64 = d;
    let offset: i64 = 5;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i - j <= offset && j - k <= offset && k - l <= offset {
        while i < bound {
            i = i + 1;
            j = j + 1;
            k = k + 1;
            l = l + 1;
        }
        let selected = lib.symbolicoffset.choose(i - l <= 15, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(0, 0, 0, 0, 3));
    print("\n");
    print(run(0, 0, 0, 0, 0));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("symbolicoffset");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n");
}

#[test]
fn cross_module_parameterized_offset_five_local_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "paramoffset"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.paramoffset;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.paramoffset;
fn run(a: i64, b: i64, c: i64, d: i64, e: i64, offset: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let mut l: i64 = d;
    let mut m: i64 = e;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if offset <= 5 && i - j <= offset && j - k <= offset && k - l <= offset && l - m <= offset {
        while i < bound {
            i = i + 1;
            j = j + 1;
            k = k + 1;
            l = l + 1;
            m = m + 1;
        }
        let selected = lib.paramoffset.choose(i - m <= 20, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(0, 0, 0, 0, 0, 5, 3));
    print("\n");
    print(run(0, 0, 0, 0, 0, 5, 0));
    print("\n");
    print(run(0, 0, 0, 0, 0, 6, 3));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("paramoffset");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n0\n");
}

#[test]
fn cross_module_six_local_diff2_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "diff2matrix"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.diff2matrix;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.diff2matrix;
fn run(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let mut l: i64 = d;
    let mut m: i64 = e;
    let mut n: i64 = f;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if i - j <= 3 && j - k <= 3 && k - l <= 3 && l - m <= 3 && m - n <= 3 && i - j <= k - l {
        while i < bound {
            i = i + 1;
            j = j + 1;
            k = k + 1;
            l = l + 1;
            m = m + 1;
            n = n + 1;
        }
        let selected = lib.diff2matrix.choose(i - j <= k - l && i - n <= 15, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(0, 0, 0, 0, 0, 0, 3));
    print("\n");
    print(run(0, 0, 0, 0, 0, 0, 0));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("diff2matrix");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n");
}

#[test]
fn cross_module_affine_loop_invariants() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "affineinv"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.affineinv;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.affineinv;
fn run(a: i64, b: i64, c: i64, bound: i64) -> i64 {
    let mut i: i64 = a;
    let mut j: i64 = b;
    let mut k: i64 = c;
    let coeff: i64 = 2;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if coeff * i - 3 * j + k <= 4 {
        while i < bound {
            i = i + 3;
            j = j + 2;
        }
        let selected = lib.affineinv.choose(coeff * i - 3 * j + k <= 4, &mut first, &mut second);
        *selected = 90;
        second = 91;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(0, 0, 0, 6));
    print("\n");
    print(run(0, 0, 0, 0));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("affineinv");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "91\n90\n0\n91\n90\n0\n");
}

#[test]
fn cross_module_relational_loop_facts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "relationalloop"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.relloop;
export fn at_least(left: i64, right: i64) -> bool effect pure {
    return left >= right;
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.relloop;
fn run(start: i64, bound: i64) -> i64 {
    let mut i = start;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while i < bound {
        i = i + 1;
    }
    let selected = lib.relloop.choose(i >= bound, &mut first, &mut second);
    *selected = 70;
    second = 71;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    if lib.relloop.at_least(i, bound) {
        let selected2 = lib.relloop.choose(i >= bound, &mut first, &mut second);
        *selected2 = 72;
        second = 73;
        print(second);
        print("\n");
        print(*selected2);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(run(0, 3));
    print("\n");
    print(run(5, 3));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("relationalloop");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "71\n70\n73\n72\n0\n71\n70\n73\n72\n0\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_relloop.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let at_least = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "at_least")
        .expect("at_least interface");
    assert_eq!(
        at_least["return_predicate"],
        serde_json::json!({
            "kind": "compare_params",
            "left": 0,
            "right": 1,
            "op": "ge"
        })
    );
}

#[test]
fn cross_module_partial_constructor_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "partialparam"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.partialparam;
export struct Box<T> { value: T; }
export struct Pair<A, B> { first: A, second: B; }
export trait Nested {
    type Apply<F<_>, G<_>>;
}
export struct Identity {}
impl Nested for Identity {
    type Apply<F<_>, G<_>> = F<G<i64>>;
}
export fn passthrough<T: Nested, F<_, _>, G<_>>(
    value: T.Apply<F<i64>, G>,
) -> T.Apply<F<i64>, G> effect pure {
    return value;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.partialparam;
export fn main() -> i64 {
    let value = lib.partialparam.Pair {
        first: 5i64,
        second: lib.partialparam.Box { value: 7i64 }
    };
    let passed = lib.partialparam.passthrough<lib.partialparam.Identity, lib.partialparam.Pair, lib.partialparam.Box>(value);
    print(passed.first);
    print("\n");
    print(passed.second.value);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("partialparam");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "5\n7\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_partialparam.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let passthrough = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "passthrough")
        .expect("passthrough interface");
    assert_eq!(
        passthrough["generics"],
        serde_json::json!(["T", "F<_, _>", "G<_>"])
    );
    assert_eq!(
        passthrough["constructor_params"],
        serde_json::json!([["F", 2], ["G", 1]])
    );
    assert_eq!(
        passthrough["params"],
        serde_json::json!(["T.Apply<F<i64>, G>"])
    );
    assert_eq!(passthrough["ret"], "T.Apply<F<i64>, G>");
}

#[test]
fn cross_module_numeric_loop_fixed_point() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "numericloop"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.numericloop;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.numericloop;
fn use_it() -> i64 {
    let mut i: i64 = 0;
    let mut ready = false;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while i < 3 {
        i = i + 1;
        if i == 3 {
            ready = true;
        }
    }
    let selected = lib.numericloop.choose(ready, &mut first, &mut second);
    *selected = 60;
    second = 61;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    let mut count: i64 = 0;
    while count < 4 {
        count = count + 1;
    }
    let selected2 = lib.numericloop.choose(count == 4, &mut first, &mut second);
    *selected2 = 62;
    second = 63;
    print(second);
    print("\n");
    print(*selected2);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    print(use_it());
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("numericloop");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "61\n60\n63\n62\n0\n");
}

#[test]
fn cross_module_generic_trait_and_iteration_predicates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "generictrait"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.generictrait;
export trait Check {
    fn ready(self: &Self, flag: bool) -> bool;
}
export struct Widget {}
impl Check for Widget {
    fn ready(self: &Widget, flag: bool) -> bool effect pure {
        return flag;
    }
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.generictrait;
fn generic_use<T: lib.generictrait.Check>(value: &T, flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if value.ready(flag) {
        let selected = lib.generictrait.choose(flag, &mut first, &mut second);
        *selected = 50;
        second = 51;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_iterations() -> i64 {
    let mut ready = false;
    let mut done = false;
    let mut iterations: i64 = 0;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while !done {
        ready = true;
        iterations = iterations + 1;
        if iterations >= 3 {
            done = true;
        }
    }
    let selected = lib.generictrait.choose(ready, &mut first, &mut second);
    *selected = 52;
    second = 53;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    let widget = lib.generictrait.Widget {};
    print(generic_use(&widget, true));
    print("\n");
    print(use_iterations());
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("generictrait");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "51\n50\n0\n53\n52\n0\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_generictrait.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let check = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Check")
        .expect("Check interface");
    assert_eq!(
        check["method_predicates"],
        serde_json::json!([["ready", {"kind": "bool_param", "index": 1}]])
    );
}

#[test]
fn cross_module_trait_and_invariant_predicates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "traitinvariant"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.traitinv;
export trait Check {
    fn ready(self: &Self, flag: bool) -> bool;
    fn positive(self: &Self, count: i64) -> bool;
}
export struct Widget {}
impl Check for Widget {
    fn ready(self: &Widget, flag: bool) -> bool effect pure {
        return flag;
    }
    fn positive(self: &Widget, count: i64) -> bool effect pure {
        return count > 0;
    }
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn choose_count(count: i64, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.traitinv;
fn use_static(flag: bool, count: i64) -> i64 {
    let widget = lib.traitinv.Widget {};
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if widget.ready(flag) {
        let selected = lib.traitinv.choose(flag, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    if widget.positive(count) {
        let selected = lib.traitinv.choose_count(count, &mut first, &mut second);
        *selected = 44;
        second = 45;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_dynamic(flag: bool) -> i64 {
    let widget = lib.traitinv.Widget {};
    let dynamic: dyn lib.traitinv.Check = cast<dyn lib.traitinv.Check>(&widget);
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if dynamic.ready(flag) {
        let selected = lib.traitinv.choose(flag, &mut first, &mut second);
        *selected = 46;
        second = 47;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_invariant(stop: bool) -> i64 {
    let mut ready = false;
    let mut run = true;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while run {
        ready = true;
        if stop {
            break;
        }
        run = false;
    }
    let selected = lib.traitinv.choose(ready, &mut first, &mut second);
    *selected = 48;
    second = 49;
    print(second);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    print(use_static(true, 1));
    print("\n");
    print(use_dynamic(true));
    print("\n");
    print(use_invariant(true));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("traitinvariant");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(
        run(&executable),
        "42\n40\n45\n44\n0\n47\n46\n0\n49\n48\n0\n"
    );

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_traitinv.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let check = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Check")
        .expect("Check interface");
    assert_eq!(
        check["method_predicates"],
        serde_json::json!([
            ["ready", {"kind": "bool_param", "index": 1}],
            ["positive", {"kind": "compare", "index": 1, "op": "gt", "value": 0}]
        ])
    );
}

#[test]
fn cross_module_multihelper_and_break_loop_predicates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "multihelper"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.multisym;
export fn identity_flag(flag: bool) -> bool effect pure {
    return flag;
}
export fn forward_flag(flag: bool) -> bool effect pure {
    return identity_flag(flag);
}
export fn negate_flag(flag: bool) -> bool effect pure {
    return !flag;
}
export fn forward_not(flag: bool) -> bool effect pure {
    return negate_flag(flag);
}
export fn is_positive(count: i64) -> bool effect pure {
    return count > 0;
}
export fn forward_positive(count: i64) -> bool effect pure {
    return is_positive(count);
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn choose_count(count: i64, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.multisym;
fn use_helper(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.multisym.forward_flag(flag) {
        let selected = lib.multisym.choose(flag, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    if lib.multisym.forward_not(flag) {
        let selected = lib.multisym.choose(flag, &mut first, &mut second);
        *selected = 41;
        first = 43;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_count_helper(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.multisym.forward_positive(count) {
        let selected = lib.multisym.choose_count(count, &mut first, &mut second);
        *selected = 44;
        second = 45;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_loop(flag: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
    }
    let selected = lib.multisym.choose(current, &mut first, &mut second);
    *selected = 46;
    first = 47;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn use_break(flag: bool, stop: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
        if stop {
            break;
        }
    }
    let selected = lib.multisym.choose(current, &mut first, &mut second);
    *selected = 48;
    first = 49;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
fn use_continue(flag: bool, stop: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
        if stop {
            continue;
        }
    }
    let selected = lib.multisym.choose(current, &mut first, &mut second);
    *selected = 50;
    first = 51;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    print(use_helper(true));
    print("\n");
    print(use_count_helper(1));
    print("\n");
    print(use_loop(true));
    print("\n");
    print(use_break(true, true));
    print("\n");
    print(use_continue(true, true));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("multihelper");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(
        run(&executable),
        "42\n40\n0\n45\n44\n0\n47\n46\n0\n49\n48\n0\n51\n50\n0\n"
    );

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_multisym.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let function = |name: &str| {
        interface["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|function| function["name"] == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("forward_flag")["return_predicate"],
        serde_json::json!({"kind": "bool_param", "index": 0})
    );
    assert_eq!(
        function("forward_not")["return_predicate"],
        serde_json::json!({
            "kind": "not",
            "expr": {"kind": "bool_param", "index": 0}
        })
    );
    assert_eq!(
        function("forward_positive")["return_predicate"],
        serde_json::json!({"kind": "compare", "index": 0, "op": "gt", "value": 0})
    );
}

#[test]
fn cross_module_helper_and_loop_predicate_reasoning() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "helperpredicate"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.symhelp;
export fn identity_flag(flag: bool) -> bool effect pure {
    return flag;
}
export fn negate_flag(flag: bool) -> bool effect pure {
    return !flag;
}
export fn is_positive(count: i64) -> bool effect pure {
    return count > 0;
}
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn choose_count(count: i64, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.symhelp;
fn use_helper(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.symhelp.identity_flag(flag) {
        let selected = lib.symhelp.choose(flag, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    if lib.symhelp.negate_flag(flag) {
        let selected = lib.symhelp.choose(flag, &mut first, &mut second);
        *selected = 41;
        first = 43;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_count_helper(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if lib.symhelp.is_positive(count) {
        let selected = lib.symhelp.choose_count(count, &mut first, &mut second);
        *selected = 44;
        second = 45;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_loop(flag: bool) -> i64 {
    let mut current = flag;
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    while current {
        current = false;
    }
    let selected = lib.symhelp.choose(current, &mut first, &mut second);
    *selected = 46;
    first = 47;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
export fn main() -> i64 {
    print(use_helper(true));
    print("\n");
    print(use_count_helper(1));
    print("\n");
    print(use_loop(true));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("helperpredicate");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n40\n0\n45\n44\n0\n47\n46\n0\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_symhelp.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let function = |name: &str| {
        interface["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|function| function["name"] == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("identity_flag")["return_predicate"],
        serde_json::json!({"kind": "bool_param", "index": 0})
    );
    assert_eq!(
        function("negate_flag")["return_predicate"],
        serde_json::json!({
            "kind": "not",
            "expr": {"kind": "bool_param", "index": 0}
        })
    );
    assert_eq!(
        function("is_positive")["return_predicate"],
        serde_json::json!({"kind": "compare", "index": 0, "op": "gt", "value": 0})
    );
}

#[test]
fn cross_module_symbolic_predicate_reasoning() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "symbolicpredicate"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.symbolic;
export fn choose(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if flag {
        return first;
    }
    return second;
}
export fn choose_count(count: i64, first: &mut i64, second: &mut i64) -> &mut i64 effect pure {
    if count > 0 {
        return first;
    }
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.symbolic;
fn use_flag(flag: bool) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if flag {
        let selected = lib.symbolic.choose(flag, &mut first, &mut second);
        *selected = 40;
        second = 42;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    } else {
        let selected = lib.symbolic.choose(flag, &mut first, &mut second);
        *selected = 41;
        first = 43;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
fn use_count(count: i64) -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    if count > 0 {
        let selected = lib.symbolic.choose_count(count, &mut first, &mut second);
        *selected = 44;
        second = 45;
        print(second);
        print("\n");
        print(*selected);
        print("\n");
    } else {
        let selected = lib.symbolic.choose_count(count, &mut first, &mut second);
        *selected = 46;
        first = 47;
        print(first);
        print("\n");
        print(*selected);
        print("\n");
    }
    return 0;
}
export fn main() -> i64 {
    print(use_flag(true));
    print("\n");
    print(use_count(1));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("symbolicpredicate");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n40\n0\n45\n44\n0\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_symbolic.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let choose = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "choose")
        .expect("choose interface");
    assert_eq!(
        choose["conditional_return_from_params"],
        serde_json::json!([{
            "lifetime": "_",
            "predicate": {"kind": "bool_param", "index": 0},
            "when_true": [1],
            "when_false": [2]
        }])
    );
    let choose_count = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "choose_count")
        .expect("choose_count interface");
    assert_eq!(
        choose_count["conditional_return_from_params"],
        serde_json::json!([{
            "lifetime": "_",
            "predicate": {"kind": "compare", "index": 0, "op": "gt", "value": 0},
            "when_true": [1],
            "when_false": [2]
        }])
    );
}

#[test]
fn cross_module_path_sensitive_return_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "pathlifetime"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.path;
export fn branch_second(
    flag: bool,
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    let mut selected = first;
    if flag {
        selected = second;
    }
    return selected;
}
export fn loop_second(
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    let mut selected = first;
    let mut index: i64 = 0;
    while index < 1 {
        selected = second;
        index = index + 1;
    }
    return selected;
}
export fn direct_second(
    first: &mut i64,
    second: &mut i64,
) -> &mut i64 effect pure {
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.path;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.path.direct_second(&mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("pathlifetime");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n40\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_path.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let function = |name: &str| {
        interface["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|function| function["name"] == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("branch_second")["return_from_params"],
        serde_json::json!([["_", [1, 2]]])
    );
    assert_eq!(
        function("loop_second")["return_from_params"],
        serde_json::json!([["_", [0, 1]]])
    );
    assert_eq!(
        function("direct_second")["return_from_params"],
        serde_json::json!([["_", [1]]])
    );
}

#[test]
fn cross_module_flow_sensitive_return_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "flowlifetime"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.flow;
export fn first_ref(first: &i64, second: &i64) -> &i64 effect pure {
    return first;
}
export fn second_ref(first: &i64, second: &i64) -> &i64 effect pure {
    return second;
}
export fn forward_second(first: &i64, second: &i64) -> &i64 effect pure {
    return second_ref(first, second);
}
export fn choose<'a>(first: &'a mut i64, second: &'a mut i64) -> &'a mut i64 effect pure {
    return second;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.flow;
export fn main() -> i64 {
    let mut first: i64 = 1;
    let mut second: i64 = 2;
    let selected = lib.flow.choose(&mut first, &mut second);
    *selected = 40;
    first = 42;
    print(first);
    print("\n");
    print(*selected);
    print("\n");
    let left: i64 = 7;
    let right: i64 = 8;
    print(*lib.flow.first_ref(&left, &right));
    print("\n");
    print(*lib.flow.forward_second(&left, &right));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("flowlifetime");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n40\n7\n8\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_flow.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let function = |name: &str| {
        interface["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|function| function["name"] == name)
            .unwrap_or_else(|| panic!("{name} interface"))
    };
    assert_eq!(
        function("first_ref")["return_from_params"],
        serde_json::json!([["_", [0]]])
    );
    assert_eq!(
        function("second_ref")["return_from_params"],
        serde_json::json!([["_", [1]]])
    );
    assert_eq!(
        function("forward_second")["return_from_params"],
        serde_json::json!([["_", [1]]])
    );
    assert_eq!(
        function("choose")["return_from_params"],
        serde_json::json!([["'a", [1]]])
    );
}

#[test]
fn cross_module_trait_method_lifetimes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "methodlifetime"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.methods;
export trait Borrowing {
    fn read(self: &Self) -> &i64;
}
export struct Number { value: i64; }
impl Borrowing for Number {
    fn read(self: &Number) -> &i64 effect pure {
        return &self.value;
    }
}
export fn static_read(value: &Number) -> i64 effect pure {
    return *value.read();
}
export fn dynamic_read(value: dyn Borrowing) -> i64 effect pure {
    return *value.read();
}
export trait Getter<'a> {
    fn get(self: &Self) -> &'a i64;
}
export struct Holder<'a> { value: &'a i64; }
impl<'a> Getter<'a> for Holder<'a> {
    fn get(self: &Holder<'a>) -> &'a i64 effect pure {
        return self.value;
    }
}
export fn explicit_read<'a>(value: &Holder<'a>) -> i64 effect pure {
    return *value.get();
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.methods;
export fn main() -> i64 {
    let number = lib.methods.Number { value: 41 };
    print(lib.methods.static_read(&number));
    print("\n");
    let dynamic: dyn lib.methods.Borrowing =
        cast<dyn lib.methods.Borrowing>(&number);
    print(lib.methods.dynamic_read(dynamic));
    print("\n");
    let value: i64 = 42;
    let holder = lib.methods.Holder { value: &value };
    print(lib.methods.explicit_read(&holder));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("methodlifetime");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "41\n41\n42\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_methods.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let borrowing = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Borrowing")
        .expect("Borrowing interface");
    assert_eq!(
        borrowing["method_lifetimes"],
        serde_json::json!([{
            "name": "read",
            "param_lifetimes": [["_"]],
            "return_lifetimes": ["_"],
            "return_from_params": [["_", [0]]],
            "param_has_reference": [true]
        }])
    );

    let getter = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Getter")
        .expect("Getter interface");
    assert_eq!(
        getter["method_lifetimes"],
        serde_json::json!([{
            "name": "get",
            "trait_lifetimes": ["'a"],
            "param_lifetimes": [["_"]],
            "return_lifetimes": ["'a"],
            "return_from_params": [["'a", []]],
            "param_has_reference": [true]
        }])
    );
}

#[test]
fn cross_module_nested_aggregate_lifetimes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "nestedlifetime"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.nested;
export struct Inner { value: &i64; }
export struct Outer { inner: Inner; }
export fn wrap(value: &i64) -> Outer effect pure {
    return Outer { inner: Inner { value: value } };
}
export fn pick(outer: &Outer) -> &i64 effect pure {
    return outer.inner.value;
}
export struct Holder<'a> { value: &'a i64; }
export struct Envelope<'a> { holder: Holder<'a>; }
export fn wrap_explicit<'a>(value: &'a i64) -> Envelope<'a> effect pure {
    return Envelope { holder: Holder { value: value } };
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.nested;
fn use_elided(value: &i64) -> i64 {
    let outer = lib.nested.wrap(value);
    let picked = lib.nested.pick(&outer);
    return *picked + *outer.inner.value;
}
fn use_explicit<'a>(value: &'a i64) -> i64 {
    let envelope = lib.nested.wrap_explicit(value);
    return *envelope.holder.value;
}
export fn main() -> i64 {
    let value: i64 = 21;
    print(use_elided(&value));
    print("\n");
    print(use_explicit(&value));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("nestedlifetime");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n21\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_nested.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let wrap = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "wrap")
        .expect("wrap interface");
    assert_eq!(wrap["return_lifetimes"], serde_json::json!(["_"]));
    assert_eq!(wrap["return_from_params"], serde_json::json!([["_", [0]]]));
    assert_eq!(wrap["param_has_reference"], serde_json::json!([true]));
    assert_eq!(wrap["ret"], "Outer");

    let wrap_explicit = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "wrap_explicit")
        .expect("wrap_explicit interface");
    assert_eq!(wrap_explicit["return_lifetimes"], serde_json::json!(["'a"]));
    assert_eq!(
        wrap_explicit["return_from_params"],
        serde_json::json!([["'a", [0]]])
    );

    let outer = interface["structs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|structure| structure["name"] == "Outer")
        .expect("Outer interface");
    assert_eq!(outer["field_lifetimes"], serde_json::json!([["_"]]));
    let envelope = interface["structs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|structure| structure["name"] == "Envelope")
        .expect("Envelope interface");
    assert_eq!(envelope["field_lifetimes"], serde_json::json!([["'a"]]));
}

#[test]
fn cross_module_const_gat_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "constgat"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.const_gat;
export trait Buffer {
    type Array<const N: usize>;
    fn make3(self: &Self) -> Self.Array<3>;
}
export struct Buf {}
impl Buffer for Buf {
    type Array<const N: usize> = [i64; N];
    fn make3(self: &Buf) -> [i64; 3] effect pure {
        return [7i64, 8i64, 9i64];
    }
}
export fn get<T: Buffer>(value: &T) -> T.Array<3> {
    return value.make3();
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.const_gat;
export fn main() -> i64 {
    let buf = lib.const_gat.Buf {};
    let values = lib.const_gat.get(&buf);
    print(values[2]);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("constgat");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "9\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_const_gat.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    assert_eq!(
        interface
            .get("abi_version")
            .and_then(|value| value.as_u64()),
        Some(19)
    );
    let buffer = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Buffer")
        .expect("Buffer interface");
    assert_eq!(
        buffer["associated_type_consts"],
        serde_json::json!([["Array", ["N"]]])
    );
    assert!(buffer.get("associated_type_params").is_none());
}

#[test]
fn cross_module_lifetime_propagation_and_interface_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "lifetimeproj"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lifetime.saq"),
        r#"module lib.lifetime;
export fn borrow<'a>(value: &'a i64) -> &'a i64 effect pure {
    return value;
}
export fn outlives<'a, 'b: 'a>(value: &'b i64) -> &'a i64 effect pure {
    return value;
}
export struct Borrowed<'a> { value: &'a i64; }
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.lifetime;
fn use_it<'a>(value: &'a i64) -> i64 {
    let direct = lib.lifetime.borrow(value);
    let out = lib.lifetime.outlives(value);
    let borrowed = lib.lifetime.Borrowed { value: direct };
    return *borrowed.value + *out;
}
export fn main() -> i64 {
    let baseline = alloc_balance();
    let value: i64 = 21;
    print(use_it(&value));
    print("\n");
    {
        let text = "lifetime";
        print(text);
        print("\n");
    }
    print(alloc_balance() - baseline);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("lifetimeproj");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\nlifetime\n0\n");

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_lifetime.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    assert_eq!(
        interface
            .get("abi_version")
            .and_then(|value| value.as_u64()),
        Some(19)
    );
    let borrow = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "borrow")
        .expect("borrow interface");
    assert_eq!(borrow["lifetime_params"], serde_json::json!(["'a"]));
    assert_eq!(borrow["param_lifetimes"], serde_json::json!([["'a"]]));
    assert_eq!(borrow["return_lifetimes"], serde_json::json!(["'a"]));
    assert_eq!(
        borrow["return_from_params"],
        serde_json::json!([["'a", [0]]])
    );
    let outlives = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "outlives")
        .expect("outlives interface");
    assert_eq!(
        outlives["lifetime_bounds"],
        serde_json::json!([["'b", "'a"]])
    );
    assert_eq!(
        outlives["return_from_params"],
        serde_json::json!([["'a", [0]]])
    );
    let borrowed = interface["structs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|structure| structure["name"] == "Borrowed")
        .expect("Borrowed interface");
    assert_eq!(borrowed["field_lifetimes"], serde_json::json!([["'a"]]));
}

#[test]
fn generic_associated_types_cross_modules_and_interface_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "gatproj"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/gat.saq"),
        r#"module lib.gat;
export trait Maker {
    type Item<T>;
    fn make_i64(self: &Self, value: i64) -> Self.Item<i64>;
}
export trait View<'a> {
    type Item<'b>;
    fn view(self: &'a Self) -> Self.Item<'a>;
}
export struct Box2 {}
export struct Pair<T> { value: T; }
impl Maker for Box2 {
    type Item<T> = Pair<T>;
    fn make_i64(self: &Box2, value: i64) -> Pair<i64> effect pure {
        return Pair { value: value };
    }
}
export fn make_one<T: Maker>(maker: &T, value: i64) -> T.Item<i64> {
    return maker.make_i64(value);
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.gat;
export fn main() -> i64 {
    let maker = lib.gat.Box2 {};
    let pair = lib.gat.make_one(&maker, 7i64);
    print(pair.value);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("gatproj");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "7\n");

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_gat.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let maker = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "Maker")
        .expect("Maker interface");
    assert_eq!(
        maker["associated_type_params"],
        serde_json::json!([["Item", ["T"]]])
    );
    assert_eq!(maker["associated_types"], serde_json::json!([["Item", []]]));
    let view = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trait_def| trait_def["name"] == "View")
        .expect("View interface");
    assert_eq!(
        view["associated_type_lifetimes"],
        serde_json::json!([["Item", ["'b"]]])
    );
}

#[test]
fn cross_module_trait_coherence_and_specialization() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "coherent"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/shapes.saq"),
        r#"module lib.shapes;
export trait Pick {
    fn pick(self: &Self) -> i64;
}
export struct Pair<A, B> { left: A; right: B; }
impl<A, B> Pick for Pair<A, B> {
    fn pick(self: &Pair<A, B>) -> i64 effect pure { return 1; }
}
impl<T> Pick for Pair<T, T> {
    fn pick(self: &Pair<T, T>) -> i64 effect pure { return 2; }
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.shapes;
export fn main() -> i64 {
    let pair = lib.shapes.Pair { left: 1i64, right: 2i64 };
    print(pair.pick());
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("coherent");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "2\n");

    let bad_dir = tempfile::tempdir().unwrap();
    let bad_root = bad_dir.path();
    write(
        &bad_root.join("saq.toml"),
        r#"[package]
name = "incoherent"
entry = "src/main.saq"
"#,
    );
    write(
        &bad_root.join("src/shapes.saq"),
        r#"module lib.shapes;
export trait Pick {
    fn pick(self: &Self) -> i64;
}
export struct Pair<A, B> { left: A; right: B; }
impl<T> Pick for Pair<T, i64> {
    fn pick(self: &Pair<T, i64>) -> i64 effect pure { return 1; }
}
impl<U> Pick for Pair<U, U> {
    fn pick(self: &Pair<U, U>) -> i64 effect pure { return 2; }
}
"#,
    );
    write(
        &bad_root.join("src/main.saq"),
        r#"module app.main;
import lib.shapes;
export fn main() -> i64 { return 0; }
"#,
    );
    let mut bad_project = Project::load(bad_root).unwrap();
    let result = bad_project.build(Some(bad_root.join("incoherent")), &local_options(bad_root));
    assert!(result.has_errors());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "S057"),
        "missing coherence diagnostic (S057): {:?}",
        result.diagnostics
    );
}

#[test]
fn erased_generic_root_maps_keep_gc_values_alive() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "erasedroots"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/lib.saq"),
        r#"module lib.gc_roots;
export struct Holder { handle: Gc<i64>; text: string; }
export fn identity_after_collect<T>(value: T) -> T effect [alloc] {
    gc_collect();
    return value;
}
export fn consume_after_collect<T>(value: T) -> i64 effect [alloc] {
    gc_collect();
    return 0;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.gc_roots;
export fn main() -> i64 {
    let baseline = alloc_balance();
    {
        let handle = lib.gc_roots.identity_after_collect<Gc<i64>>(gc_new(42i64));
        print(*gc_get(&handle));
        print("\n");
    }
    print(gc_collect() >= 0);
    print("\n");
    print(gc_live());
    print("\n");
    print(alloc_balance() - baseline);
    print("\n");

    let holder_baseline = alloc_balance();
    {
        let holder = lib.gc_roots.identity_after_collect<lib.gc_roots.Holder>(
            lib.gc_roots.Holder { handle: gc_new(7i64), text: "kept" });
        print(*gc_get(&holder.handle));
        print("\n");
        print(holder.text);
        print("\n");
    }
    print(gc_collect() >= 0);
    print("\n");
    print(gc_live());
    print("\n");
    print(alloc_balance() - holder_baseline);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("erasedroots");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\ntrue\n0\n0\n7\nkept\ntrue\n0\n0\n");

    let lib_ir = std::fs::read_to_string(
        result
            .modules
            .iter()
            .find(|module| module.module == "lib.gc_roots")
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
        lib_ir.contains("call void @saq_gc_register_frame(ptr %a0, ptr %"),
        "erased callee did not register a dictionary root map:\n{lib_ir}"
    );
    assert!(
        lib_ir.contains("call void @saq_gc_unregister_frame(ptr %a0)"),
        "erased callee did not unregister its dictionary root map:\n{lib_ir}"
    );
    assert!(
        lib_ir.contains("call void @saq_gc_unroot_to(i64 %"),
        "erased callee did not unroot concrete locals:\n{lib_ir}"
    );

    let main_ir = std::fs::read_to_string(
        result
            .modules
            .iter()
            .find(|module| module.module == "app.main")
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
        main_ir.contains("@.saq_roots_") && main_ir.contains("call void @saq_gc_register_frame"),
        "caller did not materialize dynamic argument root maps:\n{main_ir}"
    );

    let interface =
        std::fs::read_to_string(root.join(".saq/interfaces/lib_gc_roots.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let identity = interface
        .get("functions")
        .and_then(|functions| functions.as_array())
        .and_then(|functions| {
            functions.iter().find(|function| {
                function.get("name").and_then(|name| name.as_str())
                    == Some("identity_after_collect")
            })
        })
        .expect("identity_after_collect interface");
    let layout = identity
        .get("dictionary_layout")
        .and_then(|layout| layout.as_array())
        .expect("dictionary layout");
    assert!(layout
        .iter()
        .any(|entry| entry.as_str() == Some("roots_arg:0")));
    assert!(layout
        .iter()
        .any(|entry| entry.as_str() == Some("root_count_arg:0")));
    assert_eq!(
        interface
            .get("abi_version")
            .and_then(|version| version.as_u64()),
        Some(19)
    );
}

#[test]
fn cross_module_drop_specialization_metadata_and_leak_balance() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "dropspecialization"
entry = "src/main.saq"
"#,
    );
    write(
        &root.join("src/shapes.saq"),
        r#"module lib.shapes;
export struct Holder { text: string; }
export enum Maybe { None; Some(string); }
export struct Box<T> { value: T; }
export fn make_holder() -> Holder effect [alloc] {
    return Holder { text: "holder" };
}
export fn consume_holder(value: Holder) -> i64 effect pure {
    return 0;
}
export fn consume<T>(value: T) -> i64 effect pure {
    return 0;
}
export fn consume_box<T>(value: Box<T>) -> i64 effect pure {
    return 0;
}
export fn identity<T>(value: T) -> T effect pure {
    return value;
}
export fn consume_pair<T, E>(first: T, second: E) -> i64 effect pure {
    return 0;
}
export fn consume_local<T>(marker: T) -> i64 effect pure {
    let text = "local";
    return 0;
}
export fn consume_holder_with<T>(value: Holder, marker: T) -> i64 effect pure {
    return 0;
}
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.shapes;
export fn main() -> i64 {
    let baseline = alloc_balance();
    {
        print(lib.shapes.consume_holder(lib.shapes.make_holder()));
        print("\n");
    }
    print(alloc_balance() - baseline);
    print("\n");

    let erased_baseline = alloc_balance();
    {
        print(lib.shapes.consume<string>("erased"));
        print("\n");
        print(lib.shapes.consume_box<string>(lib.shapes.Box<string> { value: "boxed" }));
        print("\n");
        print(lib.shapes.consume<string>(lib.shapes.identity<string>("identity")));
        print("\n");
        print(lib.shapes.consume_pair<string, string>("left", "right"));
        print("\n");
        print(lib.shapes.consume_local<i64>(7));
        print("\n");
        print(lib.shapes.consume_holder_with<i64>(
            lib.shapes.Holder { text: "holder-argument" },
            7,
        ));
        print("\n");
    }
    print(alloc_balance() - erased_baseline);
    print("\n");

    let rc_baseline = alloc_balance();
    {
        let handle: Rc<lib.shapes.Holder> = rc_new(lib.shapes.make_holder());
        print(rc_count(&handle));
        print("\n");
    }
    print(alloc_balance() - rc_baseline);
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("dropspecialization");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "0\n0\n0\n0\n0\n0\n0\n0\n0\n1\n0\n");

    let lib_ir = std::fs::read_to_string(
        result
            .modules
            .iter()
            .find(|module| module.module == "lib.shapes")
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
        lib_ir.contains("define linkonce_odr void @saq_drop_"),
        "missing specialized drop definitions:\n{lib_ir}"
    );
    assert!(
        lib_ir.contains("define void @saq_erased_"),
        "missing erased generic definitions:\n{lib_ir}"
    );
    assert!(
        lib_ir.contains("call void %"),
        "erased generic parameters were not dropped through the dictionary:\n{lib_ir}"
    );

    let main_ir = std::fs::read_to_string(
        result
            .modules
            .iter()
            .find(|module| module.module == "app.main")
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
        "cross-module generic drop dispatch did not use the dictionary ABI:\n{main_ir}"
    );
    assert!(
        lib_ir.contains("call void @saq_drop_"),
        "cross-module named-type drop did not call the specialized symbol:\n{lib_ir}"
    );

    let interface = std::fs::read_to_string(root.join(".saq/interfaces/lib_shapes.json")).unwrap();
    let interface: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let drops = interface
        .get("drops")
        .and_then(|drops| drops.as_array())
        .expect("drop metadata");
    let holder = drops
        .iter()
        .find(|drop| drop.get("ty").and_then(|ty| ty.as_str()) == Some("Holder"))
        .expect("Holder drop metadata");
    assert_eq!(
        holder.get("generic").and_then(|value| value.as_bool()),
        Some(false)
    );
    let holder_symbol = holder
        .get("symbol")
        .and_then(|symbol| symbol.as_str())
        .expect("Holder drop symbol");
    assert!(lib_ir.contains(&format!("define linkonce_odr void @{holder_symbol}")));
    let maybe = drops
        .iter()
        .find(|drop| drop.get("ty").and_then(|ty| ty.as_str()) == Some("Maybe"))
        .expect("Maybe drop metadata");
    assert!(maybe
        .get("symbol")
        .and_then(|value| value.as_str())
        .is_some());
    let generic = drops
        .iter()
        .find(|drop| drop.get("ty").and_then(|ty| ty.as_str()) == Some("Box<T>"))
        .expect("Box drop metadata");
    assert_eq!(
        generic.get("generic").and_then(|value| value.as_bool()),
        Some(true)
    );
    assert!(generic.get("symbol").is_none());
    assert_eq!(
        generic
            .get("params")
            .and_then(|params| params.as_array())
            .map(|params| params.len()),
        Some(1)
    );

    let consume = interface
        .get("functions")
        .and_then(|functions| functions.as_array())
        .and_then(|functions| {
            functions.iter().find(|function| {
                function.get("name").and_then(|name| name.as_str()) == Some("consume_box")
            })
        })
        .expect("consume_box interface");
    assert!(
        consume
            .get("dictionary_layout")
            .and_then(|layout| layout.as_array())
            .map(|layout| layout
                .iter()
                .any(|entry| entry.as_str() == Some("drop_arg:0")))
            .unwrap_or(false),
        "consume_box dictionary does not expose a specialized drop argument: {consume:?}"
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
export trait Base {
    fn base(self: &Self) -> i64;
}
export trait Scale: Base {
    fn scale(self: &Self, factor: i64) -> i64;
}
export trait Named {
    type Name: Scale;
}
export struct Point { x: i64; }
impl Base for Point {
    fn base(self: &Point) -> i64 effect pure {
        return self.x;
    }
}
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
export fn apply_super<T: Scale>(value: T) -> i64 effect pure {
    return value.base() + value.scale(1);
}
export fn borrow_identity<'a>(value: &'a mut i64) -> &'a mut i64 effect pure {
    return value;
}
export struct Borrowed<'a> { value: &'a i64; }
export fn wrap<'a>(value: &'a i64) -> Borrowed<'a> effect pure {
    return Borrowed { value: value };
}
export fn outlives<'a, 'b: 'a>(value: &'b i64) -> &'a i64 effect pure {
    return value;
}
export fn identity_hr<'a>(value: &'a i64) -> &'a i64 effect pure {
    return value;
}
export fn apply_hr(callback: for<'a> fn(&'a i64) -> &'a i64, value: &i64) -> &i64 effect pure {
    return callback(value);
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
    let third = lib.generic.Point { x: 5 };
    print(lib.generic.apply_super(third));
    print("\n");
    let mut lifetime_value: i64 = 20;
    let lifetime_ref = lib.generic.borrow_identity(&mut lifetime_value);
    *lifetime_ref += 2;
    print(lifetime_value);
    print("\n");
    let wrapped = lib.generic.wrap(&lifetime_value);
    print(*wrapped.value);
    print("\n");
    print(*lib.generic.outlives(&lifetime_value));
    print("\n");
    print(*lib.generic.apply_hr(lib.generic.identity_hr, &lifetime_value));
    print("\n");
    return 0;
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("genericproj");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(
        run(&executable),
        "42\nopaque\n9\nfallback\n10\n22\n22\n22\n22\n"
    );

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
    assert!(interface.contains("\"method:T:Base::base\""));
    let interface_json: serde_json::Value = serde_json::from_str(&interface).unwrap();
    let traits = interface_json["traits"].as_array().unwrap();
    let scale = traits
        .iter()
        .find(|trait_def| trait_def["name"] == "Scale")
        .expect("Scale trait interface");
    assert_eq!(scale["supertraits"], serde_json::json!(["Base"]));
    let named = traits
        .iter()
        .find(|trait_def| trait_def["name"] == "Named")
        .expect("Named trait interface");
    assert_eq!(
        named["associated_types"],
        serde_json::json!([["Name", ["Scale"]]])
    );
    let borrow_identity = interface_json["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "borrow_identity")
        .expect("lifetime function interface");
    assert_eq!(
        borrow_identity["params"],
        serde_json::json!(["&'a mut i64"])
    );
    assert_eq!(borrow_identity["ret"], "&'a mut i64");
    assert_eq!(borrow_identity["generics"], serde_json::json!(["'a"]));
    let outlives = interface_json["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "outlives")
        .expect("bounded lifetime interface");
    assert_eq!(
        outlives["lifetime_bounds"],
        serde_json::json!([["'b", "'a"]])
    );
    let wrap = interface_json["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "wrap")
        .expect("struct lifetime interface");
    assert_eq!(wrap["ret"], "Borrowed<'a>");
    let apply_hr = interface_json["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "apply_hr")
        .expect("higher-ranked function interface");
    assert_eq!(apply_hr["params"][0], "for<'a> fn(&'a i64) -> &'a i64");
    let borrowed = interface_json["structs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|structure| structure["name"] == "Borrowed")
        .expect("Borrowed struct interface");
    assert_eq!(borrowed["generics"], serde_json::json!(["'a"]));
    assert_eq!(
        borrowed["fields"],
        serde_json::json!([["value", "&'a i64"]])
    );
    assert!(
        interface.contains("\"name\": \"identity_contract\"")
            && interface.contains("\"erased_compatible\": false"),
        "contract generic should fall back to monomorphization:\n{interface}"
    );
}

fn registry_request(addr: &str, method: &str, path: &str, body: Option<&str>) -> Vec<u8> {
    let body = body.unwrap_or("");
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut last = String::new();
    for attempt in 0..5 {
        match registry_request_once(addr, &request) {
            Ok(response) => return response,
            Err(error) => {
                last = error;
                std::thread::sleep(std::time::Duration::from_millis(20 * (attempt + 1)));
            }
        }
    }
    panic!("registry request failed: {last}");
}

fn registry_request_once(addr: &str, request: &str) -> Result<Vec<u8>, String> {
    let mut stream = TcpStream::connect(addr).map_err(|error| error.to_string())?;
    stream
        .write_all(request.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| error.to_string())?;
    let Some(split) = response.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Err("empty or malformed registry response".into());
    };
    let header = String::from_utf8_lossy(&response[..split]).to_string();
    let status = header
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if status != 200 {
        return Err(format!("registry response: {header}"));
    }
    Ok(response[split + 4..].to_vec())
}

fn publish_package(
    addr: &str,
    key: Option<&Ed25519KeyPair>,
    name: &str,
    version: &str,
    files: &[(&str, &str)],
) {
    let bundle = PackageBundle {
        name: name.into(),
        version: version.into(),
        files: files
            .iter()
            .map(|(path, content)| (path.to_string(), content.to_string()))
            .collect(),
    };
    let bytes = bundle.encode().unwrap();
    let signature = match key {
        Some(key) => hex_encode(key.sign(&bytes).as_ref()),
        None => hex_encode(&[0u8; 64]),
    };
    let body = serde_json::json!({
        "name": name,
        "version": version,
        "bundle": String::from_utf8(bytes).unwrap(),
        "signature": signature,
    })
    .to_string();
    let response = registry_request(addr, "POST", "/v1/packages", Some(&body));
    let response = String::from_utf8_lossy(&response);
    assert!(response.contains("\"package\""), "{response}");
}

fn registry_project(
    root: &Path,
    registry_url: &str,
    public_key: &str,
    requirement: &str,
) -> std::path::PathBuf {
    write(
        &root.join("saq.toml"),
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[registry]
url = "{registry_url}"
public_key = "{public_key}"

[dependencies]
mathlib = {{ version = "{requirement}" }}
"#
        ),
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.math;
export fn main() -> i64 {
    print(lib.math.answer());
    print("\n");
    return 0;
}
"#,
    );
    root.to_path_buf()
}

#[test]
fn semver_registry_resolution_lockfile_and_vendor_are_reproducible() {
    let server_dir = tempfile::tempdir().unwrap();
    let mut config = saq_server::ServerConfig::default();
    config.bind = "127.0.0.1:0".into();
    config.root = server_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    let server = saq_server::Server::bind(config).unwrap();
    let addr = server.addr.to_string();
    let handle = server.serve().unwrap();
    let registry_url = format!("http://{addr}");

    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let public_key = hex_encode(key.public_key().as_ref());

    let stringlib_manifest =
        |version: &str| format!("[package]\nname = \"stringlib\"\nversion = \"{version}\"\n");
    publish_package(
        &addr,
        Some(&key),
        "stringlib",
        "0.2.0",
        &[
            ("saq.toml", &stringlib_manifest("0.2.0")),
            (
                "src/strings.saq",
                "module lib.strings;\nexport fn twice(value: i64) -> i64 effect pure { return value + value; }\n",
            ),
        ],
    );
    publish_package(
        &addr,
        Some(&key),
        "stringlib",
        "0.2.1",
        &[
            ("saq.toml", &stringlib_manifest("0.2.1")),
            (
                "src/strings.saq",
                "module lib.strings;\nexport fn twice(value: i64) -> i64 effect pure { return value * 2; }\n",
            ),
        ],
    );

    for (version, source) in [
        (
            "1.0.0",
            "module lib.math;\nexport fn answer() -> i64 effect pure { return 1; }\n",
        ),
        (
            "1.1.0",
            "module lib.math;\nimport lib.strings;\nexport fn answer() -> i64 effect pure { return lib.strings.twice(21); }\n",
        ),
        (
            "2.0.0",
            "module lib.math;\nexport fn answer() -> i64 effect pure { return 2; }\n",
        ),
    ] {
        let manifest = if version == "1.1.0" {
            format!(
                "[package]\nname = \"mathlib\"\nversion = \"{version}\"\n\n[dependencies]\nstringlib = {{ version = \"^0.2\" }}\n"
            )
        } else {
            format!("[package]\nname = \"mathlib\"\nversion = \"{version}\"\n")
        };
        publish_package(
            &addr,
            Some(&key),
            "mathlib",
            version,
            &[("saq.toml", &manifest), ("src/math.saq", source)],
        );
    }

    let project_dir = tempfile::tempdir().unwrap();
    let root = registry_project(project_dir.path(), &registry_url, &public_key, "^1.0");
    let mut project = Project::load(&root).unwrap();
    let versions = project
        .resolved_packages
        .iter()
        .map(|package| (package.name.as_str(), package.version.as_str()))
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(versions.get("mathlib"), Some(&"1.1.0"));
    assert_eq!(versions.get("stringlib"), Some(&"0.2.1"));
    assert_eq!(project.registry_downloads, 2);
    let lock = fs::read_to_string(root.join("saq.lock")).unwrap();
    let parsed: saq_build::registry::Lockfile = toml::from_str(&lock).unwrap();
    assert_eq!(parsed.packages.len(), 2);
    assert!(parsed
        .packages
        .iter()
        .all(|package| !package.checksum.is_empty() && !package.signature.is_empty()));
    assert!(lock.contains("name = \"mathlib\""), "{lock}");
    assert!(lock.contains("version = \"1.1.0\""), "{lock}");
    assert!(lock.contains("name = \"stringlib\""), "{lock}");
    assert!(lock.contains("version = \"0.2.1\""), "{lock}");
    assert!(lock.contains("name = \"mathlib\""), "{lock}");

    let executable = root.join("app");
    let result = project.build(Some(executable.clone()), &local_options(&root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");

    let mut cached = Project::load(&root).unwrap();
    assert!(cached.lock_reused, "lockfile was not reused");
    assert_eq!(cached.registry_downloads, 0);
    assert_eq!(cached.registry_cache_hits, 2);
    let executable = root.join("app-cached");
    let result = cached.build(Some(executable.clone()), &local_options(&root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");

    fs::remove_dir_all(root.join(".saq/packages")).unwrap();
    let restored = Project::load(&root).unwrap();
    assert!(
        restored.lock_reused,
        "bundle-cache load did not reuse lockfile"
    );
    assert_eq!(restored.registry_downloads, 0);
    let vendor = restored.vendor(None).unwrap();
    assert!(vendor.join("mathlib-1.1.0/src/math.saq").is_file());
    assert!(vendor.join("stringlib-0.2.1/src/strings.saq").is_file());
    fs::remove_dir_all(root.join(".saq/packages")).unwrap();
    fs::remove_dir_all(root.join(".saq/registry")).unwrap();
    handle.stop();

    let mut vendored = Project::load(&root).unwrap();
    assert!(vendored.lock_reused, "vendor load did not reuse lockfile");
    assert_eq!(vendored.registry_downloads, 0);
    assert!(vendored.registry_cache_hits >= 2);
    let executable = root.join("app-vendored");
    let result = vendored.build(Some(executable.clone()), &local_options(&root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");
}

#[test]
fn hosted_registry_discovery_and_health_failover() {
    let registry_a_dir = tempfile::tempdir().unwrap();
    let mut config_a = saq_server::ServerConfig::default();
    config_a.bind = "127.0.0.1:0".into();
    config_a.root = registry_a_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    let server_a = saq_server::Server::bind(config_a).unwrap();
    let addr_a = server_a.addr.to_string();
    let url_a = format!("http://{addr_a}");
    let handle_a = server_a.serve().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));

    let registry_b_dir = tempfile::tempdir().unwrap();
    let mut config_b = saq_server::ServerConfig::default();
    config_b.bind = "127.0.0.1:0".into();
    config_b.root = registry_b_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    config_b.registry_mirrors = vec![url_a.clone()];
    let server_b = saq_server::Server::bind(config_b).unwrap();
    let addr_b = server_b.addr.to_string();
    let url_b = format!("http://{addr_b}");
    let handle_b = server_b.serve().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));

    let discovery = registry_request(&addr_b, "GET", "/v1/discovery", None);
    let discovery = String::from_utf8_lossy(&discovery);
    assert!(discovery.contains("saq-registry"), "{discovery}");
    assert!(discovery.contains(&url_a), "{discovery}");

    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let public_key = hex_encode(key.public_key().as_ref());
    publish_package(
        &addr_a,
        Some(&key),
        "mathlib",
        "1.0.0",
        &[
            (
                "saq.toml",
                "[package]\nname = \"mathlib\"\nversion = \"1.0.0\"\n",
            ),
            (
                "src/math.saq",
                "module lib.math;\nexport fn answer() -> i64 effect pure { return 42; }\n",
            ),
        ],
    );

    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let primary = format!("http://{}", dead_listener.local_addr().unwrap());
    drop(dead_listener);
    let project_dir = tempfile::tempdir().unwrap();
    let root = project_dir.path();
    write(
        &root.join("saq.toml"),
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[registry]
url = "{primary}"
mirrors = ["{url_b}"]
public_key = "{public_key}"

[dependencies]
mathlib = {{ version = "^1.0" }}
"#
        ),
    );
    write(
        &root.join("src/main.saq"),
        "module app.main;\nimport lib.math;\nexport fn main() -> i64 { print(lib.math.answer()); print(\"\\n\"); return 0; }\n",
    );
    let mut project = Project::load(root).unwrap();
    assert_eq!(project.resolved_packages.len(), 1);
    let executable = root.join("app");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");

    handle_b.stop();
    handle_a.stop();
}

#[test]
fn registry_reports_missing_versions_and_bad_signatures() {
    let server_dir = tempfile::tempdir().unwrap();
    let mut config = saq_server::ServerConfig::default();
    config.bind = "127.0.0.1:0".into();
    config.root = server_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    let server = saq_server::Server::bind(config).unwrap();
    let addr = server.addr.to_string();
    let handle = server.serve().unwrap();
    let registry_url = format!("http://{addr}");

    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let public_key = hex_encode(key.public_key().as_ref());
    let manifest = "[package]\nname = \"mathlib\"\nversion = \"1.0.0\"\n";
    publish_package(
        &addr,
        Some(&key),
        "mathlib",
        "1.0.0",
        &[("saq.toml", manifest)],
    );
    publish_package(
        &addr,
        None,
        "mathlib",
        "1.0.1",
        &[(
            "saq.toml",
            "[package]\nname = \"mathlib\"\nversion = \"1.0.1\"\n",
        )],
    );

    let missing = tempfile::tempdir().unwrap();
    let root = registry_project(missing.path(), &registry_url, &public_key, "^9.0");
    let error = match Project::load(&root) {
        Ok(_) => panic!("expected missing version error"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B115"),
        "{error:?}"
    );

    let bad = tempfile::tempdir().unwrap();
    let root = registry_project(bad.path(), &registry_url, &public_key, "=1.0.1");
    let error = match Project::load(&root) {
        Ok(_) => panic!("expected signature error"),
        Err(error) => error,
    };
    assert!(
        error
            .iter()
            .any(|diagnostic| diagnostic.code == "B116"
                && diagnostic.message.contains("signature")),
        "{error:?}"
    );
    handle.stop();
}

#[test]
fn remote_worker_executes_actions_and_updates_reference_graph() {
    let server_dir = tempfile::tempdir().unwrap();
    let mut config = saq_server::ServerConfig::default();
    config.bind = "127.0.0.1:0".into();
    config.root = server_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    let server = saq_server::Server::bind(config).unwrap();
    let addr = server.addr.to_string();
    let handle = server.serve().unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let mut worker_options =
        saq_build::remote::WorkerOptions::new(format!("http://{addr}"), "worker-test");
    worker_options.poll_interval = std::time::Duration::from_millis(10);
    worker_options.work_dir = server_dir.path().join("worker");
    let worker =
        std::thread::spawn(move || saq_build::remote::run_worker(worker_options, worker_stop));

    let dir = make_project();
    let root = dir.path();
    let mut project = Project::load(root).unwrap();
    let mut options = local_options(root);
    options.server = Some(format!("http://{addr}"));
    options.remote = true;
    options.remote_timeout_secs = 30;
    let executable = root.join("demo-remote");
    let result = project.build(Some(executable.clone()), &options);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(result.remote_executions, 2);
    assert_eq!(result.compiled, 0);
    assert_eq!(run(&executable), "42\n");

    let response = registry_request(&addr, "GET", "/v1/compile/actions", None);
    let actions: serde_json::Value = serde_json::from_slice(&response).unwrap();
    let actions = actions["actions"].as_object().unwrap();
    assert_eq!(actions.len(), 2);
    assert!(actions
        .values()
        .all(|action| action["status"] == "completed" && action["artifact"].is_string()));

    let status = registry_request(&addr, "GET", "/v1/status", None);
    let status: serde_json::Value = serde_json::from_slice(&status).unwrap();
    assert_eq!(status["compile_actions"], 2);
    assert_eq!(status["queued_actions"], 0);
    assert_eq!(status["running_actions"], 0);
    assert_eq!(status["workers"], 1);

    stop.store(true, Ordering::SeqCst);
    let completed = worker.join().unwrap().unwrap();
    assert_eq!(completed, 2);
    handle.stop();
}

fn make_tls_cert(directory: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let ca_key = directory.join("ca-key.pem");
    let ca_cert = directory.join("ca-cert.pem");
    let server_key = directory.join("server-key.pem");
    let server_csr = directory.join("server.csr");
    let server_cert = directory.join("server-cert.pem");
    let extensions = directory.join("server.ext");
    write(
        &extensions,
        "subjectAltName=DNS:localhost,IP:127.0.0.1\n\
         basicConstraints=critical,CA:FALSE\n\
         keyUsage=critical,digitalSignature,keyEncipherment\n\
         extendedKeyUsage=serverAuth\n",
    );
    let run = |args: &[&std::ffi::OsStr]| {
        let output = Command::new("openssl").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "openssl failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&[
        "genrsa".as_ref(),
        "-out".as_ref(),
        ca_key.as_os_str(),
        "2048".as_ref(),
    ]);
    run(&[
        "req".as_ref(),
        "-x509".as_ref(),
        "-new".as_ref(),
        "-nodes".as_ref(),
        "-key".as_ref(),
        ca_key.as_os_str(),
        "-sha256".as_ref(),
        "-days".as_ref(),
        "2".as_ref(),
        "-subj".as_ref(),
        "/CN=Saq Test CA".as_ref(),
        "-addext".as_ref(),
        "basicConstraints=critical,CA:TRUE".as_ref(),
        "-out".as_ref(),
        ca_cert.as_os_str(),
    ]);
    run(&[
        "genrsa".as_ref(),
        "-out".as_ref(),
        server_key.as_os_str(),
        "2048".as_ref(),
    ]);
    run(&[
        "req".as_ref(),
        "-new".as_ref(),
        "-key".as_ref(),
        server_key.as_os_str(),
        "-subj".as_ref(),
        "/CN=localhost".as_ref(),
        "-out".as_ref(),
        server_csr.as_os_str(),
    ]);
    run(&[
        "x509".as_ref(),
        "-req".as_ref(),
        "-in".as_ref(),
        server_csr.as_os_str(),
        "-CA".as_ref(),
        ca_cert.as_os_str(),
        "-CAkey".as_ref(),
        ca_key.as_os_str(),
        "-CAcreateserial".as_ref(),
        "-out".as_ref(),
        server_cert.as_os_str(),
        "-days".as_ref(),
        "2".as_ref(),
        "-sha256".as_ref(),
        "-extfile".as_ref(),
        extensions.as_os_str(),
    ]);
    (ca_cert, server_cert, server_key)
}

#[test]
fn tls_authenticated_multi_worker_remote_build() {
    let server_dir = tempfile::tempdir().unwrap();
    let (ca_cert, cert, key) = make_tls_cert(server_dir.path());
    let token = "secret-worker-token";
    let mut config = saq_server::ServerConfig::default();
    config.bind = "127.0.0.1:0".into();
    config.root = server_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    config.tls_cert = Some(cert.to_string_lossy().to_string());
    config.tls_key = Some(key.to_string_lossy().to_string());
    config.auth_token = Some(token.into());
    let server = saq_server::Server::bind(config).unwrap();
    let addr = server.addr.to_string();
    let handle = server.serve().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    let base = format!("https://{addr}");

    let authorized = ServerClient::with_auth(&base, Some(token.into()), Some(ca_cert.clone()));
    let status = authorized.status().unwrap();
    assert_eq!(status["workers"], 0);
    let unauthorized = ServerClient::with_auth(&base, Some("wrong".into()), Some(ca_cert.clone()));
    let error = unauthorized.status().unwrap_err();
    assert!(error.contains("401"), "{error}");

    let mut workers = Vec::new();
    for index in 0..2 {
        let mut worker_options =
            saq_build::remote::WorkerOptions::new(base.clone(), format!("tls-worker-{index}"));
        worker_options.poll_interval = std::time::Duration::from_millis(10);
        worker_options.max_actions = Some(1);
        worker_options.token = Some(token.into());
        worker_options.ca_cert = Some(ca_cert.clone());
        worker_options.work_dir = server_dir.path().join(format!("worker-{index}"));
        workers.push(std::thread::spawn(move || {
            saq_build::remote::run_worker(worker_options, Arc::new(AtomicBool::new(false)))
        }));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let status = authorized.status().unwrap();
        if status["workers"].as_u64().unwrap_or(0) >= 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "workers did not register"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let dir = make_project();
    let root = dir.path();
    let mut project = Project::load(root).unwrap();
    let mut options = local_options(root);
    options.server = Some(base.clone());
    options.remote = true;
    options.remote_timeout_secs = 30;
    options.auth_token = Some(token.into());
    options.ca_cert = Some(ca_cert.clone());
    let executable = root.join("demo-tls");
    let result = project.build(Some(executable.clone()), &options);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(result.remote_executions, 2);
    assert_eq!(run(&executable), "42\n");

    let completed = workers
        .into_iter()
        .map(|worker| worker.join().unwrap().unwrap())
        .sum::<usize>();
    assert_eq!(completed, 2);

    let actions = authorized.list_compile_actions().unwrap();
    let actions = actions["actions"].as_object().unwrap();
    assert_eq!(actions.len(), 2);
    assert!(actions
        .values()
        .all(|action| action["status"] == "completed"));
    let workers_used = actions
        .values()
        .filter_map(|action| action["worker"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        workers_used.len(),
        2,
        "both workers should execute: {actions:?}"
    );
    handle.stop();
}

#[test]
fn tls_registry_publish_mirror_failover_and_lockfile_checksum() {
    let registry_dir = tempfile::tempdir().unwrap();
    let (ca_cert, cert, key) = make_tls_cert(registry_dir.path());
    let token = "registry-secret";
    let mut config = saq_server::ServerConfig::default();
    config.bind = "127.0.0.1:0".into();
    config.root = registry_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    config.tls_cert = Some(cert.to_string_lossy().to_string());
    config.tls_key = Some(key.to_string_lossy().to_string());
    config.auth_token = Some(token.into());
    let server = saq_server::Server::bind(config).unwrap();
    let mirror = format!("https://{}", server.addr);
    let handle = server.serve().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));

    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let package_key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let public_key = hex_encode(package_key.public_key().as_ref());
    let bundle = PackageBundle {
        name: "mathlib".into(),
        version: "1.0.0".into(),
        files: [
            (
                "saq.toml".to_string(),
                "[package]\nname = \"mathlib\"\nversion = \"1.0.0\"\n".to_string(),
            ),
            (
                "src/math.saq".to_string(),
                "module lib.math;\nexport fn answer() -> i64 effect pure { return 42; }\n"
                    .to_string(),
            ),
        ]
        .into_iter()
        .collect(),
    };
    let bundle_bytes = bundle.encode().unwrap();
    let signature = hex_encode(package_key.sign(&bundle_bytes).as_ref());
    let unauthorized = saq_build::registry::publish_bundle(
        &mirror,
        &bundle_bytes,
        &signature,
        Some("wrong".into()),
        Some(ca_cert.clone()),
    );
    assert!(unauthorized.is_err(), "publish without auth should fail");
    saq_build::registry::publish_bundle(
        &mirror,
        &bundle_bytes,
        &signature,
        Some(token.into()),
        Some(ca_cert.clone()),
    )
    .unwrap();

    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let primary = format!("http://{}", dead_listener.local_addr().unwrap());
    drop(dead_listener);
    let token_file = registry_dir.path().join("registry-token");
    write(&token_file, token);
    let token_path = token_file.to_string_lossy().replace('\\', "/");
    let ca_path = ca_cert.to_string_lossy().replace('\\', "/");
    let project_dir = tempfile::tempdir().unwrap();
    let root = project_dir.path();
    write(
        &root.join("saq.toml"),
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[registry]
url = "{primary}"
mirrors = ["{mirror}"]
ca_cert = "{ca_path}"
token_file = "{token_path}"
public_key = "{public_key}"

[dependencies]
mathlib = {{ version = "^1.0" }}
"#
        ),
    );
    write(
        &root.join("src/main.saq"),
        "module app.main;\nimport lib.math;\nexport fn main() -> i64 { print(lib.math.answer()); print(\"\\n\"); return 0; }\n",
    );
    let mut project = Project::load(root).unwrap();
    assert_eq!(project.resolved_packages.len(), 1);
    let lock = fs::read_to_string(root.join("saq.lock")).unwrap();
    assert!(lock.contains(&format!("source = \"{primary}\"")), "{lock}");
    assert!(lock.contains("checksum = "), "{lock}");
    assert!(lock.contains("signature = "), "{lock}");
    let executable = root.join("app");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");

    // Force lockfile reuse to fetch through the mirror, not the dead primary.
    fs::remove_dir_all(root.join(".saq/packages")).unwrap();
    fs::remove_dir_all(root.join(".saq/registry")).unwrap();
    let restored = Project::load(root).unwrap();
    assert!(
        restored.lock_reused,
        "lockfile should survive failed primary"
    );
    assert_eq!(restored.registry_downloads, 1);

    // A tampered lock checksum must not be trusted; re-resolution repairs it.
    let lock = fs::read_to_string(root.join("saq.lock")).unwrap();
    let tampered = lock.replace("checksum = \"", "checksum = \"00");
    fs::write(root.join("saq.lock"), tampered).unwrap();
    fs::remove_dir_all(root.join(".saq/packages")).unwrap();
    fs::remove_dir_all(root.join(".saq/registry")).unwrap();
    let repaired = Project::load(root).unwrap();
    assert!(!repaired.lock_reused, "tampered lock should be re-resolved");
    let repaired_lock = fs::read_to_string(root.join("saq.lock")).unwrap();
    assert!(
        !repaired_lock.contains("checksum = \"00"),
        "{repaired_lock}"
    );
    assert_eq!(repaired.resolved_packages[0].checksum.len(), 64);

    let bad_key_dir = tempfile::tempdir().unwrap();
    let bad_root = bad_key_dir.path();
    write(
        &bad_root.join("saq.toml"),
        &format!(
            r#"[package]
name = "app"
entry = "src/main.saq"
[registry]
url = "{mirror}"
ca_cert = "{ca_path}"
token_file = "{token_path}"
public_key = "{}"
[dependencies]
mathlib = {{ version = "^1.0" }}
"#,
            hex_encode(&[0u8; 32])
        ),
    );
    write(
        &bad_root.join("src/main.saq"),
        "module app.main;
import lib.math;
export fn main() -> i64 { return lib.math.answer(); }
",
    );
    let error = match Project::load(bad_root) {
        Ok(_) => panic!("bad registry signature should fail"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B116"
            && diagnostic.message.contains("signature")),
        "{error:?}"
    );
    handle.stop();
}

#[test]
fn multi_region_registry_key_distribution_and_failover() {
    let rng = SystemRandom::new();
    let us_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let us_key = Ed25519KeyPair::from_pkcs8(us_pkcs8.as_ref()).unwrap();
    let eu_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let eu_key = Ed25519KeyPair::from_pkcs8(eu_pkcs8.as_ref()).unwrap();
    let us_public = hex_encode(us_key.public_key().as_ref());
    let eu_public = hex_encode(eu_key.public_key().as_ref());

    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_registry = format!("http://{}", dead_listener.local_addr().unwrap());
    drop(dead_listener);

    let registry_dir = tempfile::tempdir().unwrap();
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let registry_addr = reserved.local_addr().unwrap().to_string();
    drop(reserved);
    let registry_url = format!("http://{registry_addr}");
    let mut config = saq_server::ServerConfig::default();
    config.bind = registry_addr.clone();
    config.root = registry_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    config.registry_keys = vec![
        saq_server::RegistryKeyConfig {
            id: "us-2026".into(),
            public_key: us_public.clone(),
        },
        saq_server::RegistryKeyConfig {
            id: "eu-2026".into(),
            public_key: eu_public.clone(),
        },
    ];
    config.registry_regions = [
        ("us".to_string(), vec![dead_registry.clone()]),
        ("eu".to_string(), vec![registry_url.clone()]),
    ]
    .into_iter()
    .collect();
    let server = saq_server::Server::bind(config).unwrap();
    let addr = server.addr.to_string();
    let handle = server.serve().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));

    let discovery = registry_request(&addr, "GET", "/v1/discovery", None);
    let discovery = String::from_utf8_lossy(&discovery);
    assert!(discovery.contains("eu-2026"), "{discovery}");
    assert!(discovery.contains("us"), "{discovery}");
    let keys = registry_request(&addr, "GET", "/v1/keys", None);
    let keys = String::from_utf8_lossy(&keys);
    assert!(keys.contains("eu-2026"), "{keys}");
    assert!(keys.contains(&eu_public), "{keys}");

    for (version, key, key_id) in [("1.0.0", &eu_key, "eu-2026"), ("1.0.1", &us_key, "us-2026")] {
        let bundle = PackageBundle {
            name: "mathlib".into(),
            version: version.into(),
            files: [
                (
                    "saq.toml".to_string(),
                    format!("[package]\nname = \"mathlib\"\nversion = \"{version}\"\n"),
                ),
                (
                    "src/math.saq".to_string(),
                    "module lib.math;\nexport fn answer() -> i64 effect pure { return 42; }\n"
                        .to_string(),
                ),
            ]
            .into_iter()
            .collect(),
        };
        let bytes = bundle.encode().unwrap();
        let signature = hex_encode(key.sign(&bytes).as_ref());
        saq_build::registry::publish_bundle_with_key(
            &registry_url,
            &bytes,
            &signature,
            key_id,
            None,
            None,
        )
        .unwrap();
    }

    let project_dir = tempfile::tempdir().unwrap();
    let root = project_dir.path();
    write(
        &root.join("saq.toml"),
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[registry]
url = "{dead_registry}"
mirrors = ["{registry_url}"]
trusted_keys = [{{ id = "eu-2026", public_key = "{eu_public}" }}]

[dependencies]
mathlib = {{ version = "=1.0.0" }}
"#
        ),
    );
    write(
        &root.join("src/main.saq"),
        "module app.main;\nimport lib.math;\nexport fn main() -> i64 { print(lib.math.answer()); print(\"\\n\"); return 0; }\n",
    );
    let mut project = Project::load(root).unwrap();
    assert_eq!(project.resolved_packages.len(), 1);
    assert_eq!(project.resolved_packages[0].key_id, "eu-2026");
    let executable = root.join("app");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "42\n");

    let untrusted = tempfile::tempdir().unwrap();
    let untrusted_root = untrusted.path();
    write(
        &untrusted_root.join("saq.toml"),
        &format!(
            r#"[package]
name = "app"
entry = "src/main.saq"

[registry]
url = "{registry_url}"
trusted_keys = [{{ id = "eu-2026", public_key = "{eu_public}" }}]

[dependencies]
mathlib = {{ version = "=1.0.1" }}
"#
        ),
    );
    write(
        &untrusted_root.join("src/main.saq"),
        "module app.main;\nimport lib.math;\nexport fn main() -> i64 { return lib.math.answer(); }\n",
    );
    let error = match Project::load(untrusted_root) {
        Ok(_) => panic!("untrusted region key should be rejected"),
        Err(error) => error,
    };
    assert!(
        error
            .iter()
            .any(|diagnostic| diagnostic.code == "B116" && diagnostic.message.contains("us-2026")),
        "{error:?}"
    );
    handle.stop();
}

#[test]
fn hosted_registry_key_rotation_revocation_and_transparency() {
    let rng = SystemRandom::new();
    let root_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let root_key = Ed25519KeyPair::from_pkcs8(root_pkcs8.as_ref()).unwrap();
    let old_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let old_key = Ed25519KeyPair::from_pkcs8(old_pkcs8.as_ref()).unwrap();
    let new_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let new_key = Ed25519KeyPair::from_pkcs8(new_pkcs8.as_ref()).unwrap();
    let root_public = hex_encode(root_key.public_key().as_ref());
    let old_public = hex_encode(old_key.public_key().as_ref());
    let new_public = hex_encode(new_key.public_key().as_ref());
    let wrong_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let wrong_root = Ed25519KeyPair::from_pkcs8(wrong_pkcs8.as_ref()).unwrap();
    let wrong_public = hex_encode(wrong_root.public_key().as_ref());

    let signing_dir = tempfile::tempdir().unwrap();
    let signing_key = signing_dir.path().join("root.pk8");
    fs::write(&signing_key, root_pkcs8.as_ref()).unwrap();

    let publish_mathlib = |addr: &str, version: &str, key: &Ed25519KeyPair, key_id: &str| {
        let bundle = PackageBundle {
            name: "mathlib".into(),
            version: version.into(),
            files: [
                (
                    "saq.toml".to_string(),
                    format!("[package]\nname = \"mathlib\"\nversion = \"{version}\"\n"),
                ),
                (
                    "src/math.saq".to_string(),
                    "module lib.math;\nexport fn answer() -> i64 effect pure { return 42; }\n"
                        .to_string(),
                ),
            ]
            .into_iter()
            .collect(),
        };
        let bytes = bundle.encode().unwrap();
        let signature = hex_encode(key.sign(&bytes).as_ref());
        let url = format!("http://{addr}");
        saq_build::registry::publish_bundle_with_key(&url, &bytes, &signature, key_id, None, None)
            .unwrap();
    };

    let registry_a_dir = tempfile::tempdir().unwrap();
    let mut config_a = saq_server::ServerConfig::default();
    config_a.bind = "127.0.0.1:0".into();
    config_a.root = registry_a_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    config_a.registry_keys = vec![saq_server::RegistryKeyConfig {
        id: "old-2026".into(),
        public_key: old_public.clone(),
    }];
    config_a.registry_key_generation = 1;
    config_a.registry_key_signing_key = Some(signing_key.to_string_lossy().to_string());
    let server_a = saq_server::Server::bind(config_a).unwrap();
    let addr_a = server_a.addr.to_string();
    let url_a = format!("http://{addr_a}");
    let handle_a = server_a.serve().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));

    let registry_b_dir = tempfile::tempdir().unwrap();
    let mut config_b = saq_server::ServerConfig::default();
    config_b.bind = "127.0.0.1:0".into();
    config_b.root = registry_b_dir
        .path()
        .join("server")
        .to_string_lossy()
        .to_string();
    config_b.registry_keys = vec![
        saq_server::RegistryKeyConfig {
            id: "old-2026".into(),
            public_key: old_public.clone(),
        },
        saq_server::RegistryKeyConfig {
            id: "new-2026".into(),
            public_key: new_public.clone(),
        },
    ];
    config_b.registry_key_generation = 2;
    config_b.registry_key_revocations = vec!["old-2026".into()];
    config_b.registry_key_signing_key = Some(signing_key.to_string_lossy().to_string());
    let server_b = saq_server::Server::bind(config_b).unwrap();
    let addr_b = server_b.addr.to_string();
    let url_b = format!("http://{addr_b}");
    let handle_b = server_b.serve().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));

    publish_mathlib(&addr_a, "1.0.0", &old_key, "old-2026");
    publish_mathlib(&addr_b, "1.0.0", &old_key, "old-2026");
    publish_mathlib(&addr_b, "2.0.0", &new_key, "new-2026");

    let keys_a = registry_request(&addr_a, "GET", "/v1/keys", None);
    let keys_a = String::from_utf8_lossy(&keys_a);
    assert!(keys_a.contains("key_manifest"), "{keys_a}");
    assert!(keys_a.contains("key_signature"), "{keys_a}");
    assert!(keys_a.contains("old-2026"), "{keys_a}");
    let keys_b = registry_request(&addr_b, "GET", "/v1/keys", None);
    let keys_b = String::from_utf8_lossy(&keys_b);
    assert!(keys_b.contains("\"generation\":2"), "{keys_b}");
    assert!(keys_b.contains("new-2026"), "{keys_b}");
    assert!(keys_b.contains("revoked"), "{keys_b}");

    let project = |root: &Path, url: &str, root_key: &str, requirement: &str| {
        write(
            &root.join("saq.toml"),
            &format!(
                r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[registry]
url = "{url}"
root_keys = [{{ id = "root", public_key = "{root_key}" }}]

[dependencies]
mathlib = {{ version = "{requirement}" }}
"#
            ),
        );
        write(
            &root.join("src/main.saq"),
            "module app.main;\nimport lib.math;\nexport fn main() -> i64 { print(lib.math.answer()); return 0; }\n",
        );
    };

    let a_project = tempfile::tempdir().unwrap();
    project(a_project.path(), &url_a, &root_public, "=1.0.0");
    let a = Project::load(a_project.path()).unwrap();
    assert_eq!(a.resolved_packages.len(), 1);
    assert_eq!(a.resolved_packages[0].key_id, "old-2026");

    let b_project = tempfile::tempdir().unwrap();
    project(b_project.path(), &url_b, &root_public, "=2.0.0");
    let b = Project::load(b_project.path()).unwrap();
    assert_eq!(b.resolved_packages.len(), 1);
    assert_eq!(b.resolved_packages[0].key_id, "new-2026");

    let revoked_project = tempfile::tempdir().unwrap();
    project(revoked_project.path(), &url_b, &root_public, "=1.0.0");
    let error = match Project::load(revoked_project.path()) {
        Ok(_) => panic!("revoked key should be rejected"),
        Err(error) => error,
    };
    assert!(
        error
            .iter()
            .any(|diagnostic| diagnostic.code == "B116" && diagnostic.message.contains("revoked")),
        "{error:?}"
    );

    let untrusted_project = tempfile::tempdir().unwrap();
    project(untrusted_project.path(), &url_b, &wrong_public, "=2.0.0");
    let error = match Project::load(untrusted_project.path()) {
        Ok(_) => panic!("untrusted key manifest should be rejected"),
        Err(error) => error,
    };
    assert!(
        error
            .iter()
            .any(|diagnostic| diagnostic.code == "B116" && diagnostic.message.contains("manifest")),
        "{error:?}"
    );

    handle_b.stop();
    handle_a.stop();
}

#[test]
fn per_dependency_optimization_is_used_and_cached_separately() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[build]
optimization = "O3"

[dependencies]
mathlib = { path = "dep" }
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.math;
export fn main() -> i64 {
    print(lib.math.add(20, 22));
    print("\n");
    return 0;
}
"#,
    );
    write(
        &root.join("dep/saq.toml"),
        r#"[package]
name = "mathlib"
version = "0.1.0"
entry = "src/math.saq"

[build]
optimization = "O0"
"#,
    );
    write(
        &root.join("dep/src/math.saq"),
        r#"module lib.math;
export fn add(a: i64, b: i64) -> i64 effect pure {
    return a + b;
}
"#,
    );

    let mut project = Project::load(root).unwrap();
    let options = local_options(root);
    let executable = root.join("app");
    let first = project.build(Some(executable.clone()), &options);
    assert!(!first.has_errors(), "{:?}", first.diagnostics);
    assert_eq!(run(&executable), "42\n");

    let metadata = |module: &str| {
        let info = first
            .modules
            .iter()
            .find(|info| info.module == module)
            .unwrap_or_else(|| panic!("missing module {module}"));
        let path = options
            .cache_dir
            .join("modules")
            .join(&info.action_key)
            .join("metadata.json");
        serde_json::from_str::<serde_json::Value>(&fs::read_to_string(path).unwrap()).unwrap()
    };
    let main = metadata("app.main");
    let dependency = metadata("lib.math");
    assert_eq!(main["optimization"], "O3", "{main}");
    assert_eq!(dependency["optimization"], "O0", "{dependency}");
    assert_ne!(
        first
            .modules
            .iter()
            .find(|info| info.module == "app.main")
            .unwrap()
            .action_key,
        first
            .modules
            .iter()
            .find(|info| info.module == "lib.math")
            .unwrap()
            .action_key
    );

    let second = project.build(Some(executable), &options);
    assert!(!second.has_errors(), "{:?}", second.diagnostics);
    assert_eq!(second.cache_hits, 2, "{:?}", second.modules);
}

#[test]
fn consumes_binary_module_after_library_source_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let dep_root = dir.path().join("dep");
    write(
        &dep_root.join("saq.toml"),
        r#"[package]
name = "mathlib"
version = "0.1.0"
entry = "src/math.saq"

[build]
optimization = "O2"
"#,
    );
    write(
        &dep_root.join("src/math.saq"),
        r#"module lib.math;
@abi(frozen)
export struct Point { x: i64; y: i64; }
@abi(resilient)
export struct Counter { value: i64; }
@abi(resilient)
export struct Pair { values: [i64; 2]; }
@abi(resilient)
export struct Holder { label: string; }
export enum Status { Idle, Value(i64), Failed(string) }
export const ANSWER: i64 = 42;
export trait Scale {
    fn scale(self: &Self, factor: i64) -> i64;
}
export trait Base {
    fn base(self: &Self) -> i64;
}
export trait Container<T>: Base {
    type Item;
    type Apply<F<_>>;
    fn value(self: &Self) -> T;
}
export fn add(a: i64, b: i64) -> i64 effect pure {
    return a + b;
}
export fn make(x: i64, y: i64) -> Point effect pure {
    return Point { x: x, y: y };
}
export fn sum(point: &Point) -> i64 effect pure {
    return point.x + point.y;
}
export fn make_counter(value: i64) -> Counter effect pure {
    return Counter { value: value };
}
export fn make_pair() -> Pair effect pure {
    return Pair { values: [1, 2] };
}
export fn make_holder(value: string) -> Holder effect pure {
    return Holder { label: value };
}
export fn status(value: i64) -> Status effect pure {
    if value > 0 {
        return Status.Value(value);
    }
    return Status.Idle;
}
export fn identity<T>(value: T) -> T effect pure {
    return value;
}
export fn apply<T: Scale>(value: T, factor: i64) -> i64 effect pure {
    return value.scale(factor);
}
"#,
    );
    let dep_project = Project::load(&dep_root).unwrap();
    let dep_options = dep_project.options();
    let compiled = saq_driver::compile_units(dep_project.units(), &dep_options);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let program = compiled.program.expect("library program");
    let interface = saq_semantic::interface::ModuleInterface::from_program(&program, "lib.math");
    let codegen = saq_codegen::generate_module(&program, &dep_options, Some("lib.math"));
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    let bin_dir = dep_root.join(".saq/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::write(bin_dir.join("lib.math.json"), interface.to_json()).unwrap();
    saq_codegen::compile_object(
        &codegen.ir,
        &bin_dir.join("lib.math.o"),
        dep_options.optimization,
        &[],
    )
    .unwrap();
    write(
        &bin_dir.join("manifest.json"),
        &serde_json::json!({
            "abi_version": saq_common::ABI_VERSION,
            "compiler_version": saq_common::compiler_version(),
            "target": saq_common::Target::host().triple,
            "optimization": "O2",
            "modules": [{
                "module": "lib.math",
                "interface": "lib.math.json",
                "object": "lib.math.o"
            }]
        })
        .to_string(),
    );
    fs::remove_file(dep_root.join("src/math.saq")).unwrap();

    let app_root = dir.path().join("app");
    write(
        &app_root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
mathlib = { path = "../dep" }
"#,
    );
    write(
        &app_root.join("src/main.saq"),
        r#"module app.main;
import lib.math;
struct Number { value: i64; }
impl lib.math.Scale for Number {
    fn scale(self: &Number, factor: i64) -> i64 effect pure {
        return self.value * factor;
    }
}
impl lib.math.Base for Number {
    fn base(self: &Number) -> i64 effect pure { return self.value; }
}
impl lib.math.Container<i64> for Number {
    type Item = i64;
    type Apply<F<_>> = F<i64>;
    fn value(self: &Number) -> i64 effect pure { return self.value; }
}
export fn main() -> i64 {
    let point = lib.math.make(20, 22);
    print(lib.math.sum(&point));
    print("\n");
    let counter = lib.math.make_counter(41);
    print(counter.value);
    print("\n");
    let mut pair = lib.math.make_pair();
    print(pair.values[1]);
    print("\n");
    pair.values = [7, 8];
    print(pair.values[0]);
    print("\n");
    let mut holder = lib.math.make_holder("old");
    holder.label = "new";
    print(holder.label);
    print("\n");
    print(lib.math.ANSWER);
    print("\n");
    match lib.math.status(7) {
        lib.math.Status.Value(value) => { print(value); },
        lib.math.Status.Idle => { print(0); },
        lib.math.Status.Failed(message) => { print(message); },
    }
    print("\n");
    print(lib.math.identity<i64>(7));
    print("\n");
    print(lib.math.apply<Number>(Number { value: 3 }, 4));
    print("\n");
    let number = Number { value: 5 };
    print(lib.math.Base.base(&number));
    print("\n");
    print(lib.math.Container.value(&number));
    print("\n");
    return lib.math.add(0, 0);
}
"#,
    );
    let mut app_project = Project::load(&app_root).expect("load consumer");
    let executable = app_root.join("app");
    let result = app_project.build(Some(executable.clone()), &local_options(&app_root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(result.compiled, 1, "{:?}", result.modules);
    assert_eq!(run(&executable), "42\n41\n2\n7\nnew\n42\n7\n7\n12\n5\n5\n");
    assert!(result
        .modules
        .iter()
        .any(|module| module.module == "lib.math"));

    let interface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(bin_dir.join("lib.math.json")).unwrap()).unwrap();
    let structs = interface["structs"].as_array().unwrap();
    let point = structs
        .iter()
        .find(|structure| structure["name"] == "Point")
        .unwrap();
    assert_eq!(point["abi"], "frozen", "{interface}");
    let counter = structs
        .iter()
        .find(|structure| structure["name"] == "Counter")
        .unwrap();
    assert_eq!(counter["abi"], "resilient", "{interface}");
    assert_eq!(counter["opaque"], true, "{interface}");
    let pair = structs
        .iter()
        .find(|structure| structure["name"] == "Pair")
        .unwrap();
    assert_eq!(pair["opaque"], true, "{interface}");
    assert_eq!(interface["consts"][0]["name"], "ANSWER", "{interface}");
    assert_eq!(interface["consts"][0]["value"], "42", "{interface}");
    assert!(interface["enums"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value["name"] == "Status"));
    let identity = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "identity")
        .unwrap();
    assert_eq!(identity["erased_compatible"], true, "{interface}");
    assert!(identity["erased_symbol"].is_string(), "{interface}");
    assert!(interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value["name"] == "Scale"));
    let container = interface["traits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|value| value["name"] == "Container")
        .unwrap();
    assert_eq!(
        container["associated_type_constructors"],
        serde_json::json!([["Apply", [["F", 1]]]])
    );
    let apply = interface["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "apply")
        .unwrap();
    assert_eq!(apply["erased_compatible"], true, "{interface}");

    let manifest_path = bin_dir.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["abi_version"] = serde_json::json!(saq_common::ABI_VERSION + 1);
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("ABI mismatch must be rejected"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B130"),
        "{error:?}"
    );

    manifest["abi_version"] = serde_json::json!(saq_common::ABI_VERSION);
    manifest["target"] = serde_json::json!("x86_64-unknown-linux-gnu");
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let mut project = Project::load(&app_root).unwrap();
    let mismatch = project.build(
        Some(app_root.join("wrong-target")),
        &local_options(&app_root),
    );
    assert!(
        mismatch
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "B132"),
        "{:?}",
        mismatch.diagnostics
    );

    manifest["target"] = serde_json::json!(saq_common::Target::host().triple);
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let mut interface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(bin_dir.join("lib.math.json")).unwrap()).unwrap();
    interface["structs"][0]["abi"] = serde_json::json!("resilient");
    interface["structs"][0]["opaque"] = serde_json::json!(false);
    fs::write(bin_dir.join("lib.math.json"), interface.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("resilient binary struct must require accessor ABI"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B131"),
        "{error:?}"
    );

    let mut interface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(bin_dir.join("lib.math.json")).unwrap()).unwrap();
    let pair = interface["structs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|structure| structure["name"] == "Pair")
        .unwrap();
    pair["fields"][0][1] = serde_json::json!("MissingType");
    fs::write(bin_dir.join("lib.math.json"), interface.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("non-Copy resilient field must be rejected"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B131"),
        "{error:?}"
    );

    let pair = interface["structs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|structure| structure["name"] == "Pair")
        .unwrap();
    pair["fields"][0][1] = serde_json::json!("[i64; 2]");
    interface["enums"][0]["generics"] = serde_json::json!(["T"]);
    fs::write(bin_dir.join("lib.math.json"), interface.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("generic binary enum must be rejected"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B131"),
        "{error:?}"
    );

    interface["enums"][0]["generics"] = serde_json::json!([]);
    interface["consts"][0]["value"] = serde_json::json!("");
    fs::write(bin_dir.join("lib.math.json"), interface.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("const without serialized value must be rejected"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B131"),
        "{error:?}"
    );

    interface["consts"][0]["value"] = serde_json::json!("42");
    let identity = interface["functions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|function| function["name"] == "identity")
        .unwrap();
    identity["erased_compatible"] = serde_json::json!(false);
    identity["erased_symbol"] = serde_json::Value::Null;
    fs::write(bin_dir.join("lib.math.json"), interface.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("non-erased binary generic must be rejected"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B131"),
        "{error:?}"
    );

    let container = interface["traits"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|value| value["name"] == "Container")
        .unwrap();
    container["associated_type_constructors"] = serde_json::json!([["Apply", [["F", 0]]]]);
    fs::write(bin_dir.join("lib.math.json"), interface.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("zero-arity binary associated-type constructor must be rejected"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B131"),
        "{error:?}"
    );
}

#[test]
fn resilient_struct_uses_accessor_across_modules() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
lib = { path = "dep" }
"#,
    );
    write(
        &root.join("src/main.saq"),
        r#"module app.main;
import lib.r;
export fn main() -> i64 {
    let counter = lib.r.make(41);
    print(counter.value);
    print("\n");
    let mut pair = lib.r.pair();
    print(pair.values[1]);
    print("\n");
    pair.values = [7, 8];
    print(pair.values[0]);
    print("\n");
    let mut holder = lib.r.holder("old");
    holder.label = "new";
    print(holder.label);
    print("\n");
    return 0;
}
"#,
    );
    write(
        &root.join("dep/saq.toml"),
        r#"[package]
name = "lib"
version = "0.1.0"
entry = "src/lib.saq"
"#,
    );
    write(
        &root.join("dep/src/lib.saq"),
        r#"module lib.r;
@abi(resilient)
export struct Counter { value: i64; }
@abi(resilient)
export struct Pair { values: [i64; 2]; }
@abi(resilient)
export struct Holder { label: string; }
export fn make(value: i64) -> Counter effect pure {
    return Counter { value: value };
}
export fn pair() -> Pair effect pure {
    return Pair { values: [1, 2] };
}
export fn holder(value: string) -> Holder effect pure {
    return Holder { label: value };
}
"#,
    );
    let mut project = Project::load(root).unwrap();
    let executable = root.join("app");
    let result = project.build(Some(executable.clone()), &local_options(root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "41\n2\n7\nnew\n");
}

#[test]
fn consumes_binary_module_with_exported_generic_monomorphizations() {
    let dir = tempfile::tempdir().unwrap();
    let dep_root = dir.path().join("dep");
    write(
        &dep_root.join("saq.toml"),
        r#"[package]
name = "monolib"
version = "0.1.0"
entry = "src/mono.saq"

[build]
optimization = "O2"
"#,
    );
    write(
        &dep_root.join("src/mono.saq"),
        r#"module lib.mono;
export fn clamp<T>(value: T) -> T effect pure
    contract { requires true; ensures true; }
{
    return value;
}
export fn use_i64() -> i64 effect pure { return clamp<i64>(7); }
export fn use_bool() -> bool effect pure { return clamp<bool>(true); }
"#,
    );
    let dep_project = Project::load(&dep_root).unwrap();
    let dep_options = dep_project.options();
    let compiled = saq_driver::compile_units(dep_project.units(), &dep_options);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let program = compiled.program.expect("library program");
    let interface = saq_semantic::interface::ModuleInterface::from_program(&program, "lib.mono");
    let json: serde_json::Value = serde_json::from_str(&interface.to_json()).unwrap();
    let clamp = json["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "clamp")
        .expect("clamp interface");
    let available = clamp["monomorphizations"].as_array().unwrap();
    assert!(available.iter().any(|value| value == "i64,|"), "{json}");
    assert!(available.iter().any(|value| value == "bool,|"), "{json}");
    let codegen = saq_codegen::generate_module(&program, &dep_options, Some("lib.mono"));
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    let bin_dir = dep_root.join(".saq/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::write(bin_dir.join("lib.mono.json"), interface.to_json()).unwrap();
    saq_codegen::compile_object(
        &codegen.ir,
        &bin_dir.join("lib.mono.o"),
        dep_options.optimization,
        &[],
    )
    .unwrap();
    write(
        &bin_dir.join("manifest.json"),
        &serde_json::json!({
            "abi_version": saq_common::ABI_VERSION,
            "compiler_version": saq_common::compiler_version(),
            "target": saq_common::Target::host().triple,
            "optimization": "O2",
            "modules": [{
                "module": "lib.mono",
                "interface": "lib.mono.json",
                "object": "lib.mono.o"
            }]
        })
        .to_string(),
    );
    fs::remove_file(dep_root.join("src/mono.saq")).unwrap();

    let app_root = dir.path().join("app");
    write(
        &app_root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
monolib = { path = "../dep" }
"#,
    );
    write(
        &app_root.join("src/main.saq"),
        r#"module app.main;
import lib.mono;
export fn main() -> i64 {
    print(lib.mono.clamp<i64>(7));
    print("\n");
    print(lib.mono.clamp<bool>(false));
    print("\n");
    return 0;
}
"#,
    );
    let mut app_project = Project::load(&app_root).unwrap();
    let executable = app_root.join("app");
    let result = app_project.build(Some(executable.clone()), &local_options(&app_root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "7\nfalse\n");

    write(
        &app_root.join("src/main.saq"),
        r#"module app.main;
import lib.mono;
export fn main() -> i64 {
    return lib.mono.clamp<string>("missing");
}
"#,
    );
    let mut app_project = Project::load(&app_root).unwrap();
    let result = app_project.build(Some(executable), &local_options(&app_root));
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "B131"),
        "missing monomorphization was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn consumes_binary_module_with_generic_enums() {
    let dir = tempfile::tempdir().unwrap();
    let dep_root = dir.path().join("dep");
    write(
        &dep_root.join("saq.toml"),
        r#"[package]
name = "enumlib"
version = "0.1.0"
entry = "src/enums.saq"

[build]
optimization = "O2"
"#,
    );
    write(
        &dep_root.join("src/enums.saq"),
        r#"module lib.genum;
export enum Maybe<T> {
    Nothing,
    Just(T),
    Pair { first: T, second: T },
}
export fn make(value: i64) -> Maybe<i64> effect pure {
    return Maybe.Just(value);
}
"#,
    );
    let dep_project = Project::load(&dep_root).unwrap();
    let dep_options = dep_project.options();
    let compiled = saq_driver::compile_units(dep_project.units(), &dep_options);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let program = compiled.program.expect("library program");
    let interface = saq_semantic::interface::ModuleInterface::from_program(&program, "lib.genum");
    let json: serde_json::Value = serde_json::from_str(&interface.to_json()).unwrap();
    let maybe = json["enums"]
        .as_array()
        .unwrap()
        .iter()
        .find(|value| value["name"] == "Maybe")
        .expect("Maybe interface");
    assert_eq!(maybe["generics"], serde_json::json!(["T"]), "{json}");
    let codegen = saq_codegen::generate_module(&program, &dep_options, Some("lib.genum"));
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    let bin_dir = dep_root.join(".saq/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let interface_path = bin_dir.join("lib.genum.json");
    fs::write(&interface_path, interface.to_json()).unwrap();
    saq_codegen::compile_object(
        &codegen.ir,
        &bin_dir.join("lib.genum.o"),
        dep_options.optimization,
        &[],
    )
    .unwrap();
    write(
        &bin_dir.join("manifest.json"),
        &serde_json::json!({
            "abi_version": saq_common::ABI_VERSION,
            "compiler_version": saq_common::compiler_version(),
            "target": saq_common::Target::host().triple,
            "optimization": "O2",
            "modules": [{
                "module": "lib.genum",
                "interface": "lib.genum.json",
                "object": "lib.genum.o"
            }]
        })
        .to_string(),
    );

    let app_root = dir.path().join("app");
    write(
        &app_root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
enumlib = { path = "../dep" }
"#,
    );
    write(
        &app_root.join("src/main.saq"),
        r#"module app.main;
import lib.genum;
fn describe(value: lib.genum.Maybe<i64>) -> void effect [io] {
    match value {
        lib.genum.Maybe.Nothing => { print(0); },
        lib.genum.Maybe.Just(number) => { print(number); },
        lib.genum.Maybe.Pair { first, second } => { print(first + second); },
    }
    print("\n");
}
export fn main() -> i64 {
    describe(lib.genum.make(7));
    describe(lib.genum.Maybe.Pair { first: 1, second: 2 });
    return 0;
}
"#,
    );
    fs::remove_file(dep_root.join("src/enums.saq")).unwrap();
    let mut app_project = Project::load(&app_root).unwrap();
    let executable = app_root.join("app");
    let result = app_project.build(Some(executable.clone()), &local_options(&app_root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "7\n3\n");

    let mut interface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&interface_path).unwrap()).unwrap();
    let maybe = interface["enums"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|value| value["name"] == "Maybe")
        .unwrap();
    maybe["generics"] = serde_json::json!(["T", "F"]);
    maybe["constructor_params"] = serde_json::json!([["F", 0]]);
    fs::write(&interface_path, interface.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("zero-arity enum constructor must be rejected"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B131"),
        "zero-arity enum constructor was accepted: {error:?}"
    );
    let _ = executable;
}

#[test]
fn consumes_binary_module_with_generic_frozen_structs() {
    let dir = tempfile::tempdir().unwrap();
    let dep_root = dir.path().join("dep");
    write(
        &dep_root.join("saq.toml"),
        r#"[package]
name = "structlib"
version = "0.1.0"
entry = "src/structs.saq"

[build]
optimization = "O2"
"#,
    );
    write(
        &dep_root.join("src/structs.saq"),
        r#"module lib.gstruct;
@abi(frozen)
export struct Wrapper<T> {
    value: T;
    count: i64;
}
export fn wrap(value: i64) -> Wrapper<i64> effect pure {
    return Wrapper { value: value, count: 1 };
}
"#,
    );
    let dep_project = Project::load(&dep_root).unwrap();
    let dep_options = dep_project.options();
    let compiled = saq_driver::compile_units(dep_project.units(), &dep_options);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let program = compiled.program.expect("library program");
    let interface = saq_semantic::interface::ModuleInterface::from_program(&program, "lib.gstruct");
    let json: serde_json::Value = serde_json::from_str(&interface.to_json()).unwrap();
    let wrapper = json["structs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|value| value["name"] == "Wrapper")
        .expect("Wrapper interface");
    assert_eq!(wrapper["generics"], serde_json::json!(["T"]), "{json}");
    assert_eq!(wrapper["abi"], "frozen", "{json}");
    let codegen = saq_codegen::generate_module(&program, &dep_options, Some("lib.gstruct"));
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    let bin_dir = dep_root.join(".saq/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let interface_path = bin_dir.join("lib.gstruct.json");
    fs::write(&interface_path, interface.to_json()).unwrap();
    saq_codegen::compile_object(
        &codegen.ir,
        &bin_dir.join("lib.gstruct.o"),
        dep_options.optimization,
        &[],
    )
    .unwrap();
    write(
        &bin_dir.join("manifest.json"),
        &serde_json::json!({
            "abi_version": saq_common::ABI_VERSION,
            "compiler_version": saq_common::compiler_version(),
            "target": saq_common::Target::host().triple,
            "optimization": "O2",
            "modules": [{
                "module": "lib.gstruct",
                "interface": "lib.gstruct.json",
                "object": "lib.gstruct.o"
            }]
        })
        .to_string(),
    );

    let app_root = dir.path().join("app");
    write(
        &app_root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
structlib = { path = "../dep" }
"#,
    );
    write(
        &app_root.join("src/main.saq"),
        r#"module app.main;
import lib.gstruct;
export fn main() -> i64 {
    let wrapped = lib.gstruct.wrap(9);
    print(wrapped.value);
    print("\n");
    print(wrapped.count);
    print("\n");
    let named = lib.gstruct.Wrapper<string> { value: "x", count: 2 };
    print(named.value);
    print("\n");
    print(named.count);
    print("\n");
    return 0;
}
"#,
    );
    fs::remove_file(dep_root.join("src/structs.saq")).unwrap();
    let mut app_project = Project::load(&app_root).unwrap();
    let executable = app_root.join("app");
    let result = app_project.build(Some(executable.clone()), &local_options(&app_root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "9\n1\nx\n2\n");

    let mut interface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&interface_path).unwrap()).unwrap();
    let wrapper = interface["structs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|value| value["name"] == "Wrapper")
        .unwrap();
    wrapper["generics"] = serde_json::json!(["T", "F"]);
    wrapper["constructor_params"] = serde_json::json!([["F", 0]]);
    fs::write(&interface_path, interface.to_string()).unwrap();
    let error = match Project::load(&app_root) {
        Ok(_) => panic!("zero-arity struct constructor must be rejected"),
        Err(error) => error,
    };
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "B131"),
        "zero-arity struct constructor was accepted: {error:?}"
    );
    let _ = executable;
}

#[test]
fn consumes_binary_module_with_generic_resilient_struct_accessors() {
    let dir = tempfile::tempdir().unwrap();
    let dep_root = dir.path().join("dep");
    write(
        &dep_root.join("saq.toml"),
        r#"[package]
name = "reslib"
version = "0.1.0"
entry = "src/res.saq"

[build]
optimization = "O2"
"#,
    );
    write(
        &dep_root.join("src/res.saq"),
        r#"module lib.gres;
@abi(resilient)
export struct Holder<T> {
    value: T;
}
export fn make(value: i64) -> Holder<i64> effect pure {
    return Holder { value: value };
}
export fn read(holder: &Holder<i64>) -> i64 effect pure {
    return holder.value;
}
"#,
    );
    let dep_project = Project::load(&dep_root).unwrap();
    let dep_options = dep_project.options();
    let compiled = saq_driver::compile_units(dep_project.units(), &dep_options);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let program = compiled.program.expect("library program");
    let interface = saq_semantic::interface::ModuleInterface::from_program(&program, "lib.gres");
    let json: serde_json::Value = serde_json::from_str(&interface.to_json()).unwrap();
    let holder = json["structs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|value| value["name"] == "Holder")
        .expect("Holder interface");
    assert_eq!(
        holder["accessor_monomorphizations"],
        serde_json::json!(["i64,|"]),
        "{json}"
    );
    let codegen = saq_codegen::generate_module(&program, &dep_options, Some("lib.gres"));
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    assert!(
        codegen
            .ir
            .contains("saq_resilient_get_lib_gres_Holder_value_g"),
        "generic getter symbol missing from library IR"
    );
    assert!(
        codegen
            .ir
            .contains("saq_resilient_set_lib_gres_Holder_value_g"),
        "generic setter symbol missing from library IR"
    );
    let bin_dir = dep_root.join(".saq/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let interface_path = bin_dir.join("lib.gres.json");
    fs::write(&interface_path, interface.to_json()).unwrap();
    saq_codegen::compile_object(
        &codegen.ir,
        &bin_dir.join("lib.gres.o"),
        dep_options.optimization,
        &[],
    )
    .unwrap();
    write(
        &bin_dir.join("manifest.json"),
        &serde_json::json!({
            "abi_version": saq_common::ABI_VERSION,
            "compiler_version": saq_common::compiler_version(),
            "target": saq_common::Target::host().triple,
            "optimization": "O2",
            "modules": [{
                "module": "lib.gres",
                "interface": "lib.gres.json",
                "object": "lib.gres.o"
            }]
        })
        .to_string(),
    );

    let app_root = dir.path().join("app");
    write(
        &app_root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
reslib = { path = "../dep" }
"#,
    );
    write(
        &app_root.join("src/main.saq"),
        r#"module app.main;
import lib.gres;
export fn main() -> i64 {
    let mut holder = lib.gres.make(11);
    print(holder.value);
    print("\n");
    holder.value = 12;
    print(holder.value);
    print("\n");
    print(lib.gres.read(&holder));
    print("\n");
    return 0;
}
"#,
    );
    fs::remove_file(dep_root.join("src/res.saq")).unwrap();
    let mut app_project = Project::load(&app_root).unwrap();
    let executable = app_root.join("app");
    let result = app_project.build(Some(executable.clone()), &local_options(&app_root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "11\n12\n12\n");

    let mut interface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&interface_path).unwrap()).unwrap();
    let holder = interface["structs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|value| value["name"] == "Holder")
        .unwrap();
    holder["accessor_monomorphizations"] = serde_json::json!(["bool,|"]);
    fs::write(&interface_path, interface.to_string()).unwrap();
    let mut app_project = Project::load(&app_root).unwrap();
    let result = app_project.build(Some(executable), &local_options(&app_root));
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("does not export accessor")),
        "missing generic accessor instantiation was accepted: {:?}",
        result.diagnostics
    );
}

#[test]
fn consumes_binary_module_with_nested_resilient_accessors() {
    let dir = tempfile::tempdir().unwrap();
    let dep_root = dir.path().join("dep");
    write(
        &dep_root.join("saq.toml"),
        r#"[package]
name = "nestlib"
version = "0.1.0"
entry = "src/nest.saq"

[build]
optimization = "O2"
"#,
    );
    write(
        &dep_root.join("src/nest.saq"),
        r#"module lib.nested;
@abi(resilient)
export struct Inner {
    value: i64;
}
@abi(resilient)
export struct Outer {
    inner: Inner;
    label: string;
}
export fn make(value: i64) -> Outer effect pure {
    return Outer { inner: Inner { value: value }, label: "old" };
}
"#,
    );
    let dep_project = Project::load(&dep_root).unwrap();
    let dep_options = dep_project.options();
    let compiled = saq_driver::compile_units(dep_project.units(), &dep_options);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let program = compiled.program.expect("library program");
    let interface = saq_semantic::interface::ModuleInterface::from_program(&program, "lib.nested");
    let codegen = saq_codegen::generate_module(&program, &dep_options, Some("lib.nested"));
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    assert!(
        codegen
            .ir
            .contains("saq_resilient_ref_lib_nested_Outer_inner"),
        "nested field ref accessor missing from library IR"
    );
    let bin_dir = dep_root.join(".saq/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::write(bin_dir.join("lib.nested.json"), interface.to_json()).unwrap();
    saq_codegen::compile_object(
        &codegen.ir,
        &bin_dir.join("lib.nested.o"),
        dep_options.optimization,
        &[],
    )
    .unwrap();
    write(
        &bin_dir.join("manifest.json"),
        &serde_json::json!({
            "abi_version": saq_common::ABI_VERSION,
            "compiler_version": saq_common::compiler_version(),
            "target": saq_common::Target::host().triple,
            "optimization": "O2",
            "modules": [{
                "module": "lib.nested",
                "interface": "lib.nested.json",
                "object": "lib.nested.o"
            }]
        })
        .to_string(),
    );
    fs::remove_file(dep_root.join("src/nest.saq")).unwrap();

    let app_root = dir.path().join("app");
    write(
        &app_root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
nestlib = { path = "../dep" }
"#,
    );
    write(
        &app_root.join("src/main.saq"),
        r#"module app.main;
import lib.nested;
export fn main() -> i64 {
    let mut outer = lib.nested.make(3);
    print(outer.inner.value);
    print("\n");
    outer.inner.value = 9;
    print(outer.inner.value);
    print("\n");
    let outer2 = lib.nested.make(4);
    let inner = outer2.inner;
    print(inner.value);
    print("\n");
    let outer3 = lib.nested.make(5);
    print(outer3.label);
    print("\n");
    return 0;
}
"#,
    );
    let mut app_project = Project::load(&app_root).unwrap();
    let executable = app_root.join("app");
    let result = app_project.build(Some(executable.clone()), &local_options(&app_root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "3\n9\n4\nold\n");
}

#[test]
fn consumes_binary_module_with_generic_templates() {
    let dir = tempfile::tempdir().unwrap();
    let dep_root = dir.path().join("dep");
    write(
        &dep_root.join("saq.toml"),
        r#"[package]
name = "templatelib"
version = "0.1.0"
entry = "src/template.saq"

[build]
optimization = "O2"
"#,
    );
    write(
        &dep_root.join("src/template.saq"),
        r#"module lib.template;
@template
export fn clamp<T>(value: T) -> T effect pure
    contract { requires true; ensures true; }
{
    return value;
}
"#,
    );
    let dep_project = Project::load(&dep_root).unwrap();
    let dep_options = dep_project.options();
    let compiled = saq_driver::compile_units(dep_project.units(), &dep_options);
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let program = compiled.program.expect("library program");
    let interface =
        saq_semantic::interface::ModuleInterface::from_program(&program, "lib.template");
    let json: serde_json::Value = serde_json::from_str(&interface.to_json()).unwrap();
    let clamp = json["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["name"] == "clamp")
        .expect("clamp interface");
    let template = clamp["template_source"].as_str().expect("template source");
    assert!(template.contains("fn clamp"), "{template}");
    assert!(template.contains("return value"), "{template}");
    let codegen = saq_codegen::generate_module(&program, &dep_options, Some("lib.template"));
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    let bin_dir = dep_root.join(".saq/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let interface_path = bin_dir.join("lib.template.json");
    fs::write(&interface_path, interface.to_json()).unwrap();
    saq_codegen::compile_object(
        &codegen.ir,
        &bin_dir.join("lib.template.o"),
        dep_options.optimization,
        &[],
    )
    .unwrap();
    write(
        &bin_dir.join("manifest.json"),
        &serde_json::json!({
            "abi_version": saq_common::ABI_VERSION,
            "compiler_version": saq_common::compiler_version(),
            "target": saq_common::Target::host().triple,
            "optimization": "O2",
            "modules": [{
                "module": "lib.template",
                "interface": "lib.template.json",
                "object": "lib.template.o"
            }]
        })
        .to_string(),
    );
    fs::remove_file(dep_root.join("src/template.saq")).unwrap();

    let app_root = dir.path().join("app");
    write(
        &app_root.join("saq.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
entry = "src/main.saq"

[dependencies]
templatelib = { path = "../dep" }
"#,
    );
    write(
        &app_root.join("src/main.saq"),
        r#"module app.main;
import lib.template;
struct Local {
    value: i64;
}
export fn main() -> i64 {
    let value = lib.template.clamp<Local>(Local { value: 9 });
    print(value.value);
    print("\n");
    return 0;
}
"#,
    );
    let mut app_project = Project::load(&app_root).unwrap();
    let executable = app_root.join("app");
    let result = app_project.build(Some(executable.clone()), &local_options(&app_root));
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(run(&executable), "9\n");

    let mut interface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&interface_path).unwrap()).unwrap();
    let clamp = interface["functions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|function| function["name"] == "clamp")
        .unwrap();
    clamp["template_source"] = serde_json::json!(
        "@template\nexport fn clamp<T>(value: T) -> T effect pure { let hidden = secret(); return value; }\n"
    );
    fs::write(&interface_path, interface.to_string()).unwrap();
    let mut app_project = Project::load(&app_root).unwrap();
    let result = app_project.build(Some(executable), &local_options(&app_root));
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("secret")),
        "template with a private dependency was accepted: {:?}",
        result.diagnostics
    );
}
