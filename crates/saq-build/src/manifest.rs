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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DependencySpec {
    Path(String),
    Detailed(DependencyDetail),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DependencyDetail {
    pub path: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub features: Vec<String>,
}

impl DependencySpec {
    pub fn path(&self) -> &str {
        match self {
            DependencySpec::Path(path) => path,
            DependencySpec::Detailed(detail) => &detail.path,
        }
    }

    pub fn version(&self) -> Option<&str> {
        match self {
            DependencySpec::Path(_) => None,
            DependencySpec::Detailed(detail) => detail.version.as_deref(),
        }
    }
}
