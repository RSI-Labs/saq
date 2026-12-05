//! Saq build system: manifest, module graph, content-addressed incremental
//! artifacts, action locks and native linking.

use saq_common::protocol::{RemoteCompileAction, RemoteSourceUnit};
use saq_common::{
    hash_bytes, hash_parts, CompileOptions, ContractMode, Diagnostic, Optimization, Target,
};
use saq_driver::SourceUnit;
use saq_parser::parse_file;
use saq_semantic::interface::{check_cross_module_lifetimes, ModuleInterface};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub mod binary;
pub mod cas;
pub mod manifest;
pub mod registry;
pub mod remote;
pub mod server_client;
pub mod tests;

pub use manifest::{BuildSettings, DependencySpec, Manifest, Package};

#[derive(Clone, Debug)]
pub struct BuildOptions {
    pub cache_dir: PathBuf,
    pub force: bool,
    pub keep_ir: bool,
    pub server: Option<String>,
    /// Submit cache misses to the server's remote worker queue instead of
    /// compiling locally.
    pub remote: bool,
    pub remote_timeout_secs: u64,
    pub auth_token: Option<String>,
    pub ca_cert: Option<PathBuf>,
}

impl BuildOptions {
    pub fn for_project(_root: &Path) -> Self {
        let cache_dir = std::env::var("SAQ_CACHE_DIR")
            .map(PathBuf::from)
            .or_else(|_| {
                std::env::var("HOME").map(|home| PathBuf::from(home).join(".saq").join("cache"))
            })
            .unwrap_or_else(|_| PathBuf::from(".saq").join("cache"));
        Self {
            cache_dir,
            force: false,
            keep_ir: true,
            server: None,
            remote: false,
            remote_timeout_secs: 120,
            auth_token: None,
            ca_cert: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModuleBuildInfo {
    pub module: String,
    pub source_hash: String,
    pub interface_hash: String,
    pub action_key: String,
    pub object: PathBuf,
    pub from_cache: bool,
    pub imports: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct BuildResult {
    pub executable: Option<PathBuf>,
    pub modules: Vec<ModuleBuildInfo>,
    pub diagnostics: Vec<Diagnostic>,
    pub compiled: usize,
    pub cache_hits: usize,
    pub remote_hits: usize,
    pub remote_executions: usize,
    pub interface_dir: Option<PathBuf>,
}

impl BuildResult {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ActionMetadata {
    pub action_key: String,
    pub module: String,
    pub source_hash: String,
    pub interface_hash: String,
    pub object_hash: String,
    pub optimization: String,
    pub target: String,
    pub contracts: String,
    pub compiler_version: String,
}

pub struct Project {
    pub root: PathBuf,
    pub manifest: Manifest,
    pub build: BuildSettings,
    pub module_files: BTreeMap<String, PathBuf>,
    pub sources: BTreeMap<String, String>,
    pub imports: BTreeMap<String, Vec<String>>,
    pub entry_module: String,
    pub order: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub lockfile_path: PathBuf,
    pub resolved_packages: Vec<registry::ResolvedPackage>,
    pub lock_reused: bool,
    pub registry_downloads: usize,
    pub registry_cache_hits: usize,
    pub registry_roots: BTreeMap<String, PathBuf>,
    pub module_optimizations: BTreeMap<String, Optimization>,
    pub binary_modules: BTreeMap<String, binary::BinaryModule>,
}

impl Project {
    pub fn load(root: &Path) -> Result<Self, Vec<Diagnostic>> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let manifest_path = root.join("saq.toml");
        let manifest_text = fs::read_to_string(&manifest_path).map_err(|error| {
            vec![Diagnostic::error(
                "B100",
                format!("cannot read {}: {error}", manifest_path.display()),
            )]
        })?;
        let manifest: Manifest = toml::from_str(&manifest_text).map_err(|error| {
            vec![Diagnostic::error(
                "B101",
                format!("invalid saq.toml: {error}"),
            )]
        })?;
        let build = manifest.build.clone();
        let lockfile_path = root.join(registry::LOCKFILE_NAME);
        let packages_dir = root.join(".saq").join("packages");
        let vendor_dir = manifest
            .registry
            .vendor
            .as_deref()
            .map(|path| root.join(path))
            .unwrap_or_else(|| root.join("vendor"));
        let resolution = registry::resolve_project(
            registry::ResolvePaths {
                root: &root,
                packages_dir: &packages_dir,
                lockfile_path: &lockfile_path,
                vendor_dir: &vendor_dir,
            },
            &manifest,
        )?;
        let registry_roots = resolution
            .packages
            .iter()
            .map(|package| (package.name.clone(), package.root.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut project = Self {
            root: root.clone(),
            manifest,
            build,
            module_files: BTreeMap::new(),
            sources: BTreeMap::new(),
            imports: BTreeMap::new(),
            entry_module: String::new(),
            order: Vec::new(),
            diagnostics: Vec::new(),
            lockfile_path,
            resolved_packages: resolution.packages.clone(),
            lock_reused: resolution.lock_reused,
            registry_downloads: resolution.downloads,
            registry_cache_hits: resolution.cache_hits,
            registry_roots,
            module_optimizations: BTreeMap::new(),
            binary_modules: BTreeMap::new(),
        };
        project.scan_package(&root, true, &mut BTreeSet::new());
        let std_optimization = project
            .build
            .optimization
            .as_deref()
            .and_then(Optimization::parse)
            .unwrap_or(Optimization::O2);
        for (module, unit) in saq_driver::std_sources() {
            if project.module_files.contains_key(&module) {
                continue;
            }
            let parsed = saq_parser::parse_file(unit.path.clone(), &unit.source);
            let imports = parsed
                .module
                .as_ref()
                .map(|module| {
                    module
                        .items
                        .iter()
                        .filter_map(|item| match item {
                            saq_ast::Item::Import(import) => Some(import.path.display()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            project
                .module_files
                .insert(module.clone(), unit.path.clone());
            project.sources.insert(module.clone(), unit.source.clone());
            project.imports.insert(module.clone(), imports);
            project
                .module_optimizations
                .insert(module, std_optimization);
        }
        project.find_entry()?;
        project.resolve_graph()?;
        project.validate_security();
        if project.has_errors() {
            return Err(project.diagnostics);
        }
        Ok(project)
    }

    fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }

    fn validate_security(&mut self) {
        for name in self.manifest.security.untrusted.clone() {
            if !self.manifest.dependencies.contains_key(&name) {
                self.diagnostics.push(Diagnostic::error(
                    "B133",
                    format!("security.untrusted lists unknown dependency `{name}`"),
                ));
            }
        }
        if let Some(profile) = &self.manifest.security.profile {
            let path = self.root.join(profile);
            if !path.is_file() {
                self.diagnostics.push(Diagnostic::error(
                    "B133",
                    format!("security profile is missing: {}", path.display()),
                ));
            }
        }
    }

    pub fn requires_sandbox(&self) -> bool {
        !self.manifest.security.untrusted.is_empty()
    }

    pub fn sandbox_profile_path(&self) -> Option<PathBuf> {
        self.manifest
            .security
            .profile
            .as_ref()
            .map(|profile| self.root.join(profile))
    }

    fn package_root(&self, root: &Path, manifest: &Manifest) -> PathBuf {
        let _ = manifest;
        if root.join("src").is_dir() {
            root.join("src")
        } else {
            root.to_path_buf()
        }
    }

    fn scan_package(&mut self, root: &Path, is_root: bool, visited: &mut BTreeSet<PathBuf>) {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        if !visited.insert(canonical.clone()) {
            return;
        }
        let manifest_path = canonical.join("saq.toml");
        let manifest = if is_root {
            self.manifest.clone()
        } else {
            match fs::read_to_string(&manifest_path)
                .ok()
                .and_then(|text| toml::from_str::<Manifest>(&text).ok())
            {
                Some(manifest) => manifest,
                None => {
                    self.diagnostics.push(Diagnostic::error(
                        "B102",
                        format!(
                            "dependency at {} has no valid saq.toml",
                            canonical.display()
                        ),
                    ));
                    return;
                }
            }
        };
        let source_root = self.package_root(&canonical, &manifest);
        self.scan_sources(&source_root, &manifest.build);
        self.scan_binary_package(&canonical);
        for (name, spec) in &manifest.dependencies {
            if let Some(path) = spec.path() {
                if path.is_empty() {
                    self.diagnostics.push(Diagnostic::error(
                        "B103",
                        format!("dependency `{name}` needs a path or version"),
                    ));
                    continue;
                }
                let dependency_root = canonical.join(path);
                self.scan_package(&dependency_root, false, visited);
            } else if spec.is_registry() {
                if let Some(root) = self.registry_roots.get(name).cloned() {
                    self.scan_package(&root, false, visited);
                } else {
                    self.diagnostics.push(Diagnostic::error(
                        "B114",
                        format!("registry dependency `{name}` was not resolved"),
                    ));
                }
            } else {
                self.diagnostics.push(Diagnostic::error(
                    "B103",
                    format!("dependency `{name}` needs a path or version"),
                ));
            }
        }
    }

    fn scan_binary_package(&mut self, root: &Path) {
        let (manifest, modules) = match binary::load(root) {
            Ok(Some(package)) => package,
            Ok(None) => return,
            Err(error) => {
                self.diagnostics.push(Diagnostic::error("B130", error));
                return;
            }
        };
        let optimization = Optimization::parse(&manifest.optimization).unwrap_or(Optimization::O2);
        for module in modules {
            if self.sources.contains_key(&module.module) {
                continue;
            }
            let source = match binary::stub_source(&module.interface) {
                Ok(source) => source,
                Err(error) => {
                    self.diagnostics.push(Diagnostic::error(
                        "B131",
                        format!("binary module `{}`: {error}", module.module),
                    ));
                    continue;
                }
            };
            self.module_files
                .insert(module.module.clone(), module.interface_path.clone());
            self.sources.insert(module.module.clone(), source);
            self.imports.insert(module.module.clone(), Vec::new());
            self.module_optimizations
                .insert(module.module.clone(), optimization);
            self.binary_modules.insert(module.module.clone(), module);
        }
    }

    fn scan_sources(&mut self, root: &Path, build: &BuildSettings) {
        let mut stack = vec![root.to_path_buf()];
        while let Some(directory) = stack.pop() {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().and_then(|name| name.to_str()) == Some(".saq") {
                        continue;
                    }
                    stack.push(path);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("saq") {
                    let Ok(source) = fs::read_to_string(&path) else {
                        continue;
                    };
                    let parsed = parse_file(path.clone(), &source);
                    if let Some(module) = parsed.module {
                        let name = module.name.display();
                        if let Some(existing) = self.module_files.get(&name) {
                            if existing != &path {
                                self.diagnostics.push(Diagnostic::error(
                                    "B104",
                                    format!(
                                        "duplicate module `{name}` at {} and {}",
                                        existing.display(),
                                        path.display()
                                    ),
                                ));
                            }
                            continue;
                        }
                        let imports = module
                            .items
                            .iter()
                            .filter_map(|item| match item {
                                saq_ast::Item::Import(import) => Some(import.path.display()),
                                _ => None,
                            })
                            .collect();
                        let optimization = build
                            .optimization
                            .as_deref()
                            .and_then(Optimization::parse)
                            .unwrap_or(Optimization::O2);
                        self.module_files.insert(name.clone(), path.clone());
                        self.imports.insert(name.clone(), imports);
                        self.sources.insert(name.clone(), source);
                        self.module_optimizations.insert(name, optimization);
                    }
                    self.diagnostics.extend(parsed.errors);
                }
            }
        }
    }

    fn find_entry(&mut self) -> Result<(), Vec<Diagnostic>> {
        let entry = self
            .manifest
            .package
            .entry
            .clone()
            .unwrap_or_else(|| "src/main.saq".into());
        let entry_path = self.root.join(&entry);
        let source = fs::read_to_string(&entry_path).map_err(|error| {
            self.diagnostics.push(Diagnostic::error(
                "B105",
                format!("cannot read entry {}: {error}", entry_path.display()),
            ));
            self.diagnostics.clone()
        })?;
        let parsed = parse_file(entry_path.clone(), &source);
        self.diagnostics.extend(parsed.errors);
        let Some(module) = parsed.module else {
            return Err(self.diagnostics.clone());
        };
        let name = module.name.display();
        self.entry_module = name.clone();
        self.module_files.entry(name.clone()).or_insert(entry_path);
        self.sources.entry(name).or_insert(source);
        Ok(())
    }

    fn resolve_graph(&mut self) -> Result<(), Vec<Diagnostic>> {
        let mut order = Vec::new();
        let mut state: BTreeMap<String, u8> = BTreeMap::new();
        self.visit(&self.entry_module.clone(), &mut state, &mut order);
        if self.entry_module.is_empty() {
            self.diagnostics
                .push(Diagnostic::error("B106", "no entry module was found"));
        }
        self.order = order;
        if self.has_errors() {
            Err(self.diagnostics.clone())
        } else {
            Ok(())
        }
    }

    fn visit(&mut self, module: &str, state: &mut BTreeMap<String, u8>, order: &mut Vec<String>) {
        match state.get(module).copied() {
            Some(2) => return,
            Some(1) => {
                self.diagnostics.push(Diagnostic::error(
                    "B107",
                    format!("import cycle involving `{module}`"),
                ));
                return;
            }
            _ => {}
        }
        state.insert(module.to_string(), 1);
        if !self.sources.contains_key(module) {
            self.diagnostics.push(Diagnostic::error(
                "B108",
                format!("module `{module}` was not found in any package source root"),
            ));
            state.insert(module.to_string(), 2);
            return;
        }
        let imports = self.imports.get(module).cloned().unwrap_or_default();
        for import in imports {
            if !self.module_files.contains_key(&import) {
                self.diagnostics.push(Diagnostic::error(
                    "B109",
                    format!("`{module}` imports missing module `{import}`"),
                ));
                continue;
            }
            self.visit(&import, state, order);
        }
        state.insert(module.to_string(), 2);
        order.push(module.to_string());
    }

    pub fn units(&self) -> Vec<SourceUnit> {
        self.order
            .iter()
            .filter_map(|module| {
                let path = self.module_files.get(module)?;
                let source = self.sources.get(module)?;
                Some(SourceUnit::new(path, source))
            })
            .collect()
    }

    pub fn options(&self) -> CompileOptions {
        let mut options = CompileOptions::default();
        options.optimization = self
            .build
            .optimization
            .as_deref()
            .and_then(Optimization::parse)
            .unwrap_or(Optimization::O2);
        options.contracts = self
            .build
            .contracts
            .as_deref()
            .and_then(ContractMode::parse)
            .unwrap_or(ContractMode::Runtime);
        options.target = self
            .build
            .target
            .clone()
            .map(Target::new)
            .unwrap_or_else(Target::host);
        options.allowed_effects = self.build.allowed_effects.clone();
        options.denied_effects = self.build.denied_effects.clone();
        options.shared_abi = self.build.shared_abi;
        if self.requires_sandbox() {
            options.sandbox_profile = Some(match self.sandbox_profile_path() {
                Some(path) => fs::read_to_string(path).unwrap_or_default(),
                None => default_sandbox_profile(&self.root),
            });
        }
        options
    }

    pub fn vendor(&self, destination: Option<PathBuf>) -> Result<PathBuf, String> {
        let destination = destination.unwrap_or_else(|| {
            self.manifest
                .registry
                .vendor
                .as_deref()
                .map(|path| self.root.join(path))
                .unwrap_or_else(|| self.root.join("vendor"))
        });
        fs::create_dir_all(&destination).map_err(|error| error.to_string())?;
        for package in &self.resolved_packages {
            let target = destination.join(format!("{}-{}", package.name, package.version));
            if target.exists() {
                fs::remove_dir_all(&target).map_err(|error| error.to_string())?;
            }
            copy_tree(&package.root, &target)?;
        }
        Ok(destination)
    }

    pub fn check(&self) -> BuildResult {
        let units = self.units();
        let options = self.options();
        let result = saq_driver::compile_units(units, &options);
        BuildResult {
            executable: None,
            modules: Vec::new(),
            diagnostics: result.diagnostics,
            compiled: 0,
            cache_hits: 0,
            remote_hits: 0,
            remote_executions: 0,
            interface_dir: None,
        }
    }

    pub fn build(&mut self, output: Option<PathBuf>, options: &BuildOptions) -> BuildResult {
        let units = self.units();
        let compile_options = self.options();
        let mut binary_diagnostics = Vec::new();
        for (module, binary) in &self.binary_modules {
            if binary.target != compile_options.target.triple {
                binary_diagnostics.push(Diagnostic::error(
                    "B132",
                    format!(
                        "binary module `{module}` targets `{}` but the build targets `{}`",
                        binary.target, compile_options.target.triple
                    ),
                ));
            }
        }
        if !binary_diagnostics.is_empty() {
            return BuildResult {
                executable: None,
                modules: Vec::new(),
                diagnostics: binary_diagnostics,
                compiled: 0,
                cache_hits: 0,
                remote_hits: 0,
                remote_executions: 0,
                interface_dir: None,
            };
        }
        let result = saq_driver::compile_units(units.clone(), &compile_options);
        let mut diagnostics = result.diagnostics.clone();
        if result.has_errors() {
            return BuildResult {
                executable: None,
                modules: Vec::new(),
                diagnostics,
                compiled: 0,
                cache_hits: 0,
                remote_hits: 0,
                remote_executions: 0,
                interface_dir: None,
            };
        }
        let Some(program) = result.program else {
            diagnostics.push(Diagnostic::error("B110", "analysis produced no program"));
            return BuildResult {
                executable: None,
                modules: Vec::new(),
                diagnostics,
                compiled: 0,
                cache_hits: 0,
                remote_hits: 0,
                remote_executions: 0,
                interface_dir: None,
            };
        };

        let mut interfaces = BTreeMap::new();
        let mut source_hashes = BTreeMap::new();
        let inferred_return_sources = saq_semantic::borrow::inferred_return_sources(&program);
        for module in &self.order {
            if let Some(binary) = self.binary_modules.get(module) {
                let object_hash = file_hash(&binary.object).unwrap_or_default();
                interfaces.insert(module.clone(), binary.interface.clone());
                source_hashes.insert(
                    module.clone(),
                    hash_parts([binary.interface.hash().as_bytes(), object_hash.as_bytes()]),
                );
                continue;
            }
            let interface = ModuleInterface::from_program_with_inferred_sources(
                &program,
                module,
                &inferred_return_sources,
            );
            interfaces.insert(module.clone(), interface);
            let source = self.sources.get(module).cloned().unwrap_or_default();
            let path = self
                .module_files
                .get(module)
                .map(|path| path.to_string_lossy().to_string())
                .unwrap_or_default();
            source_hashes.insert(
                module.clone(),
                hash_parts([path.as_bytes(), source.as_bytes()]),
            );
        }

        let lifetime_diagnostics = check_cross_module_lifetimes(&program, &interfaces);
        diagnostics.extend(lifetime_diagnostics);
        if diagnostics.iter().any(Diagnostic::is_error) {
            return BuildResult {
                executable: None,
                modules: Vec::new(),
                diagnostics,
                compiled: 0,
                cache_hits: 0,
                remote_hits: 0,
                remote_executions: 0,
                interface_dir: None,
            };
        }

        // Transitive source hashes keep generic instantiations and inline
        // implementation details correct.
        let transitive = self.transitive_source_hashes(&source_hashes);
        let interface_dir = self.root.join(".saq").join("interfaces");
        let _ = fs::create_dir_all(&interface_dir);
        for (module, interface) in &interfaces {
            let json = interface.to_json();
            let path = interface_dir.join(format!("{}.json", module.replace('.', "_")));
            let _ = fs::write(path, json);
        }

        let mut modules = Vec::new();
        let mut objects = Vec::new();
        let mut compiled = 0;
        let mut cache_hits = 0;
        let mut remote_hits = 0;
        let mut remote_executions = 0;
        let server_client = options.server.as_ref().map(|server| {
            server_client::ServerClient::with_auth(
                server.clone(),
                options.auth_token.clone(),
                options.ca_cert.clone(),
            )
        });
        let client_id = format!(
            "build-{}",
            &hash_bytes(self.root.to_string_lossy().as_bytes())[..16]
        );
        let mut action_keys: BTreeMap<String, String> = BTreeMap::new();
        if let Some(server) = &server_client {
            let mode = if options.remote { "remote" } else { "native" };
            if let Ok(response) = server.register_client(
                &client_id,
                &self.root.to_string_lossy(),
                &self.root.to_string_lossy(),
                mode,
            ) {
                let _ = response;
            }
        }
        for module in &self.order {
            let mut module_options = compile_options.clone();
            if let Some(optimization) = self.module_optimizations.get(module) {
                module_options.optimization = *optimization;
            }
            if let Some(binary) = self.binary_modules.get(module) {
                let object_hash = file_hash(&binary.object).unwrap_or_default();
                let action_key = binary_action_key(binary, &object_hash);
                action_keys.insert(module.clone(), action_key.clone());
                modules.push(ModuleBuildInfo {
                    module: module.clone(),
                    source_hash: source_hashes[module].clone(),
                    interface_hash: binary.interface.hash(),
                    action_key: action_key.clone(),
                    object: binary.object.clone(),
                    from_cache: false,
                    imports: Vec::new(),
                });
                objects.push(binary.object.clone());
                if let Some(server) = &server_client {
                    let _ = server.add_dependency(&client_id, module, &action_key);
                }
                continue;
            }
            let interface = &interfaces[module];
            let interface_hash = interface.hash();
            let dependencies = transitive.get(module).cloned().unwrap_or_default();
            let action_key = module_action_key(
                module,
                &source_hashes[module],
                &interface_hash,
                &dependencies,
                &module_options,
            );
            let dependency_action_keys = self
                .imports
                .get(module)
                .into_iter()
                .flatten()
                .filter_map(|import| action_keys.get(import).cloned())
                .collect::<Vec<_>>();
            action_keys.insert(module.clone(), action_key.clone());
            let cache = ModuleCache::new(&options.cache_dir, &action_key);
            if !options.force {
                if let Some(object) = cache.lookup() {
                    modules.push(ModuleBuildInfo {
                        module: module.clone(),
                        source_hash: source_hashes[module].clone(),
                        interface_hash,
                        action_key: action_key.clone(),
                        object: object.clone(),
                        from_cache: true,
                        imports: self.imports.get(module).cloned().unwrap_or_default(),
                    });
                    objects.push(object);
                    cache_hits += 1;
                    if let Some(server) = &server_client {
                        let _ = server.add_dependency(&client_id, module, &action_key);
                    }
                    continue;
                }
            }
            let _guard = cache.lock();
            if !options.force {
                if let Some(object) = cache.lookup() {
                    modules.push(ModuleBuildInfo {
                        module: module.clone(),
                        source_hash: source_hashes[module].clone(),
                        interface_hash,
                        action_key: action_key.clone(),
                        object: object.clone(),
                        from_cache: true,
                        imports: self.imports.get(module).cloned().unwrap_or_default(),
                    });
                    objects.push(object);
                    cache_hits += 1;
                    if let Some(server) = &server_client {
                        let _ = server.add_dependency(&client_id, module, &action_key);
                    }
                    continue;
                }
            }
            if !options.force {
                if let Some(server) = &server_client {
                    if let Ok(lookup) = server.lookup(&action_key) {
                        if lookup.hit {
                            if let Ok(bytes) = server.get(&action_key) {
                                let object_path = cache.object_path();
                                if let Some(parent) = object_path.parent() {
                                    let _ = fs::create_dir_all(parent);
                                }
                                if fs::write(&object_path, &bytes).is_ok() {
                                    cache.write_metadata(&ActionMetadata {
                                        action_key: action_key.clone(),
                                        module: module.clone(),
                                        source_hash: source_hashes[module].clone(),
                                        interface_hash: interface_hash.clone(),
                                        object_hash: saq_common::hash_bytes(&bytes),
                                        optimization: module_options.optimization.as_str().into(),
                                        target: compile_options.target.triple.clone(),
                                        contracts: compile_options.contracts.as_str().into(),
                                        compiler_version: saq_common::compiler_version().into(),
                                    });
                                    let stored = cas::store(&options.cache_dir, &object_path)
                                        .unwrap_or(object_path.clone());
                                    modules.push(ModuleBuildInfo {
                                        module: module.clone(),
                                        source_hash: source_hashes[module].clone(),
                                        interface_hash,
                                        action_key: action_key.clone(),
                                        object: stored.clone(),
                                        from_cache: true,
                                        imports: self
                                            .imports
                                            .get(module)
                                            .cloned()
                                            .unwrap_or_default(),
                                    });
                                    objects.push(stored);
                                    cache_hits += 1;
                                    remote_hits += 1;
                                    let _ = server.add_dependency(&client_id, module, &action_key);
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            if options.remote {
                let Some(server) = &server_client else {
                    diagnostics.push(Diagnostic::error(
                        "B124",
                        format!(
                            "module `{module}` needs remote execution but no `--server` was configured"
                        ),
                    ));
                    continue;
                };
                let mut action = self.remote_action(
                    module,
                    interface,
                    &source_hashes[module],
                    &dependency_action_keys,
                    &module_options,
                );
                action.key = action_key.clone();
                match execute_remote_action(
                    server,
                    &client_id,
                    &action,
                    options.remote_timeout_secs,
                ) {
                    Ok(bytes) => {
                        let object_path = cache.object_path();
                        if let Some(parent) = object_path.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        if let Err(error) = fs::write(&object_path, &bytes) {
                            diagnostics.push(Diagnostic::error(
                                "B123",
                                format!(
                                    "module `{module}`: cannot materialize remote object: {error}"
                                ),
                            ));
                            continue;
                        }
                        let stored =
                            cas::store(&options.cache_dir, &object_path).unwrap_or(object_path);
                        cache.write_metadata(&ActionMetadata {
                            action_key: action_key.clone(),
                            module: module.clone(),
                            source_hash: source_hashes[module].clone(),
                            interface_hash: interface_hash.clone(),
                            object_hash: saq_common::hash_bytes(&bytes),
                            optimization: module_options.optimization.as_str().into(),
                            target: compile_options.target.triple.clone(),
                            contracts: compile_options.contracts.as_str().into(),
                            compiler_version: saq_common::compiler_version().into(),
                        });
                        modules.push(ModuleBuildInfo {
                            module: module.clone(),
                            source_hash: source_hashes[module].clone(),
                            interface_hash,
                            action_key: action_key.clone(),
                            object: stored.clone(),
                            from_cache: false,
                            imports: self.imports.get(module).cloned().unwrap_or_default(),
                        });
                        objects.push(stored);
                        remote_executions += 1;
                        let _ = server.add_dependency(&client_id, module, &action_key);
                        continue;
                    }
                    Err(message) => {
                        diagnostics.push(Diagnostic::error(
                            "B123",
                            format!("module `{module}` remote execution failed: {message}"),
                        ));
                        continue;
                    }
                }
            }
            let codegen = saq_codegen::generate_module(&program, &module_options, Some(module));
            if codegen.has_errors() {
                diagnostics.extend(codegen.diagnostics);
                continue;
            }
            let ir_path = cache.ir_path();
            let object_path = cache.object_path();
            if let Err(error) = saq_codegen::compile_object(
                &codegen.ir,
                &object_path,
                module_options.optimization,
                &[],
            ) {
                diagnostics.push(Diagnostic::error(
                    "B111",
                    format!("module `{module}`: {error}"),
                ));
                continue;
            }
            cache.write_metadata(&ActionMetadata {
                action_key: action_key.clone(),
                module: module.clone(),
                source_hash: source_hashes[module].clone(),
                interface_hash: interface_hash.clone(),
                object_hash: file_hash(&object_path).unwrap_or_default(),
                optimization: module_options.optimization.as_str().into(),
                target: compile_options.target.triple.clone(),
                contracts: compile_options.contracts.as_str().into(),
                compiler_version: saq_common::compiler_version().into(),
            });
            let _ = fs::write(&ir_path, &codegen.ir);
            let stored =
                cas::store(&options.cache_dir, &object_path).unwrap_or(object_path.clone());
            modules.push(ModuleBuildInfo {
                module: module.clone(),
                source_hash: source_hashes[module].clone(),
                interface_hash,
                action_key: action_key.clone(),
                object: stored.clone(),
                from_cache: false,
                imports: self.imports.get(module).cloned().unwrap_or_default(),
            });
            if let Some(server) = &server_client {
                if let Ok(bytes) = fs::read(&stored) {
                    let _ = server.put_with_deps(&action_key, &bytes, &dependency_action_keys);
                }
                let _ = server.add_dependency(&client_id, module, &action_key);
            }
            objects.push(stored);
            compiled += 1;
        }

        if let Some(server) = &server_client {
            let current = self.order.iter().cloned().collect::<BTreeSet<_>>();
            let previous = read_client_dependencies(&self.root);
            for stale in previous.difference(&current) {
                let _ = server.remove_dependency(&client_id, stale);
            }
            write_client_dependencies(&self.root, &current);
            let _ = server.heartbeat(&client_id);
        }

        if diagnostics.iter().any(Diagnostic::is_error) {
            return BuildResult {
                executable: None,
                modules,
                diagnostics,
                compiled,
                cache_hits,
                remote_hits,
                remote_executions,
                interface_dir: Some(interface_dir),
            };
        }

        let output = output.unwrap_or_else(|| self.root.join(&self.manifest.package.name));
        let executable = match link_project(
            &objects,
            &output,
            compile_options.optimization,
            &options.cache_dir,
        ) {
            Ok(()) => Some(output),
            Err(message) => {
                diagnostics.push(Diagnostic::error("B112", message));
                None
            }
        };
        BuildResult {
            executable,
            modules,
            diagnostics,
            compiled,
            cache_hits,
            remote_hits,
            remote_executions,
            interface_dir: Some(interface_dir),
        }
    }

    fn remote_action(
        &self,
        module: &str,
        interface: &ModuleInterface,
        source_hash: &str,
        dependencies: &[String],
        options: &CompileOptions,
    ) -> RemoteCompileAction {
        let units = self
            .order
            .iter()
            .filter_map(|name| {
                Some(RemoteSourceUnit {
                    module: name.clone(),
                    path: self.module_files.get(name)?.to_string_lossy().to_string(),
                    source: self.sources.get(name)?.clone(),
                })
            })
            .collect();
        let mut required_capabilities = vec![
            "native".to_string(),
            "compile".to_string(),
            format!("target:{}", options.target.triple),
            format!("os:{}", options.target.os),
            format!("arch:{}", options.target.arch),
            format!("abi:{}", saq_common::ABI_VERSION),
        ];
        if !options.shared_abi {
            required_capabilities.push(format!("compiler:{}", saq_common::compiler_version()));
        }
        RemoteCompileAction {
            key: String::new(),
            module: module.to_string(),
            units,
            options: options.clone(),
            source_hash: source_hash.to_string(),
            interface_hash: interface.hash(),
            dependencies: dependencies.to_vec(),
            compiler_version: saq_common::compiler_version().into(),
            priority: 0,
            required_capabilities,
            resource_cost: 1,
        }
    }

    fn transitive_source_hashes(
        &self,
        hashes: &BTreeMap<String, String>,
    ) -> BTreeMap<String, Vec<String>> {
        let mut result = BTreeMap::new();
        for module in &self.order {
            let mut seen = BTreeSet::new();
            let mut stack = self.imports.get(module).cloned().unwrap_or_default();
            while let Some(import) = stack.pop() {
                if !seen.insert(import.clone()) {
                    continue;
                }
                if let Some(children) = self.imports.get(&import) {
                    stack.extend(children.iter().cloned());
                }
            }
            let mut values = seen
                .into_iter()
                .filter_map(|module| hashes.get(&module).cloned())
                .collect::<Vec<_>>();
            values.sort();
            result.insert(module.clone(), values);
        }
        result
    }
}

fn copy_tree(source: &Path, target: &Path) -> Result<(), String> {
    fs::create_dir_all(target).map_err(|error| error.to_string())?;
    let entries = fs::read_dir(source).map_err(|error| error.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &destination)?;
        } else {
            fs::copy(&path, &destination).map_err(|error| {
                format!(
                    "cannot vendor {} -> {}: {error}",
                    path.display(),
                    destination.display()
                )
            })?;
        }
    }
    Ok(())
}

fn execute_remote_action(
    server: &server_client::ServerClient,
    client: &str,
    action: &RemoteCompileAction,
    timeout_secs: u64,
) -> Result<Vec<u8>, String> {
    let mut status = server.submit_remote_action(client, action)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        match status.status.as_str() {
            "completed" => return server.get(&action.key),
            "failed" => {
                return Err(status.error.unwrap_or_else(|| "worker failed".into()));
            }
            _ => {}
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "timed out after {timeout_secs}s waiting for action `{}`",
                action.key
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        status = server.remote_action_status(&action.key)?;
    }
}

fn compiler_fingerprint(options: &CompileOptions) -> String {
    if options.shared_abi {
        format!("abi:{}", saq_common::ABI_VERSION)
    } else {
        saq_common::compiler_version().to_string()
    }
}

fn binary_action_key(binary: &binary::BinaryModule, object_hash: &str) -> String {
    hash_parts([
        "saq-binary-v1".to_string(),
        saq_common::ABI_VERSION.to_string(),
        binary.compiler_version.clone(),
        binary.target.clone(),
        binary.optimization.clone(),
        binary.module.clone(),
        binary.interface.hash(),
        object_hash.to_string(),
    ])
}

pub fn default_sandbox_profile(root: &Path) -> String {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    format!(
        "(version 1)\n(allow default)\n(deny network*)\n(deny file-write*)\n(allow file-write* (subpath \"{}\"))\n",
        root.display()
    )
}

fn module_action_key(
    module: &str,
    source_hash: &str,
    interface_hash: &str,
    dependencies: &[String],
    options: &CompileOptions,
) -> String {
    let mut parts = vec![
        "saq-module-v1".to_string(),
        compiler_fingerprint(options),
        module.to_string(),
        source_hash.to_string(),
        interface_hash.to_string(),
        options.optimization.as_str().to_string(),
        options.target.triple.clone(),
        options.contracts.as_str().to_string(),
        options.denied_effects.join(","),
        options.allowed_effects.join(","),
        options
            .sandbox_profile
            .as_deref()
            .unwrap_or_default()
            .to_string(),
    ];
    parts.extend(dependencies.iter().cloned());
    hash_parts(parts)
}

fn file_hash(path: &Path) -> std::io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(hash_bytes(&bytes))
}

struct ModuleCache {
    dir: PathBuf,
    action_key: String,
}

impl ModuleCache {
    fn new(cache_dir: &Path, action_key: &str) -> Self {
        Self {
            dir: cache_dir.join("modules").join(action_key),
            action_key: action_key.to_string(),
        }
    }

    fn object_path(&self) -> PathBuf {
        self.dir.join("module.o")
    }

    fn ir_path(&self) -> PathBuf {
        self.dir.join("module.ll")
    }

    fn lookup(&self) -> Option<PathBuf> {
        let object = self.object_path();
        if object.is_file() {
            Some(object)
        } else {
            None
        }
    }

    fn lock(&self) -> CacheLock {
        let _ = fs::create_dir_all(self.dir.join("locks"));
        let path = self
            .dir
            .join("locks")
            .join(format!("{}.lock", self.action_key));
        let start = Instant::now();
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    let _ = writeln!(file, "{}", std::process::id());
                    return CacheLock { path };
                }
                Err(_) if start.elapsed() < Duration::from_secs(120) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    return CacheLock { path };
                }
            }
        }
    }

    fn write_metadata(&self, metadata: &ActionMetadata) {
        let _ = fs::create_dir_all(&self.dir);
        if let Ok(json) = serde_json::to_vec_pretty(metadata) {
            let _ = fs::write(self.dir.join("metadata.json"), json);
        }
    }
}

struct CacheLock {
    path: PathBuf,
}

impl Drop for CacheLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn link_project(
    objects: &[PathBuf],
    output: &Path,
    optimization: Optimization,
    cache_dir: &Path,
) -> Result<(), String> {
    let runtime = saq_codegen::compile_runtime(&cache_dir.join("runtime"), optimization)?;
    let mut command = std::process::Command::new(saq_codegen::link::clang_binary());
    command.arg("-v");
    command.arg(format!("-{}", optimization.as_str()));
    for object in objects {
        command.arg(object);
    }
    command.arg(&runtime).arg("-o").arg(output);
    if cfg!(target_os = "macos") {
        command
            .args(["-framework", "Network"])
            .args(["-framework", "Security"])
            .args(["-framework", "CoreFoundation"])
            .arg("-lsandbox")
            .arg("-lz");
    }
    if cfg!(target_os = "linux") {
        command.arg("-lpthread").arg("-lz");
    }
    let result = command.output().map_err(|error| error.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "link failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    Ok(())
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn action_key_changes_with_source() {
        let options = CompileOptions::default();
        let a = module_action_key("m", "a", "i", &[], &options);
        let b = module_action_key("m", "b", "i", &[], &options);
        assert_ne!(a, b);
    }

    #[test]
    fn shared_abi_uses_stable_compiler_fingerprint() {
        let mut options = CompileOptions::default();
        options.shared_abi = true;
        assert_eq!(
            compiler_fingerprint(&options),
            format!("abi:{}", saq_common::ABI_VERSION)
        );
        options.shared_abi = false;
        assert_eq!(
            compiler_fingerprint(&options),
            saq_common::compiler_version()
        );
    }

    #[test]
    fn action_key_changes_with_optimization() {
        let mut options = CompileOptions::default();
        let a = module_action_key("m", "a", "i", &[], &options);
        options.optimization = Optimization::O3;
        let b = module_action_key("m", "a", "i", &[], &options);
        assert_ne!(a, b);
    }
}

fn client_dependency_path(root: &Path) -> PathBuf {
    root.join(".saq").join("client-deps")
}

fn read_client_dependencies(root: &Path) -> BTreeSet<String> {
    fs::read_to_string(client_dependency_path(root))
        .ok()
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn write_client_dependencies(root: &Path, dependencies: &BTreeSet<String>) {
    let path = client_dependency_path(root);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut text = dependencies.iter().cloned().collect::<Vec<_>>().join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    let _ = fs::write(path, text);
}
