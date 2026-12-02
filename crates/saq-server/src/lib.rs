//! Global Saq build manager: artifact store, reference graph, leases, pins,
//! trash, cost-aware GC, action deduplication and an operable web dashboard.

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig as RustlsServerConfig, ServerConnection, StreamOwned};
use saq_common::hash_bytes;
use saq_common::protocol::{RegistryKeyEntry, RegistryKeyManifest, RemoteCompileAction};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub mod dashboard;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    pub bind: String,
    pub root: String,
    #[serde(default = "default_cache_size")]
    pub cache_size_bytes: u64,
    #[serde(default = "default_log_size")]
    pub log_size: usize,
    #[serde(default = "default_opt")]
    pub default_optimization: String,
    #[serde(default = "default_true")]
    pub pin_enabled: bool,
    #[serde(default = "default_true")]
    pub trash_enabled: bool,
    #[serde(default = "default_lease")]
    pub lease_seconds: u64,
    #[serde(default = "default_lease")]
    pub lease_grace_seconds: u64,
    #[serde(default = "default_concurrency")]
    pub max_concurrent_compiles: usize,
    /// PEM certificate chain for HTTPS. Requires `tls_key`.
    #[serde(default)]
    pub tls_cert: Option<String>,
    /// PEM private key for HTTPS. Requires `tls_cert`.
    #[serde(default)]
    pub tls_key: Option<String>,
    /// Optional bearer token required by every `/v1/*` API request.
    #[serde(default)]
    pub auth_token: Option<String>,
    /// Mirrors advertised by `GET /v1/discovery`.
    #[serde(default)]
    pub registry_mirrors: Vec<String>,
    /// Public keys associated with registry regions/key IDs.
    #[serde(default)]
    pub registry_keys: Vec<RegistryKeyConfig>,
    /// Region name to ordered mirror URLs.
    #[serde(default)]
    pub registry_regions: BTreeMap<String, Vec<String>>,
    /// Monotonic key-manifest generation.
    #[serde(default = "default_key_generation")]
    pub registry_key_generation: u64,
    /// Key IDs revoked by this registry generation.
    #[serde(default)]
    pub registry_key_revocations: Vec<String>,
    /// PKCS#8 Ed25519 key used to sign the transparency manifest.
    #[serde(default)]
    pub registry_key_signing_key: Option<String>,
}

fn default_key_generation() -> u64 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryKeyConfig {
    pub id: String,
    pub public_key: String,
}

fn default_cache_size() -> u64 {
    8 * 1024 * 1024 * 1024
}
fn default_log_size() -> usize {
    10_000
}
fn default_opt() -> String {
    "O2".into()
}
fn default_true() -> bool {
    true
}
fn default_lease() -> u64 {
    300
}
fn default_concurrency() -> usize {
    8
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:7878".into(),
            root: "~/.saq/global".into(),
            cache_size_bytes: default_cache_size(),
            log_size: default_log_size(),
            default_optimization: default_opt(),
            pin_enabled: true,
            trash_enabled: true,
            lease_seconds: default_lease(),
            lease_grace_seconds: default_lease(),
            max_concurrent_compiles: default_concurrency(),
            tls_cert: None,
            tls_key: None,
            auth_token: None,
            registry_mirrors: Vec::new(),
            registry_keys: Vec::new(),
            registry_regions: BTreeMap::new(),
            registry_key_generation: default_key_generation(),
            registry_key_revocations: Vec::new(),
            registry_key_signing_key: None,
        }
    }
}

impl ServerConfig {
    pub fn load_or_default(path: &Path) -> std::io::Result<Self> {
        if path.is_file() {
            let text = fs::read_to_string(path)?;
            Ok(toml::from_str(&text).unwrap_or_default())
        } else {
            Ok(Self::default())
        }
    }

