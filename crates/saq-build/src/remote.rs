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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct WorkerOptions {
    pub server: String,
    pub id: String,
    pub capabilities: Vec<String>,
    pub poll_interval: Duration,
    pub max_actions: Option<usize>,
    pub work_dir: PathBuf,
    pub capacity: u32,
    pub token: Option<String>,
    pub ca_cert: Option<PathBuf>,
}

impl WorkerOptions {
    pub fn new(server: impl Into<String>, id: impl Into<String>) -> Self {
        let target = saq_common::Target::host();
        Self {
            server: server.into(),
            id: id.into(),
            capabilities: vec![
                "native".into(),
                "compile".into(),
                format!("target:{}", target.triple),
                format!("os:{}", target.os),
                format!("arch:{}", target.arch),
                format!("compiler:{}", saq_common::compiler_version()),
                format!("abi:{}", saq_common::ABI_VERSION),
            ],
            poll_interval: Duration::from_millis(50),
            max_actions: None,
            work_dir: std::env::temp_dir().join(format!("saq-worker-{}", std::process::id())),
            capacity: 1,
            token: None,
            ca_cert: None,
        }
    }
}

/// Compile one remote action and return the object bytes.
pub fn execute_action(action: &RemoteCompileAction, work_dir: &Path) -> Result<Vec<u8>, String> {
    if action.compiler_version != saq_common::compiler_version() && !action.options.shared_abi {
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
    let capacity = options.capacity.max(1) as usize;
    if capacity == 1 {
        return run_worker_slot(options, stop, None, None, None);
    }
    let internal_stop = Arc::new(AtomicBool::new(false));
    let processed = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(AtomicUsize::new(0));
    let error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mut handles = Vec::new();
    for slot in 0..capacity {
        let mut slot_options = options.clone();
        slot_options.work_dir = options.work_dir.join(format!("slot-{slot}"));
        let stop = Arc::clone(&stop);
        let internal_stop = Arc::clone(&internal_stop);
        let processed = Arc::clone(&processed);
        let completed = Arc::clone(&completed);
        let error = Arc::clone(&error);
        handles.push(std::thread::spawn(move || {
            let result = run_worker_slot(
                slot_options,
                stop,
                Some(Arc::clone(&internal_stop)),
                Some(processed),
                Some(Arc::clone(&completed)),
            );
            if let Err(message) = &result {
                if let Ok(mut error) = error.lock() {
                    if error.is_none() {
                        *error = Some(message.clone());
                    }
                }
                internal_stop.store(true, Ordering::SeqCst);
            }
            result
        }));
    }
    for handle in handles {
        let _ = handle.join();
    }
    if let Some(message) = error.lock().ok().and_then(|error| error.clone()) {
        return Err(message);
    }
    Ok(completed.load(Ordering::SeqCst))
}

fn run_worker_slot(
    options: WorkerOptions,
    stop: Arc<AtomicBool>,
    internal_stop: Option<Arc<AtomicBool>>,
    processed: Option<Arc<AtomicUsize>>,
    completed: Option<Arc<AtomicUsize>>,
) -> Result<usize, String> {
    let client = ServerClient::with_auth(
        options.server.clone(),
        options.token.clone(),
        options.ca_cert.clone(),
    );
    client.register_worker(&options.id, &options.capabilities, options.capacity)?;
    let mut local_completed = 0usize;
    let mut local_processed = 0usize;
    loop {
        if stop.load(Ordering::SeqCst)
            || internal_stop
                .as_ref()
                .map(|stop| stop.load(Ordering::SeqCst))
                .unwrap_or(false)
        {
            break;
        }
        if let Some(limit) = options.max_actions {
            let current = processed
                .as_ref()
                .map(|processed| processed.load(Ordering::SeqCst))
                .unwrap_or(local_processed);
            if current >= limit {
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
                local_processed += 1;
                if let Some(processed) = &processed {
                    processed.fetch_add(1, Ordering::SeqCst);
                }
                let key = action.key.clone();
                match execute_action(&action, &options.work_dir) {
                    Ok(object) => {
                        let _ = client.worker_heartbeat(&options.id);
                        if let Err(error) =
                            client.put_with_deps(&key, &object, &action.dependencies)
                        {
                            let _ = client.fail_remote_action(&key, &options.id, &error);
                            return Err(error);
                        }
                        match client.complete_remote_action(&key, &options.id, &action.dependencies)
                        {
                            Ok(_) => {
                                local_completed += 1;
                                if let Some(completed) = &completed {
                                    completed.fetch_add(1, Ordering::SeqCst);
                                }
                            }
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
    Ok(local_completed)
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
