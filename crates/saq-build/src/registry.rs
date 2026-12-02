//! Semver registry resolution, package download, lockfiles and vendor trees.
//!
//! Registry packages are deterministic JSON bundles:
//!
//! ```json
//! { "name": "mathlib", "version": "1.2.0", "files": { "saq.toml": "...", "src/lib.saq": "..." } }
//! ```
//!
//! The registry protocol is intentionally tiny and HTTP-only:
//!
//! - `GET  /v1/packages/<name>`            -> `{ name, versions: [...] }`
//! - `GET  /v1/packages/<name>/<version>`  -> bundle bytes
//! - `POST /v1/packages`                   -> publish `{name, version, bundle, signature}`
//!
//! Checksums are BLAKE3 hex strings. If `registry.public_key` is configured,
//! bundles must also carry a detached Ed25519 signature over the bundle bytes.

use crate::manifest::{DependencySpec, Manifest};
use ring::signature::{Ed25519KeyPair, UnparsedPublicKey, ED25519};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use saq_common::protocol::RegistryKeyManifest;
use saq_common::{hash_bytes, Diagnostic};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

pub const LOCKFILE_NAME: &str = "saq.lock";
pub const LOCKFILE_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageBundle {
    pub name: String,
    pub version: String,
    pub files: BTreeMap<String, String>,
}

impl PackageBundle {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|error| error.to_string())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|error| format!("invalid package bundle: {error}"))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ResolveOutput {
    pub packages: Vec<ResolvedPackage>,
    pub lock_reused: bool,
    pub downloads: usize,
    pub cache_hits: usize,
}

