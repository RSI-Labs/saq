//! `saq.toml` manifest types.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub package: Package,
    #[serde(default)]
    pub build: BuildSettings,
    #[serde(default)]
    pub dependencies: BTreeMap<String, DependencySpec>,
    #[serde(default)]
    pub registry: RegistrySettings,
    #[serde(default)]
    pub security: SecuritySettings,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SecuritySettings {
    /// Dependencies that must execute under an OS sandbox.
    #[serde(default)]
    pub untrusted: Vec<String>,
    /// Seatbelt profile path relative to the package root. When omitted, the
    /// CLI generates a conservative default profile for untrusted runs.
    #[serde(default)]
    pub profile: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

fn default_version() -> String {
    "0.1.0".into()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RegistrySettings {
    /// Registry base URL, e.g. `http://127.0.0.1:7878`. `SAQ_REGISTRY_URL`
    /// overrides it for local/CI testing.
    #[serde(default)]
    pub url: Option<String>,
    /// Ordered fallback registries for index/download requests.
    #[serde(default)]
    pub mirrors: Vec<String>,
    /// Optional Ed25519 public key (hex). When present, downloaded bundles must
    /// carry a valid detached signature.
    #[serde(default)]
    pub public_key: Option<String>,
    /// Additional trusted registry keys for multi-region key distribution.
    /// Bundles carry a `key_id` in the index; only pinned keys are trusted.
    #[serde(default)]
    pub trusted_keys: Vec<RegistryKey>,
    /// Root keys used to verify the signed key-transparency manifest.
    #[serde(default)]
    pub root_keys: Vec<RegistryKey>,
    /// Optional CA certificate PEM for HTTPS registries.
    #[serde(default)]
    pub ca_cert: Option<String>,
    /// File containing a bearer token for registry authorization.
    #[serde(default)]
    pub token_file: Option<String>,
    /// Environment variable containing a registry bearer token.
    #[serde(default)]
    pub token_env: Option<String>,
    /// Optional vendor directory, relative to the project root.
    #[serde(default)]
    pub vendor: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistryKey {
    pub id: String,
    pub public_key: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildSettings {
    #[serde(default)]
    pub optimization: Option<String>,
    #[serde(default)]
    pub contracts: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub allowed_effects: Vec<String>,
    #[serde(default)]
    pub denied_effects: Vec<String>,
    /// Opt in to cross-compiler-version object reuse for the stable ABI.
    #[serde(default)]
    pub shared_abi: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DependencySpec {
    Path(String),
    Detailed(DependencyDetail),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DependencyDetail {
    /// Path dependencies keep the existing relative-path behavior.
    #[serde(default)]
    pub path: Option<String>,
    /// Semver requirement for registry dependencies.
    #[serde(default)]
    pub version: Option<String>,
    /// Optional per-dependency registry override.
    #[serde(default)]
    pub registry: Option<String>,
    /// Optional expected bundle checksum (BLAKE3 hex).
    #[serde(default)]
    pub checksum: Option<String>,
    #[serde(default)]
    pub features: Vec<String>,
}

impl DependencySpec {
    pub fn path(&self) -> Option<&str> {
        match self {
            DependencySpec::Path(path) => Some(path),
            DependencySpec::Detailed(detail) => detail.path.as_deref(),
        }
    }

    pub fn version(&self) -> Option<&str> {
        match self {
            DependencySpec::Path(_) => None,
            DependencySpec::Detailed(detail) => detail.version.as_deref(),
        }
    }

    pub fn registry(&self) -> Option<&str> {
        match self {
            DependencySpec::Path(_) => None,
            DependencySpec::Detailed(detail) => detail.registry.as_deref(),
        }
    }

    pub fn checksum(&self) -> Option<&str> {
        match self {
            DependencySpec::Path(_) => None,
            DependencySpec::Detailed(detail) => detail.checksum.as_deref(),
        }
    }

    pub fn is_registry(&self) -> bool {
        self.path().is_none() && self.version().is_some()
    }
}
