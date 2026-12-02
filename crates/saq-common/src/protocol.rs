//! Wire protocol shared by the build client, global server and remote workers.

use crate::CompileOptions;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteSourceUnit {
    pub module: String,
    pub path: String,
    pub source: String,
}

/// A complete, self-contained module compilation action.
///
/// The worker receives every source unit needed to rebuild the checked
/// program, so it can run the same `compile_units` + `generate_module` path as a
/// local build without reading the submitting machine's filesystem.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteCompileAction {
    pub key: String,
    pub module: String,
    pub units: Vec<RemoteSourceUnit>,
    pub options: CompileOptions,
    pub source_hash: String,
    pub interface_hash: String,
    pub dependencies: Vec<String>,
    pub compiler_version: String,
    #[serde(default)]
    pub priority: i32,
    /// Worker capabilities required to execute this action, e.g.
    /// `native`, `compile`, `target:<triple>`, `os:<os>`, `arch:<arch>`.
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    /// Abstract capacity cost. Workers only claim actions whose cost fits
    /// their advertised capacity.
    #[serde(default = "default_resource_cost")]
    pub resource_cost: u32,
}

fn default_resource_cost() -> u32 {
    1
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RemoteActionStatus {
    pub key: String,
    pub status: String,
    #[serde(default)]
    pub worker: Option<String>,
    #[serde(default)]
    pub artifact: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub attempts: u32,
}

impl RemoteActionStatus {
    pub fn is_terminal(&self) -> bool {
        self.status == "completed" || self.status == "failed"
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryKeyEntry {
    pub id: String,
    pub public_key: String,
    #[serde(default)]
    pub revoked: bool,
}

/// Signed transparency manifest for registry key rotation and revocation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryKeyManifest {
    pub generation: u64,
    pub issued_at: u64,
    #[serde(default)]
    pub keys: Vec<RegistryKeyEntry>,
    #[serde(default)]
    pub revoked: Vec<String>,
    #[serde(default)]
    pub regions: BTreeMap<String, Vec<String>>,
}