#[derive(Clone, Debug)]
pub struct ResolvedPackage {
    pub name: String,
    pub version: String,
    pub source: String,
    pub checksum: String,
    pub signature: String,
    pub key_id: String,
    pub root: PathBuf,
    pub manifest: Manifest,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Lockfile {
    #[serde(default = "lock_version")]
    pub version: u32,
    #[serde(default)]
    pub packages: Vec<LockPackage>,
}

fn lock_version() -> u32 {
    LOCKFILE_VERSION
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockPackage {
    pub name: String,
    pub version: String,
    pub source: String,
    pub checksum: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub key_id: String,
    #[serde(default)]
    pub requirements: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct IndexResponse {
    #[serde(default)]
    name: String,
    #[serde(default)]
    versions: Vec<IndexVersion>,
}

#[derive(Clone, Debug, Deserialize)]
struct IndexVersion {
    version: String,
    checksum: String,
    #[serde(default)]
    signature: String,
    #[serde(default)]
    key_id: String,
    #[serde(default)]
    yanked: bool,
}

#[derive(Clone, Debug)]
struct Requirement {
    name: String,
    text: String,
    req: VersionReq,
    source: String,
    checksum: Option<String>,
    from: String,
}

#[derive(Clone, Debug)]
struct Candidate {
    version: Version,
    checksum: String,
    signature: String,
    key_id: String,
}

#[derive(Clone, Debug)]
struct ResolveError {
    code: &'static str,
    message: String,
}

impl ResolveError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PackageMarker {
    name: String,
    version: String,
    checksum: String,
    #[serde(default)]
    key_id: String,
}

#[derive(Clone, Copy)]
pub struct ResolvePaths<'a> {
    pub root: &'a Path,
    pub packages_dir: &'a Path,
    pub lockfile_path: &'a Path,
    pub vendor_dir: &'a Path,
}

#[derive(Clone, Debug, Default)]
struct SourceHealth {
    failures: u32,
    successes: u64,
    cooldown_until: Option<Instant>,
    last_latency_ms: u64,
}

#[derive(Clone, Debug, Default)]
struct DiscoveryCache {
    mirrors: Vec<String>,
    expires: Option<Instant>,
}

#[derive(Clone, Debug, Default)]
struct RegistryTransport {
    mirrors: Vec<String>,
    ca_cert: Option<PathBuf>,
    token: Option<String>,
    trusted_keys: BTreeMap<String, String>,
    root_keys: BTreeMap<String, String>,
    manifest_keys: RefCell<BTreeMap<String, String>>,
    revoked_keys: RefCell<BTreeSet<String>>,
    manifest_generation: RefCell<Option<u64>>,
    manifest_digest: RefCell<Option<String>>,
    manifest_error: RefCell<Option<String>>,
    discovered_keys: RefCell<BTreeMap<String, String>>,
    regions: RefCell<Vec<String>>,
    health: RefCell<BTreeMap<String, SourceHealth>>,
    discovered: RefCell<BTreeMap<String, DiscoveryCache>>,
}

impl RegistryTransport {
    fn from_manifest(manifest: &Manifest, root: &Path) -> Result<Self, String> {
        let ca_cert = std::env::var("SAQ_REGISTRY_CA")
            .ok()
            .map(PathBuf::from)
            .or_else(|| {
                manifest.registry.ca_cert.as_deref().map(|path| {
                    let path = PathBuf::from(path);
                    if path.is_absolute() {
                        path
                    } else {
                        root.join(path)
                    }
                })
            });
        let token = manifest
            .registry
            .token_env
            .as_deref()
            .and_then(|name| std::env::var(name).ok())
            .or_else(|| std::env::var("SAQ_REGISTRY_TOKEN").ok())
            .or_else(|| {
                manifest.registry.token_file.as_deref().and_then(|path| {
                    let path = PathBuf::from(path);
                    let path = if path.is_absolute() {
                        path
                    } else {
                        root.join(path)
                    };
                    fs::read_to_string(path)
                        .ok()
                        .map(|token| token.trim().to_string())
                })
            })
            .filter(|token| !token.is_empty());
        let mut trusted_keys = BTreeMap::new();
        for key in &manifest.registry.trusted_keys {
            if key.id.trim().is_empty() || key.public_key.trim().is_empty() {
                return Err("registry trusted key requires non-empty id and public_key".into());
            }
            if let Some(existing) = trusted_keys.insert(key.id.clone(), key.public_key.clone()) {
                if existing != key.public_key {
                    return Err(format!(
                        "registry trusted key id `{}` is configured with conflicting keys",
                        key.id
                    ));
                }
            }
        }
        if let Some(public_key) = manifest
            .registry
            .public_key
            .as_deref()
            .filter(|key| !key.is_empty())
        {
            trusted_keys
                .entry("default".to_string())
                .or_insert_with(|| public_key.to_string());
        }
        let mut root_keys = BTreeMap::new();
        for key in &manifest.registry.root_keys {
            if key.id.trim().is_empty() || key.public_key.trim().is_empty() {
                return Err("registry root key requires non-empty id and public_key".into());
            }
            if let Some(existing) = root_keys.insert(key.id.clone(), key.public_key.clone()) {
                if existing != key.public_key {
                    return Err(format!(
                        "registry root key id `{}` is configured with conflicting keys",
                        key.id
                    ));
                }
            }
        }
        let mut mirrors = manifest
            .registry
            .mirrors
            .iter()
            .map(|url| url.trim_end_matches('/').to_string())
            .filter(|url| !url.is_empty())
            .collect::<Vec<_>>();
        mirrors.dedup();
        Ok(Self {
            mirrors,
            ca_cert,
            token,
            trusted_keys,
            root_keys,
            manifest_keys: RefCell::new(BTreeMap::new()),
            revoked_keys: RefCell::new(BTreeSet::new()),
            manifest_generation: RefCell::new(None),
            manifest_digest: RefCell::new(None),
            manifest_error: RefCell::new(None),
            discovered_keys: RefCell::new(BTreeMap::new()),
            regions: RefCell::new(Vec::new()),
            health: RefCell::new(BTreeMap::new()),
            discovered: RefCell::new(BTreeMap::new()),
        })
    }

    fn apply_key_manifest(
        &self,
        manifest: &RegistryKeyManifest,
        signature: &str,
    ) -> Result<(), String> {
        verify_key_manifest(manifest, signature, &self.root_keys)?;
        let canonical = serde_json::to_vec(manifest).map_err(|error| error.to_string())?;
        let digest = hash_bytes(&canonical);
        if let Some(current) = *self.manifest_generation.borrow() {
            if manifest.generation < current {
                return Err(format!(
                    "registry key manifest rolled back from generation {current} to {}",
                    manifest.generation
                ));
            }
            if manifest.generation == current
                && self.manifest_digest.borrow().as_deref() != Some(digest.as_str())
            {
                return Err(format!(
                    "registry key manifest for generation {} is equivocal",
                    manifest.generation
                ));
            }
        }
        let revoked = manifest
            .revoked
            .iter()
            .cloned()
            .chain(
                manifest
                    .keys
                    .iter()
                    .filter(|key| key.revoked)
                    .map(|key| key.id.clone()),
            )
            .collect::<BTreeSet<_>>();
        let keys = manifest
            .keys
            .iter()
            .filter(|key| !revoked.contains(&key.id))
            .map(|key| (key.id.clone(), key.public_key.clone()))
            .collect::<BTreeMap<_, _>>();
        *self.manifest_keys.borrow_mut() = keys;
        *self.revoked_keys.borrow_mut() = revoked;
        *self.manifest_generation.borrow_mut() = Some(manifest.generation);
        *self.manifest_digest.borrow_mut() = Some(digest);
        let mut regions = self.regions.borrow_mut();
        for mirrors in manifest.regions.values() {
            for mirror in mirrors {
                let mirror = mirror.trim_end_matches('/').to_string();
                if !mirror.is_empty() && !regions.contains(&mirror) {
                    regions.push(mirror);
                }
            }
        }
        Ok(())
    }

    fn record_success(&self, source: &str, elapsed: Duration) {
        let mut health = self.health.borrow_mut();
        let entry = health.entry(source.to_string()).or_default();
        entry.failures = 0;
        entry.successes += 1;
        entry.cooldown_until = None;
        entry.last_latency_ms = elapsed.as_millis().min(u64::MAX as u128) as u64;
    }

    fn record_failure(&self, source: &str) {
        let mut health = self.health.borrow_mut();
        let entry = health.entry(source.to_string()).or_default();
        entry.failures = entry.failures.saturating_add(1);
        let shift = entry.failures.saturating_sub(1).min(6);
        let cooldown =
            Duration::from_millis(50u64.saturating_mul(1u64 << shift)).min(Duration::from_secs(2));
        entry.cooldown_until = Some(Instant::now() + cooldown);
    }

    fn refresh_discovery(&self, primary: &str) {
        let now = Instant::now();
        if self
            .discovered
            .borrow()
            .get(primary)
            .and_then(|cache| cache.expires)
            .map(|expires| expires > now)
            .unwrap_or(false)
        {
            return;
        }
        let mut candidates = vec![primary.trim_end_matches('/').to_string()];
        for mirror in &self.mirrors {
            if !candidates.contains(mirror) {
                candidates.push(mirror.clone());
            }
        }
        let mut discovered = Vec::new();
        let mut ttl = 30u64;
        for candidate in candidates {
            let started = Instant::now();
            match http_get_once(&candidate, "/v1/discovery", self) {
                Ok(bytes) => {
                    self.record_success(&candidate, started.elapsed());
                    if let Ok(document) = serde_json::from_slice::<DiscoveryDocument>(&bytes) {
                        ttl = document.ttl_seconds.clamp(1, 300);
                        if !self.root_keys.is_empty() {
                            let result = match (
                                document.key_manifest.as_ref(),
                                document.key_signature.as_deref(),
                            ) {
                                (Some(manifest), Some(signature)) => {
                                    self.apply_key_manifest(manifest, signature)
                                }
                                _ => Err("registry returned no signed key manifest".to_string()),
                            };
                            *self.manifest_error.borrow_mut() = result.err();
                        }
                        for mirror in document.mirrors {
                            let mirror = mirror.trim_end_matches('/').to_string();
                            if !mirror.is_empty()
                                && (mirror.starts_with("http://")
                                    || mirror.starts_with("https://")
                                    || !mirror.contains("://"))
                                && !discovered.contains(&mirror)
                            {
                                discovered.push(mirror);
                            }
                        }
                        for key in document.keys {
                            if !key.id.is_empty() && !key.public_key.is_empty() {
                                self.discovered_keys
                                    .borrow_mut()
                                    .insert(key.id, key.public_key);
                            }
                        }
                        let mut regions = self.regions.borrow_mut();
                        for mirrors in document.regions.values() {
                            for mirror in mirrors {
                                let mirror = mirror.trim_end_matches('/').to_string();
                                if !mirror.is_empty()
                                    && (mirror.starts_with("http://")
                                        || mirror.starts_with("https://")
                                        || !mirror.contains("://"))
                                    && !regions.contains(&mirror)
                                {
                                    regions.push(mirror);
                                }
                            }
                        }
                    }
                    break;
                }
                Err(error) => {
                    if !error.contains("HTTP 4") {
                        self.record_failure(&candidate);
                    }
                }
            }
        }
        self.discovered.borrow_mut().insert(
            primary.to_string(),
            DiscoveryCache {
                mirrors: discovered,
                expires: Some(Instant::now() + Duration::from_secs(ttl)),
            },
        );
    }

    fn sources(&self, primary: &str) -> Vec<String> {
        self.refresh_discovery(primary);
        let mut sources = vec![primary.trim_end_matches('/').to_string()];
        for mirror in &self.mirrors {
            if !sources.contains(mirror) {
                sources.push(mirror.clone());
            }
        }
        if let Some(cache) = self.discovered.borrow().get(primary) {
            for mirror in &cache.mirrors {
                if !sources.contains(mirror) {
                    sources.push(mirror.clone());
                }
            }
        }
        for mirror in self.regions.borrow().iter() {
            if !sources.contains(mirror) {
                sources.push(mirror.clone());
            }
        }
        let health = self.health.borrow();
        let now = Instant::now();
        sources.sort_by_key(|source| {
            let entry = health.get(source);
            let cooling = entry
                .and_then(|entry| entry.cooldown_until)
                .map(|until| until > now)
                .unwrap_or(false);
            (
                cooling,
                entry.map(|entry| entry.failures).unwrap_or(0),
                entry.map(|entry| entry.last_latency_ms).unwrap_or(u64::MAX),
            )
        });
        sources
    }
}

#[derive(Debug, Deserialize)]
struct DiscoveryDocument {
    #[serde(default)]
    mirrors: Vec<String>,
    #[serde(default)]
    regions: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    keys: Vec<DiscoveryKey>,
    #[serde(default)]
    key_manifest: Option<RegistryKeyManifest>,
    #[serde(default)]
    key_signature: Option<String>,
    #[serde(default = "default_discovery_ttl")]
    ttl_seconds: u64,
}

#[derive(Debug, Deserialize)]
struct DiscoveryKey {
    id: String,
    public_key: String,
}

fn default_discovery_ttl() -> u64 {
    30
}

/// Resolve all registry requirements for a project and materialize their source
/// roots. Path-only projects return an empty output and do not create a lockfile.
pub fn resolve_project(
    paths: ResolvePaths<'_>,
    manifest: &Manifest,
) -> Result<ResolveOutput, Vec<Diagnostic>> {
    let mut diagnostics = Vec::new();
    let mut base = Vec::new();
    let mut seen = BTreeSet::new();
    collect_manifest_requirements(
        manifest,
        paths.root,
        None,
        &mut seen,
        &mut base,
        &mut diagnostics,
    );
    if diagnostics.iter().any(Diagnostic::is_error) {
        return Err(diagnostics);
    }
    if base.is_empty() {
        return Ok(ResolveOutput::default());
    }
    let env_url = std::env::var("SAQ_REGISTRY_URL").ok();
    let public_key = manifest.registry.public_key.clone();
    let transport = match RegistryTransport::from_manifest(manifest, paths.root) {
        Ok(transport) => transport,
        Err(error) => {
            diagnostics.push(Diagnostic::error(
                "B125",
                format!("cannot configure registry transport: {error}"),
            ));
            return Err(diagnostics);
        }
    };
    let lockfile = read_lockfile(paths.lockfile_path);

    if let Some(lockfile) = lockfile.as_ref() {
        if let Some(mut output) = try_lock_reuse(
            paths,
            &base,
            lockfile,
            public_key.as_deref(),
            env_url.as_deref(),
            &transport,
        ) {
            output.lock_reused = true;
            return Ok(output);
        }
    }

    let mut output = full_resolve(
        paths,
        &base,
        public_key.as_deref(),
        env_url.as_deref(),
        &transport,
        &mut diagnostics,
    )?;
    if diagnostics.iter().any(Diagnostic::is_error) {
        return Err(diagnostics);
    }
    output.lock_reused = false;
    let lock = build_lockfile(&output.packages);
    write_lockfile(paths.lockfile_path, &lock, &mut diagnostics)?;
    if diagnostics.iter().any(Diagnostic::is_error) {
        return Err(diagnostics);
    }
    Ok(output)
}

fn read_lockfile(path: &Path) -> Option<Lockfile> {
    let text = fs::read_to_string(path).ok()?;
    toml::from_str::<Lockfile>(&text).ok()
}

fn write_lockfile(
    path: &Path,
    lock: &Lockfile,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(), Vec<Diagnostic>> {
    let text = match toml::to_string_pretty(lock) {
        Ok(text) => text,
        Err(error) => {
            diagnostics.push(Diagnostic::error(
                "B121",
                format!("cannot serialize lockfile: {error}"),
            ));
            return Err(diagnostics.clone());
        }
    };
    let temporary = path.with_extension(format!("lock.tmp.{}", std::process::id()));
    if let Err(error) = fs::write(&temporary, text) {
        diagnostics.push(Diagnostic::error(
            "B121",
            format!("cannot write {}: {error}", temporary.display()),
        ));
        return Err(diagnostics.clone());
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        diagnostics.push(Diagnostic::error(
            "B121",
            format!("cannot replace {}: {error}", path.display()),
        ));
        return Err(diagnostics.clone());
    }
    Ok(())
}

fn build_lockfile(packages: &[ResolvedPackage]) -> Lockfile {
    let versions = packages
        .iter()
        .map(|package| (package.name.clone(), package.version.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut entries = packages
        .iter()
        .map(|package| {
            let mut requirements = package
                .manifest
                .dependencies
                .iter()
                .filter_map(|(_, spec)| spec.version().map(ToString::to_string))
                .collect::<Vec<_>>();
            requirements.sort();
            requirements.dedup();
            let mut dependencies = package
                .manifest
                .dependencies
                .iter()
                .filter_map(|(name, _)| {
                    versions
                        .get(name)
                        .map(|version| format!("{name}@{version}"))
                })
                .collect::<Vec<_>>();
            dependencies.sort();
            LockPackage {
                name: package.name.clone(),
                version: package.version.clone(),
                source: package.source.clone(),
                checksum: package.checksum.clone(),
                signature: package.signature.clone(),
                key_id: package.key_id.clone(),
                requirements,
                dependencies,
            }
        })
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| a.name.cmp(&b.name).then(a.version.cmp(&b.version)));
    Lockfile {
        version: LOCKFILE_VERSION,
        packages: entries,
    }
}

fn collect_manifest_requirements(
    manifest: &Manifest,
    base: &Path,
    inherited_url: Option<&str>,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<Requirement>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let env_url = std::env::var("SAQ_REGISTRY_URL").ok();
    let default_url = manifest.registry.url.as_deref().or(inherited_url);
    for (name, spec) in &manifest.dependencies {
        if spec.is_registry() {
            let source = env_url
                .clone()
                .or_else(|| spec.registry().map(ToString::to_string))
                .or_else(|| default_url.map(ToString::to_string))
                .map(|url| url.trim_end_matches('/').to_string())
                .filter(|url| !url.is_empty());
            let Some(source) = source else {
                diagnostics.push(Diagnostic::error(
                    "B113",
                    format!(
                        "dependency `{name}` is a registry dependency but no `[registry].url` is configured"
                    ),
                ));
                continue;
            };
            let text = spec.version().unwrap_or_default().to_string();
            let req = match VersionReq::parse(&text) {
                Ok(req) => req,
                Err(error) => {
                    diagnostics.push(Diagnostic::error(
                        "B120",
                        format!("invalid semver requirement `{text}` for `{name}`: {error}"),
                    ));
                    continue;
                }
            };
            out.push(Requirement {
                name: name.clone(),
                text,
                req,
                source,
                checksum: spec.checksum().map(ToString::to_string),
                from: "root".into(),
            });
        } else if let Some(path) = spec.path() {
            if path.is_empty() {
                diagnostics.push(Diagnostic::error(
                    "B103",
                    format!("dependency `{name}` needs a path or version"),
                ));
                continue;
            }
            let dependency_root = base.join(path);
            let canonical = dependency_root
                .canonicalize()
                .unwrap_or_else(|_| dependency_root.clone());
            if !seen.insert(canonical.clone()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(canonical.join("saq.toml")) else {
                // Project scanning reports the missing manifest with B102.
                continue;
            };
            let Ok(dependency_manifest) = toml::from_str::<Manifest>(&text) else {
                continue;
            };
            collect_manifest_requirements(
                &dependency_manifest,
                &canonical,
                default_url,
                seen,
                out,
                diagnostics,
            );
        } else {
            diagnostics.push(Diagnostic::error(
                "B103",
                format!("dependency `{name}` needs a path or version"),
            ));
        }
    }
}

fn registry_source(
    manifest: &Manifest,
    spec: &DependencySpec,
    env_url: Option<&str>,
) -> Option<String> {
    env_url
        .map(ToString::to_string)
        .or_else(|| spec.registry().map(ToString::to_string))
        .or_else(|| manifest.registry.url.clone())
        .map(|url| url.trim_end_matches('/').to_string())
        .filter(|url| !url.is_empty())
}

fn full_resolve(
    paths: ResolvePaths<'_>,
    base: &[Requirement],
    public_key: Option<&str>,
    env_url: Option<&str>,
    transport: &RegistryTransport,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<ResolveOutput, Vec<Diagnostic>> {
    let mut chosen: BTreeMap<String, ResolvedPackage> = BTreeMap::new();
    let mut downloads = 0;
    let mut cache_hits = 0;
    let mut index_cache: BTreeMap<(String, String), Vec<Candidate>> = BTreeMap::new();
    let mut final_requirements: BTreeMap<String, Vec<Requirement>> = BTreeMap::new();
    let mut converged = false;

    for _ in 0..64 {
        let requirements = match expand_requirements(base, &chosen, env_url, diagnostics) {
            Ok(requirements) => requirements,
            Err(()) => return Err(diagnostics.clone()),
        };
        final_requirements = requirements.clone();
        let mut next = BTreeMap::new();
        let mut changed = false;
        for (name, requirements) in &requirements {
            let sources = requirements
                .iter()
                .map(|requirement| requirement.source.clone())
                .collect::<BTreeSet<_>>();
            if sources.len() > 1 {
                diagnostics.push(Diagnostic::error(
                    "B118",
                    format!(
                        "dependency `{name}` is requested from multiple registries: {}",
                        sources.into_iter().collect::<Vec<_>>().join(", ")
                    ),
                ));
                return Err(diagnostics.clone());
            }
            let source = sources.into_iter().next().unwrap_or_default();
            let reusable = chosen.get(name).and_then(|package| {
                let version = Version::parse(&package.version).ok()?;
                Some(package.clone()).filter(|_| {
                    requirements
                        .iter()
                        .all(|requirement| requirement.req.matches(&version))
                })
            });
            let package = if let Some(package) = reusable {
                package
            } else {
                let (package, downloaded, hit) = match choose_package(
                    &paths,
                    name,
                    &source,
                    requirements,
                    public_key,
                    transport,
                    &mut index_cache,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        diagnostics.push(Diagnostic::error(
                            error.code,
                            format!("cannot resolve dependency `{name}`: {}", error.message),
                        ));
                        return Err(diagnostics.clone());
                    }
                };
                if downloaded {
                    downloads += 1;
                }
                if hit {
                    cache_hits += 1;
                }
                package
            };
            if chosen
                .get(name)
                .map(|previous| previous.version != package.version)
                .unwrap_or(true)
            {
                changed = true;
            }
            next.insert(name.clone(), package);
        }
        if next.len() != chosen.len() {
            changed = true;
        }
        chosen = next;
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        diagnostics.push(Diagnostic::error(
            "B122",
            "semver resolution did not converge after 64 iterations",
        ));
        return Err(diagnostics.clone());
    }

    let mut packages = chosen.into_values().collect::<Vec<_>>();
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    for package in &packages {
        if let Some(requirements) = final_requirements.get(&package.name) {
            package_requirements_sane(package, requirements, diagnostics);
        }
    }
    if diagnostics.iter().any(Diagnostic::is_error) {
        return Err(diagnostics.clone());
    }
    Ok(ResolveOutput {
        packages,
        lock_reused: false,
        downloads,
        cache_hits,
    })
}

fn package_requirements_sane(
    package: &ResolvedPackage,
    requirements: &[Requirement],
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Ok(version) = Version::parse(&package.version) else {
        return;
    };
    for requirement in requirements {
        if !requirement.req.matches(&version) {
            diagnostics.push(Diagnostic::error(
                "B115",
                format!(
                    "resolved `{}` {} does not satisfy `{}` (from {})",
                    package.name, package.version, requirement.text, requirement.from
                ),
            ));
        }
    }
}

fn expand_requirements(
    base: &[Requirement],
    chosen: &BTreeMap<String, ResolvedPackage>,
    env_url: Option<&str>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<BTreeMap<String, Vec<Requirement>>, ()> {
    let mut requirements: BTreeMap<String, Vec<Requirement>> = BTreeMap::new();
    for requirement in base {
        push_requirement(&mut requirements, requirement.clone());
    }
    let mut queue = requirements.keys().cloned().collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(package) = chosen.get(&name) else {
            continue;
        };
        for (dependency, spec) in &package.manifest.dependencies {
            if spec.path().is_some() {
                diagnostics.push(Diagnostic::error(
                    "B119",
                    format!(
                        "registry package `{}` {} uses unsupported path dependency `{dependency}`",
                        package.name, package.version
                    ),
                ));
                return Err(());
            }
            let source = registry_source(&package.manifest, spec, env_url)
                .unwrap_or_else(|| package.source.clone());
            let Some(text) = spec.version().map(ToString::to_string) else {
                diagnostics.push(Diagnostic::error(
                    "B103",
                    format!("registry dependency `{dependency}` needs a version"),
                ));
                return Err(());
            };
            let req = match VersionReq::parse(&text) {
                Ok(req) => req,
                Err(error) => {
                    diagnostics.push(Diagnostic::error(
                        "B120",
                        format!("invalid semver requirement `{text}` for `{dependency}`: {error}"),
                    ));
                    return Err(());
                }
            };
            let requirement = Requirement {
                name: dependency.clone(),
                text,
                req,
                source,
                checksum: spec.checksum().map(ToString::to_string),
                from: format!("{} {}", package.name, package.version),
            };
            if push_requirement(&mut requirements, requirement) {
                queue.push(dependency.clone());
            }
        }
    }
    Ok(requirements)
}

fn push_requirement(
    requirements: &mut BTreeMap<String, Vec<Requirement>>,
    requirement: Requirement,
) -> bool {
    let entries = requirements.entry(requirement.name.clone()).or_default();
    if entries.iter().any(|existing| {
        existing.text == requirement.text
            && existing.source == requirement.source
            && existing.checksum == requirement.checksum
    }) {
        return false;
    }
    entries.push(requirement);
    true
}

fn choose_package(
    paths: &ResolvePaths<'_>,
    name: &str,
    source: &str,
    requirements: &[Requirement],
    public_key: Option<&str>,
    transport: &RegistryTransport,
    index_cache: &mut BTreeMap<(String, String), Vec<Candidate>>,
) -> Result<(ResolvedPackage, bool, bool), ResolveError> {
    let key = (source.to_string(), name.to_string());
    if !index_cache.contains_key(&key) {
        let index = fetch_index(source, name, transport).map_err(|error| {
            ResolveError::new("B114", format!("registry fetch failed: {error}"))
        })?;
        let mut candidates = Vec::new();
        for entry in index.versions {
            if entry.yanked {
                continue;
            }
            let Ok(version) = Version::parse(&entry.version) else {
                continue;
            };
            candidates.push(Candidate {
                version,
                checksum: entry.checksum,
                signature: entry.signature,
                key_id: entry.key_id,
            });
        }
        candidates.sort_by(|a, b| a.version.cmp(&b.version));
        index_cache.insert(key.clone(), candidates);
    }
    let candidates = index_cache.get(&key).cloned().unwrap_or_default();
    let selected = candidates
        .into_iter()
        .filter(|candidate| {
            requirements
                .iter()
                .all(|requirement| requirement.req.matches(&candidate.version))
        })
        .max_by(|a, b| a.version.cmp(&b.version))
        .ok_or_else(|| {
            ResolveError::new(
                "B115",
                format!(
                    "no published version satisfies {}",
                    requirements
                        .iter()
                        .map(|requirement| requirement.text.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        })?;
    for requirement in requirements {
        if let Some(expected) = &requirement.checksum {
            if expected != &selected.checksum {
                return Err(ResolveError::new(
                    "B116",
                    format!(
                        "checksum for `{name}` {} is `{}`, manifest requires `{expected}`",
                        selected.version, selected.checksum
                    ),
                ));
            }
        }
    }
    let (package, downloaded, hit) = materialize_package(
        paths,
        name,
        &selected.version.to_string(),
        source,
        &selected.checksum,
        &selected.signature,
        &selected.key_id,
        public_key,
        transport,
    )
    .map_err(|error| ResolveError::new("B116", error))?;
    Ok((package, downloaded, hit))
}

fn materialize_package(
    paths: &ResolvePaths<'_>,
    name: &str,
    version: &str,
    source: &str,
    checksum: &str,
    signature: &str,
    key_id: &str,
    public_key: Option<&str>,
    transport: &RegistryTransport,
) -> Result<(ResolvedPackage, bool, bool), String> {
    let directory_name = format!("{name}-{version}");
    let vendor = paths.vendor_dir.join(&directory_name);
    if let Some(package) = materialized_package(
        &vendor, name, version, checksum, signature, key_id, source, false,
    )? {
        return Ok((package, false, true));
    }
    let cached = paths.packages_dir.join(&directory_name);
    if let Some(package) = materialized_package(
        &cached, name, version, checksum, signature, key_id, source, true,
    )? {
        return Ok((package, false, true));
    }

    let registry_cache = paths
        .packages_dir
        .parent()
        .unwrap_or(paths.packages_dir)
        .join("registry")
        .join(format!("{name}-{version}.saqpkg"));
    let mut downloaded = false;
    let bytes = if registry_cache.is_file() {
        fs::read(&registry_cache).map_err(|error| error.to_string())?
    } else {
        let bytes = download_bundle(source, name, version, transport)?;
        downloaded = true;
        if let Some(parent) = registry_cache.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(&registry_cache, &bytes).map_err(|error| error.to_string())?;
        bytes
    };
    let actual = hash_bytes(&bytes);
    if actual != checksum {
        return Err(format!(
            "bundle checksum mismatch for `{name}` {version}: expected {checksum}, got {actual}"
        ));
    }
    verify_signature(&bytes, signature, key_id, public_key, transport)?;
    let bundle = PackageBundle::decode(&bytes)?;
    if bundle.name != name || bundle.version != version {
        return Err(format!(
            "bundle identity mismatch: expected `{name}` {version}, got `{}` {}",
            bundle.name, bundle.version
        ));
    }
    let package = write_bundle(
        &paths.packages_dir,
        &bundle,
        checksum,
        signature,
        key_id,
        source,
    )?;
    Ok((package, downloaded, false))
}

fn materialized_package(
    directory: &Path,
    name: &str,
    version: &str,
    checksum: &str,
    signature: &str,
    key_id: &str,
    source: &str,
    require_marker: bool,
) -> Result<Option<ResolvedPackage>, String> {
    if !directory.join("saq.toml").is_file() {
        return Ok(None);
    }
    let marker_path = directory.join(".saq-package.json");
    if marker_path.is_file() {
        let marker: PackageMarker = fs::read_to_string(&marker_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .ok_or_else(|| format!("invalid package marker {}", marker_path.display()))?;
        if marker.name != name
            || marker.version != version
            || marker.checksum != checksum
            || (!key_id.is_empty() && !marker.key_id.is_empty() && marker.key_id != key_id)
        {
            return Ok(None);
        }
    } else if require_marker {
        return Ok(None);
    }
    let text = fs::read_to_string(directory.join("saq.toml")).map_err(|error| error.to_string())?;
    let manifest: Manifest = toml::from_str(&text).map_err(|error| error.to_string())?;
    if manifest.package.name != name || manifest.package.version != version {
        return Ok(None);
    }
    Ok(Some(ResolvedPackage {
        name: name.to_string(),
        version: version.to_string(),
        source: source.to_string(),
        checksum: checksum.to_string(),
        signature: signature.to_string(),
        key_id: key_id.to_string(),
        root: directory.to_path_buf(),
        manifest,
    }))
}

fn write_bundle(
    packages_dir: &Path,
    bundle: &PackageBundle,
    checksum: &str,
    signature: &str,
    key_id: &str,
    source: &str,
) -> Result<ResolvedPackage, String> {
    let manifest_text = bundle
        .files
        .get("saq.toml")
        .ok_or_else(|| "package bundle has no saq.toml".to_string())?;
    let manifest: Manifest = toml::from_str(manifest_text).map_err(|error| error.to_string())?;
    if manifest.package.name != bundle.name || manifest.package.version != bundle.version {
        return Err("bundle manifest identity does not match bundle header".into());
    }
    let directory = packages_dir.join(format!("{}-{}", bundle.name, bundle.version));
    if directory.exists() {
        fs::remove_dir_all(&directory).map_err(|error| error.to_string())?;
    }
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    for (path, content) in &bundle.files {
        let relative = safe_relative_path(path)?;
        let target = directory.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(&target, content).map_err(|error| error.to_string())?;
    }
    let marker = PackageMarker {
        name: bundle.name.clone(),
        version: bundle.version.clone(),
        checksum: checksum.to_string(),
        key_id: key_id.to_string(),
    };
    let marker_text = serde_json::to_vec_pretty(&marker).map_err(|error| error.to_string())?;
    fs::write(directory.join(".saq-package.json"), marker_text)
        .map_err(|error| error.to_string())?;
    Ok(ResolvedPackage {
        name: bundle.name.clone(),
        version: bundle.version.clone(),
        source: source.to_string(),
        checksum: checksum.to_string(),
        signature: signature.to_string(),
        key_id: key_id.to_string(),
        root: directory,
        manifest,
    })
}

fn safe_relative_path(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Err("empty package file path".into());
    }
    let candidate = Path::new(path);
    if candidate.is_absolute()
        || candidate
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!("unsafe package path `{path}`"));
    }
    Ok(candidate.to_path_buf())
}

fn verify_key_manifest(
    manifest: &RegistryKeyManifest,
    signature: &str,
    root_keys: &BTreeMap<String, String>,
) -> Result<(), String> {
    if signature.is_empty() {
        return Err("registry key manifest has no signature".into());
    }
    let bytes = serde_json::to_vec(manifest).map_err(|error| error.to_string())?;
    let signature =
        hex_decode(signature).map_err(|error| format!("invalid key signature: {error}"))?;
    for key in root_keys.values() {
        let key = hex_decode(key).map_err(|error| format!("invalid root key: {error}"))?;
        if UnparsedPublicKey::new(&ED25519, key)
            .verify(&bytes, &signature)
            .is_ok()
        {
            return Ok(());
        }
    }
    Err("registry key manifest signature is not trusted".into())
}

fn verify_signature(
    bytes: &[u8],
    signature: &str,
    key_id: &str,
    public_key: Option<&str>,
    transport: &RegistryTransport,
) -> Result<(), String> {
    if !transport.root_keys.is_empty() {
        if let Some(error) = transport.manifest_error.borrow().as_ref() {
            return Err(format!("registry key manifest: {error}"));
        }
        if transport.manifest_generation.borrow().is_none() {
            return Err("registry key manifest is unavailable".into());
        }
    }
    if !key_id.is_empty() && transport.revoked_keys.borrow().contains(key_id) {
        return Err(format!("registry key `{key_id}` is revoked"));
    }
    if signature.is_empty() {
        if public_key.is_some() || !transport.trusted_keys.is_empty() {
            return Err("registry bundle has no signature but a trusted key is configured".into());
        }
        return Ok(());
    }
    let signature = hex_decode(signature).map_err(|error| format!("invalid signature: {error}"))?;
    let mut candidates = Vec::new();
    if !key_id.is_empty() {
        if let Some(key) = transport.manifest_keys.borrow().get(key_id) {
            candidates.push(key.clone());
        }
        if let Some(key) = transport.trusted_keys.get(key_id) {
            candidates.push(key.clone());
        }
        if let Some(key) = transport.discovered_keys.borrow().get(key_id) {
            if transport
                .trusted_keys
                .values()
                .any(|trusted| trusted == key)
            {
                candidates.push(key.clone());
            }
        }
    }
    if candidates.is_empty() {
        if let Some(key) = public_key.filter(|key| !key.is_empty()) {
            candidates.push(key.to_string());
        }
        for key in transport.trusted_keys.values() {
            if !candidates.contains(key) {
                candidates.push(key.clone());
            }
        }
    }
    if candidates.is_empty() {
        return Ok(());
    }
    let mut last_error = "registry bundle signature verification failed".to_string();
    for key in candidates {
        let key =
            hex_decode(&key).map_err(|error| format!("invalid registry public key: {error}"))?;
        if UnparsedPublicKey::new(&ED25519, key)
            .verify(bytes, &signature)
            .is_ok()
        {
            return Ok(());
        }
        if !key_id.is_empty() {
            last_error = format!("registry bundle signature does not match key `{key_id}`");
        }
    }
    Err(last_error)
}

fn try_lock_reuse(
    paths: ResolvePaths<'_>,
    base: &[Requirement],
    lockfile: &Lockfile,
    public_key: Option<&str>,
    env_url: Option<&str>,
    transport: &RegistryTransport,
) -> Option<ResolveOutput> {
    if lockfile.version != LOCKFILE_VERSION {
        return None;
    }
    let by_name = lockfile
        .packages
        .iter()
        .map(|package| (package.name.clone(), package.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut selected: BTreeMap<String, LockPackage> = BTreeMap::new();
    let mut queue = base.to_vec();
    let mut seen = BTreeSet::new();
    while let Some(requirement) = queue.pop() {
        let Some(package) = by_name.get(&requirement.name).cloned() else {
            return None;
        };
        let version = Version::parse(&package.version).ok()?;
        if !requirement.req.matches(&version) || package.source != requirement.source {
            return None;
        }
        if let Some(expected) = &requirement.checksum {
            if expected != &package.checksum {
                return None;
            }
        }
        if !seen.insert(package.name.clone()) {
            continue;
        }
        for dependency in &package.dependencies {
            let (name, version) = dependency.split_once('@')?;
            if let Some(package) = lockfile
                .packages
                .iter()
                .find(|candidate| candidate.name == name && candidate.version == version)
            {
                queue.push(Requirement {
                    name: name.to_string(),
                    text: format!("={version}"),
                    req: VersionReq::parse(&format!("={version}")).ok()?,
                    source: package.source.clone(),
                    checksum: Some(package.checksum.clone()),
                    from: "lockfile".into(),
                });
            } else {
                return None;
            }
        }
        selected.insert(package.name.clone(), package);
    }
    if selected.len() != seen.len() {
        return None;
    }

    let mut packages = Vec::new();
    let mut downloads = 0;
    let mut cache_hits = 0;
    for package in selected.values() {
        let (resolved, downloaded, hit) = match materialize_package(
            &paths,
            &package.name,
            &package.version,
            &package.source,
            &package.checksum,
            &package.signature,
            &package.key_id,
            public_key,
            transport,
        ) {
            Ok(result) => result,
            Err(_) => return None,
        };
        if downloaded {
            downloads += 1;
        }
        if hit {
            cache_hits += 1;
        }
        packages.push(resolved);
    }
    // Ensure the locked manifest closure still matches the lockfile.
    for package in &packages {
        for (name, spec) in &package.manifest.dependencies {
            if spec.path().is_some() {
                return None;
            }
            let source = registry_source(&package.manifest, spec, env_url)
                .unwrap_or_else(|| package.source.clone());
            let Some(requirement) = spec.version().and_then(|text| VersionReq::parse(text).ok())
            else {
                return None;
            };
            let Some(locked) = selected.get(name) else {
                return None;
            };
            let Some(version) = Version::parse(&locked.version).ok() else {
                return None;
            };
            if !requirement.matches(&version) || locked.source != source {
                return None;
            }
        }
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Some(ResolveOutput {
        packages,
        lock_reused: true,
        downloads,
        cache_hits,
    })
}

fn fetch_index(
    source: &str,
    name: &str,
    transport: &RegistryTransport,
) -> Result<IndexResponse, String> {
    let endpoint = format!("/v1/packages/{name}");
    let mut empty_index = None;
    let mut last_error = String::new();
    for candidate in transport.sources(source) {
        for attempt in 0..2 {
            let started = Instant::now();
            match http_get_once(&candidate, &endpoint, transport) {
                Ok(bytes) => {
                    transport.record_success(&candidate, started.elapsed());
                    let index: IndexResponse = serde_json::from_slice(&bytes)
                        .map_err(|error| format!("invalid registry index for `{name}`: {error}"))?;
                    if !index.name.is_empty() && index.name != name {
                        last_error = format!(
                            "registry returned index for `{}` when `{name}` was requested",
                            index.name
                        );
                        break;
                    }
                    if !index.versions.is_empty() {
                        return Ok(index);
                    }
                    if empty_index.is_none() {
                        empty_index = Some(index);
                    }
                    break;
                }
                Err(error) => {
                    if !error.contains("HTTP 4") {
                        transport.record_failure(&candidate);
                    }
                    last_error = format!("{candidate}: {error}");
                    if attempt < 1 {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
    }
    if let Some(index) = empty_index {
        return Ok(index);
    }
    Err(last_error)
}

fn download_bundle(
    source: &str,
    name: &str,
    version: &str,
    transport: &RegistryTransport,
) -> Result<Vec<u8>, String> {
    http_get(source, &format!("/v1/packages/{name}/{version}"), transport)
}

fn http_get(
    source: &str,
    endpoint: &str,
    transport: &RegistryTransport,
) -> Result<Vec<u8>, String> {
    let mut last = String::new();
    for candidate in transport.sources(source) {
        for attempt in 0..2 {
            let started = Instant::now();
            match http_get_once(&candidate, endpoint, transport) {
                Ok(bytes) => {
                    transport.record_success(&candidate, started.elapsed());
                    return Ok(bytes);
                }
                Err(error) => {
                    if !error.contains("HTTP 4") {
                        transport.record_failure(&candidate);
                    }
                    last = format!("{candidate}: {error}");
                    if attempt < 1 {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
    }
    Err(last)
}

fn http_get_once(
    source: &str,
    endpoint: &str,
    transport: &RegistryTransport,
) -> Result<Vec<u8>, String> {
    let (secure, host, port, prefix) = parse_registry_url(source)?;
    let path = format!("{prefix}{endpoint}");
    let auth = transport
        .token
        .as_deref()
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\n{auth}Connection: close\r\n\r\n");
    let mut stream = registry_connect(secure, &host, port, transport.ca_cert.as_deref())?;
    stream
        .write_all(request.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| error.to_string())?;
    let Some(header_end) = response.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Err("malformed registry response".into());
    };
    let header = String::from_utf8_lossy(&response[..header_end]).to_string();
    let status = header
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        let body = String::from_utf8_lossy(&response[header_end + 4..]).to_string();
        return Err(format!(
            "registry request {path} failed with HTTP {status}: {}",
            body.trim()
        ));
    }
    Ok(response[header_end + 4..].to_vec())
}

fn parse_registry_url(source: &str) -> Result<(bool, String, u16, String), String> {
    let (secure, rest) = if let Some(rest) = source.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = source.strip_prefix("http://") {
        (false, rest)
    } else {
        (false, source)
    };
    let rest = rest.trim_end_matches('/');
    let (authority, prefix) = match rest.split_once('/') {
        Some((authority, prefix)) => (authority, format!("/{}", prefix.trim_end_matches('/'))),
        None => (rest, String::new()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (
            host.to_string(),
            port.parse::<u16>()
                .map_err(|error| format!("invalid registry port: {error}"))?,
        ),
        None => (authority.to_string(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err("registry URL has an empty host".into());
    }
    Ok((secure, host, port, prefix))
}

fn registry_connect(
    secure: bool,
    host: &str,
    port: u16,
    ca_cert: Option<&Path>,
) -> Result<Box<dyn ReadWrite>, String> {
    let stream = TcpStream::connect((host, port))
        .map_err(|error| format!("cannot connect to {host}:{port}: {error}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    if !secure {
        return Ok(Box::new(stream));
    }
    let ca_cert = ca_cert
        .ok_or_else(|| "https registry requires registry.ca_cert or SAQ_REGISTRY_CA".to_string())?;
    let mut reader = BufReader::new(File::open(ca_cert).map_err(|error| error.to_string())?);
    let mut roots = RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut reader) {
        let cert = cert.map_err(|error| error.to_string())?;
        roots.add(cert).map_err(|error| error.to_string())?;
    }
    if roots.is_empty() {
        return Err("CA certificate file contains no certificates".into());
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name = ServerName::try_from(host.to_string())
        .map_err(|error| format!("invalid TLS registry name `{host}`: {error}"))?;
    let connection =
        ClientConnection::new(Arc::new(config), server_name).map_err(|error| error.to_string())?;
    Ok(Box::new(StreamOwned::new(connection, stream)))
}

fn hex_decode(value: &str) -> Result<Vec<u8>, String> {
    if value.len() % 2 != 0 {
        return Err("odd-length hex string".into());
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    let chars = value.as_bytes();
    let mut index = 0;
    while index < chars.len() {
        let high = hex_digit(chars[index])?;
        let low = hex_digit(chars[index + 1])?;
        bytes.push((high << 4) | low);
        index += 2;
    }
    Ok(bytes)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_digit(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(format!("invalid hex digit `{}`", byte as char)),
    }
}

#[derive(Clone, Debug)]
pub struct PublishOutcome {
    pub name: String,
    pub version: String,
    pub checksum: String,
}

/// Publish a package directory (saq.toml + source files) using a raw PKCS#8
/// Ed25519 private key. The registry may require a bearer token and HTTPS CA.
pub fn publish_package_dir(
    directory: &Path,
    registry: &str,
    key_file: &Path,
    token: Option<String>,
    ca_cert: Option<PathBuf>,
) -> Result<PublishOutcome, String> {
    publish_package_dir_with_key(directory, registry, key_file, "", token, ca_cert)
}

pub fn publish_package_dir_with_key(
    directory: &Path,
    registry: &str,
    key_file: &Path,
    key_id: &str,
    token: Option<String>,
    ca_cert: Option<PathBuf>,
) -> Result<PublishOutcome, String> {
    let bundle = bundle_from_directory(directory)?;
    let key_bytes = fs::read(key_file).map_err(|error| error.to_string())?;
    let key = Ed25519KeyPair::from_pkcs8(&key_bytes)
        .map_err(|error| format!("invalid PKCS#8 Ed25519 key: {error}"))?;
    let bytes = bundle.encode()?;
    let signature = hex_encode(key.sign(&bytes).as_ref());
    publish_bundle_with_key(registry, &bytes, &signature, key_id, token, ca_cert)?;
    Ok(PublishOutcome {
        name: bundle.name,
        version: bundle.version,
        checksum: hash_bytes(&bytes),
    })
}

pub fn publish_bundle(
    registry: &str,
    bundle_bytes: &[u8],
    signature: &str,
    token: Option<String>,
    ca_cert: Option<PathBuf>,
) -> Result<(), String> {
    publish_bundle_with_key(registry, bundle_bytes, signature, "", token, ca_cert)
}

pub fn publish_bundle_with_key(
    registry: &str,
    bundle_bytes: &[u8],
    signature: &str,
    key_id: &str,
    token: Option<String>,
    ca_cert: Option<PathBuf>,
) -> Result<(), String> {
    let bundle = PackageBundle::decode(bundle_bytes)?;
    let bundle_text =
        String::from_utf8(bundle_bytes.to_vec()).map_err(|error| error.to_string())?;
    let body = serde_json::json!({
        "name": bundle.name,
        "version": bundle.version,
        "bundle": bundle_text,
        "signature": signature,
        "key_id": key_id,
    })
    .to_string();
    let transport = RegistryTransport {
        mirrors: Vec::new(),
        ca_cert,
        token,
        trusted_keys: BTreeMap::new(),
        root_keys: BTreeMap::new(),
        manifest_keys: RefCell::new(BTreeMap::new()),
        revoked_keys: RefCell::new(BTreeSet::new()),
        manifest_generation: RefCell::new(None),
        manifest_digest: RefCell::new(None),
        manifest_error: RefCell::new(None),
        discovered_keys: RefCell::new(BTreeMap::new()),
        regions: RefCell::new(Vec::new()),
        health: RefCell::new(BTreeMap::new()),
        discovered: RefCell::new(BTreeMap::new()),
    };
    http_post(registry, "/v1/packages", &body, &transport)
}

pub fn bundle_from_directory(directory: &Path) -> Result<PackageBundle, String> {
    let manifest_path = directory.join("saq.toml");
    let manifest_text = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("cannot read {}: {error}", manifest_path.display()))?;
    let manifest: Manifest = toml::from_str(&manifest_text)
        .map_err(|error| format!("invalid {}: {error}", manifest_path.display()))?;
    let mut files = BTreeMap::new();
    collect_package_files(directory, directory, &mut files)?;
    if !files.contains_key("saq.toml") {
        return Err("package has no saq.toml".into());
    }
    Ok(PackageBundle {
        name: manifest.package.name,
        version: manifest.package.version,
        files,
    })
}

fn collect_package_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let entries = fs::read_dir(directory).map_err(|error| error.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if matches!(name.as_ref(), ".saq" | ".git" | "target" | "vendor") {
                continue;
            }
            collect_package_files(root, &path, files)?;
        } else {
            if name == "saq.lock" {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|error| error.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            let content = fs::read_to_string(&path).map_err(|error| {
                format!(
                    "package file `{}` is not readable UTF-8: {error}",
                    path.display()
                )
            })?;
            files.insert(relative, content);
        }
    }
    Ok(())
}

fn http_post(
    source: &str,
    endpoint: &str,
    body: &str,
    transport: &RegistryTransport,
) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 0..3 {
        match http_post_once(source, endpoint, body, transport) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = error;
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(20 * (attempt as u64 + 1)));
                }
            }
        }
    }
    Err(last)
}

fn http_post_once(
    source: &str,
    endpoint: &str,
    body: &str,
    transport: &RegistryTransport,
) -> Result<(), String> {
    let (secure, host, port, prefix) = parse_registry_url(source)?;
    let path = format!("{prefix}{endpoint}");
    let auth = transport
        .token
        .as_deref()
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = registry_connect(secure, &host, port, transport.ca_cert.as_deref())?;
    stream
        .write_all(request.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| error.to_string())?;
    let Some(header_end) = response.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Err("malformed registry publish response".into());
    };
    let header = String::from_utf8_lossy(&response[..header_end]).to_string();
    let status = header
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        let body = String::from_utf8_lossy(&response[header_end + 4..]).to_string();
        return Err(format!(
            "registry publish failed with HTTP {status}: {}",
            body.trim()
        ));
    }
    Ok(())
}
