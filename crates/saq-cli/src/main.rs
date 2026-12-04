use clap::{Parser, Subcommand};
use saq_common::{CompileOptions, ContractMode, Optimization, Target};
use saq_driver::{compile_file, compile_units, render_diagnostics, SourceUnit};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "saq", version, about = "Saq compiler and build tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Type-check a Saq source file.
    Check {
        file: PathBuf,
        #[arg(long, default_value = "O2")]
        opt: String,
    },
    /// Compile a Saq source file to a native executable.
    Build {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = "O2")]
        opt: String,
        #[arg(long)]
        emit_ir: bool,
        /// Target triple for --emit-ir (for example x86_64-pc-windows-msvc).
        #[arg(long)]
        target: Option<String>,
        #[arg(long, default_value = "runtime")]
        contracts: String,
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        remote: bool,
        #[arg(long, env = "SAQ_SERVER_TOKEN")]
        token: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
    },
    /// Compile and run a Saq source file.
    Run {
        file: PathBuf,
        #[arg(long, default_value = "O2")]
        opt: String,
        #[arg(long, default_value = "runtime")]
        contracts: String,
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        remote: bool,
        #[arg(long, env = "SAQ_SERVER_TOKEN")]
        token: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        /// Run under a macOS Seatbelt profile file.
        #[arg(long)]
        sandbox: Option<PathBuf>,
    },
    /// Print the checked HIR of a file as JSON-like debug output.
    Hir { file: PathBuf },
    /// Print stable module interface metadata (ABI view).
    Abi { file: PathBuf },
    /// Format Saq source files in place (or check with --check).
    Fmt {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        check: bool,
        /// Spaces per indentation level (1-8).
        #[arg(long, default_value_t = 4)]
        indent_width: usize,
        /// Indent with tabs instead of spaces.
        #[arg(long)]
        tabs: bool,
        /// Output line ending: lf or crlf.
        #[arg(long, default_value = "lf")]
        line_ending: String,
        /// Omit the final newline.
        #[arg(long)]
        no_final_newline: bool,
        /// Maximum line width; 0 disables wrapping.
        #[arg(long, default_value_t = 100)]
        max_width: usize,
    },
    /// Run an LSP diagnostics/completion server over stdin/stdout.
    Lsp {
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// Generate Markdown documentation for Saq modules.
    Doc {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Run tests in tests/ and examples/.
    Test {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        filter: Option<String>,
        #[arg(long, default_value = "O2")]
        opt: String,
    },
    /// Resolve registry dependencies and copy them into a vendor tree.
    Vendor {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Publish a package directory to a registry.
    Publish {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        registry: String,
        #[arg(long)]
        key: PathBuf,
        /// Region key id recorded in the package index (for multi-region rings).
        #[arg(long)]
        key_id: Option<String>,
        #[arg(long, env = "SAQ_REGISTRY_TOKEN")]
        token: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
    },
    /// Run a remote compile worker against a global server.
    Worker {
        #[arg(long, default_value = "http://127.0.0.1:7878")]
        server: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long, default_value_t = 100)]
        poll_ms: u64,
        #[arg(long)]
        once: bool,
        #[arg(long)]
        work_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 1)]
        jobs: u32,
        #[arg(long, env = "SAQ_SERVER_TOKEN")]
        token: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
    },
    /// Run the global build manager (cache server).
    Server {
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        config: Option<PathBuf>,
        /// Mirror URL advertised through `/v1/discovery` (repeatable).
        #[arg(long = "mirror")]
        mirrors: Vec<String>,
    },
}

fn options(opt: &str, contracts: &str) -> CompileOptions {
    let mut options = CompileOptions::default();
    options.optimization = Optimization::parse(opt).unwrap_or(Optimization::O2);
    options.contracts = ContractMode::parse(contracts).unwrap_or(ContractMode::Runtime);
    options.target = Target::host();
    options
}