    pub fn root_path(&self) -> PathBuf {
        expand_tilde(&self.root)
    }
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientDependency {
    pub name: String,
    pub checksum: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub optimization: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub kind: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageVersion {
    pub version: String,
    pub checksum: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub key_id: String,
    #[serde(default)]
    pub yanked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Client {
    pub id: String,
    pub repo: String,
    pub mode: String,
    pub path: String,
    pub host: String,
    pub capabilities: Vec<String>,
    pub registered_at: u64,
    pub last_seen: u64,
    pub dependencies: BTreeMap<String, ClientDependency>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Artifact {
    pub key: String,
    pub size: u64,
    pub created_at: u64,
    pub last_access: u64,
    pub hits: u64,
    pub fetch_cost: f64,
    pub pinned_by: BTreeSet<String>,
    pub deps: BTreeSet<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrashEntry {
    pub key: String,
    pub size: u64,
    pub trashed_at: u64,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActionClaim {
    pub key: String,
    pub client: String,
    pub started_at: u64,
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteActionRecord {
    pub key: String,
    pub action: RemoteCompileAction,
    pub status: String,
    pub submitted_by: String,
    pub submitted_at: u64,
    #[serde(default)]
    pub started_at: Option<u64>,
    #[serde(default)]
    pub finished_at: Option<u64>,
    #[serde(default)]
    pub worker: Option<String>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub artifact: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Worker {
    pub id: String,
    pub capabilities: Vec<String>,
    pub last_seen: u64,
    #[serde(default = "default_worker_capacity")]
    pub capacity: u32,
    #[serde(default)]
    pub current_actions: BTreeSet<String>,
}

fn default_worker_capacity() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub id: u64,
    pub at: u64,
    pub level: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Metrics {
    pub requests: u64,
    pub artifact_hits: u64,
    pub artifact_misses: u64,
    pub cache_bytes_uploaded: u64,
    pub compiles_claimed: u64,
    pub gc_runs: u64,
    pub evicted_artifacts: u64,
    pub evicted_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub clients: BTreeMap<String, Client>,
    pub artifacts: BTreeMap<String, Artifact>,
    pub trash: BTreeMap<String, TrashEntry>,
    pub actions: BTreeMap<String, ActionClaim>,
    #[serde(default)]
    pub compile_queue: BTreeMap<String, RemoteActionRecord>,
    pub workers: BTreeMap<String, Worker>,
    pub config: ServerConfig,
    pub logs: Vec<LogEntry>,
    pub metrics: Metrics,
    pub next_client: u64,
    pub next_log: u64,
    pub started_at: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            clients: BTreeMap::new(),
            artifacts: BTreeMap::new(),
            trash: BTreeMap::new(),
            actions: BTreeMap::new(),
            compile_queue: BTreeMap::new(),
            workers: BTreeMap::new(),
            config: ServerConfig::default(),
            logs: Vec::new(),
            metrics: Metrics::default(),
            next_client: 1,
            next_log: 1,
            started_at: now(),
        }
    }
}

impl State {
    fn log(&mut self, level: &str, message: impl Into<String>) {
        let id = self.next_log;
        self.next_log += 1;
        self.logs.push(LogEntry {
            id,
            at: now(),
            level: level.into(),
            message: message.into(),
        });
        while self.logs.len() > self.config.log_size.max(100) {
            self.logs.remove(0);
        }
    }

    fn cache_bytes(&self) -> u64 {
        self.artifacts.values().map(|artifact| artifact.size).sum()
    }

    fn expire_clients(&mut self) {
        let current = now();
        let lease = self.config.lease_seconds + self.config.lease_grace_seconds;
        let expired = self
            .clients
            .values()
            .filter(|client| current.saturating_sub(client.last_seen) > lease)
            .map(|client| client.id.clone())
            .collect::<Vec<_>>();
        for id in expired {
            if let Some(client) = self.clients.remove(&id) {
                self.log(
                    "warn",
                    format!("client `{id}` lease expired; releasing references"),
                );
                for artifact in self.artifacts.values_mut() {
                    artifact.pinned_by.remove(&id);
                }
                let _ = client;
            }
        }
    }
}

pub struct Manager {
    pub root: PathBuf,
    pub state: State,
}

impl Manager {
    pub fn open(root: PathBuf, config: ServerConfig) -> Self {
        let _ = fs::create_dir_all(root.join("artifacts"));
        let _ = fs::create_dir_all(root.join("trash"));
        let state_path = root.join("state.json");
        let mut state = fs::read_to_string(&state_path)
            .ok()
            .and_then(|text| serde_json::from_str::<State>(&text).ok())
            .unwrap_or_default();
        state.config = config;
        for key in state.artifacts.keys().cloned().collect::<Vec<_>>() {
            if !artifact_path(&root, &key).is_file() {
                state.artifacts.remove(&key);
            }
        }
        Self { root, state }
    }

    pub fn save(&self) {
        let _ = fs::create_dir_all(&self.root);
        let path = self.root.join("state.json");
        let temporary = self
            .root
            .join(format!("state.json.tmp.{}", std::process::id()));
        if let Ok(json) = serde_json::to_vec_pretty(&self.state) {
            if fs::write(&temporary, json).is_ok() {
                let _ = fs::rename(&temporary, &path);
            }
        }
    }

    fn artifact_file(&self, key: &str) -> PathBuf {
        artifact_path(&self.root, key)
    }

    fn trash_file(&self, key: &str) -> PathBuf {
        self.root.join("trash").join(safe_key(key))
    }

    fn packages_root(&self) -> PathBuf {
        self.root.join("packages")
    }

    pub fn publish_package(
        &mut self,
        name: &str,
        version: &str,
        bundle: &[u8],
        signature: &str,
    ) -> Result<PackageVersion, String> {
        self.publish_package_with_key(name, version, bundle, signature, "")
    }

    pub fn publish_package_with_key(
        &mut self,
        name: &str,
        version: &str,
        bundle: &[u8],
        signature: &str,
        key_id: &str,
    ) -> Result<PackageVersion, String> {
        let name =
            safe_package_component(name).ok_or_else(|| "invalid package name".to_string())?;
        let version =
            safe_package_component(version).ok_or_else(|| "invalid package version".to_string())?;
        let value: serde_json::Value = serde_json::from_slice(bundle)
            .map_err(|error| format!("invalid package bundle: {error}"))?;
        if value.get("name").and_then(|value| value.as_str()) != Some(name) {
            return Err("bundle name does not match publish request".into());
        }
        if value.get("version").and_then(|value| value.as_str()) != Some(version) {
            return Err("bundle version does not match publish request".into());
        }
        if !value
            .get("files")
            .map(serde_json::Value::is_object)
            .unwrap_or(false)
        {
            return Err("bundle files must be an object".into());
        }
        let directory = self.packages_root().join(name);
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let bundle_path = directory.join(format!("{version}.saqpkg"));
        let metadata_path = directory.join(format!("{version}.json"));
        let temporary = directory.join(format!(".{version}.{}.tmp", std::process::id()));
        fs::write(&temporary, bundle).map_err(|error| error.to_string())?;
        fs::rename(&temporary, &bundle_path).map_err(|error| error.to_string())?;
        let package = PackageVersion {
            version: version.to_string(),
            checksum: hash_bytes(bundle),
            signature: signature.to_string(),
            key_id: key_id.to_string(),
            yanked: false,
        };
        let metadata = serde_json::to_vec_pretty(&package).map_err(|error| error.to_string())?;
        fs::write(&metadata_path, metadata).map_err(|error| error.to_string())?;
        self.state.log(
            "info",
            format!(
                "published package `{name}` {version} ({})",
                &package.checksum[..package.checksum.len().min(12)]
            ),
        );
        self.save();
        Ok(package)
    }

    pub fn package_index(&self, name: &str) -> Vec<PackageVersion> {
        let Some(name) = safe_package_component(name) else {
            return Vec::new();
        };
        let directory = self.packages_root().join(name);
        let Ok(entries) = fs::read_dir(&directory) else {
            return Vec::new();
        };
        let mut versions = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(package) = serde_json::from_str::<PackageVersion>(&text) {
                    versions.push(package);
                }
            }
        }
        versions.sort_by(|a, b| a.version.cmp(&b.version));
        versions
    }

    pub fn package_bundle(&self, name: &str, version: &str) -> Option<Vec<u8>> {
        let name = safe_package_component(name)?;
        let version = safe_package_component(version)?;
        let path = self
            .packages_root()
            .join(name)
            .join(format!("{version}.saqpkg"));
        fs::read(path).ok()
    }

    pub fn register_client(&mut self, body: RegisterClient) -> Client {
        let id = body.id.filter(|id| !id.is_empty()).unwrap_or_else(|| {
            let id = format!("client-{}", self.state.next_client);
            self.state.next_client += 1;
            id
        });
        let current = now();
        let client = Client {
            id: id.clone(),
            repo: body.repo,
            mode: body.mode.unwrap_or_else(|| "native".into()),
            path: body.path,
            host: body.host.unwrap_or_default(),
            capabilities: body.capabilities,
            registered_at: current,
            last_seen: current,
            dependencies: BTreeMap::new(),
        };
        self.state.clients.insert(id.clone(), client.clone());
        self.state.log(
            "info",
            format!(
                "client `{id}` registered ({} references)",
                client.dependencies.len()
            ),
        );
        self.save();
        client
    }

    pub fn heartbeat(&mut self, id: &str) -> Result<(), String> {
        let Some(client) = self.state.clients.get_mut(id) else {
            return Err(format!("unknown client `{id}`"));
        };
        client.last_seen = now();
        self.save();
        Ok(())
    }

    pub fn remove_client(&mut self, id: &str) -> Result<Vec<String>, String> {
        let Some(client) = self.state.clients.remove(id) else {
            return Err(format!("unknown client `{id}`"));
        };
        for artifact in self.state.artifacts.values_mut() {
            artifact.pinned_by.remove(id);
        }
        self.state.log(
            "info",
            format!(
                "client `{id}` removed; {} dependencies released",
                client.dependencies.len()
            ),
        );
        let report = self.gc(false);
        self.save();
        Ok(report.trashed)
    }

    pub fn add_dependency(&mut self, client_id: &str, dep: ClientDependency) -> Result<(), String> {
        let Some(client) = self.state.clients.get_mut(client_id) else {
            return Err(format!("unknown client `{client_id}`"));
        };
        client.last_seen = now();
        client.dependencies.insert(dep.name.clone(), dep.clone());
        self.state.log(
            "info",
            format!(
                "client `{client_id}` references `{}` ({})",
                dep.name, dep.checksum
            ),
        );
        self.save();
        Ok(())
    }

    pub fn remove_dependency(&mut self, client_id: &str, name: &str) -> Result<(), String> {
        let Some(client) = self.state.clients.get_mut(client_id) else {
            return Err(format!("unknown client `{client_id}`"));
        };
        client.dependencies.remove(name);
        client.last_seen = now();
        self.state
            .log("info", format!("client `{client_id}` released `{name}`"));
        self.gc(false);
        self.save();
        Ok(())
    }

    pub fn put_artifact(
        &mut self,
        key: &str,
        bytes: Vec<u8>,
        deps: Vec<String>,
    ) -> Result<Artifact, String> {
        let key = safe_key(key);
        if key.is_empty() {
            return Err("invalid artifact key".into());
        }
        let path = self.artifact_file(&key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(&path, &bytes).map_err(|error| error.to_string())?;
        let size = bytes.len() as u64;
        self.state.metrics.cache_bytes_uploaded += size;
        let current = now();
        let artifact = self
            .state
            .artifacts
            .entry(key.clone())
            .and_modify(|artifact| {
                artifact.size = size;
                artifact.last_access = current;
                artifact.deps.extend(deps.iter().cloned());
            })
            .or_insert_with(|| Artifact {
                key: key.clone(),
                size,
                created_at: current,
                last_access: current,
                hits: 0,
                fetch_cost: 1.0,
                pinned_by: BTreeSet::new(),
                deps: deps.into_iter().collect(),
            })
            .clone();
        self.state.artifacts.insert(key.clone(), artifact.clone());
        self.state
            .log("info", format!("artifact `{key}` stored ({} bytes)", size));
        self.save();
        Ok(artifact)
    }

    pub fn lookup(&mut self, key: &str) -> Option<Artifact> {
        let key = safe_key(key);
        let mut artifact = self.state.artifacts.get(&key).cloned()?;
        if !self.artifact_file(&key).is_file() {
            self.state.artifacts.remove(&key);
            return None;
        }
        artifact.hits += 1;
        artifact.last_access = now();
        self.state.artifacts.insert(key.clone(), artifact.clone());
        self.state.metrics.artifact_hits += 1;
        self.save();
        Some(artifact)
    }

    pub fn read_artifact(&mut self, key: &str) -> Option<Vec<u8>> {
        let key = safe_key(key);
        let path = self.artifact_file(&key);
        if !path.is_file() {
            return None;
        }
        fs::read(path).ok()
    }

    pub fn pin(&mut self, key: &str, client: &str) -> Result<(), String> {
        let key = safe_key(key);
        let Some(artifact) = self.state.artifacts.get_mut(&key) else {
            return Err(format!("unknown artifact `{key}`"));
        };
        artifact.pinned_by.insert(client.to_string());
        self.state
            .log("info", format!("artifact `{key}` pinned by `{client}`"));
        self.save();
        Ok(())
    }

    pub fn unpin(&mut self, key: &str, client: &str) -> Result<(), String> {
        let key = safe_key(key);
        let Some(artifact) = self.state.artifacts.get_mut(&key) else {
            return Err(format!("unknown artifact `{key}`"));
        };
        artifact.pinned_by.remove(client);
        self.state
            .log("info", format!("artifact `{key}` unpinned by `{client}`"));
        self.save();
        Ok(())
    }

    pub fn claim_action(&mut self, key: &str, client: &str) -> bool {
        let key = safe_key(key);
        if let Some(existing) = self.state.actions.get(&key) {
            if existing.status == "running" {
                return false;
            }
        }
        if self.state.actions.len() >= self.state.config.max_concurrent_compiles {
            return false;
        }
        self.state.actions.insert(
            key.clone(),
            ActionClaim {
                key: key.clone(),
                client: client.into(),
                started_at: now(),
                status: "running".into(),
            },
        );
        self.state.metrics.compiles_claimed += 1;
        self.state.log(
            "info",
            format!("compile action `{key}` claimed by `{client}`"),
        );
        self.save();
        true
    }

    pub fn complete_action(&mut self, key: &str) -> Result<(), String> {
        let key = safe_key(key);
        self.state
            .actions
            .remove(&key)
            .ok_or_else(|| format!("unknown action `{key}`"))?;
        self.state
            .log("info", format!("compile action `{key}` completed"));
        self.save();
        Ok(())
    }

    pub fn submit_remote_action(
        &mut self,
        mut action: RemoteCompileAction,
        client: &str,
    ) -> RemoteActionRecord {
        action.key = safe_key(&action.key);
        if let Some(existing) = self.state.compile_queue.get(&action.key) {
            return existing.clone();
        }
        let key = action.key.clone();
        let record = RemoteActionRecord {
            key,
            action,
            status: "queued".into(),
            submitted_by: client.to_string(),
            submitted_at: now(),
            started_at: None,
            finished_at: None,
            worker: None,
            attempts: 0,
            artifact: None,
            error: None,
        };
        self.state
            .compile_queue
            .insert(record.action.key.clone(), record.clone());
        self.state.log(
            "info",
            format!("remote action `{}` queued by `{client}`", record.action.key),
        );
        self.save();
        record
    }

    pub fn remote_action_record(&self, key: &str) -> Option<RemoteActionRecord> {
        self.state.compile_queue.get(&safe_key(key)).cloned()
    }

    fn requeue_stale_actions(&mut self) {
        let current = now();
        let timeout = self
            .state
            .config
            .lease_seconds
            .saturating_add(self.state.config.lease_grace_seconds);
        let stale = self
            .state
            .compile_queue
            .iter()
            .filter(|(_, record)| record.status == "running")
            .filter(|(_, record)| {
                record
                    .worker
                    .as_ref()
                    .and_then(|worker| self.state.workers.get(worker))
                    .map(|worker| current.saturating_sub(worker.last_seen) > timeout)
                    .unwrap_or(true)
            })
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in stale {
            if let Some(record) = self.state.compile_queue.get_mut(&key) {
                if let Some(worker) = record.worker.clone() {
                    if let Some(worker) = self.state.workers.get_mut(&worker) {
                        worker.current_actions.remove(&key);
                    }
                }
                record.status = "queued".into();
                record.worker = None;
                record.started_at = None;
                record.error = Some("worker lease expired; action requeued".into());
                self.state.log(
                    "warn",
                    format!("remote action `{key}` requeued after worker lease"),
                );
            }
        }
    }

    pub fn claim_next_remote_action(&mut self, worker_id: &str) -> Option<RemoteCompileAction> {
        self.requeue_stale_actions();
        let Some(worker) = self.state.workers.get(worker_id) else {
            return None;
        };
        if worker.capacity == 1 {
            if let Some(current) = worker.current_actions.iter().next().cloned() {
                if let Some(record) = self.state.compile_queue.get(&current) {
                    if record.status == "running" && record.worker.as_deref() == Some(worker_id) {
                        return Some(record.action.clone());
                    }
                }
            }
        }
        if worker.current_actions.len() >= worker.capacity as usize {
            return None;
        }
        let running = self
            .state
            .compile_queue
            .values()
            .filter(|record| record.status == "running")
            .count();
        if running >= self.state.config.max_concurrent_compiles {
            return None;
        }
        let capabilities = worker.capabilities.iter().cloned().collect::<BTreeSet<_>>();
        let capacity = worker.capacity;
        if let Some(worker) = self.state.workers.get_mut(worker_id) {
            worker.last_seen = now();
        }
        let selected = self
            .state
            .compile_queue
            .iter()
            .filter(|(_, record)| record.status == "queued")
            .filter(|(_, record)| {
                record.action.resource_cost <= capacity
                    && record
                        .action
                        .required_capabilities
                        .iter()
                        .all(|capability| capabilities.contains(capability))
            })
            .min_by(|(_, a), (_, b)| {
                b.action
                    .priority
                    .cmp(&a.action.priority)
                    .then(a.submitted_at.cmp(&b.submitted_at))
            })
            .map(|(key, _)| key.clone())?;
        let current = now();
        let action = {
            let record = self.state.compile_queue.get_mut(&selected)?;
            record.status = "running".into();
            record.worker = Some(worker_id.to_string());
            record.started_at = Some(current);
            record.attempts += 1;
            record.error = None;
            record.action.clone()
        };
        if let Some(worker) = self.state.workers.get_mut(worker_id) {
            worker.current_actions.insert(selected.clone());
            worker.last_seen = current;
        }
        self.state.metrics.compiles_claimed += 1;
        self.state.log(
            "info",
            format!("remote action `{selected}` claimed by worker `{worker_id}`"),
        );
        self.save();
        Some(action)
    }

    pub fn worker_heartbeat(&mut self, worker_id: &str) -> Result<(), String> {
        let Some(worker) = self.state.workers.get_mut(worker_id) else {
            return Err(format!("unknown worker `{worker_id}`"));
        };
        worker.last_seen = now();
        self.save();
        Ok(())
    }

    pub fn complete_remote_action(
        &mut self,
        key: &str,
        worker_id: &str,
        deps: &[String],
    ) -> Result<RemoteActionRecord, String> {
        let key = safe_key(key);
        let artifact_key = key.clone();
        if !self.state.artifacts.contains_key(&artifact_key)
            && !self.artifact_file(&artifact_key).is_file()
        {
            return Err("action artifact has not been uploaded".into());
        }
        let record = self
            .state
            .compile_queue
            .get_mut(&key)
            .ok_or_else(|| format!("unknown remote action `{key}`"))?;
        if record.status == "completed" {
            return Ok(record.clone());
        }
        if record.status != "running" {
            return Err(format!("action `{key}` is not running"));
        }
        if record.worker.as_deref() != Some(worker_id) {
            return Err(format!("action `{key}` is owned by another worker"));
        }
        record.status = "completed".into();
        record.finished_at = Some(now());
        record.artifact = Some(artifact_key.clone());
        record.error = None;
        let module = record.action.module.clone();
        let submitted_by = record.submitted_by.clone();
        let worker = record.worker.clone();
        if let Some(worker) = worker {
            if let Some(worker) = self.state.workers.get_mut(&worker) {
                worker.current_actions.remove(&key);
                worker.last_seen = now();
            }
        }
        if let Some(artifact) = self.state.artifacts.get_mut(&artifact_key) {
            artifact.deps.extend(deps.iter().cloned());
        }
        if let Some(client) = self.state.clients.get_mut(&submitted_by) {
            client.dependencies.insert(
                module.clone(),
                ClientDependency {
                    name: module,
                    checksum: artifact_key.clone(),
                    version: None,
                    optimization: None,
                    target: None,
                    kind: "module".into(),
                },
            );
        }
        let record = record.clone();
        self.state.log(
            "info",
            format!("remote action `{key}` completed by worker `{worker_id}`"),
        );
        self.save();
        Ok(record)
    }

    pub fn fail_remote_action(
        &mut self,
        key: &str,
        worker_id: &str,
        error: impl Into<String>,
    ) -> Result<RemoteActionRecord, String> {
        let key = safe_key(key);
        let record = self
            .state
            .compile_queue
            .get_mut(&key)
            .ok_or_else(|| format!("unknown remote action `{key}`"))?;
        if record.status == "failed" {
            return Ok(record.clone());
        }
        if record.worker.as_deref() != Some(worker_id) {
            return Err(format!("action `{key}` is owned by another worker"));
        }
        record.status = "failed".into();
        record.finished_at = Some(now());
        record.error = Some(error.into());
        if let Some(worker) = record.worker.clone() {
            if let Some(worker) = self.state.workers.get_mut(&worker) {
                worker.current_actions.remove(&key);
                worker.last_seen = now();
            }
        }
        let record = record.clone();
        self.state.log(
            "warn",
            format!("remote action `{key}` failed by `{worker_id}`"),
        );
        self.save();
        Ok(record)
    }

    pub fn register_worker(
        &mut self,
        id: String,
        capabilities: Vec<String>,
        capacity: u32,
    ) -> Worker {
        let capacity = capacity.max(1);
        let worker = if let Some(worker) = self.state.workers.get_mut(&id) {
            worker.capabilities = capabilities;
            worker.capacity = capacity;
            worker.last_seen = now();
            worker.clone()
        } else {
            let worker = Worker {
                id: id.clone(),
                capabilities,
                last_seen: now(),
                capacity,
                current_actions: BTreeSet::new(),
            };
            self.state.workers.insert(id, worker.clone());
            worker
        };
        self.state
            .log("info", format!("worker `{}` registered", worker.id));
        self.save();
        worker
    }

    pub fn gc(&mut self, dry_run: bool) -> GcReport {
        self.state.expire_clients();
        let pin_enabled = self.state.config.pin_enabled;
        let mut roots = BTreeSet::new();
        for client in self.state.clients.values() {
            for dep in client.dependencies.values() {
                roots.insert(safe_key(&dep.checksum));
                roots.insert(safe_key(&dep.name));
            }
        }
        if pin_enabled {
            for artifact in self.state.artifacts.values() {
                if !artifact.pinned_by.is_empty() {
                    roots.insert(artifact.key.clone());
                }
            }
        }
        // Reachable dependencies.
        let mut stack = roots.iter().cloned().collect::<Vec<_>>();
        while let Some(key) = stack.pop() {
            if let Some(artifact) = self.state.artifacts.get(&key) {
                for dep in artifact.deps.iter() {
                    if roots.insert(dep.clone()) {
                        stack.push(dep.clone());
                    }
                }
            }
        }

        let mut report = GcReport::default();
        let mut candidates = self
            .state
            .artifacts
            .values()
            .filter(|artifact| {
                (!roots.contains(&artifact.key)
                    || self.state.cache_bytes() > self.state.config.cache_size_bytes)
                    && (!pin_enabled || artifact.pinned_by.is_empty())
            })
            .cloned()
            .collect::<Vec<_>>();
        // Cost-aware ordering: lower score is evicted first.
        candidates.sort_by(|a, b| {
            score(a)
                .partial_cmp(&score(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for artifact in candidates {
            let over_limit = self.state.cache_bytes() > self.state.config.cache_size_bytes;
            let unreferenced = !roots.contains(&artifact.key);
            if !unreferenced && !over_limit {
                continue;
            }
            report.trashed.push(artifact.key.clone());
            report.bytes += artifact.size;
            if dry_run {
                continue;
            }
            let file = self.artifact_file(&artifact.key);
            if self.state.config.trash_enabled {
                let trashed = self.trash_file(&artifact.key);
                let _ = fs::create_dir_all(trashed.parent().unwrap_or(Path::new(".")));
                let _ = fs::rename(&file, &trashed);
                self.state.trash.insert(
                    artifact.key.clone(),
                    TrashEntry {
                        key: artifact.key.clone(),
                        size: artifact.size,
                        trashed_at: now(),
                        reason: if unreferenced {
                            "unreferenced".into()
                        } else {
                            "cache-limit".into()
                        },
                    },
                );
            } else {
                let _ = fs::remove_file(&file);
            }
            self.state.artifacts.remove(&artifact.key);
            self.state.metrics.evicted_artifacts += 1;
            self.state.metrics.evicted_bytes += artifact.size;
        }
        self.state.metrics.gc_runs += 1;
        self.state.log(
            "info",
            format!(
                "gc{}: {} artifact(s), {} bytes",
                if dry_run { " (dry run)" } else { "" },
                report.trashed.len(),
                report.bytes
            ),
        );
        if !dry_run {
            self.save();
        }
        report
    }

    pub fn restore(&mut self, key: &str) -> Result<(), String> {
        let key = safe_key(key);
        let Some(entry) = self.state.trash.remove(&key) else {
            return Err(format!("artifact `{key}` is not in trash"));
        };
        let source = self.trash_file(&key);
        let target = self.artifact_file(&key);
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::rename(&source, &target).map_err(|error| error.to_string())?;
        let current = now();
        self.state.artifacts.insert(
            key.clone(),
            Artifact {
                key: key.clone(),
                size: entry.size,
                created_at: current,
                last_access: current,
                hits: 0,
                fetch_cost: 1.0,
                pinned_by: BTreeSet::new(),
                deps: BTreeSet::new(),
            },
        );
        self.state
            .log("info", format!("artifact `{key}` restored from trash"));
        self.save();
        Ok(())
    }

    pub fn status_json(&self) -> serde_json::Value {
        serde_json::json!({
            "clients": self.state.clients.len(),
            "artifacts": self.state.artifacts.len(),
            "trash": self.state.trash.len(),
            "actions": self.state.actions.len(),
            "compile_actions": self.state.compile_queue.len(),
            "queued_actions": self
                .state
                .compile_queue
                .values()
                .filter(|record| record.status == "queued")
                .count(),
            "running_actions": self
                .state
                .compile_queue
                .values()
                .filter(|record| record.status == "running")
                .count(),
            "workers": self.state.workers.len(),
            "cache_bytes": self.state.cache_bytes(),
            "cache_limit": self.state.config.cache_size_bytes,
            "pin_enabled": self.state.config.pin_enabled,
            "trash_enabled": self.state.config.trash_enabled,
            "default_optimization": self.state.config.default_optimization,
            "metrics": self.state.metrics,
            "uptime_seconds": now().saturating_sub(self.state.started_at),
        })
    }
}

#[derive(Default, Clone, Debug, Serialize)]
pub struct GcReport {
    pub trashed: Vec<String>,
    pub bytes: u64,
}

fn score(artifact: &Artifact) -> f64 {
    let age = now().saturating_sub(artifact.last_access) as f64;
    artifact.hits as f64 * 100.0 + artifact.fetch_cost * 10.0 - age / 60.0
}

#[derive(Clone, Debug, Deserialize)]
pub struct RegisterClient {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

pub struct ServerHandle {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl ServerHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

pub struct Server {
    pub manager: Arc<Mutex<Manager>>,
    listener: TcpListener,
    pub addr: SocketAddr,
    tls: Option<Arc<RustlsServerConfig>>,
}

impl Server {
    pub fn bind(config: ServerConfig) -> std::io::Result<Self> {
        let tls = load_tls_config(&config)?;
        let root = config.root_path();
        let manager = Manager::open(root, config);
        let listener = TcpListener::bind(&manager.state.config.bind)?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            manager: Arc::new(Mutex::new(manager)),
            listener,
            addr,
            tls,
        })
    }

    pub fn serve(self) -> std::io::Result<ServerHandle> {
        let stop = Arc::new(AtomicBool::new(false));
        let manager = Arc::clone(&self.manager);
        let listener = self.listener;
        let addr = self.addr;
        let tls = self.tls;
        let stop_thread = Arc::clone(&stop);
        let join = thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let manager = Arc::clone(&manager);
                        let tls = tls.clone();
                        thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                            if let Some(tls) = tls {
                                if let Ok(connection) = ServerConnection::new(tls) {
                                    let mut stream = StreamOwned::new(connection, stream);
                                    let _ = handle_connection(&mut stream, manager);
                                    stream.conn.send_close_notify();
                                    let _ = stream.flush();
                                }
                            } else {
                                let mut stream = stream;
                                let _ = handle_connection(&mut stream, manager);
                            }
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(ServerHandle {
            addr,
            stop,
            join: Some(join),
        })
    }
}

fn load_tls_config(config: &ServerConfig) -> std::io::Result<Option<Arc<RustlsServerConfig>>> {
    match (&config.tls_cert, &config.tls_key) {
        (None, None) => Ok(None),
        (Some(_), None) | (None, Some(_)) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "both tls_cert and tls_key are required",
        )),
        (Some(cert), Some(key)) => {
            let mut cert_reader = BufReader::new(fs::File::open(cert)?);
            let certs = rustls_pemfile::certs(&mut cert_reader)
                .collect::<Result<Vec<CertificateDer<'static>>, _>>()
                .map_err(std::io::Error::other)?;
            if certs.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "TLS certificate file contains no certificates",
                ));
            }
            let mut key_reader = BufReader::new(fs::File::open(key)?);
            let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)
                .map_err(std::io::Error::other)?
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "TLS key file contains no private key",
                    )
                })?;
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let tls = RustlsServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(std::io::Error::other)?
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .map_err(std::io::Error::other)?;
            Ok(Some(Arc::new(tls)))
        }
    }
}

