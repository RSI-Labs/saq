//! Remote worker execution loop.
//!
//! Workers are deliberately stateless: a claimed action carries every source
//! unit and compiler option needed to rebuild the checked program. The worker
//! verifies the module interface hash, compiles one module object, uploads it
//! under the action key, then marks the action complete.

use crate::server_client::ServerClient;
use saq_common::protocol::RemoteCompileAction;
use saq_driver::{compile_units, render_diagnostics, SourceUnit};
use saq_semantic::interface::ModuleInterface;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct WorkerOptions {
    pub server: String,
    pub id: String,
    pub capabilities: Vec<String>,
    pub poll_interval: Duration,
    pub max_actions: Option<usize>,
    pub work_dir: PathBuf,
}

impl WorkerOptions {
    pub fn new(server: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            server: server.into(),
            id: id.into(),
            capabilities: vec!["native".into(), "compile".into()],
            poll_interval: Duration::from_millis(50),
            max_actions: None,
            work_dir: std::env::temp_dir().join(format!("saq-worker-{}", std::process::id())),
        }
    }
}

/// Compile one remote action and return the object bytes.
pub fn execute_action(action: &RemoteCompileAction, work_dir: &Path) -> Result<Vec<u8>, String> {
    if action.compiler_version != saq_common::compiler_version() {
        return Err(format!(
            "action was produced by compiler `{}`, worker has `{}`",
            action.compiler_version,
            saq_common::compiler_version()
        ));
    }
    let target = action
        .units
        .iter()
        .find(|unit| unit.module == action.module)
        .ok_or_else(|| format!("action has no source for module `{}`", action.module))?;
    let source_hash = saq_common::hash_parts([target.path.as_bytes(), target.source.as_bytes()]);
    if source_hash != action.source_hash {
        return Err(format!(
            "source hash mismatch for `{}`: expected {}, got {}",
            action.module, action.source_hash, source_hash
        ));
    }
    let units = action
        .units
        .iter()
        .map(|unit| SourceUnit::new(unit.path.clone(), unit.source.clone()))
        .collect::<Vec<_>>();
    let result = compile_units(units.clone(), &action.options);
    if result.has_errors() {
        return Err(render_diagnostics(&units, &result.diagnostics));
    }
    let program = result
        .program
        .ok_or_else(|| "action analysis produced no program".to_string())?;
    let interface = ModuleInterface::from_program(&program, &action.module);
    if interface.hash() != action.interface_hash {
        return Err(format!(
            "interface hash mismatch for `{}`: expected {}, got {}",
            action.module,
            action.interface_hash,
            interface.hash()
        ));
    }
    let codegen = saq_codegen::generate_module(&program, &action.options, Some(&action.module));
    if codegen.has_errors() {
        return Err(render_diagnostics(&units, &codegen.diagnostics));
    }
    fs::create_dir_all(work_dir).map_err(|error| error.to_string())?;
    let object = work_dir.join(format!("{}.o", action.key));
    if let Err(error) =
        saq_codegen::compile_object(&codegen.ir, &object, action.options.optimization, &[])
    {
        return Err(error);
    }
    let bytes = fs::read(&object).map_err(|error| error.to_string())?;
    let _ = fs::remove_file(&object);
    Ok(bytes)
}

/// Register a worker and consume actions until `stop` is set or the optional
/// action budget is exhausted. Returns the number of successfully completed
/// actions.
pub fn run_worker(options: WorkerOptions, stop: Arc<AtomicBool>) -> Result<usize, String> {
    let client = ServerClient::new(options.server.clone());
    client.register_worker(&options.id, &options.capabilities)?;
    let mut completed = 0usize;
    let mut processed = 0usize;
    while !stop.load(Ordering::SeqCst) {
        if let Some(limit) = options.max_actions {
            if processed >= limit {
                break;
            }
        }
        if client.worker_heartbeat(&options.id).is_err() {
            std::thread::sleep(options.poll_interval);
            continue;
        }
        let action = match client.claim_remote_action(&options.id) {
            Ok(action) => action,
            Err(_) => {
                std::thread::sleep(options.poll_interval);
                continue;
            }
        };
        match action {
            Some(action) => {
                processed += 1;
                let key = action.key.clone();
                match execute_action(&action, &options.work_dir) {
                    Ok(object) => {
                        client.worker_heartbeat(&options.id)?;
                        if let Err(error) =
                            client.put_with_deps(&key, &object, &action.dependencies)
                        {
                            let _ = client.fail_remote_action(&key, &options.id, &error);
                            return Err(error);
                        }
                        match client.complete_remote_action(&key, &options.id, &action.dependencies)
                        {
                            Ok(_) => completed += 1,
                            Err(error) => {
                                let _ = client.fail_remote_action(&key, &options.id, &error);
                                return Err(error);
                            }
                        }
                    }
                    Err(error) => {
                        client.fail_remote_action(&key, &options.id, &error)?;
                    }
                }
            }
            None => std::thread::sleep(options.poll_interval),
        }
    }
    Ok(completed)
}

/// Convenience used by tests and `saq worker --once`.
pub fn run_worker_once(options: WorkerOptions) -> Result<usize, String> {
    let options = WorkerOptions {
        max_actions: Some(1),
        ..options
    };
    run_worker(options, Arc::new(AtomicBool::new(false)))
}

pub fn default_worker_dir() -> PathBuf {
    std::env::temp_dir().join(format!("saq-worker-{}", std::process::id()))
}