fn collect_saq_files(path: &std::path::Path, files: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        let mut entries = entries.filter_map(Result::ok).collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.path());
        for entry in entries {
            collect_saq_files(&entry.path(), files);
        }
    } else if path.extension().and_then(|extension| extension.to_str()) == Some("saq") {
        files.push(path.to_path_buf());
    }
}

fn format_path(
    path: &std::path::Path,
    check: bool,
    options: &saq_fmt::FormatOptions,
) -> Result<(usize, usize), ()> {
    let mut files = Vec::new();
    collect_saq_files(path, &mut files);
    let mut changed = 0;
    for file in &files {
        let source = match std::fs::read_to_string(file) {
            Ok(source) => source,
            Err(error) => {
                eprintln!("{}: {error}", file.display());
                return Err(());
            }
        };
        let formatted = match saq_fmt::format_source_with_options(&source, options) {
            Ok(formatted) => formatted,
            Err(errors) => {
                for error in errors {
                    eprintln!("{}: {error}", file.display());
                }
                return Err(());
            }
        };
        if formatted == source {
            continue;
        }
        changed += 1;
        if check {
            eprintln!("would reformat {}", file.display());
        } else if let Err(error) = std::fs::write(file, formatted) {
            eprintln!("{}: {error}", file.display());
            return Err(());
        }
    }
    Ok((changed, files.len()))
}

fn fail(diagnostics: &[saq_common::Diagnostic], units: &[SourceUnit]) -> ! {
    eprint!("{}", render_diagnostics(units, diagnostics));
    std::process::exit(1);
}

fn run_program(
    executable: &std::path::Path,
    profile: Option<&std::path::Path>,
) -> std::process::ExitStatus {
    let result = if let Some(profile) = profile {
        if cfg!(target_os = "macos") {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .arg("-f")
                .arg(profile)
                .arg(executable)
                .status()
        } else {
            eprintln!("OS sandboxing is only supported on macOS");
            std::process::exit(1);
        }
    } else {
        std::process::Command::new(executable).status()
    };
    result.unwrap_or_else(|error| {
        eprintln!("cannot run {}: {error}", executable.display());
        std::process::exit(1);
    })
}

