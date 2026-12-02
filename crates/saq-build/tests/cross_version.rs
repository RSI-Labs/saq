use saq_common::protocol::{RemoteCompileAction, RemoteSourceUnit};
use saq_common::CompileOptions;
use saq_semantic::interface::ModuleInterface;

#[test]
fn shared_abi_remote_action_accepts_older_compiler_version() {
    let source = "module lib.math;\nexport fn answer() -> i64 effect pure { return 42; }\n";
    let path = "lib.math.saq";
    let units = vec![RemoteSourceUnit {
        module: "lib.math".into(),
        path: path.into(),
        source: source.into(),
    }];
    let compiled = saq_driver::compile_units(
        vec![saq_driver::SourceUnit::new(path, source)],
        &CompileOptions::default(),
    );
    assert!(!compiled.has_errors(), "{:?}", compiled.diagnostics);
    let program = compiled.program.expect("program");
    let interface = ModuleInterface::from_program(&program, "lib.math");
    let mut older_interface = interface.clone();
    older_interface.compiler_version = "0.0.0-old".into();
    assert_eq!(interface.hash(), older_interface.hash());

    let mut options = CompileOptions::default();
    options.shared_abi = true;
    let action = RemoteCompileAction {
        key: "shared-abi-action".into(),
        module: "lib.math".into(),
        units: units.clone(),
        options: options.clone(),
        source_hash: saq_common::hash_parts([path.as_bytes(), source.as_bytes()]),
        interface_hash: interface.hash(),
        dependencies: Vec::new(),
        compiler_version: "0.0.0-old".into(),
        priority: 0,
        required_capabilities: Vec::new(),
        resource_cost: 1,
    };
    let directory = tempfile::tempdir().unwrap();
    let object = saq_build::remote::execute_action(&action, directory.path()).unwrap();
    assert!(!object.is_empty());

    let mut strict = action;
    strict.options.shared_abi = false;
    let error = saq_build::remote::execute_action(&strict, directory.path()).unwrap_err();
    assert!(error.contains("produced by compiler"), "{error}");
}