fn artifact_path(root: &Path, key: &str) -> PathBuf {
    let key = safe_key(key);
    if key.len() >= 2 {
        root.join("artifacts").join(&key[..2]).join(&key)
    } else {
        root.join("artifacts").join(&key)
    }
}

fn safe_package_component(value: &str) -> Option<&str> {
    if value.is_empty() || value == "." || value == ".." {
        return None;
    }
    if value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' || ch == '+')
    {
        Some(value)
    } else {
        None
    }
}

fn safe_key(key: &str) -> String {
    key.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-' || *ch == '.')
        .collect()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn handle_connection<S: Read + Write>(
    mut stream: S,
    manager: Arc<Mutex<Manager>>,
) -> std::io::Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end;
    loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(index) = find_header_end(&buffer) {
            header_end = index;
            break;
        }
        if buffer.len() > 64 * 1024 {
            return respond_json(
                &mut stream,
                431,
                serde_json::json!({"error":"headers too large"}),
            );
        }
    }
    let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut pieces = request_line.split_whitespace();
    let method = pieces.next().unwrap_or("GET").to_string();
    let target = pieces.next().unwrap_or("/").to_string();
    let mut content_length = 0usize;
    let mut deps = Vec::new();
    let mut authorization: Option<String> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "content-length" => content_length = value.trim().parse().unwrap_or(0),
                "x-saq-deps" => {
                    deps = value
                        .trim()
                        .split(',')
                        .filter(|value| !value.is_empty())
                        .map(ToString::to_string)
                        .collect()
                }
                "authorization" => authorization = Some(value.trim().to_string()),
                _ => {}
            }
        }
    }
    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    if path.starts_with("/v1/") {
        let required = {
            let state = manager.lock().unwrap();
            state.state.config.auth_token.clone()
        };
        if let Some(token) = required.filter(|token| !token.is_empty()) {
            let expected = format!("Bearer {token}");
            if authorization.as_deref() != Some(expected.as_str()) {
                return respond_json(
                    &mut stream,
                    401,
                    serde_json::json!({"error":"unauthorized"}),
                );
            }
        }
    }
    let response = route(&method, path, query, &body, &deps, &manager);
    match response {
        Response::Json(status, value) => respond_json(&mut stream, status, value),
        Response::Html(status, html) => respond(
            &mut stream,
            status,
            "text/html; charset=utf-8",
            html.as_bytes(),
        ),
        Response::Bytes(status, bytes) => {
            respond(&mut stream, status, "application/octet-stream", &bytes)
        }
        Response::Text(status, text) => respond(
            &mut stream,
            status,
            "text/plain; charset=utf-8",
            text.as_bytes(),
        ),
    }
}