fn default_sandbox_profile(root: &std::path::Path, work: &std::path::Path) -> std::path::PathBuf {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let path = work.join("saq-default.sandbox");
    let profile = format!(
        "(version 1)\n(allow default)\n(deny network*)\n(deny file-write*)\n(allow file-write* (subpath \"{}\"))\n",
        root.display()
    );
    if let Err(error) = std::fs::write(&path, profile) {
        eprintln!("cannot write sandbox profile {}: {error}", path.display());
        std::process::exit(1);
    }
    path
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Command::Check { file, opt } => {
            if file.is_dir() {
                let project = match saq_build::Project::load(&file) {
                    Ok(project) => project,
                    Err(diagnostics) => fail(&diagnostics, &[]),
                };
                let result = project.check();
                if result.has_errors() {
                    fail(&result.diagnostics, &project.units());
                }
                println!("ok: {} module(s)", project.order.len());
                return;
            }
            let options = options(&opt, "runtime");
            let result = compile_file(&file, &options);
            if result.has_errors() {
                let unit =
                    SourceUnit::new(&file, std::fs::read_to_string(&file).unwrap_or_default());
                fail(&result.diagnostics, &[unit]);
            }
            println!("ok: {}", file.display());
        }
        Command::Build {
            file,
            output,
            opt,
            emit_ir,
            target,
            contracts,
            server,
            remote,
            token,
            ca_cert,
        } => {
            if target.is_some() && !emit_ir {
                eprintln!("--target is supported with --emit-ir");
                std::process::exit(1);
            }
            if file.is_dir() {
                let mut project = match saq_build::Project::load(&file) {
                    Ok(project) => project,
                    Err(diagnostics) => fail(&diagnostics, &[]),
                };
                project.build.optimization = Some(opt.clone());
                project.build.contracts = Some(contracts.clone());
                let mut options = saq_build::BuildOptions::for_project(&project.root);
                options.force = false;
                options.server = server.clone();
                options.remote = remote;
                options.auth_token = token.clone();
                options.ca_cert = ca_cert.clone();
                let output =
                    output.or_else(|| Some(project.root.join(&project.manifest.package.name)));
                let result = project.build(output, &options);
                if result.has_errors() {
                    fail(&result.diagnostics, &project.units());
                }
                if let Some(executable) = &result.executable {
                    println!(
                        "{} ({} compiled, {} cached, {} remote, {} remote-exec)",
                        executable.display(),
                        result.compiled,
                        result.cache_hits,
                        result.remote_hits,
                        result.remote_executions
                    );
                }
                return;
            }
            let mut options = options(&opt, &contracts);
            if let Some(target) = target {
                options.target = Target::new(target);
            }
            let output = output.unwrap_or_else(|| {
                file.with_file_name(
                    file.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string(),
                )
            });
            let source = std::fs::read_to_string(&file).unwrap_or_else(|error| {
                eprintln!("cannot read {}: {error}", file.display());
                std::process::exit(1);
            });
            let units = vec![SourceUnit::new(&file, source)];
            if emit_ir {
                let result = compile_units(units.clone(), &options);
                if result.has_errors() {
                    fail(&result.diagnostics, &units);
                }
                if let Some(ir) = &result.ir {
                    let ir_path = output.with_extension("ll");
                    std::fs::write(&ir_path, ir).unwrap();
                    println!("{}", ir_path.display());
                }
                return;
            }
            let work = tempfile::tempdir().expect("temp dir");
            let result =
                saq_driver::build_executable(units.clone(), &output, &options, work.path());
            if result.has_errors() {
                fail(&result.diagnostics, &units);
            }
            println!("{}", output.display());
        }
        Command::Run {
            file,
            opt,
            contracts,
            server,
            remote,
            token,
            ca_cert,
            sandbox,
        } => {
            if file.is_dir() {
                let mut project = match saq_build::Project::load(&file) {
                    Ok(project) => project,
                    Err(diagnostics) => fail(&diagnostics, &[]),
                };
                project.build.optimization = Some(opt.clone());
                project.build.contracts = Some(contracts.clone());
                let work = tempfile::tempdir().expect("temp dir");
                let executable = work.path().join("program");
                let mut options = saq_build::BuildOptions::for_project(&project.root);
                options.force = false;
                options.server = server.clone();
                options.remote = remote;
                options.auth_token = token.clone();
                options.ca_cert = ca_cert.clone();
                let result = project.build(Some(executable.clone()), &options);
                if result.has_errors() {
                    fail(&result.diagnostics, &project.units());
                }
                let profile = if let Some(profile) = sandbox.clone() {
                    Some(profile)
                } else if project.requires_sandbox() {
                    Some(
                        project
                            .sandbox_profile_path()
                            .unwrap_or_else(|| default_sandbox_profile(&project.root, work.path())),
                    )
                } else {
                    None
                };
                let status = run_program(&executable, profile.as_deref());
                std::process::exit(status.code().unwrap_or(1));
            }
            let options = options(&opt, &contracts);
            let source = std::fs::read_to_string(&file).unwrap_or_else(|error| {
                eprintln!("cannot read {}: {error}", file.display());
                std::process::exit(1);
            });
            let units = vec![SourceUnit::new(&file, source)];
            let work = tempfile::tempdir().expect("temp dir");
            let exe = work.path().join("program");
            let result = saq_driver::build_executable(units.clone(), &exe, &options, work.path());
            if result.has_errors() {
                fail(&result.diagnostics, &units);
            }
            let status = run_program(&exe, sandbox.as_deref());
            std::process::exit(status.code().unwrap_or(1));
        }
        Command::Publish {
            path,
            registry,
            key,
            key_id,
            token,
            ca_cert,
        } => {
            match saq_build::registry::publish_package_dir_with_key(
                &path,
                &registry,
                &key,
                key_id.as_deref().unwrap_or(""),
                token,
                ca_cert,
            ) {
                Ok(outcome) => println!(
                    "published {} {} ({})",
                    outcome.name, outcome.version, outcome.checksum
                ),
                Err(error) => {
                    eprintln!("publish failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        Command::Worker {
            server,
            id,
            poll_ms,
            once,
            work_dir,
            jobs,
            token,
            ca_cert,
        } => {
            let id = id.unwrap_or_else(|| {
                format!(
                    "worker-{}",
                    &saq_common::hash_bytes(server.as_bytes())[..12]
                )
            });
            let mut options = saq_build::remote::WorkerOptions::new(server, id);
            options.poll_interval = std::time::Duration::from_millis(poll_ms.max(1));
            options.max_actions = once.then_some(1);
            options.capacity = jobs.max(1);
            options.token = token;
            options.ca_cert = ca_cert;
            if let Some(work_dir) = work_dir {
                options.work_dir = work_dir;
            }
            match saq_build::remote::run_worker(options, Arc::new(AtomicBool::new(false))) {
                Ok(completed) => println!("worker completed {completed} action(s)"),
                Err(error) => {
                    eprintln!("worker failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        Command::Vendor { path, output } => {
            let project = match saq_build::Project::load(&path) {
                Ok(project) => project,
                Err(diagnostics) => fail(&diagnostics, &[]),
            };
            let destination = output.map(|output| {
                if output.is_absolute() {
                    output
                } else {
                    project.root.join(output)
                }
            });
            match project.vendor(destination) {
                Ok(directory) => {
                    println!(
                        "{} ({} package(s))",
                        directory.display(),
                        project.resolved_packages.len()
                    );
                }
                Err(error) => {
                    eprintln!("vendor failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        Command::Test { path, filter, opt } => {
            let options = options(&opt, "runtime");
            let outcomes = if path.is_dir() {
                saq_build::tests::run_all(&path, filter.as_deref(), &options)
            } else {
                let case = saq_build::tests::TestCase {
                    name: path
                        .file_stem()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| "test".into()),
                    path: path.clone(),
                    expected_stdout: String::new(),
                    expected_exit: 0,
                };
                vec![saq_build::tests::run_case(&case, &options)]
            };
            let mut failures = 0;
            for outcome in &outcomes {
                if outcome.passed {
                    println!("test {} ... ok ({:?})", outcome.name, outcome.duration);
                } else {
                    failures += 1;
                    println!("test {} ... FAILED", outcome.name);
                    if !outcome.message.is_empty() {
                        println!("  {}", outcome.message);
                    }
                    if !outcome.stderr.is_empty() {
                        println!("  stderr: {}", outcome.stderr.trim_end());
                    }
                }
            }
            println!(
                "{} passed, {} failed ({} total)",
                outcomes.len().saturating_sub(failures),
                failures,
                outcomes.len()
            );
            if failures > 0 {
                std::process::exit(1);
            }
        }
        Command::Server {
            bind,
            root,
            config,
            mirrors,
        } => {
            let mut settings = if let Some(config) = config {
                saq_server::ServerConfig::load_or_default(&config).unwrap_or_default()
            } else {
                saq_server::ServerConfig::default()
            };
            if let Some(bind) = bind {
                settings.bind = bind;
            }
            if let Some(root) = root {
                settings.root = root;
            }
            if !mirrors.is_empty() {
                settings.registry_mirrors = mirrors;
            }
            let server = match saq_server::Server::bind(settings) {
                Ok(server) => server,
                Err(error) => {
                    eprintln!("cannot start server: {error}");
                    std::process::exit(1);
                }
            };
            let addr = server.addr;
            let _handle = server.serve().unwrap();
            println!("saq global manager listening on http://{addr}");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
        Command::Abi { file } => {
            let options = options("O2", "runtime");
            let units = if file.is_dir() {
                match saq_build::Project::load(&file) {
                    Ok(project) => project.units(),
                    Err(diagnostics) => fail(&diagnostics, &[]),
                }
            } else {
                vec![SourceUnit::new(
                    &file,
                    std::fs::read_to_string(&file).unwrap_or_default(),
                )]
            };
            let result = compile_units(units, &options);
            let Some(program) = result.program else {
                fail(&result.diagnostics, &[]);
            };
            let inferred = saq_semantic::borrow::inferred_return_sources(&program);
            for module in &program.modules {
                let interface =
                    saq_semantic::interface::ModuleInterface::from_program_with_inferred_sources(
                        &program, module, &inferred,
                    );
                println!("{}", interface.to_json());
            }
        }
        Command::Fmt {
            path,
            check,
            indent_width,
            tabs,
            line_ending,
            no_final_newline,
            max_width,
        } => {
            let line_ending = match line_ending.to_ascii_lowercase().as_str() {
                "lf" => saq_fmt::LineEnding::Lf,
                "crlf" => saq_fmt::LineEnding::Crlf,
                other => {
                    eprintln!("unsupported line ending `{other}`; expected lf or crlf");
                    std::process::exit(1);
                }
            };
            if !(1..=8).contains(&indent_width) && !tabs {
                eprintln!("indent width must be between 1 and 8");
                std::process::exit(1);
            }
            if max_width != 0 && max_width < 20 {
                eprintln!("max width must be 0 or at least 20");
                std::process::exit(1);
            }
            let format_options = saq_fmt::FormatOptions {
                indent_width,
                use_tabs: tabs,
                line_ending,
                final_newline: !no_final_newline,
                max_width,
            };
            match format_path(&path, check, &format_options) {
                Ok((changed, total)) => {
                    if check {
                        if changed > 0 {
                            eprintln!("{changed} of {total} file(s) need formatting");
                            std::process::exit(1);
                        }
                        println!("{total} file(s) already formatted");
                    } else {
                        println!("formatted {changed} of {total} file(s)");
                    }
                }
                Err(()) => std::process::exit(1),
            }
        }
        Command::Doc { path, out } => {
            let mut files = Vec::new();
            collect_saq_files(&path, &mut files);
            if files.is_empty() {
                eprintln!("no Saq files found in {}", path.display());
                std::process::exit(1);
            }
            let mut rendered = 0;
            for file in files {
                let source = match std::fs::read_to_string(&file) {
                    Ok(source) => source,
                    Err(error) => {
                        eprintln!("{}: {error}", file.display());
                        std::process::exit(1);
                    }
                };
                let markdown = match saq_doc::render_module(&source) {
                    Ok(markdown) => markdown,
                    Err(errors) => {
                        for error in errors {
                            eprintln!("{}: {error}", file.display());
                        }
                        std::process::exit(1);
                    }
                };
                match &out {
                    Some(directory) => {
                        if let Err(error) = std::fs::create_dir_all(directory) {
                            eprintln!("{}: {error}", directory.display());
                            std::process::exit(1);
                        }
                        let module = saq_doc::module_name(&source).unwrap_or_else(|| {
                            file.file_stem()
                                .and_then(|stem| stem.to_str())
                                .unwrap_or("module")
                                .to_string()
                        });
                        let target = directory.join(format!("{module}.md"));
                        if let Err(error) = std::fs::write(&target, markdown) {
                            eprintln!("{}: {error}", target.display());
                            std::process::exit(1);
                        }
                    }
                    None => print!("{markdown}\n"),
                }
                rendered += 1;
            }
            println!("documented {rendered} module(s)");
        }
        Command::Lsp { root } => {
            let mut server = saq_lsp::LspServer::new(root);
            let stdin = std::io::stdin();
            let mut stdout = std::io::stdout();
            if let Err(error) = saq_lsp::serve(&mut server, stdin.lock(), &mut stdout) {
                eprintln!("lsp: {error}");
                std::process::exit(1);
            }
        }
        Command::Hir { file } => {
            let options = options("O2", "runtime");
            let result = compile_file(&file, &options);
            if result.has_errors() {
                let unit =
                    SourceUnit::new(&file, std::fs::read_to_string(&file).unwrap_or_default());
                fail(&result.diagnostics, &[unit]);
            }
            if let Some(program) = result.program {
                println!("{program:#?}");
            }
        }
    }
}