fn hex_encode_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn signed_key_manifest(config: &ServerConfig) -> (RegistryKeyManifest, String) {
    let revoked = config
        .registry_key_revocations
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    let keys = config
        .registry_keys
        .iter()
        .map(|key| RegistryKeyEntry {
            id: key.id.clone(),
            public_key: key.public_key.clone(),
            revoked: revoked.contains(&key.id),
        })
        .collect::<Vec<_>>();
    let issued_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let manifest = RegistryKeyManifest {
        generation: config.registry_key_generation,
        issued_at,
        keys,
        revoked: revoked.into_iter().collect(),
        regions: config.registry_regions.clone(),
    };
    let signature = config
        .registry_key_signing_key
        .as_deref()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| ring::signature::Ed25519KeyPair::from_pkcs8(&bytes).ok())
        .and_then(|key| {
            serde_json::to_vec(&manifest)
                .ok()
                .map(|bytes| hex_encode_bytes(key.sign(&bytes).as_ref()))
        })
        .unwrap_or_default();
    (manifest, signature)
}

enum Response {
    Json(u16, serde_json::Value),
    Html(u16, String),
    Bytes(u16, Vec<u8>),
    Text(u16, String),
}

fn route(
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    deps: &[String],
    manager: &Arc<Mutex<Manager>>,
) -> Response {
    if method == "GET" && path == "/" {
        return Response::Html(200, dashboard::render());
    }
    if method == "GET" && path == "/metrics" {
        let manager = manager.lock().unwrap();
        return Response::Text(200, dashboard::metrics(&manager));
    }
    let mut state = manager.lock().unwrap();
    state.state.metrics.requests += 1;
    if method == "GET" && path == "/v1/status" {
        return Response::Json(200, state.status_json());
    }
    if method == "GET" && path == "/v1/discovery" {
        let (key_manifest, key_signature) = signed_key_manifest(&state.state.config);
        return Response::Json(
            200,
            serde_json::json!({
                "service": "saq-registry",
                "version": "0.1.0",
                "registry": state.state.config.bind,
                "mirrors": state.state.config.registry_mirrors,
                "regions": state.state.config.registry_regions,
                "keys": state.state.config.registry_keys,
                "key_manifest": key_manifest,
                "key_signature": key_signature,
                "ttl_seconds": 30,
            }),
        );
    }
    if method == "GET" && path == "/v1/keys" {
        let (key_manifest, key_signature) = signed_key_manifest(&state.state.config);
        return Response::Json(
            200,
            serde_json::json!({
                "service": "saq-registry",
                "regions": state.state.config.registry_regions,
                "keys": state.state.config.registry_keys,
                "key_manifest": key_manifest,
                "key_signature": key_signature,
            }),
        );
    }
    if method == "POST" && path == "/v1/packages" {
        let value = serde_json::from_slice::<serde_json::Value>(body)
            .unwrap_or_else(|_| serde_json::json!({}));
        let name = value
            .get("name")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let version = value
            .get("version")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let bundle = value
            .get("bundle")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let signature = value
            .get("signature")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let key_id = value
            .get("key_id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        return match state.publish_package_with_key(
            name,
            version,
            bundle.as_bytes(),
            signature,
            key_id,
        ) {
            Ok(package) => Response::Json(200, serde_json::json!({"package": package})),
            Err(error) => Response::Json(400, serde_json::json!({"error": error})),
        };
    }
    if method == "GET" && path == "/v1/packages" {
        let mut packages = Vec::new();
        if let Ok(entries) = fs::read_dir(state.packages_root()) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    if let Some(name) = entry.file_name().to_str() {
                        packages.push(name.to_string());
                    }
                }
            }
        }
        packages.sort();
        return Response::Json(200, serde_json::json!({ "packages": packages }));
    }
    if let Some(rest) = path.strip_prefix("/v1/packages/") {
        let mut parts = rest.split('/');
        let name = percent_decode(parts.next().unwrap_or(""));
        let version = parts.next().map(percent_decode);
        return match (method, version) {
            ("GET", None) => Response::Json(
                200,
                serde_json::json!({
                    "name": name,
                    "versions": state.package_index(&name),
                }),
            ),
            ("GET", Some(version)) => match state.package_bundle(&name, &version) {
                Some(bytes) => Response::Bytes(200, bytes),
                None => Response::Json(404, serde_json::json!({"error":"package not found"})),
            },
            _ => Response::Json(405, serde_json::json!({"error":"method not allowed"})),
        };
    }
    if method == "GET" && path == "/v1/clients" {
        return Response::Json(200, serde_json::json!({ "clients": state.state.clients }));
    }
    if method == "GET" && path == "/v1/artifacts" {
        return Response::Json(
            200,
            serde_json::json!({ "artifacts": state.state.artifacts }),
        );
    }
    if method == "GET" && path == "/v1/references" {
        return Response::Json(
            200,
            serde_json::json!({
                "clients": state.state.clients,
                "artifacts": state.state.artifacts,
            }),
        );
    }
    if method == "GET" && path == "/v1/trash" {
        return Response::Json(200, serde_json::json!({ "trash": state.state.trash }));
    }
    if method == "GET" && path == "/v1/actions" {
        return Response::Json(200, serde_json::json!({ "actions": state.state.actions }));
    }
    if method == "GET" && path == "/v1/workers" {
        return Response::Json(200, serde_json::json!({ "workers": state.state.workers }));
    }
    if path == "/v1/logs" {
        let limit = query
            .split('&')
            .find_map(|part| part.strip_prefix("limit="))
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(200);
        let logs = state
            .state
            .logs
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect::<Vec<_>>();
        return Response::Json(200, serde_json::json!({ "logs": logs }));
    }
    if path == "/v1/config" {
        match method {
            "GET" => {
                return Response::Json(200, serde_json::to_value(&state.state.config).unwrap())
            }
            "PUT" | "POST" => {
                if let Ok(config) = serde_json::from_slice::<ServerConfig>(body) {
                    state.state.config = config;
                    state.state.log("info", "server configuration updated");
                    state.save();
                    return Response::Json(200, serde_json::json!({"ok": true}));
                }
                return Response::Json(400, serde_json::json!({"error":"invalid config"}));
            }
            _ => {}
        }
    }
    if method == "POST" && path == "/v1/clients/register" {
        let Ok(body) = serde_json::from_slice::<RegisterClient>(body) else {
            return Response::Json(400, serde_json::json!({"error":"invalid register body"}));
        };
        let client = state.register_client(body);
        return Response::Json(
            200,
            serde_json::json!({"client": client, "lease_seconds": state.state.config.lease_seconds}),
        );
    }
    if method == "POST" && path == "/v1/gc" {
        let dry_run = serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|value| value.get("dry_run").and_then(|value| value.as_bool()))
            .unwrap_or(false);
        let report = state.gc(dry_run);
        return Response::Json(200, serde_json::json!({"report": report}));
    }
    if method == "POST" && path == "/v1/workers/register" {
        let value = serde_json::from_slice::<serde_json::Value>(body).unwrap_or_default();
        let id = value
            .get("id")
            .and_then(|value| value.as_str())
            .unwrap_or("worker")
            .to_string();
        let capabilities = value
            .get("capabilities")
            .and_then(|value| value.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let capacity = value
            .get("capacity")
            .and_then(|value| value.as_u64())
            .unwrap_or(1) as u32;
        let worker = state.register_worker(id, capabilities, capacity);
        return Response::Json(200, serde_json::json!({ "worker": worker }));
    }

    if method == "POST" && path == "/v1/compile/actions" {
        let value = serde_json::from_slice::<serde_json::Value>(body)
            .unwrap_or_else(|_| serde_json::json!({}));
        let client = value
            .get("client")
            .and_then(|value| value.as_str())
            .unwrap_or("anonymous");
        let Some(action) = value
            .get("action")
            .cloned()
            .and_then(|action| serde_json::from_value::<RemoteCompileAction>(action).ok())
        else {
            return Response::Json(400, serde_json::json!({"error":"invalid compile action"}));
        };
        let record = state.submit_remote_action(action, client);
        return Response::Json(200, serde_json::json!({ "action": record }));
    }
    if method == "GET" && path == "/v1/compile/actions" {
        return Response::Json(
            200,
            serde_json::json!({ "actions": state.state.compile_queue }),
        );
    }
    if method == "POST" && path == "/v1/compile/actions/claim" {
        let value = serde_json::from_slice::<serde_json::Value>(body)
            .unwrap_or_else(|_| serde_json::json!({}));
        let worker = value
            .get("worker")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let action = state.claim_next_remote_action(worker);
        return Response::Json(200, serde_json::json!({ "action": action }));
    }
    if let Some(rest) = path.strip_prefix("/v1/compile/actions/") {
        let mut parts = rest.split('/');
        let key = percent_decode(parts.next().unwrap_or(""));
        if let Some(action) = parts.next() {
            let value = serde_json::from_slice::<serde_json::Value>(body)
                .unwrap_or_else(|_| serde_json::json!({}));
            let worker = value
                .get("worker")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            match (method, action) {
                ("POST", "complete") => {
                    let deps = value
                        .get("deps")
                        .and_then(|value| value.as_array())
                        .map(|values| {
                            values
                                .iter()
                                .filter_map(|value| value.as_str().map(ToString::to_string))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    return match state.complete_remote_action(&key, worker, &deps) {
                        Ok(record) => Response::Json(200, serde_json::json!({ "action": record })),
                        Err(error) => Response::Json(409, serde_json::json!({"error":error})),
                    };
                }
                ("POST", "fail") => {
                    let error = value
                        .get("error")
                        .and_then(|value| value.as_str())
                        .unwrap_or("worker failed");
                    return match state.fail_remote_action(&key, worker, error) {
                        Ok(record) => Response::Json(200, serde_json::json!({ "action": record })),
                        Err(error) => Response::Json(409, serde_json::json!({"error":error})),
                    };
                }
                _ => {}
            }
        } else if method == "GET" {
            return match state.remote_action_record(&key) {
                Some(record) => Response::Json(200, serde_json::json!({ "action": record })),
                None => Response::Json(404, serde_json::json!({"error":"unknown action"})),
            };
        }
    }
    if let Some(rest) = path.strip_prefix("/v1/workers/") {
        if let Some(id) = rest.strip_suffix("/heartbeat") {
            if method == "POST" {
                return match state.worker_heartbeat(id) {
                    Ok(()) => Response::Json(200, serde_json::json!({"ok": true})),
                    Err(error) => Response::Json(404, serde_json::json!({"error":error})),
                };
            }
        }
    }

    if let Some(rest) = path.strip_prefix("/v1/clients/") {
        let mut parts = rest.split('/');
        let client_id = parts.next().unwrap_or("");
        match (method, parts.next()) {
            ("POST", None) => match state.heartbeat(client_id) {
                Ok(()) => return Response::Json(200, serde_json::json!({"ok": true})),
                Err(error) => return Response::Json(404, serde_json::json!({"error":error})),
            },
            ("DELETE", None) => match state.remove_client(client_id) {
                Ok(trashed) => {
                    return Response::Json(200, serde_json::json!({"ok": true, "trashed": trashed}))
                }
                Err(error) => return Response::Json(404, serde_json::json!({"error":error})),
            },
            ("POST", Some("dependencies")) => {
                let Ok(dependency) = serde_json::from_slice::<ClientDependency>(body) else {
                    return Response::Json(400, serde_json::json!({"error":"invalid dependency"}));
                };
                match state.add_dependency(client_id, dependency) {
                    Ok(()) => return Response::Json(200, serde_json::json!({"ok": true})),
                    Err(error) => return Response::Json(404, serde_json::json!({"error":error})),
                }
            }
            ("DELETE", Some("dependencies")) => {
                let name = percent_decode(parts.next().unwrap_or(""));
                return match state.remove_dependency(client_id, &name) {
                    Ok(()) => Response::Json(200, serde_json::json!({"ok": true})),
                    Err(error) => Response::Json(404, serde_json::json!({"error":error})),
                };
            }
            ("POST", Some("heartbeat")) => match state.heartbeat(client_id) {
                Ok(()) => return Response::Json(200, serde_json::json!({"ok": true})),
                Err(error) => return Response::Json(404, serde_json::json!({"error":error})),
            },
            _ => {}
        }
    }

    if method == "POST" && path == "/v1/artifacts/lookup" {
        let key = serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|value| {
                value
                    .get("key")
                    .and_then(|value| value.as_str())
                    .map(ToString::to_string)
            })
            .unwrap_or_default();
        return match state.lookup(&key) {
            Some(artifact) => Response::Json(
                200,
                serde_json::json!({"key": artifact.key, "hit": true, "size": artifact.size}),
            ),
            None => {
                state.state.metrics.artifact_misses += 1;
                Response::Json(200, serde_json::json!({"key": key, "hit": false}))
            }
        };
    }

    if let Some(rest) = path.strip_prefix("/v1/artifacts/") {
        let mut parts = rest.split('/');
        let key = parts.next().unwrap_or("");
        let action = parts.next();
        match (method, action) {
            ("GET", Some("data")) => {
                if let Some(bytes) = state.read_artifact(key) {
                    return Response::Bytes(200, bytes);
                }
                return Response::Json(404, serde_json::json!({"error":"artifact not found"}));
            }
            ("GET", Some("metadata")) => {
                if let Some(artifact) = state.state.artifacts.get(&safe_key(key)) {
                    return Response::Json(200, serde_json::to_value(artifact).unwrap());
                }
                return Response::Json(404, serde_json::json!({"error":"artifact not found"}));
            }
            ("PUT", None) => {
                return match state.put_artifact(key, body.to_vec(), deps.to_vec()) {
                    Ok(artifact) => Response::Json(200, serde_json::json!({"artifact": artifact})),
                    Err(error) => Response::Json(400, serde_json::json!({"error":error})),
                }
            }
            ("POST", Some("pin")) => {
                let client = serde_json::from_slice::<serde_json::Value>(body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("client")
                            .and_then(|value| value.as_str())
                            .map(ToString::to_string)
                    })
                    .unwrap_or_default();
                return match state.pin(key, &client) {
                    Ok(()) => Response::Json(200, serde_json::json!({"ok": true})),
                    Err(error) => Response::Json(404, serde_json::json!({"error":error})),
                };
            }
            ("POST", Some("unpin")) | ("DELETE", Some("pin")) => {
                let client = serde_json::from_slice::<serde_json::Value>(body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("client")
                            .and_then(|value| value.as_str())
                            .map(ToString::to_string)
                    })
                    .unwrap_or_default();
                return match state.unpin(key, &client) {
                    Ok(()) => Response::Json(200, serde_json::json!({"ok": true})),
                    Err(error) => Response::Json(404, serde_json::json!({"error":error})),
                };
            }
            ("POST", Some("deps")) => {
                let deps = serde_json::from_slice::<serde_json::Value>(body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("deps")
                            .and_then(|value| value.as_array())
                            .map(|values| {
                                values
                                    .iter()
                                    .filter_map(|value| value.as_str().map(ToString::to_string))
                                    .collect::<Vec<_>>()
                            })
                    })
                    .unwrap_or_default();
                if let Some(artifact) = state.state.artifacts.get_mut(&safe_key(key)) {
                    artifact.deps.extend(deps);
                    state.save();
                    return Response::Json(200, serde_json::json!({"ok": true}));
                }
                return Response::Json(404, serde_json::json!({"error":"artifact not found"}));
            }
            _ => {}
        }
    }

    if let Some(rest) = path.strip_prefix("/v1/trash/restore/") {
        if method == "POST" {
            return match state.restore(rest) {
                Ok(()) => Response::Json(200, serde_json::json!({"ok": true})),
                Err(error) => Response::Json(404, serde_json::json!({"error":error})),
            };
        }
    }

    if method == "POST" && path == "/v1/actions/claim" {
        let value = serde_json::from_slice::<serde_json::Value>(body).unwrap_or_default();
        let key = value
            .get("key")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let client = value
            .get("client")
            .and_then(|value| value.as_str())
            .unwrap_or("anonymous");
        let acquired = state.claim_action(key, client);
        return Response::Json(200, serde_json::json!({"acquired": acquired, "key": key}));
    }
    if let Some(rest) = path.strip_prefix("/v1/actions/") {
        if let Some(key) = rest.strip_suffix("/complete") {
            if method == "POST" {
                return match state.complete_action(key) {
                    Ok(()) => Response::Json(200, serde_json::json!({"ok": true})),
                    Err(error) => Response::Json(404, serde_json::json!({"error":error})),
                };
            }
        }
    }

    if method == "GET" && path == "/v1/dashboard" {
        return Response::Html(200, dashboard::render());
    }
    if method == "GET" && path == "/v1/dashboard/data" {
        return Response::Json(200, state.status_json());
    }

    Response::Json(404, serde_json::json!({"error":"not found", "path": path}))
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn respond_json<W: Write>(
    stream: &mut W,
    status: u16,
    value: serde_json::Value,
) -> std::io::Result<()> {
    respond(
        stream,
        status,
        "application/json",
        serde_json::to_vec(&value).unwrap_or_default().as_slice(),
    )
}

fn respond<W: Write>(
    stream: &mut W,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

pub fn config_from_args(bind: Option<String>, root: Option<String>) -> ServerConfig {
    let mut config = ServerConfig::default();
    if let Some(bind) = bind {
        config.bind = bind;
    }
    if let Some(root) = root {
        config.root = root;
    }
    config
}

#[allow(dead_code)]
fn artifact_digest(bytes: &[u8]) -> String {
    hash_bytes(bytes)
}
