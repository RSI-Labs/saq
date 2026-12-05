//! LLVM IR backend.
//!
//! We emit textual LLVM IR and let clang assemble/link it. This keeps the
//! compiler independent of the installed LLVM library version while still
//! producing optimized native code.

use crate::abi::TargetAbi;
use crate::layout::{self, align_up};
use crate::subst::substitute_function;
use saq_ast::UnaryOp;
use saq_common::{CompileOptions, Diagnostic, Span};
use saq_semantic::hir::*;
use saq_semantic::ty::{ArraySize, Subst, Ty, TypePath};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

#[derive(Clone, Debug)]
pub struct CodegenOutput {
    pub ir: String,
    pub diagnostics: Vec<Diagnostic>,
}

impl CodegenOutput {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }
}

pub fn generate(program: &HirProgram, options: &CompileOptions) -> CodegenOutput {
    generate_module(program, options, None)
}

pub fn generate_module(
    program: &HirProgram,
    options: &CompileOptions,
    local_module: Option<&str>,
) -> CodegenOutput {
    let mut backend = Backend::new(program, options, local_module.map(str::to_string));
    backend.run();
    backend.finish()
}

struct StringConst {
    content: String,
    symbol: String,
}

struct Backend<'a> {
    program: &'a HirProgram,
    options: &'a CompileOptions,
    abi: TargetAbi,
    strings: Vec<StringConst>,
    string_map: HashMap<String, String>,
    globals: String,
    declarations: BTreeSet<String>,
    definitions: String,
    vtables: String,
    vtable_map: HashMap<String, String>,
    vtable_remap_map: HashMap<String, String>,
    symbols: HashMap<String, String>,
    base_symbols: HashMap<FunctionId, String>,
    scheduled: BTreeSet<String>,
    scheduled_erased: BTreeSet<String>,
    pending: Vec<(HirFunction, String, bool)>,
    pending_erased: Vec<(HirFunction, String)>,
    dictionary_map: HashMap<String, String>,
    closure_drop_map: HashMap<String, String>,
    drop_symbols: HashMap<String, String>,
    root_map_constants: HashMap<String, (String, usize)>,
    drop_functions: String,
    drop_counter: usize,
    errors: Vec<Diagnostic>,
    entry_symbol: Option<String>,
    invariant_map: HashMap<String, String>,
    local_module: Option<String>,
}

impl<'a> Backend<'a> {
    fn new(
        program: &'a HirProgram,
        options: &'a CompileOptions,
        local_module: Option<String>,
    ) -> Self {
        let mut backend = Self {
            program,
            options,
            abi: TargetAbi::for_target(&options.target),
            strings: Vec::new(),
            string_map: HashMap::new(),
            globals: String::new(),
            declarations: BTreeSet::new(),
            definitions: String::new(),
            vtables: String::new(),
            vtable_map: HashMap::new(),
            vtable_remap_map: HashMap::new(),
            symbols: HashMap::new(),
            base_symbols: HashMap::new(),
            scheduled: BTreeSet::new(),
            scheduled_erased: BTreeSet::new(),
            pending: Vec::new(),
            pending_erased: Vec::new(),
            dictionary_map: HashMap::new(),
            closure_drop_map: HashMap::new(),
            drop_symbols: HashMap::new(),
            root_map_constants: HashMap::new(),
            drop_functions: String::new(),
            drop_counter: 0,
            errors: Vec::new(),
            entry_symbol: None,
            invariant_map: HashMap::new(),
            local_module,
        };
        backend.register_functions();
        backend.emit_resilient_accessors();
        backend.predeclare_runtime();
        backend
    }

    fn error(&mut self, code: &str, message: impl Into<String>, span: Span) {
        self.errors.push(Diagnostic::error(code, message).at(span));
    }

    fn register_functions(&mut self) {
        let ids = self.program.functions.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            let Some(function) = self.program.functions.get(&id).cloned() else {
                continue;
            };
            let symbol = if function.abi.is_some() {
                self.abi.c_symbol(&function.name)
            } else {
                format!("saq_f_{}", &saq_common::hash_bytes(id.as_bytes())[..16])
            };
            self.base_symbols.insert(id.clone(), symbol.clone());
            self.symbols.insert(id.clone(), symbol.clone());
            if function.abi.is_some() {
                self.emit_extern_declaration(&function);
                continue;
            }
            if function.body.is_none() {
                if function.erased_generic {
                    let erased = erased_symbol(&function.id);
                    self.emit_erased_declaration(&function, &erased);
                } else if !function.monomorphization_abi && !has_runtime_generics(&function) {
                    self.emit_symbol_declaration(&function, &symbol);
                }
                continue;
            }
            let is_local = self
                .local_module
                .as_deref()
                .map(|module| module == function.module)
                .unwrap_or(true);
            if function.is_public
                && function.body.is_some()
                && has_runtime_generics(&function)
                && erased_compatible(self.program, &function)
            {
                let erased = erased_symbol(&function.id);
                if is_local {
                    if self.scheduled_erased.insert(function.id.clone()) {
                        self.pending_erased.push((function.clone(), erased));
                    }
                } else {
                    self.emit_erased_declaration(&function, &erased);
                }
            }
            if !is_local && !has_runtime_generics(&function) && function.name != "__invariant" {
                self.emit_symbol_declaration(&function, &symbol);
                continue;
            }
            if is_local
                && function.body.is_some()
                && !has_runtime_generics(&function)
                && function.name != "__invariant"
                && !self.scheduled.contains(&id)
            {
                if let Some(function) = self.program.functions.get(&id).cloned() {
                    self.scheduled.insert(id.clone());
                    self.pending.push((function, symbol, false));
                }
            }
        }
    }

    fn emit_resilient_accessors(&mut self) {
        let structures = self.program.structs.values().cloned().collect::<Vec<_>>();
        for structure in structures {
            if !structure.explicit_resilient {
                continue;
            }
            if self
                .local_module
                .as_deref()
                .is_some_and(|module| module != structure.module)
            {
                continue;
            }
            let instantiations = if structure.generics.is_empty() {
                vec![Vec::new()]
            } else {
                concrete_struct_instantiations(self.program, &structure.id)
            };
            for args in instantiations {
                let mut subst = Subst::default();
                for (generic, arg) in structure.generics.iter().zip(&args) {
                    if matches!(
                        generic.kind,
                        GenericKind::Type | GenericKind::Constructor(_)
                    ) {
                        subst.types.insert(generic.name.clone(), arg.clone());
                    }
                }
                let struct_ty = match layout::struct_llvm_ty(self.program, &structure, &args) {
                    Ok(ty) => ty,
                    Err(message) => {
                        self.error("G013", message, structure.span);
                        continue;
                    }
                };
                for (index, field) in structure.fields.iter().enumerate() {
                    let field_ty = match layout::llvm_ty(self.program, &field.ty, &subst) {
                        Ok(ty) => ty,
                        Err(message) => {
                            self.error("G014", message, field.span);
                            continue;
                        }
                    };
                    let symbol = resilient_accessor_symbol(
                        &structure.module,
                        &structure.name,
                        &field.name,
                        &args,
                    );
                    let mut getter = format!(
                        "define {field_ty} @{symbol}(ptr %self){{\nentry:\n  %field = getelementptr inbounds {struct_ty}, ptr %self, i32 0, i32 {index}\n  %value = load {field_ty}, ptr %field\n"
                    );
                    let substituted_field_ty = field.ty.substitute(&subst);
                    if !substituted_field_ty.is_copy() {
                        getter
                            .push_str(&format!("  store {field_ty} zeroinitializer, ptr %field\n"));
                    }
                    getter.push_str(&format!("  ret {field_ty} %value\n}}\n"));
                    self.definitions.push_str(&getter);

                    let setter = resilient_setter_symbol(
                        &structure.module,
                        &structure.name,
                        &field.name,
                        &args,
                    );
                    let drop_symbol = match self.ensure_drop_symbol(&substituted_field_ty) {
                        Ok(symbol) => symbol,
                        Err(message) => {
                            self.error("G015", message, field.span);
                            None
                        }
                    };
                    let mut setter_body = format!(
                        "define void @{setter}(ptr %self, {field_ty} %value){{\nentry:\n  %field = getelementptr inbounds {struct_ty}, ptr %self, i32 0, i32 {index}\n"
                    );
                    if let Some(drop_symbol) = drop_symbol {
                        setter_body.push_str(&format!("  call void @{drop_symbol}(ptr %field)\n"));
                    }
                    setter_body.push_str(&format!(
                        "  store {field_ty} %value, ptr %field\n  ret void\n}}\n"
                    ));
                    self.definitions.push_str(&setter_body);

                    let ref_symbol = resilient_ref_symbol(
                        &structure.module,
                        &structure.name,
                        &field.name,
                        &args,
                    );
                    self.definitions.push_str(&format!(
                        "define ptr @{ref_symbol}(ptr %self){{\nentry:\n  %field = getelementptr inbounds {struct_ty}, ptr %self, i32 0, i32 {index}\n  ret ptr %field\n}}\n"
                    ));
                }
            }
        }
    }

    fn predeclare_runtime(&mut self) {
        for (name, signature) in [
            ("saq_print_i64", "declare void @saq_print_i64(i64)"),
            ("saq_file_read", "declare ptr @saq_file_read(ptr, i64, ptr)"),
            (
                "saq_file_write",
                "declare i32 @saq_file_write(ptr, i64, ptr, i64)",
            ),
            ("saq_file_exists", "declare i32 @saq_file_exists(ptr, i64)"),
            (
                "saq_std_thread_spawn",
                "declare ptr @saq_std_thread_spawn(ptr)",
            ),
            (
                "saq_std_thread_join",
                "declare i64 @saq_std_thread_join(ptr)",
            ),
            ("saq_thread_id", "declare i64 @saq_thread_id()"),
            ("saq_thread_yield", "declare void @saq_thread_yield()"),
            ("saq_thread_name", "declare ptr @saq_thread_name(ptr)"),
            ("saq_thread_set_name", "declare void @saq_thread_set_name(ptr, i64)"),
            ("saq_thread_handle_id", "declare i64 @saq_thread_handle_id(ptr)"),
            ("saq_call_i64", "declare i64 @saq_call_i64(ptr, i64)"),
            ("saq_call_string", "declare {ptr, i64} @saq_call_string(ptr, {ptr, i64})"),
            ("saq_process_args", "declare ptr @saq_process_args(ptr)"),
            ("saq_arg_count", "declare i64 @saq_arg_count()"),
            ("saq_arg_at", "declare ptr @saq_arg_at(i64, ptr)"),
            ("sin", "declare double @sin(double)"),
            ("cos", "declare double @cos(double)"),
            ("tan", "declare double @tan(double)"),
            ("exp", "declare double @exp(double)"),
            ("log", "declare double @log(double)"),
            ("pow", "declare double @pow(double, double)"),
            (
                "saq_std_sandbox_run",
                "declare i64 @saq_std_sandbox_run(ptr, i64, ptr)",
            ),
            ("saq_std_time_now", "declare i64 @saq_std_time_now()"),
            ("saq_std_sleep_ms", "declare void @saq_std_sleep_ms(i64)"),
            ("saq_std_random_u64", "declare i64 @saq_std_random_u64()"),
            (
                "saq_std_ptr_offset",
                "declare ptr @saq_std_ptr_offset(ptr, i64)",
            ),
            ("saq_ptr_is_null", "declare i32 @saq_ptr_is_null(ptr)"),
            ("saq_mem_copy", "declare void @saq_mem_copy(ptr, ptr, i64)"),
            ("saq_mem_set", "declare void @saq_mem_set(ptr, i64, i64)"),
            ("saq_mem_zero", "declare void @saq_mem_zero(ptr, i64)"),
            ("saq_mem_compare", "declare i64 @saq_mem_compare(ptr, ptr, i64)"),
            (
                "saq_std_env_get",
                "declare ptr @saq_std_env_get(ptr, i64, ptr)",
            ),
            (
                "saq_std_env_set",
                "declare i32 @saq_std_env_set(ptr, i64, ptr, i64)",
            ),
            ("saq_std_os_name", "declare ptr @saq_std_os_name(ptr)"),
            ("saq_std_hostname", "declare ptr @saq_std_hostname(ptr)"),
            ("saq_uname_info", "declare ptr @saq_uname_info(ptr)"),
            ("saq_ip_is_ipv4", "declare i32 @saq_ip_is_ipv4(ptr, i64)"),
            ("saq_ip_is_ipv6", "declare i32 @saq_ip_is_ipv6(ptr, i64)"),
            ("saq_ip_is_loopback", "declare i32 @saq_ip_is_loopback(ptr, i64)"),
            ("saq_ip_is_private", "declare i32 @saq_ip_is_private(ptr, i64)"),
            ("saq_ip_is_multicast", "declare i32 @saq_ip_is_multicast(ptr, i64)"),
            ("saq_dns_resolve", "declare ptr @saq_dns_resolve(ptr, i64, ptr)"),
            ("saq_net_interfaces", "declare ptr @saq_net_interfaces(ptr)"),
            ("saq_net_interface_addresses", "declare ptr @saq_net_interface_addresses(ptr, i64, ptr)"),
            ("saq_net_interface_is_up", "declare i32 @saq_net_interface_is_up(ptr, i64)"),
            ("saq_net_interface_mac", "declare ptr @saq_net_interface_mac(ptr, i64, ptr)"),
            ("saq_dlopen", "declare ptr @saq_dlopen(ptr, i64)"),
            ("saq_dlsym", "declare ptr @saq_dlsym(ptr, ptr, i64)"),
            ("saq_dlclose", "declare i64 @saq_dlclose(ptr)"),
            ("saq_dlerror", "declare ptr @saq_dlerror(ptr)"),
            ("saq_http_get", "declare ptr @saq_http_get(ptr, i64, ptr)"),
            ("saq_http_post", "declare ptr @saq_http_post(ptr, i64, ptr, i64, ptr)"),
            ("saq_http_serve", "declare void @saq_http_serve(i64, ptr)"),
            ("saq_path_join", "declare ptr @saq_path_join(ptr, i64, ptr, i64, ptr)"),
            ("saq_path_dirname", "declare ptr @saq_path_dirname(ptr, i64, ptr)"),
            ("saq_path_basename", "declare ptr @saq_path_basename(ptr, i64, ptr)"),
            ("saq_path_extension", "declare ptr @saq_path_extension(ptr, i64, ptr)"),
            ("saq_dir_create", "declare i32 @saq_dir_create(ptr, i64)"),
            ("saq_dir_remove", "declare i32 @saq_dir_remove(ptr, i64)"),
            ("saq_file_remove", "declare i32 @saq_file_remove(ptr, i64)"),
            ("saq_file_rename", "declare i32 @saq_file_rename(ptr, i64, ptr, i64)"),
            ("saq_dir_list", "declare ptr @saq_dir_list(ptr, i64, ptr)"),
            ("saq_file_append", "declare i32 @saq_file_append(ptr, i64, ptr, i64)"),
            ("saq_is_dir", "declare i32 @saq_is_dir(ptr, i64)"),
            ("saq_std_mutex_new", "declare ptr @saq_std_mutex_new()"),
            (
                "saq_std_mutex_lock",
                "declare void @saq_std_mutex_lock(ptr)",
            ),
            (
                "saq_std_mutex_unlock",
                "declare void @saq_std_mutex_unlock(ptr)",
            ),
            ("saq_std_channel_new", "declare ptr @saq_std_channel_new()"),
            (
                "saq_std_channel_send",
                "declare void @saq_std_channel_send(ptr, i64)",
            ),
            (
                "saq_std_channel_recv",
                "declare i64 @saq_std_channel_recv(ptr)",
            ),
            ("saq_std_atomic_new", "declare ptr @saq_std_atomic_new(i64)"),
            (
                "saq_std_atomic_load",
                "declare i64 @saq_std_atomic_load(ptr)",
            ),
            (
                "saq_std_atomic_store",
                "declare void @saq_std_atomic_store(ptr, i64)",
            ),
            (
                "saq_std_atomic_add",
                "declare i64 @saq_std_atomic_add(ptr, i64)",
            ),
            (
                "saq_std_atomic_swap",
                "declare i64 @saq_std_atomic_swap(ptr, i64)",
            ),
            (
                "saq_std_atomic_cas",
                "declare i32 @saq_std_atomic_cas(ptr, i64, i64)",
            ),
            ("saq_std_process_id", "declare i64 @saq_std_process_id()"),
            (
                "saq_std_process_run",
                "declare i64 @saq_std_process_run(ptr, i64)",
            ),
            (
                "saq_std_shm_create",
                "declare ptr @saq_std_shm_create(ptr, i64, i64)",
            ),
            (
                "saq_std_shm_open",
                "declare ptr @saq_std_shm_open(ptr, i64, i64)",
            ),
            (
                "saq_std_shm_read",
                "declare i64 @saq_std_shm_read(ptr, i64)",
            ),
            (
                "saq_std_shm_write",
                "declare void @saq_std_shm_write(ptr, i64, i64)",
            ),
            (
                "saq_std_shm_close",
                "declare void @saq_std_shm_close(ptr, i64)",
            ),
            (
                "saq_std_shm_unlink",
                "declare void @saq_std_shm_unlink(ptr, i64)",
            ),
            (
                "saq_std_net_connect",
                "declare i64 @saq_std_net_connect(ptr, i64, i64)",
            ),
            (
                "saq_std_net_send",
                "declare i64 @saq_std_net_send(i64, ptr, i64)",
            ),
            (
                "saq_std_net_recv",
                "declare ptr @saq_std_net_recv(i64, i64, ptr)",
            ),
            ("saq_std_net_close", "declare void @saq_std_net_close(i64)"),
            (
                "saq_std_net_listen",
                "declare i64 @saq_std_net_listen(ptr, i64, i64)",
            ),
            ("saq_std_net_accept", "declare i64 @saq_std_net_accept(i64)"),
            ("saq_std_udp_socket", "declare i64 @saq_std_udp_socket()"),
            (
                "saq_std_udp_bind",
                "declare i64 @saq_std_udp_bind(ptr, i64, i64)",
            ),
            (
                "saq_std_udp_send",
                "declare i64 @saq_std_udp_send(i64, ptr, i64, i64, ptr, i64)",
            ),
            (
                "saq_std_udp_recv",
                "declare ptr @saq_std_udp_recv(i64, i64, ptr)",
            ),
            ("saq_std_udp_close", "declare void @saq_std_udp_close(i64)"),
            (
                "saq_std_net_set_nonblocking",
                "declare i64 @saq_std_net_set_nonblocking(i64, i64)",
            ),
            (
                "saq_std_net_wait",
                "declare i64 @saq_std_net_wait(i64, i64, i64)",
            ),
            (
                "saq_std_net_try_send",
                "declare i64 @saq_std_net_try_send(i64, ptr, i64)",
            ),
            (
                "saq_std_net_try_recv",
                "declare ptr @saq_std_net_try_recv(i64, i64, ptr)",
            ),
            (
                "saq_std_net_connect_timeout",
                "declare i64 @saq_std_net_connect_timeout(ptr, i64, i64, i64)",
            ),
            (
                "saq_std_tls_connect",
                "declare i64 @saq_std_tls_connect(ptr, i64, i64, ptr, i64, i64, i64)",
            ),
            (
                "saq_std_tls_server",
                "declare i64 @saq_std_tls_server(ptr, i64, i64, ptr, i64, ptr, i64)",
            ),
            ("saq_std_tls_accept", "declare i64 @saq_std_tls_accept(i64)"),
            (
                "saq_std_tls_send",
                "declare i64 @saq_std_tls_send(i64, ptr, i64)",
            ),
            (
                "saq_std_tls_recv",
                "declare ptr @saq_std_tls_recv(i64, i64, ptr)",
            ),
            ("saq_std_tls_close", "declare void @saq_std_tls_close(i64)"),
            (
                "saq_std_tls_listener_close",
                "declare void @saq_std_tls_listener_close(i64)",
            ),
            (
                "saq_std_fs_capability",
                "declare ptr @saq_std_fs_capability(ptr, i64)",
            ),
            (
                "saq_std_fs_read",
                "declare ptr @saq_std_fs_read(ptr, ptr, i64, ptr)",
            ),
            (
                "saq_std_fs_write",
                "declare i32 @saq_std_fs_write(ptr, ptr, i64, ptr, i64)",
            ),
            (
                "saq_std_fs_allowed",
                "declare i32 @saq_std_fs_allowed(ptr, ptr, i64)",
            ),
            ("saq_std_fs_close", "declare void @saq_std_fs_close(ptr)"),
            ("saq_print_u64", "declare void @saq_print_u64(i64)"),
            ("saq_print_f64", "declare void @saq_print_f64(double)"),
            ("saq_print_bool", "declare void @saq_print_bool(i64)"),
            ("saq_print_char", "declare void @saq_print_char(i32)"),
            ("saq_print_str", "declare void @saq_print_str(ptr, i64)"),
            ("saq_print_newline", "declare void @saq_print_newline()"),
            ("saq_panic", "declare void @saq_panic(ptr, i64)"),
            (
                "saq_contract_fail",
                "declare void @saq_contract_fail(ptr, i64)",
            ),
            ("saq_bounds_fail", "declare void @saq_bounds_fail(ptr, i64)"),
            ("saq_div_zero", "declare void @saq_div_zero()"),
            ("saq_assert_fail", "declare void @saq_assert_fail(ptr, i64)"),
            ("saq_alloc", "declare ptr @saq_alloc(i64)"),
            ("saq_alloc_zeroed", "declare ptr @saq_alloc_zeroed(i64)"),
            ("saq_free", "declare void @saq_free(ptr)"),
            ("saq_str_eq", "declare i32 @saq_str_eq(ptr, i64, ptr, i64)"),
            (
                "saq_str_cmp",
                "declare i32 @saq_str_cmp(ptr, i64, ptr, i64)",
            ),
            ("saq_parse_i64", "declare i64 @saq_parse_i64(ptr, i64)"),
            ("saq_parse_f64", "declare double @saq_parse_f64(ptr, i64)"),
            ("saq_i64_to_string", "declare ptr @saq_i64_to_string(i64, ptr)"),
            ("saq_f64_to_string", "declare ptr @saq_f64_to_string(double, ptr)"),
            ("saq_str_clone", "declare ptr @saq_str_clone(ptr, i64)"),
            ("saq_str_concat", "declare ptr @saq_str_concat(ptr, i64, ptr, i64, ptr)"),
            ("saq_str_copy_to", "declare void @saq_str_copy_to(ptr, ptr, i64)"),
            ("saq_str_find_byte", "declare i64 @saq_str_find_byte(ptr, i64, i64)"),
            ("saq_str_line", "declare ptr @saq_str_line(ptr, i64, ptr, i64)"),
            ("saq_str_hash", "declare i64 @saq_str_hash(ptr, i64)"),
            ("saq_str_to_upper", "declare ptr @saq_str_to_upper(ptr, i64, ptr)"),
            ("saq_str_to_lower", "declare ptr @saq_str_to_lower(ptr, i64, ptr)"),
            ("saq_str_trim", "declare ptr @saq_str_trim(ptr, i64, ptr)"),
            ("saq_str_replace", "declare ptr @saq_str_replace(ptr, i64, ptr, i64, ptr, i64, ptr)"),
            ("saq_str_substring", "declare ptr @saq_str_substring(ptr, i64, i64, i64, ptr)"),
            ("saq_hash_bytes", "declare i64 @saq_hash_bytes(ptr, i64)"),
            ("saq_buffer_append", "declare void @saq_buffer_append(ptr, ptr, i64)"),
            ("saq_base64_encode", "declare ptr @saq_base64_encode(ptr, i64, ptr)"),
            ("saq_base64_decode", "declare ptr @saq_base64_decode(ptr, i64, ptr)"),
            ("saq_hex_encode", "declare ptr @saq_hex_encode(ptr, i64, ptr)"),
            ("saq_hex_decode", "declare ptr @saq_hex_decode(ptr, i64, ptr)"),
            ("saq_url_encode", "declare ptr @saq_url_encode(ptr, i64, ptr)"),
            ("saq_url_decode", "declare ptr @saq_url_decode(ptr, i64, ptr)"),
            ("saq_sha256", "declare ptr @saq_sha256(ptr, i64, ptr)"),
            ("saq_sha512", "declare ptr @saq_sha512(ptr, i64, ptr)"),
            ("saq_hmac_sha256", "declare ptr @saq_hmac_sha256(ptr, i64, ptr, i64, ptr)"),
            ("saq_compress", "declare ptr @saq_compress(ptr, i64, ptr)"),
            ("saq_decompress", "declare ptr @saq_decompress(ptr, i64, ptr)"),
            ("saq_str_contains", "declare i32 @saq_str_contains(ptr, i64, ptr, i64)"),
            ("saq_str_starts_with", "declare i32 @saq_str_starts_with(ptr, i64, ptr, i64)"),
            ("saq_str_ends_with", "declare i32 @saq_str_ends_with(ptr, i64, ptr, i64)"),
            ("saq_i64_to_string", "declare ptr @saq_i64_to_string(i64, ptr)"),
            (
                "saq_task_new",
                "declare ptr @saq_task_new(ptr, ptr, i64, ptr, ptr)",
            ),
            ("saq_task_frame", "declare ptr @saq_task_frame(ptr)"),
            ("saq_task_cancelled", "declare i1 @saq_task_cancelled(ptr)"),
            (
                "saq_task_complete",
                "declare void @saq_task_complete(ptr, ptr, i64)",
            ),
            ("saq_task_poll", "declare i32 @saq_task_poll(ptr)"),
            ("saq_task_result", "declare ptr @saq_task_result(ptr)"),
            ("saq_task_destroy", "declare void @saq_task_destroy(ptr)"),
            ("saq_task_wait", "declare void @saq_task_wait(ptr, ptr)"),
            ("saq_task_block_on", "declare ptr @saq_task_block_on(ptr)"),
            ("saq_task_cancel", "declare void @saq_task_cancel(ptr)"),
            ("saq_task_yield", "declare ptr @saq_task_yield()"),
            (
                "saq_live_allocations",
                "declare i64 @saq_live_allocations()",
            ),
            ("saq_str_clone", "declare ptr @saq_str_clone(ptr, i64)"),
            ("saq_str_concat", "declare ptr @saq_str_concat(ptr, i64, ptr, i64, ptr)"),
            ("saq_str_copy_to", "declare void @saq_str_copy_to(ptr, ptr, i64)"),
            ("saq_str_find_byte", "declare i64 @saq_str_find_byte(ptr, i64, i64)"),
            ("saq_str_line", "declare ptr @saq_str_line(ptr, i64, ptr, i64)"),
            ("saq_str_hash", "declare i64 @saq_str_hash(ptr, i64)"),
            ("saq_str_to_upper", "declare ptr @saq_str_to_upper(ptr, i64, ptr)"),
            ("saq_str_to_lower", "declare ptr @saq_str_to_lower(ptr, i64, ptr)"),
            ("saq_str_trim", "declare ptr @saq_str_trim(ptr, i64, ptr)"),
            ("saq_str_replace", "declare ptr @saq_str_replace(ptr, i64, ptr, i64, ptr, i64, ptr)"),
            ("saq_str_substring", "declare ptr @saq_str_substring(ptr, i64, i64, i64, ptr)"),
            ("saq_hash_bytes", "declare i64 @saq_hash_bytes(ptr, i64)"),
            ("saq_buffer_append", "declare void @saq_buffer_append(ptr, ptr, i64)"),
            ("saq_base64_encode", "declare ptr @saq_base64_encode(ptr, i64, ptr)"),
            ("saq_base64_decode", "declare ptr @saq_base64_decode(ptr, i64, ptr)"),
            ("saq_hex_encode", "declare ptr @saq_hex_encode(ptr, i64, ptr)"),
            ("saq_hex_decode", "declare ptr @saq_hex_decode(ptr, i64, ptr)"),
            ("saq_url_encode", "declare ptr @saq_url_encode(ptr, i64, ptr)"),
            ("saq_url_decode", "declare ptr @saq_url_decode(ptr, i64, ptr)"),
            ("saq_sha256", "declare ptr @saq_sha256(ptr, i64, ptr)"),
            ("saq_sha512", "declare ptr @saq_sha512(ptr, i64, ptr)"),
            ("saq_hmac_sha256", "declare ptr @saq_hmac_sha256(ptr, i64, ptr, i64, ptr)"),
            ("saq_compress", "declare ptr @saq_compress(ptr, i64, ptr)"),
            ("saq_decompress", "declare ptr @saq_decompress(ptr, i64, ptr)"),
            ("saq_str_contains", "declare i32 @saq_str_contains(ptr, i64, ptr, i64)"),
            ("saq_str_starts_with", "declare i32 @saq_str_starts_with(ptr, i64, ptr, i64)"),
            ("saq_str_ends_with", "declare i32 @saq_str_ends_with(ptr, i64, ptr, i64)"),
            ("saq_str_free", "declare void @saq_str_free(ptr)"),
            ("saq_rc_new", "declare ptr @saq_rc_new(i64, ptr, ptr)"),
            ("saq_rc_retain", "declare ptr @saq_rc_retain(ptr)"),
            ("saq_rc_count", "declare i64 @saq_rc_count(ptr)"),
            ("saq_rc_release", "declare void @saq_rc_release(ptr)"),
            ("saq_gc_new", "declare ptr @saq_gc_new(i64, ptr, ptr)"),
            ("saq_gc_root", "declare void @saq_gc_root(ptr)"),
            ("saq_gc_mark", "declare i64 @saq_gc_mark()"),
            ("saq_gc_unroot_to", "declare void @saq_gc_unroot_to(i64)"),
            ("saq_gc_collect", "declare i64 @saq_gc_collect()"),
            ("saq_gc_live", "declare i64 @saq_gc_live()"),
            ("saq_gc_get", "declare ptr @saq_gc_get(ptr)"),
            ("saq_gc_moves", "declare i64 @saq_gc_moves()"),
            ("saq_gc_markers", "declare i64 @saq_gc_markers()"),
            (
                "saq_gc_parallel_collections",
                "declare i64 @saq_gc_parallel_collections()",
            ),
            ("saq_gc_stress", "declare i64 @saq_gc_stress(i64, i64)"),
            (
                "saq_vtable_remap",
                "declare ptr @saq_vtable_remap(ptr, i64, ptr, i64)",
            ),
            (
                "saq_gc_collect_concurrent",
                "declare i64 @saq_gc_collect_concurrent()",
            ),
            (
                "saq_gc_register_frame",
                "declare void @saq_gc_register_frame(ptr, ptr, i64)",
            ),
            (
                "saq_gc_unregister_frame",
                "declare void @saq_gc_unregister_frame(ptr)",
            ),
            (
                "llvm.memcpy",
                "declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)",
            ),
            ("saq_process_exit", "declare void @saq_process_exit(i32)"),
        ] {
            self.declarations
                .insert(self.abi.c_declaration(name, signature));
            let _ = name;
        }
    }

    fn emit_extern_declaration(&mut self, function: &HirFunction) {
        let symbol = function.name.clone();
        let subst = Subst::default();
        let ret = match layout::llvm_ty(self.program, &function.ret, &subst) {
            Ok(ty) => ty,
            Err(message) => {
                self.error("G001", message, function.span);
                return;
            }
        };
        let mut params = Vec::new();
        for param in &function.params {
            match layout::llvm_ty(self.program, &param.ty, &subst) {
                Ok(ty) => params.push(ty),
                Err(message) => {
                    self.error("G002", message, param.span);
                    return;
                }
            }
        }
        let declaration = format!(
            "declare {}{} @{}({})",
            self.abi.c_calling_convention,
            ret,
            sanitize_symbol(&symbol),
            params.join(", ")
        );
        self.declarations.insert(declaration);
    }

    fn emit_symbol_declaration(&mut self, function: &HirFunction, symbol: &str) {
        let subst = Subst::default();
        let ret = if function.is_async {
            "ptr".to_string()
        } else {
            match layout::llvm_ty(self.program, &function.ret, &subst) {
                Ok(ty) => ty,
                Err(message) => {
                    self.error("G008", message, function.span);
                    return;
                }
            }
        };
        let mut params = Vec::new();
        for param in &function.params {
            match layout::llvm_ty(self.program, &param.ty, &subst) {
                Ok(ty) => params.push(ty),
                Err(message) => {
                    self.error("G009", message, param.span);
                    return;
                }
            }
        }
        let declaration = format!("declare {} @{}({})", ret, symbol, params.join(", "));
        self.declarations.insert(declaration);
    }

    fn emit_erased_declaration(&mut self, function: &HirFunction, symbol: &str) {
        let mut params = vec!["ptr".to_string(), "ptr".to_string()];
        for _ in &function.params {
            params.push("ptr".to_string());
        }
        self.declarations
            .insert(format!("declare void @{symbol}({})", params.join(", ")));
    }

    fn generate_erased_function(
        &mut self,
        function: &HirFunction,
        symbol: &str,
    ) -> Result<(), String> {
        let mut generator = FunctionGen::new_erased(self, function, symbol.to_string(), false);
        let body = generator.generate()?;
        self.definitions.push_str(&body);
        Ok(())
    }

    fn run(&mut self) {
        // Entry point symbol must exist even before wrappers are generated.
        if let Some(entry) = self.program.entry.clone() {
            if let Ok(symbol) = self.ensure_function(&entry, &[], &[]) {
                self.entry_symbol = Some(symbol);
            }
        }
        if let Err(message) = self.emit_exported_drops() {
            self.error("G012", message, Span::empty(0));
        }
        let mut guard = 0;
        while !self.pending.is_empty() {
            guard += 1;
            if guard > 20_000 {
                self.error(
                    "G003",
                    "codegen instantiation limit reached",
                    Span::empty(0),
                );
                break;
            }
            let (function, symbol, linkonce) = self.pending.remove(0);
            if let Err(message) = self.generate_function(&function, &symbol, linkonce) {
                self.error(
                    "G004",
                    format!("function `{}`: {message}", function.id),
                    function.span,
                );
            }
        }
        let erased = std::mem::take(&mut self.pending_erased);
        for (function, symbol) in erased {
            if let Err(message) = self.generate_erased_function(&function, &symbol) {
                self.error(
                    "G010",
                    format!("erased function `{}`: {message}", function.id),
                    function.span,
                );
            }
        }
        self.emit_entry_wrapper();
    }

    fn finish(self) -> CodegenOutput {
        let mut output = String::new();
        let target = &self.options.target.triple;
        let _ = writeln!(output, "; Saq LLVM IR (generated)");
        if let Some(layout) = self.abi.data_layout {
            let _ = writeln!(output, "target datalayout = \"{layout}\"");
        }
        if !target.is_empty() && target != "unknown-unknown" {
            let _ = writeln!(output, "target triple = \"{}\"", target);
        }
        let _ = writeln!(output);
        for string in &self.strings {
            let bytes = escape_llvm_bytes(string.content.as_bytes());
            let _ = writeln!(
                output,
                "{} = private unnamed_addr constant [{} x i8] c\"{}\"",
                string.symbol,
                string.content.len(),
                bytes
            );
        }
        if !self.strings.is_empty() {
            let _ = writeln!(output);
        }
        output.push_str(&self.vtables);
        output.push_str(&self.globals);
        output.push_str(&self.drop_functions);
        for declaration in &self.declarations {
            let _ = writeln!(output, "{declaration}");
        }
        if !self.declarations.is_empty() {
            let _ = writeln!(output);
        }
        output.push_str(&self.definitions);
        if let Some(attributes) = self.abi.attributes_group() {
            let _ = writeln!(output);
            let _ = writeln!(output, "{attributes}");
        }
        if let Some(flags) = self.abi.module_flags_ir() {
            let _ = writeln!(output);
            output.push_str(flags);
        }
        CodegenOutput {
            ir: output,
            diagnostics: self.errors,
        }
    }

    fn intern_string(&mut self, content: &str) -> String {
        if let Some(symbol) = self.string_map.get(content) {
            return symbol.clone();
        }
        let symbol = format!("@.saq_str{}", self.strings.len());
        self.strings.push(StringConst {
            content: content.to_string(),
            symbol: symbol.clone(),
        });
        self.string_map.insert(content.to_string(), symbol.clone());
        symbol
    }

    fn ensure_function(
        &mut self,
        id: &str,
        type_args: &[Ty],
        const_args: &[u64],
    ) -> Result<String, String> {
        let Some(function) = self.program.functions.get(id).cloned() else {
            return Err(format!("unknown function `{id}`"));
        };
        let type_generics = function
            .generics
            .iter()
            .filter(|generic| {
                matches!(
                    generic.kind,
                    GenericKind::Type | GenericKind::Constructor(_)
                )
            })
            .map(|generic| generic.name.clone())
            .collect::<Vec<_>>();
        let const_generics = function
            .generics
            .iter()
            .filter(|generic| matches!(generic.kind, GenericKind::Const(_)))
            .map(|generic| generic.name.clone())
            .collect::<Vec<_>>();
        if !has_runtime_generics(&function) {
            return self
                .base_symbols
                .get(id)
                .cloned()
                .ok_or_else(|| format!("unknown function symbol `{id}`"));
        }
        if type_args.len() != type_generics.len() {
            return Err(format!(
                "function `{}` expects {} type arguments, found {}",
                function.name,
                type_generics.len(),
                type_args.len()
            ));
        }
        if const_args.len() != const_generics.len() {
            return Err(format!(
                "function `{}` expects {} const arguments, found {}",
                function.name,
                const_generics.len(),
                const_args.len()
            ));
        }
        let key = instantiation_key(id, type_args, const_args);
        if let Some(symbol) = self.symbols.get(&key) {
            return Ok(symbol.clone());
        }
        let mut subst = Subst::default();
        for (name, ty) in type_generics.iter().zip(type_args) {
            subst.types.insert(name.clone(), ty.clone());
        }
        for (name, value) in const_generics.iter().zip(const_args) {
            subst.consts.insert(name.clone(), *value);
        }
        add_associated_type_subst(self.program, &function, &mut subst);
        let instantiated = substitute_function(&function, &subst);
        let symbol = format!("saq_f_{}", &saq_common::hash_bytes(key.as_bytes())[..16]);
        if function.monomorphization_abi && !function.erased_generic {
            let suffix = instantiation_suffix(type_args, const_args);
            if !function
                .monomorphizations
                .iter()
                .any(|available| available == &suffix)
            {
                return Err(format!(
                    "binary generic function `{}` does not export monomorphization `{suffix}`",
                    function.name
                ));
            }
            self.emit_symbol_declaration(&instantiated, &symbol);
            self.symbols.insert(key, symbol.clone());
            return Ok(symbol);
        }
        self.symbols.insert(key, symbol.clone());
        let linkonce = self
            .local_module
            .as_deref()
            .map(|module| module != function.module)
            .unwrap_or(false);
        self.pending.push((instantiated, symbol.clone(), linkonce));
        Ok(symbol)
    }

    fn generate_function(
        &mut self,
        function: &HirFunction,
        symbol: &str,
        linkonce: bool,
    ) -> Result<(), String> {
        if function.is_async {
            self.generate_async_function(function, symbol, linkonce)
        } else {
            let mut generator =
                FunctionGen::new(self, function, symbol.to_string(), linkonce, None);
            let body = generator.generate()?;
            self.definitions.push_str(&body);
            Ok(())
        }
    }

    fn generate_async_function(
        &mut self,
        function: &HirFunction,
        symbol: &str,
        linkonce: bool,
    ) -> Result<(), String> {
        let subst = Subst::default();
        let attrs = self.abi.attribute_suffix();
        let frame = build_async_frame(self.program, function, &subst)?;
        let frame_gc_offsets = async_frame_gc_offsets(self.program, &frame, &subst)?;
        self.drop_counter += 1;
        let frame_drop_symbol = format!("{symbol}.drop_frame");
        let mut frame_drop = DropGen::new(
            self.program,
            Subst::default(),
            format!("frame_drop_{}", self.drop_counter),
        );
        for (slot, ty) in &frame.local_types {
            if !ty_needs_drop(self.program, ty, &Subst::default()) {
                continue;
            }
            let Some(index) = frame.local_indices.get(slot).copied() else {
                continue;
            };
            let addr = frame_drop.temp();
            frame_drop.line(&format!(
                "{addr} = getelementptr inbounds {}, ptr %frame, i32 0, i32 {index}",
                frame.frame_ty
            ));
            frame_drop.emit(ty, &addr)?;
        }
        let mut frame_drop_ir = String::new();
        let _ = writeln!(
            frame_drop_ir,
            "define internal void @{frame_drop_symbol}(ptr %frame){attrs} {{\nentry:"
        );
        frame_drop_ir.push_str(&frame_drop.out);
        frame_drop_ir.push_str("  ret void\n}\n");
        self.definitions.push_str(&frame_drop_ir);
        let result_drop_symbol = if ty_needs_drop(self.program, &function.ret, &Subst::default()) {
            self.drop_counter += 1;
            let symbol_drop = format!("{symbol}.drop_result");
            let mut result_drop = DropGen::new(
                self.program,
                Subst::default(),
                format!("result_drop_{}", self.drop_counter),
            );
            result_drop.emit(&function.ret, "%ret")?;
            let mut result_drop_ir = String::new();
            let _ = writeln!(
                result_drop_ir,
                "define internal void @{symbol_drop}(ptr %ret){attrs} {{\nentry:"
            );
            result_drop_ir.push_str(&result_drop.out);
            result_drop_ir.push_str("  ret void\n}\n");
            self.definitions.push_str(&result_drop_ir);
            Some(symbol_drop)
        } else {
            None
        };
        let poll_symbol = format!("{symbol}.poll");
        let mut generator = FunctionGen::new(
            self,
            function,
            poll_symbol.clone(),
            linkonce,
            Some(frame.clone()),
        );
        let poll = generator.generate_async()?;
        self.definitions.push_str(&poll);

        let prefix = if linkonce { "linkonce_odr " } else { "" };
        let mut params = Vec::new();
        for param in &function.params {
            let llvm_ty = layout::llvm_ty(self.program, &param.ty, &subst)?;
            params.push(format!("{llvm_ty} %a{}", param.slot));
        }
        let mut wrapper = String::new();
        let _ = writeln!(
            wrapper,
            "define {}ptr @{symbol}({}){attrs} {{",
            prefix,
            params.join(", ")
        );
        let _ = writeln!(wrapper, "entry:");
        let _ = writeln!(
            wrapper,
            "  %sizeptr = getelementptr inbounds {}, ptr null, i32 1",
            frame.frame_ty
        );
        let _ = writeln!(wrapper, "  %framesize = ptrtoint ptr %sizeptr to i64");
        let _ = writeln!(
            wrapper,
            "  %frame = call ptr @saq_alloc_zeroed(i64 %framesize)"
        );
        for param in &function.params {
            let index = *frame
                .local_indices
                .get(&param.slot)
                .ok_or_else(|| format!("async parameter {} is not in frame", param.slot))?;
            let llvm_ty = layout::llvm_ty(self.program, &param.ty, &subst)?;
            let _ = writeln!(
                wrapper,
                "  %p{} = getelementptr inbounds {}, ptr %frame, i32 0, i32 {index}",
                param.slot, frame.frame_ty
            );
            let _ = writeln!(
                wrapper,
                "  store {llvm_ty} %a{}, ptr %p{}",
                param.slot, param.slot
            );
        }
        if !frame_gc_offsets.is_empty() {
            let _ = writeln!(
                wrapper,
                "  %gc_offsets = alloca [{} x i64]",
                frame_gc_offsets.len()
            );
            for (index, offset) in frame_gc_offsets.iter().enumerate() {
                let _ = writeln!(
                    wrapper,
                    "  %gc_offset_{index} = getelementptr inbounds [{} x i64], ptr %gc_offsets, i64 0, i64 {index}",
                    frame_gc_offsets.len()
                );
                let _ = writeln!(wrapper, "  store i64 {offset}, ptr %gc_offset_{index}");
            }
            let _ = writeln!(
                wrapper,
                "  call void @saq_gc_register_frame(ptr %frame, ptr %gc_offsets, i64 {})",
                frame_gc_offsets.len()
            );
        }
        let result_drop = result_drop_symbol
            .as_deref()
            .map(|symbol| format!("ptr @{symbol}"))
            .unwrap_or_else(|| "ptr null".into());
        let _ = writeln!(
            wrapper,
            "  %task = call ptr @saq_task_new(ptr @{poll_symbol}, ptr %frame, i64 {}, ptr @{frame_drop_symbol}, {result_drop})",
            frame.result_size
        );
        let _ = writeln!(wrapper, "  ret ptr %task");
        let _ = writeln!(wrapper, "}}");
        self.definitions.push_str(&wrapper);
        Ok(())
    }

    fn emit_entry_wrapper(&mut self) {
        let Some(entry_symbol) = self.entry_symbol.clone() else {
            return;
        };
        let Some(entry_id) = self.program.entry.clone() else {
            return;
        };
        if let Some(local) = &self.local_module {
            let entry_module = self
                .program
                .functions
                .get(&entry_id)
                .map(|function| function.module.as_str())
                .unwrap_or("");
            if local != entry_module {
                return;
            }
        }
        let Some(entry) = self.program.functions.get(&entry_id) else {
            return;
        };
        if !entry.params.is_empty() {
            self.error("G005", "`main` must not take parameters", entry.span);
            return;
        }
        let subst = Subst::default();
        let ret_ty = match layout::llvm_ty(self.program, &entry.ret, &subst) {
            Ok(ty) => ty,
            Err(message) => {
                self.error("G006", message, entry.span);
                return;
            }
        };
        let mut out = String::new();
        let _ = writeln!(
            out,
            "define {}{}i32 @main(){} {{",
            self.abi.entry_linkage(),
            self.abi.c_calling_convention,
            self.abi.attribute_suffix()
        );
        let _ = writeln!(out, "entry:");
        if let Some(profile) = self.options.sandbox_profile.clone() {
            if !profile.is_empty() {
                let symbol = "@.saq_sandbox_profile";
                self.globals.push_str(&format!(
                    "{symbol} = private unnamed_addr constant [{} x i8] c\"{}\"\n",
                    profile.len(),
                    escape_llvm_bytes(profile.as_bytes())
                ));
                self.declarations
                    .insert("declare void @saq_sandbox_apply(ptr, i64)".into());
                let _ = writeln!(
                    out,
                    "  call void @saq_sandbox_apply(ptr {symbol}, i64 {})",
                    profile.len()
                );
            }
        }
        if entry.is_async {
            let _ = writeln!(out, "  %task = call ptr @{entry_symbol}()");
            let _ = writeln!(out, "  %box = call ptr @saq_task_block_on(ptr %task)");
            if ret_ty == "void" {
                let _ = writeln!(out, "  call void @saq_task_destroy(ptr %task)");
                let _ = writeln!(out, "  ret i32 0");
            } else {
                let _ = writeln!(out, "  %value = load {ret_ty}, ptr %box");
                let _ = writeln!(out, "  call void @saq_task_destroy(ptr %task)");
                self.emit_main_return(&mut out, &entry.ret, "%value");
            }
        } else if ret_ty == "void" {
            let _ = writeln!(out, "  call void @{entry_symbol}()");
            let _ = writeln!(out, "  ret i32 0");
        } else {
            let _ = writeln!(out, "  %value = call {ret_ty} @{entry_symbol}()");
            self.emit_main_return(&mut out, &entry.ret, "%value");
        }
        let _ = writeln!(out, "}}");
        self.definitions.push_str(&out);
    }

    fn emit_main_return(&mut self, out: &mut String, ty: &Ty, value: &str) {
        match ty {
            Ty::Void => {
                let _ = writeln!(out, "  ret i32 0");
            }
            Ty::I64 | Ty::U64 | Ty::Usize => {
                let _ = writeln!(out, "  %code = trunc i64 {value} to i32");
                let _ = writeln!(out, "  ret i32 %code");
            }
            Ty::I32 | Ty::U32 => {
                let _ = writeln!(out, "  ret i32 {value}");
            }
            Ty::I16 | Ty::U16 => {
                let _ = writeln!(out, "  %code = zext i16 {value} to i32");
                let _ = writeln!(out, "  ret i32 %code");
            }
            Ty::I8 | Ty::U8 => {
                let _ = writeln!(out, "  %code = zext i8 {value} to i32");
                let _ = writeln!(out, "  ret i32 %code");
            }
            Ty::Bool => {
                let _ = writeln!(out, "  %code = zext i8 {value} to i32");
                let _ = writeln!(out, "  ret i32 %code");
            }
            other => {
                self.error(
                    "G007",
                    format!("`main` cannot return `{other}`"),
                    Span::empty(0),
                );
                let _ = writeln!(out, "  ret i32 0");
            }
        }
    }

    fn ensure_smart_drop(&mut self, ty: &Ty, subst: &Subst) -> Result<String, String> {
        let substituted = ty.substitute(subst);
        if !ty_needs_drop(self.program, &substituted, &Subst::default()) {
            return Ok("null".into());
        }
        match self.ensure_drop_symbol(&substituted)? {
            Some(symbol) => Ok(symbol),
            None => Ok("null".into()),
        }
    }

    fn ensure_drop_symbol(&mut self, ty: &Ty) -> Result<Option<String>, String> {
        let ty = ty.substitute(&Subst::default());
        if matches!(ty, Ty::Param(_)) || !ty_needs_drop(self.program, &ty, &Subst::default()) {
            return Ok(None);
        }
        let key = canonical_drop_key(&ty);
        if let Some(symbol) = self.drop_symbols.get(&key) {
            return Ok(Some(symbol.clone()));
        }
        let symbol = type_drop_symbol(&ty);
        self.drop_symbols.insert(key, symbol.clone());
        self.drop_counter += 1;
        let mut generator = DropGen::new(
            self.program,
            Subst::default(),
            format!("drop_{}", self.drop_counter),
        );
        generator.emit_root(&ty, "%value")?;
        let mut out = String::new();
        let attrs = self.abi.attribute_suffix();
        let _ = writeln!(
            out,
            "define linkonce_odr void @{symbol}(ptr %value){attrs} {{\nentry:"
        );
        out.push_str(&generator.out);
        let _ = writeln!(out, "  ret void");
        let _ = writeln!(out, "}}");
        self.drop_functions.push_str(&out);
        Ok(Some(symbol))
    }

    fn ensure_root_offsets_constant(
        &mut self,
        ty: &Ty,
        subst: &Subst,
    ) -> Result<(Option<String>, usize), String> {
        let ty = ty.substitute(subst);
        let key = format!("{ty:?}");
        if let Some((symbol, count)) = self.root_map_constants.get(&key) {
            return Ok(((!symbol.is_empty()).then(|| symbol.clone()), *count));
        }
        let offsets = gc_roots_for_type(self.program, &ty, &Subst::default());
        if offsets.is_empty() {
            self.root_map_constants.insert(key, (String::new(), 0));
            return Ok((None, 0));
        }
        let symbol = format!(
            ".saq_roots_{}",
            &saq_common::hash_bytes(key.as_bytes())[..16]
        );
        let values = offsets
            .iter()
            .map(|offset| format!("i64 {offset}"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            self.globals,
            "@{symbol} = private unnamed_addr constant [{} x i64] [{}]",
            offsets.len(),
            values
        );
        self.root_map_constants
            .insert(key, (symbol.clone(), offsets.len()));
        Ok((Some(symbol), offsets.len()))
    }

    fn emit_exported_drops(&mut self) -> Result<(), String> {
        let modules = match &self.local_module {
            Some(module) => vec![module.clone()],
            None => self.program.modules.iter().cloned().collect(),
        };
        for module in modules {
            let structures = self
                .program
                .structs
                .values()
                .filter(|structure| structure.module == module)
                .cloned()
                .collect::<Vec<_>>();
            for structure in structures {
                let params = structure
                    .generics
                    .iter()
                    .filter(|generic| !matches!(generic.kind, GenericKind::Lifetime))
                    .collect::<Vec<_>>();
                if params.is_empty() {
                    let ty = Ty::Struct(TypePath {
                        module: structure.module.clone(),
                        name: structure.name.clone(),
                        lifetimes: Vec::new(),
                        args: Vec::new(),
                    });
                    self.ensure_drop_symbol(&ty)?;
                }
            }
            let enumerations = self
                .program
                .enums
                .values()
                .filter(|enumeration| enumeration.module == module)
                .cloned()
                .collect::<Vec<_>>();
            for enumeration in enumerations {
                let params = enumeration
                    .generics
                    .iter()
                    .filter(|generic| !matches!(generic.kind, GenericKind::Lifetime))
                    .collect::<Vec<_>>();
                if params.is_empty() {
                    let ty = Ty::Enum(TypePath {
                        module: enumeration.module.clone(),
                        name: enumeration.name.clone(),
                        lifetimes: Vec::new(),
                        args: Vec::new(),
                    });
                    self.ensure_drop_symbol(&ty)?;
                }
            }
        }
        Ok(())
    }

    fn ensure_closure_drop(&mut self, captures: &[Ty]) -> Result<String, String> {
        let key = captures
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        if let Some(symbol) = self.closure_drop_map.get(&key) {
            return Ok(symbol.clone());
        }
        let symbol = format!("saq_closure_drop_{}", self.drop_counter);
        self.drop_counter += 1;
        let env_ty = layout::closure_env_ty(self.program, captures)?;
        let mut generator = DropGen::new(
            self.program,
            Subst::default(),
            format!("closure_drop_{}", self.drop_counter),
        );
        for (index, ty) in captures.iter().enumerate() {
            if !ty_needs_drop(self.program, ty, &Subst::default()) {
                continue;
            }
            let field = generator.temp();
            generator.line(&format!(
                "{field} = getelementptr inbounds {env_ty}, ptr %env, i32 0, i32 {}",
                index + 1
            ));
            generator.emit(ty, &field)?;
        }
        let attrs = self.abi.attribute_suffix();
        let _ = writeln!(
            self.drop_functions,
            "define internal void @{symbol}(ptr %env){attrs} {{\nentry:"
        );
        self.drop_functions.push_str(&generator.out);
        self.drop_functions.push_str("  ret void\n}\n");
        self.closure_drop_map.insert(key, symbol.clone());
        Ok(symbol)
    }

    fn ensure_vtable_remap_map(&mut self, indices: &[usize]) -> (String, u64) {
        let key = indices
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let hash = saq_common::hash_bytes(key.as_bytes());
        let numeric = u64::from_str_radix(&hash[..16], 16).unwrap_or(0);
        if let Some(symbol) = self.vtable_remap_map.get(&key) {
            return (symbol.clone(), numeric);
        }
        let symbol = format!(".saq_vtable_map_{}", &hash[..16]);
        let values = indices
            .iter()
            .map(|index| format!("i64 {index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            self.vtables,
            "@{symbol} = private unnamed_addr constant [{} x i64] [{}]",
            indices.len(),
            values
        );
        self.vtable_remap_map.insert(key, symbol.clone());
        (symbol, numeric)
    }

    fn ensure_vtable(
        &mut self,
        traits: &[saq_semantic::ty::DynTrait],
        self_ty: &Ty,
    ) -> Result<String, String> {
        let key = format!(
            "{}|{}",
            traits
                .iter()
                .map(|dynamic_trait| dynamic_trait.display())
                .collect::<Vec<_>>()
                .join("+"),
            self_ty
        );
        if let Some(symbol) = self.vtable_map.get(&key) {
            return Ok(symbol.clone());
        }
        let symbol = format!("@.saq_vtable_{}", self.vtable_map.len());
        let mut slots = Vec::new();
        for dynamic_trait in traits {
            let trait_id = &dynamic_trait.trait_id;
            let trait_def = self
                .program
                .traits
                .get(trait_id)
                .ok_or_else(|| format!("unknown trait `{trait_id}`"))?;
            let (implementation, subst) = self
                .program
                .find_impl_with_args(trait_id, &dynamic_trait.args, self_ty)
                .ok_or_else(|| format!("no implementation of `{trait_id}` for `{self_ty}`"))?;
            for method in &trait_def.methods {
                let function_id = implementation
                    .methods
                    .get(&method.name)
                    .ok_or_else(|| format!("missing method `{}`", method.name))?;
                let type_args = implementation
                    .generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Type))
                    .map(|generic| subst.types.get(&generic.name).cloned().unwrap_or(Ty::Error))
                    .collect::<Vec<_>>();
                let function_symbol = self.ensure_function(function_id, &type_args, &[])?;
                slots.push(function_symbol);
            }
        }
        let mut out = String::new();
        let slot_count = slots.len().max(1);
        let slots = slots
            .iter()
            .map(|slot| format!("ptr @{slot}"))
            .collect::<Vec<_>>()
            .join(", ");
        let linkage = if self.local_module.is_some() {
            "linkonce_odr "
        } else {
            "private "
        };
        let _ = writeln!(
            out,
            "{} = {}unnamed_addr constant [{} x ptr] [{}]",
            symbol, linkage, slot_count, slots
        );
        self.vtables.push_str(&out);
        self.vtable_map.insert(key, symbol.clone());
        Ok(symbol)
    }

    fn ensure_erased_dictionary(
        &mut self,
        function: &HirFunction,
        type_args: &[Ty],
    ) -> Result<String, String> {
        let key = format!(
            "{}|{}",
            function.id,
            type_args
                .iter()
                .map(|ty| ty.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        if let Some(symbol) = self.dictionary_map.get(&key) {
            return Ok(symbol.clone());
        }
        let type_params = function
            .generics
            .iter()
            .filter(|generic| matches!(generic.kind, GenericKind::Type))
            .map(|generic| generic.name.clone())
            .collect::<Vec<_>>();
        if type_args.len() != type_params.len() {
            return Err(format!(
                "erased dictionary for `{}` expects {} type argument(s), found {}",
                function.name,
                type_params.len(),
                type_args.len()
            ));
        }
        let mut field_tys = Vec::new();
        let mut values = Vec::new();
        for field in erased_dictionary_fields(self.program, function) {
            match field {
                ErasedDictionaryField::Size(name) => {
                    let index = type_params
                        .iter()
                        .position(|param| param == &name)
                        .ok_or_else(|| format!("unknown type parameter `{name}`"))?;
                    let ty = type_args
                        .get(index)
                        .ok_or_else(|| format!("missing type argument for `{name}`"))?;
                    let layout = layout::layout(self.program, ty, &Subst::default(), 0)?;
                    field_tys.push("i64");
                    values.push(format!("i64 {}", layout.size));
                }
                ErasedDictionaryField::Align(name) => {
                    let index = type_params
                        .iter()
                        .position(|param| param == &name)
                        .ok_or_else(|| format!("unknown type parameter `{name}`"))?;
                    let ty = type_args
                        .get(index)
                        .ok_or_else(|| format!("missing type argument for `{name}`"))?;
                    let layout = layout::layout(self.program, ty, &Subst::default(), 0)?;
                    field_tys.push("i64");
                    values.push(format!("i64 {}", layout.align));
                }
                ErasedDictionaryField::ValueDrop { param } => {
                    let template = function
                        .params
                        .get(param)
                        .ok_or_else(|| format!("unknown dictionary parameter {param}"))?;
                    let mut subst = Subst::default();
                    for (name, ty) in type_params.iter().zip(type_args) {
                        subst.types.insert(name.clone(), ty.clone());
                    }
                    let ty = template.ty.substitute(&subst);
                    let symbol = self.ensure_drop_symbol(&ty)?;
                    field_tys.push("ptr");
                    values.push(
                        symbol
                            .map(|symbol| format!("ptr @{symbol}"))
                            .unwrap_or_else(|| "ptr null".into()),
                    );
                }
                ErasedDictionaryField::RootMap { param } => {
                    let template = function
                        .params
                        .get(param)
                        .ok_or_else(|| format!("unknown dictionary parameter {param}"))?;
                    let mut subst = Subst::default();
                    for (name, ty) in type_params.iter().zip(type_args) {
                        subst.types.insert(name.clone(), ty.clone());
                    }
                    let (symbol, _) = self.ensure_root_offsets_constant(&template.ty, &subst)?;
                    field_tys.push("ptr");
                    values.push(
                        symbol
                            .map(|symbol| format!("ptr @{symbol}"))
                            .unwrap_or_else(|| "ptr null".into()),
                    );
                }
                ErasedDictionaryField::RootCount { param } => {
                    let template = function
                        .params
                        .get(param)
                        .ok_or_else(|| format!("unknown dictionary parameter {param}"))?;
                    let mut subst = Subst::default();
                    for (name, ty) in type_params.iter().zip(type_args) {
                        subst.types.insert(name.clone(), ty.clone());
                    }
                    let (_, count) = self.ensure_root_offsets_constant(&template.ty, &subst)?;
                    field_tys.push("i64");
                    values.push(format!("i64 {count}"));
                }
                ErasedDictionaryField::Method {
                    type_param,
                    trait_id,
                    method,
                } => {
                    let index = type_params
                        .iter()
                        .position(|param| param == &type_param)
                        .ok_or_else(|| format!("unknown type parameter `{type_param}`"))?;
                    let ty = type_args
                        .get(index)
                        .ok_or_else(|| format!("missing type argument for `{type_param}`"))?;
                    let (implementation, subst) = self
                        .program
                        .find_impl(&trait_id, ty)
                        .ok_or_else(|| format!("no implementation of `{trait_id}` for `{ty}`"))?;
                    let method_def = self
                        .program
                        .traits
                        .get(&trait_id)
                        .and_then(|trait_def| trait_def.methods.get(method))
                        .ok_or_else(|| format!("unknown dictionary method {method}"))?;
                    let method_id = implementation
                        .methods
                        .get(&method_def.name)
                        .ok_or_else(|| format!("missing method `{}`", method_def.name))?;
                    let impl_type_args = implementation
                        .generics
                        .iter()
                        .filter(|generic| matches!(generic.kind, GenericKind::Type))
                        .map(|generic| subst.types.get(&generic.name).cloned().unwrap_or(Ty::Error))
                        .collect::<Vec<_>>();
                    let symbol = self.ensure_function(method_id, &impl_type_args, &[])?;
                    field_tys.push("ptr");
                    values.push(format!("ptr @{symbol}"));
                }
            }
        }
        let symbol = format!(
            "@.saq_dict_{}",
            &saq_common::hash_bytes(key.as_bytes())[..16]
        );
        let ty = format!("{{ {} }}", field_tys.join(", "));
        let _ = writeln!(
            self.globals,
            "{symbol} = private unnamed_addr constant {ty} {{ {} }}",
            values.join(", ")
        );
        self.dictionary_map.insert(key, symbol.clone());
        Ok(symbol)
    }

    fn ensure_invariant(
        &mut self,
        struct_id: &str,
        type_args: &[Ty],
    ) -> Result<Option<String>, String> {
        let Some(structure) = self.program.structs.get(struct_id) else {
            return Ok(None);
        };
        if structure.invariants.is_empty() {
            return Ok(None);
        }
        let key = format!("{struct_id}|{:?}", type_args);
        if let Some(symbol) = self.invariant_map.get(&key) {
            return Ok(Some(symbol.clone()));
        }
        let function_id = format!("{struct_id}::__invariant");
        let Some(function) = self.program.functions.get(&function_id).cloned() else {
            return Ok(None);
        };
        let mut subst = Subst::default();
        for (generic, arg) in structure.generics.iter().zip(type_args) {
            if matches!(generic.kind, GenericKind::Type) {
                subst.types.insert(generic.name.clone(), arg.clone());
            }
        }
        let instantiated = substitute_function(&function, &subst);
        let symbol = format!("saq_inv_{}", &saq_common::hash_bytes(key.as_bytes())[..16]);
        self.symbols.insert(key, symbol.clone());
        let linkonce = self
            .local_module
            .as_deref()
            .map(|module| module != structure.module)
            .unwrap_or(false);
        self.pending.push((instantiated, symbol.clone(), linkonce));
        self.invariant_map
            .insert(format!("{struct_id}|{:?}", type_args), symbol.clone());
        Ok(Some(symbol))
    }
}

fn has_runtime_generics(function: &HirFunction) -> bool {
    function
        .generics
        .iter()
        .any(|generic| !matches!(generic.kind, GenericKind::Lifetime))
}

fn instantiation_key(id: &str, type_args: &[Ty], const_args: &[u64]) -> String {
    format!("{id}|{}", instantiation_suffix(type_args, const_args))
}

fn sanitize_symbol(symbol: &str) -> String {
    let mut out = String::new();
    for (index, ch) in symbol.chars().enumerate() {
        if (index == 0 && ch.is_ascii_digit())
            || !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' || ch == '.')
        {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    out
}

fn escape_llvm_bytes(bytes: &[u8]) -> String {
    let mut out = String::new();
    for byte in bytes {
        match byte {
            b'\n' => out.push_str("\\0A"),
            b'\r' => out.push_str("\\0D"),
            b'\t' => out.push_str("\\09"),
            b'\\' => out.push_str("\\5C"),
            b'"' => out.push_str("\\22"),
            0x20..=0x7e => out.push(*byte as char),
            other => out.push_str(&format!("\\{:02X}", other)),
        }
    }
    out
}

#[derive(Clone, Debug)]
struct Value {
    repr: String,
    ty: Ty,
}

impl Value {
    fn void() -> Self {
        Self {
            repr: String::new(),
            ty: Ty::Void,
        }
    }
}

fn erased_param_is_opaque_value(ty: &Ty) -> bool {
    match ty {
        Ty::Param(_) => true,
        Ty::Struct(_) | Ty::Enum(_) => ty.contains_param(),
        _ => false,
    }
}

fn ty_needs_drop(program: &HirProgram, ty: &Ty, subst: &Subst) -> bool {
    type_needs_drop_with_subst(program, ty, subst)
}

fn gc_root_offsets(
    program: &HirProgram,
    ty: &Ty,
    subst: &Subst,
    base: u64,
    out: &mut Vec<u64>,
    depth: usize,
) -> Result<(), String> {
    if depth > 64 {
        return Ok(());
    }
    match ty {
        Ty::Gc(_) => out.push(base),
        Ty::Param(name) => {
            if let Some(ty) = subst.types.get(name) {
                gc_root_offsets(program, ty, subst, base, out, depth + 1)?;
            }
        }
        Ty::Struct(path) => {
            let Some(structure) = program
                .structs
                .get(&format!("{}::{}", path.module, path.name))
            else {
                return Ok(());
            };
            let (_, offsets) = layout::struct_layout(program, structure, &path.args, 0)?;
            let inner = layout::type_subst(&structure.generics, &path.args);
            for (index, field) in structure.fields.iter().enumerate() {
                if let Some(offset) = offsets.get(&index) {
                    gc_root_offsets(
                        program,
                        &field.ty.substitute(&inner),
                        &Subst::default(),
                        base + offset,
                        out,
                        depth + 1,
                    )?;
                }
            }
        }
        Ty::Enum(path) => {
            let Some(enumeration) = program
                .enums
                .get(&format!("{}::{}", path.module, path.name))
            else {
                return Ok(());
            };
            let (enum_layout, _) = layout::enum_layout(program, enumeration, &path.args, 0)?;
            let inner = layout::type_subst(&enumeration.generics, &path.args);
            for variant in &enumeration.variants {
                let mut offset = 0u64;
                for field in &variant.fields {
                    let field_ty = field.ty.substitute(&inner);
                    let field_layout = layout::layout(program, &field_ty, &Subst::default(), 0)?;
                    offset = layout::align_up(offset, field_layout.align);
                    gc_root_offsets(
                        program,
                        &field_ty,
                        &Subst::default(),
                        base + enum_layout.payload_offset + offset,
                        out,
                        depth + 1,
                    )?;
                    offset += field_layout.size;
                }
            }
        }
        Ty::Array(element, ArraySize::Const(length)) => {
            let element_layout = layout::layout(program, element, &Subst::default(), 0)?;
            for index in 0..*length {
                gc_root_offsets(
                    program,
                    element,
                    &Subst::default(),
                    base + element_layout.size * index,
                    out,
                    depth + 1,
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn gc_roots_for_type(program: &HirProgram, ty: &Ty, subst: &Subst) -> Vec<u64> {
    let mut offsets = Vec::new();
    let _ = gc_root_offsets(program, ty, subst, 0, &mut offsets, 0);
    offsets.sort_unstable();
    offsets.dedup();
    offsets
}

fn async_frame_gc_offsets(
    program: &HirProgram,
    frame: &AsyncFrameInfo,
    subst: &Subst,
) -> Result<Vec<u64>, String> {
    let mut offset = 0u64;
    // `{ i32, ptr, locals... }`
    offset = layout::align_up(offset, 4) + 4;
    offset = layout::align_up(offset, 8) + 8;
    let mut roots = Vec::new();
    for ty in frame.local_types.values() {
        let field_layout = layout::layout(program, ty, subst, 0)?;
        offset = layout::align_up(offset, field_layout.align);
        let mut local_roots = Vec::new();
        gc_root_offsets(program, ty, subst, offset, &mut local_roots, 0)?;
        roots.extend(local_roots);
        offset += field_layout.size;
    }
    roots.sort_unstable();
    roots.dedup();
    Ok(roots)
}

struct DropGen<'a> {
    program: &'a HirProgram,
    subst: Subst,
    prefix: String,
    temp_counter: usize,
    label_counter: usize,
    out: String,
}

impl<'a> DropGen<'a> {
    fn new(program: &'a HirProgram, subst: Subst, prefix: String) -> Self {
        Self {
            program,
            subst,
            prefix,
            temp_counter: 0,
            label_counter: 0,
            out: String::new(),
        }
    }

    fn emit_root(&mut self, ty: &Ty, addr: &str) -> Result<(), String> {
        self.emit(ty, addr)
    }

    fn temp(&mut self) -> String {
        let name = format!("%{}.t{}", self.prefix, self.temp_counter);
        self.temp_counter += 1;
        name
    }

    fn label(&mut self, prefix: &str) -> String {
        let name = format!("{}.{}.{}", self.prefix, prefix, self.label_counter);
        self.label_counter += 1;
        name
    }

    fn line(&mut self, line: &str) {
        let _ = writeln!(self.out, "  {line}");
    }

    fn emit(&mut self, ty: &Ty, addr: &str) -> Result<(), String> {
        let ty = ty.substitute(&self.subst);
        match &ty {
            Ty::String => {
                let value = self.temp();
                self.line(&format!("{value} = load ptr, ptr {addr}"));
                self.conditional_free(&value, addr, "saq_str_free");
            }
            Ty::Rc(_) => {
                let value = self.temp();
                self.line(&format!("{value} = load ptr, ptr {addr}"));
                self.conditional_free(&value, addr, "saq_rc_release");
            }
            Ty::Gc(_) => {
                self.line(&format!("store ptr null, ptr {addr}"));
            }
            Ty::Task(_) => {
                let value = self.temp();
                self.line(&format!("{value} = load ptr, ptr {addr}"));
                self.conditional_free(&value, addr, "saq_task_destroy");
            }
            Ty::Closure { .. } => {
                let env_slot = self.temp();
                self.line(&format!(
                    "{env_slot} = getelementptr inbounds {{ ptr, ptr }}, ptr {addr}, i32 0, i32 1"
                ));
                let env = self.temp();
                self.line(&format!("{env} = load ptr, ptr {env_slot}"));
                let done = self.label("closure.done");
                let drop = self.label("closure.drop");
                let present = self.temp();
                self.line(&format!("{present} = icmp ne ptr {env}, null"));
                self.line(&format!("br i1 {present}, label %{drop}, label %{done}"));
                let _ = writeln!(self.out, "{drop}:");
                let function = self.temp();
                self.line(&format!("{function} = load ptr, ptr {env}"));
                self.line(&format!("call void {function}(ptr {env})"));
                self.line(&format!("call void @saq_free(ptr {env})"));
                self.line(&format!("store ptr null, ptr {env_slot}"));
                self.line(&format!("br label %{done}"));
                let _ = writeln!(self.out, "{done}:");
            }
            Ty::Struct(path) => {
                let Some(structure) = self
                    .program
                    .structs
                    .get(&format!("{}::{}", path.module, path.name))
                else {
                    return Ok(());
                };
                let inner = layout::type_subst(&structure.generics, &path.args);
                let struct_ty = layout::struct_llvm_ty(self.program, structure, &path.args)?;
                if let Some(id) = custom_drop_function(self.program, &ty) {
                    let symbol = format!("saq_f_{}", &saq_common::hash_bytes(id.as_bytes())[..16]);
                    self.line(&format!("call void @{symbol}(ptr {addr})"));
                }
                for (index, field) in structure.fields.iter().enumerate() {
                    let field_ty = field.ty.substitute(&inner);
                    if !ty_needs_drop(self.program, &field_ty, &Subst::default()) {
                        continue;
                    }
                    let field_addr = self.temp();
                    self.line(&format!(
                        "{field_addr} = getelementptr inbounds {struct_ty}, ptr {addr}, i32 0, i32 {index}"
                    ));
                    self.emit(&field_ty, &field_addr)?;
                }
            }
            Ty::Enum(path) => {
                let Some(enumeration) = self
                    .program
                    .enums
                    .get(&format!("{}::{}", path.module, path.name))
                else {
                    return Ok(());
                };
                let (enum_layout, _) =
                    layout::enum_layout(self.program, enumeration, &path.args, 0)?;
                let enum_ty = layout::enum_llvm_ty(self.program, enumeration, &path.args)?;
                let tag_ptr = self.temp();
                self.line(&format!(
                    "{tag_ptr} = getelementptr inbounds {enum_ty}, ptr {addr}, i32 0, i32 0"
                ));
                let tag = self.temp();
                self.line(&format!("{tag} = load i32, ptr {tag_ptr}"));
                let done = self.label("enum.done");
                let mut labels = Vec::new();
                for (index, _) in enumeration.variants.iter().enumerate() {
                    labels.push((index, self.label("enum.arm")));
                }
                let cases = labels
                    .iter()
                    .map(|(index, label)| format!("i32 {index}, label %{label}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.line(&format!("switch i32 {tag}, label %{done} [ {cases} ]"));
                let inner = layout::type_subst(&enumeration.generics, &path.args);
                for (variant_index, variant) in enumeration.variants.iter().enumerate() {
                    let label = labels[variant_index].1.clone();
                    let _ = writeln!(self.out, "{label}:");
                    if !variant.fields.is_empty() {
                        let payload = self.temp();
                        self.line(&format!(
                            "{payload} = getelementptr inbounds i8, ptr {addr}, i64 {}",
                            enum_layout.payload_offset
                        ));
                        let variant_ty = layout::variant_llvm_ty(
                            self.program,
                            enumeration,
                            variant_index,
                            &path.args,
                        )?;
                        for (field_index, field) in variant.fields.iter().enumerate() {
                            let field_ty = field.ty.substitute(&inner);
                            if !ty_needs_drop(self.program, &field_ty, &Subst::default()) {
                                continue;
                            }
                            let field_addr = self.temp();
                            self.line(&format!(
                                "{field_addr} = getelementptr inbounds {variant_ty}, ptr {payload}, i32 0, i32 {field_index}"
                            ));
                            self.emit(&field_ty, &field_addr)?;
                        }
                    }
                    self.line(&format!("br label %{done}"));
                }
                let _ = writeln!(self.out, "{done}:");
            }
            Ty::Array(element, ArraySize::Const(length)) => {
                if !ty_needs_drop(self.program, element, &Subst::default()) {
                    return Ok(());
                }
                let array_ty = layout::llvm_ty(self.program, &ty, &Subst::default())?;
                for index in 0..*length {
                    let element_addr = self.temp();
                    self.line(&format!(
                        "{element_addr} = getelementptr inbounds {array_ty}, ptr {addr}, i64 0, i64 {index}"
                    ));
                    self.emit(element, &element_addr)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn conditional_free(&mut self, value: &str, addr: &str, function: &str) {
        let done = self.label("free.done");
        let free = self.label("free");
        let present = self.temp();
        self.line(&format!("{present} = icmp ne ptr {value}, null"));
        self.line(&format!("br i1 {present}, label %{free}, label %{done}"));
        let _ = writeln!(self.out, "{free}:");
        self.line(&format!("call void @{function}(ptr {value})"));
        self.line(&format!("store ptr null, ptr {addr}"));
        self.line(&format!("br label %{done}"));
        let _ = writeln!(self.out, "{done}:");
    }
}

#[derive(Clone, Debug)]
struct ErasedInfo {
    dict_ty: String,
    ret_ptr: String,
    return_is_generic: bool,
}

#[derive(Clone, Debug, Default)]
struct ForFrameInfo {
    slots: BTreeMap<String, usize>,
}

#[derive(Clone, Debug)]
struct AsyncFrameInfo {
    frame_ty: String,
    local_indices: BTreeMap<LocalId, usize>,
    local_types: BTreeMap<LocalId, Ty>,
    for_indices: BTreeMap<usize, ForFrameInfo>,
    old_indices: BTreeMap<usize, usize>,
    ret_index: usize,
    result_size: u64,
}

fn build_async_frame(
    program: &HirProgram,
    function: &HirFunction,
    subst: &Subst,
) -> Result<AsyncFrameInfo, String> {
    let mut locals = BTreeMap::new();
    for param in &function.params {
        locals.insert(param.slot, param.ty.clone());
    }
    for capture in &function.captures {
        locals.insert(capture.slot, capture.ty.clone());
    }
    let mut for_specs = BTreeMap::new();
    if let Some(body) = &function.body {
        collect_async_block_locals(body, &mut locals);
        collect_for_specs_block(body, &mut for_specs);
    }
    for expr in function
        .contract
        .requires
        .iter()
        .chain(function.contract.ensures.iter())
    {
        collect_async_expr_locals(expr, &mut locals);
    }
    let ret_llvm = if matches!(function.ret, Ty::Void) {
        "i8".to_string()
    } else {
        layout::llvm_ty(program, &function.ret, subst)?
    };
    let mut fields = vec!["i32".to_string(), "ptr".to_string()];
    let mut local_indices = BTreeMap::new();
    for (slot, ty) in &locals {
        let index = fields.len();
        local_indices.insert(*slot, index);
        fields.push(if matches!(ty, Ty::Void) {
            "i8".to_string()
        } else {
            layout::llvm_ty(program, ty, subst)?
        });
    }
    let mut for_indices = BTreeMap::new();
    for (key, spec) in for_specs {
        let mut slots = BTreeMap::new();
        let mut entries: Vec<(&str, String)> = Vec::new();
        match spec.kind {
            ForKind::Range { .. } => {
                let element_ty = match &spec.iter_ty {
                    Ty::Range(element) => (**element).clone(),
                    _ => spec.element_ty.clone(),
                };
                let element = layout::llvm_ty(program, &element_ty, subst)?;
                entries.push(("index", element.clone()));
                entries.push(("end", element));
            }
            ForKind::Array => {
                entries.push(("value", layout::llvm_ty(program, &spec.iter_ty, subst)?));
                entries.push(("pointer", "ptr".into()));
                entries.push(("index", "i64".into()));
            }
            ForKind::Slice | ForKind::String => {
                entries.push(("pointer", "ptr".into()));
                entries.push(("len", "i64".into()));
                entries.push(("index", "i64".into()));
            }
        }
        for (name, ty) in entries {
            let index = fields.len();
            fields.push(ty);
            slots.insert(name.to_string(), index);
        }
        for_indices.insert(key, ForFrameInfo { slots });
    }
    let mut old_indices = BTreeMap::new();
    let mut old_values = BTreeMap::new();
    for ensure in &function.contract.ensures {
        collect_old_types(ensure, &mut old_values);
    }
    for (key, ty) in old_values {
        let index = fields.len();
        old_indices.insert(key, index);
        fields.push(if matches!(ty, Ty::Void) {
            "i8".to_string()
        } else {
            layout::llvm_ty(program, &ty, subst)?
        });
    }
    let ret_index = fields.len();
    fields.push(ret_llvm);
    let result_size = layout::layout(program, &function.ret, subst, 0)?
        .size
        .max(1);
    Ok(AsyncFrameInfo {
        frame_ty: format!("{{ {} }}", fields.join(", ")),
        local_indices,
        local_types: locals,
        for_indices,
        old_indices,
        ret_index,
        result_size,
    })
}

fn collect_old_types(expr: &HirExpr, out: &mut BTreeMap<usize, Ty>) {
    match &expr.kind {
        HirExprKind::Old(inner) => {
            out.insert(inner.span.start, inner.ty.clone());
            collect_old_types(inner, out);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr) => collect_old_types(expr, out),
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_old_types(lhs, out);
            collect_old_types(rhs, out);
        }
        HirExprKind::Call { args, .. } => {
            for arg in args {
                collect_old_types(arg, out);
            }
        }
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_old_types(condition, out);
            collect_old_types_in_block(then_block, out);
            if let Some(branch) = else_branch {
                collect_old_types(branch, out);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_old_types(scrutinee, out);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_old_types(guard, out);
                }
                collect_old_types(&arm.body, out);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            collect_old_types_in_block(block, out)
        }
        _ => {}
    }
}

fn collect_old_types_in_block(block: &HirBlock, out: &mut BTreeMap<usize, Ty>) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { init, .. } => {
                if let Some(init) = init {
                    collect_old_types(init, out);
                }
            }
            HirStmtKind::Expr(expr) => collect_old_types(expr, out),
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    collect_old_types(expr, out);
                }
            }
            HirStmtKind::While { condition, body } => {
                collect_old_types(condition, out);
                collect_old_types_in_block(body, out);
            }
            HirStmtKind::For { iter, body, .. } => {
                collect_old_types(iter, out);
                collect_old_types_in_block(body, out);
            }
            HirStmtKind::Loop { body } => collect_old_types_in_block(body, out),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_old_types(tail, out);
    }
}

#[derive(Clone, Debug)]
struct ForSpec {
    kind: ForKind,
    element_ty: Ty,
    iter_ty: Ty,
}

fn collect_for_specs_block(block: &HirBlock, out: &mut BTreeMap<usize, ForSpec>) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { init, .. } => {
                if let Some(init) = init {
                    collect_for_specs_expr(init, out);
                }
            }
            HirStmtKind::Expr(expr) => collect_for_specs_expr(expr, out),
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    collect_for_specs_expr(expr, out);
                }
            }
            HirStmtKind::While { condition, body } => {
                collect_for_specs_expr(condition, out);
                collect_for_specs_block(body, out);
            }
            HirStmtKind::For {
                element_ty,
                iter,
                kind,
                body,
                ..
            } => {
                out.insert(
                    statement.span.start,
                    ForSpec {
                        kind: *kind,
                        element_ty: element_ty.clone(),
                        iter_ty: iter.ty.clone(),
                    },
                );
                collect_for_specs_expr(iter, out);
                collect_for_specs_block(body, out);
            }
            HirStmtKind::Loop { body } => collect_for_specs_block(body, out),
            HirStmtKind::Break | HirStmtKind::Continue => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_for_specs_expr(tail, out);
    }
}

fn collect_for_specs_expr(expr: &HirExpr, out: &mut BTreeMap<usize, ForSpec>) {
    match &expr.kind {
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_for_specs_expr(condition, out);
            collect_for_specs_block(then_block, out);
            if let Some(branch) = else_branch {
                collect_for_specs_expr(branch, out);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_for_specs_expr(scrutinee, out);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_for_specs_expr(guard, out);
                }
                collect_for_specs_expr(&arm.body, out);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            collect_for_specs_block(block, out)
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr)
        | HirExprKind::Old(expr) => collect_for_specs_expr(expr, out),
        HirExprKind::Field { base, .. } => collect_for_specs_expr(base, out),
        HirExprKind::Index { base, index } => {
            collect_for_specs_expr(base, out);
            collect_for_specs_expr(index, out);
        }
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_for_specs_expr(lhs, out);
            collect_for_specs_expr(rhs, out);
        }
        HirExprKind::Assign { target, value, .. } => {
            collect_for_specs_place(target, out);
            collect_for_specs_expr(value, out);
        }
        HirExprKind::Call { target, args } => {
            if let CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) = target {
                collect_for_specs_expr(callee, out);
            }
            for arg in args {
                collect_for_specs_expr(arg, out);
            }
        }
        HirExprKind::StructLit { fields, .. }
        | HirExprKind::EnumCtor { fields, .. }
        | HirExprKind::Array(fields) => {
            for field in fields {
                collect_for_specs_expr(field, out);
            }
        }
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                collect_for_specs_expr(&capture.source, out);
            }
        }
        HirExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                collect_for_specs_expr(start, out);
            }
            if let Some(end) = end {
                collect_for_specs_expr(end, out);
            }
        }
        _ => {}
    }
}

fn collect_for_specs_place(place: &HirPlace, out: &mut BTreeMap<usize, ForSpec>) {
    match place {
        HirPlace::Field { base, .. } => collect_for_specs_place(base, out),
        HirPlace::Index { base, index } => {
            collect_for_specs_place(base, out);
            collect_for_specs_expr(index, out);
        }
        HirPlace::Deref(expr) => collect_for_specs_expr(expr, out),
        HirPlace::Local(_) => {}
    }
}

fn collect_async_block_locals(block: &HirBlock, locals: &mut BTreeMap<LocalId, Ty>) {
    for statement in &block.statements {
        match &statement.kind {
            HirStmtKind::Let { slot, ty, init, .. } => {
                locals.insert(*slot, ty.clone());
                if let Some(init) = init {
                    collect_async_expr_locals(init, locals);
                }
            }
            HirStmtKind::Expr(expr) => collect_async_expr_locals(expr, locals),
            HirStmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    collect_async_expr_locals(expr, locals);
                }
            }
            HirStmtKind::While { condition, body } => {
                collect_async_expr_locals(condition, locals);
                collect_async_block_locals(body, locals);
            }
            HirStmtKind::For {
                slot,
                element_ty,
                iter,
                body,
                ..
            } => {
                locals.insert(*slot, element_ty.clone());
                collect_async_expr_locals(iter, locals);
                collect_async_block_locals(body, locals);
            }
            HirStmtKind::Loop { body } => collect_async_block_locals(body, locals),
            HirStmtKind::Break | HirStmtKind::Continue => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_async_expr_locals(tail, locals);
    }
}

fn collect_async_expr_locals(expr: &HirExpr, locals: &mut BTreeMap<LocalId, Ty>) {
    match &expr.kind {
        HirExprKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_async_expr_locals(condition, locals);
            collect_async_block_locals(then_block, locals);
            if let Some(branch) = else_branch {
                collect_async_expr_locals(branch, locals);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_async_expr_locals(scrutinee, locals);
            for arm in arms {
                collect_async_pattern_locals(&arm.pattern, locals);
                if let Some(guard) = &arm.guard {
                    collect_async_expr_locals(guard, locals);
                }
                collect_async_expr_locals(&arm.body, locals);
            }
        }
        HirExprKind::Block(block) | HirExprKind::Unsafe(block) => {
            collect_async_block_locals(block, locals)
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Cast { expr }
        | HirExprKind::Borrow { expr, .. }
        | HirExprKind::Deref(expr)
        | HirExprKind::Await(expr)
        | HirExprKind::Old(expr) => collect_async_expr_locals(expr, locals),
        HirExprKind::Field { base, .. } => collect_async_expr_locals(base, locals),
        HirExprKind::Index { base, index } => {
            collect_async_expr_locals(base, locals);
            collect_async_expr_locals(index, locals);
        }
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_async_expr_locals(lhs, locals);
            collect_async_expr_locals(rhs, locals);
        }
        HirExprKind::Assign { target, value, .. } => {
            collect_async_place_locals(target, locals);
            collect_async_expr_locals(value, locals);
        }
        HirExprKind::Call { target, args } => {
            if let CallTarget::ClosureValue(callee) | CallTarget::FnValue(callee) = target {
                collect_async_expr_locals(callee, locals);
            }
            for arg in args {
                collect_async_expr_locals(arg, locals);
            }
        }
        HirExprKind::StructLit { fields, .. }
        | HirExprKind::EnumCtor { fields, .. }
        | HirExprKind::Array(fields) => {
            for field in fields {
                collect_async_expr_locals(field, locals);
            }
        }
        HirExprKind::Closure { captures, .. } => {
            for capture in captures {
                collect_async_expr_locals(&capture.source, locals);
            }
        }
        HirExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                collect_async_expr_locals(start, locals);
            }
            if let Some(end) = end {
                collect_async_expr_locals(end, locals);
            }
        }
        _ => {}
    }
}

fn collect_async_place_locals(place: &HirPlace, locals: &mut BTreeMap<LocalId, Ty>) {
    match place {
        HirPlace::Field { base, .. } => collect_async_place_locals(base, locals),
        HirPlace::Index { base, index } => {
            collect_async_place_locals(base, locals);
            collect_async_expr_locals(index, locals);
        }
        HirPlace::Deref(expr) => collect_async_expr_locals(expr, locals),
        HirPlace::Local(_) => {}
    }
}

fn collect_async_pattern_locals(pattern: &HirPattern, locals: &mut BTreeMap<LocalId, Ty>) {
    match &pattern.kind {
        HirPatternKind::Binding { slot, .. } => {
            locals.insert(*slot, pattern.ty.clone());
        }
        HirPatternKind::Enum { payload, .. } => {
            for pattern in payload {
                collect_async_pattern_locals(pattern, locals);
            }
        }
        HirPatternKind::Or(alternatives) => {
            for pattern in alternatives {
                collect_async_pattern_locals(pattern, locals);
            }
        }
        _ => {}
    }
}

struct FunctionGen<'a, 'b> {
    backend: &'a mut Backend<'b>,
    function: HirFunction,
    symbol: String,
    subst: Subst,
    entry_allocas: String,
    body: String,
    terminated: bool,
    label_counter: usize,
    temp_counter: usize,
    ret_slot: Option<String>,
    exit_label: String,
    locals: HashMap<LocalId, String>,
    local_types: HashMap<LocalId, Ty>,
    loop_stack: Vec<(String, String)>,
    old_values: HashMap<usize, String>,
    old_types: HashMap<usize, Ty>,
    current_span: Span,
    linkonce: bool,
    async_frame: Option<AsyncFrameInfo>,
    erased: Option<ErasedInfo>,
    async_frame_ptr: String,
    await_labels: BTreeMap<usize, String>,
    await_counter: usize,
    gc_mark: Option<String>,
    gc_rooted_slots: BTreeSet<LocalId>,
    moved_locals: BTreeSet<LocalId>,
}

impl<'a, 'b> FunctionGen<'a, 'b> {
    fn new(
        backend: &'a mut Backend<'b>,
        function: &HirFunction,
        symbol: String,
        linkonce: bool,
        async_frame: Option<AsyncFrameInfo>,
    ) -> Self {
        Self::new_with_erased(backend, function, symbol, linkonce, async_frame, None)
    }

    fn new_with_erased(
        backend: &'a mut Backend<'b>,
        function: &HirFunction,
        symbol: String,
        linkonce: bool,
        async_frame: Option<AsyncFrameInfo>,
        erased: Option<ErasedInfo>,
    ) -> Self {
        let exit_label = "exit".to_string();
        let mut local_types = HashMap::new();
        for param in &function.params {
            local_types.insert(param.slot, param.ty.clone());
        }
        for capture in &function.captures {
            local_types.insert(capture.slot, capture.ty.clone());
        }
        Self {
            backend,
            function: function.clone(),
            symbol,
            subst: Subst::default(),
            entry_allocas: String::new(),
            body: String::new(),
            terminated: false,
            label_counter: 0,
            temp_counter: 0,
            ret_slot: None,
            exit_label,
            locals: HashMap::new(),
            local_types,
            loop_stack: Vec::new(),
            old_values: HashMap::new(),
            old_types: HashMap::new(),
            current_span: function.span,
            linkonce,
            async_frame,
            erased,
            async_frame_ptr: "%frame".into(),
            await_labels: BTreeMap::new(),
            await_counter: 0,
            gc_mark: None,
            gc_rooted_slots: BTreeSet::new(),
            moved_locals: BTreeSet::new(),
        }
    }

    fn new_erased(
        backend: &'a mut Backend<'b>,
        function: &HirFunction,
        symbol: String,
        linkonce: bool,
    ) -> Self {
        let fields = erased_dictionary_fields(backend.program, function);
        let mut field_tys = Vec::new();
        for field in &fields {
            field_tys.push(match field {
                ErasedDictionaryField::Size(_) | ErasedDictionaryField::Align(_) => "i64",
                ErasedDictionaryField::ValueDrop { .. }
                | ErasedDictionaryField::RootMap { .. }
                | ErasedDictionaryField::Method { .. } => "ptr",
                ErasedDictionaryField::RootCount { .. } => "i64",
            });
        }
        let dict_ty = format!("{{ {} }}", field_tys.join(", "));
        let erased = ErasedInfo {
            dict_ty,
            ret_ptr: "%ret".into(),
            return_is_generic: matches!(function.ret, Ty::Param(_)),
        };
        Self::new_with_erased(backend, function, symbol, linkonce, None, Some(erased))
    }

    fn generate(&mut self) -> Result<String, String> {
        if self.erased.is_some() {
            return self.generate_erased();
        }
        self.generate_regular()
    }

    fn generate_regular(&mut self) -> Result<String, String> {
        let subst = self.subst.clone();
        let ret_ty = layout::llvm_ty(self.backend.program, &self.function.ret, &subst)?;
        let mut params = Vec::new();
        if self.function.is_closure {
            params.push("ptr %env".to_string());
        }
        for param in &self.function.params {
            let ty = layout::llvm_ty(self.backend.program, &param.ty, &subst)?;
            params.push(format!("{ty} %a{}", param.slot));
        }
        let mut out = String::new();
        let linkage = if self.linkonce { "linkonce_odr " } else { "" };
        let attrs = self.backend.abi.attribute_suffix();
        let _ = writeln!(
            out,
            "define {}{} @{}({}){attrs} {{",
            linkage,
            ret_ty,
            self.symbol,
            params.join(", ")
        );
        let _ = writeln!(out, "entry:");
        let gc_mark = self.temp();
        let _ = writeln!(self.entry_allocas, "  {gc_mark} = call i64 @saq_gc_mark()");
        self.gc_mark = Some(gc_mark);
        // Allocate parameter and closure-capture locals.
        if self.function.is_closure {
            let env_ty = layout::closure_env_ty(
                self.backend.program,
                &self
                    .function
                    .captures
                    .iter()
                    .map(|capture| capture.ty.clone())
                    .collect::<Vec<_>>(),
            )?;
            for (index, capture) in self.function.captures.clone().iter().enumerate() {
                let llvm_ty = layout::llvm_ty(self.backend.program, &capture.ty, &subst)?;
                let slot = self.alloca(&llvm_ty);
                let _ = writeln!(
                    self.entry_allocas,
                    "  %ep{index} = getelementptr inbounds {env_ty}, ptr %env, i32 0, i32 {}",
                    index + 1
                );
                let _ = writeln!(
                    self.entry_allocas,
                    "  %ec{index} = load {llvm_ty}, ptr %ep{index}"
                );
                let _ = writeln!(
                    self.entry_allocas,
                    "  store {llvm_ty} %ec{index}, ptr {slot}"
                );
                self.locals.insert(capture.slot, slot.clone());
                self.root_gc_local(capture.slot, &capture.ty, &slot, true)?;
            }
        }
        for param in self.function.params.clone() {
            let llvm_ty = layout::llvm_ty(self.backend.program, &param.ty, &subst)?;
            let slot = self.alloca(&llvm_ty);
            let _ = writeln!(
                self.entry_allocas,
                "  store {llvm_ty} %a{}, ptr {slot}",
                param.slot
            );
            self.locals.insert(param.slot, slot.clone());
            self.root_gc_local(param.slot, &param.ty, &slot, true)?;
        }
        if !matches!(self.function.ret, Ty::Void) {
            let slot = self.alloca(&ret_ty);
            self.ret_slot = Some(slot);
        }
        if let Some(result_slot) = self.function.contract.result_slot {
            if let Some(ret_slot) = &self.ret_slot {
                self.locals.insert(result_slot, ret_slot.clone());
                self.local_types
                    .insert(result_slot, self.function.ret.clone());
            }
        }

        // Contract preconditions and `old` snapshots.
        if self.backend.options.contracts == saq_common::ContractMode::Runtime {
            let requires = self.function.contract.requires.clone();
            for (index, requirement) in requires.iter().enumerate() {
                let value = self.gen_expr(requirement)?;
                let cond = self.to_i1(&value)?;
                let ok = self.new_label("req.ok");
                let fail = self.new_label("req.fail");
                self.cond_br(&cond, &ok, &fail);
                self.label(&fail);
                let message = format!(
                    "precondition #{} of `{}` failed",
                    index + 1,
                    self.function.name
                );
                self.call_panic_runtime("saq_contract_fail", &message)?;
                self.label(&ok);
            }
            // Snapshot all `old(...)` expressions in ensures clauses.
            let ensures = self.function.contract.ensures.clone();
            for ensure in &ensures {
                self.collect_old_values(ensure)?;
            }
        }

        let body = self.function.body.clone();
        let tail_value = if let Some(body) = &body {
            self.gen_block(body)?
        } else {
            None
        };
        if !self.terminated {
            if let Some(ret_slot) = &self.ret_slot {
                if let Some(value) = tail_value {
                    let ty = layout::llvm_ty(self.backend.program, &value.ty, &subst)?;
                    let _ = writeln!(self.body, "  store {ty} {}, ptr {ret_slot}", value.repr);
                } else if !matches!(self.function.ret, Ty::Void) {
                    let _ = writeln!(
                        self.body,
                        "  store {ret_ty} zeroinitializer, ptr {ret_slot}"
                    );
                }
            }
            self.br(&self.exit_label.clone());
        }

        // Exit block: postconditions, then return.
        let _ = writeln!(self.body, "{}:", self.exit_label);
        self.terminated = false;
        if self.backend.options.contracts == saq_common::ContractMode::Runtime {
            let ensures = self.function.contract.ensures.clone();
            for (index, ensure) in ensures.iter().enumerate() {
                let value = self.gen_expr(ensure)?;
                let cond = self.to_i1(&value)?;
                let ok = self.new_label("ens.ok");
                let fail = self.new_label("ens.fail");
                self.cond_br(&cond, &ok, &fail);
                self.label(&fail);
                let message = format!(
                    "postcondition #{} of `{}` failed",
                    index + 1,
                    self.function.name
                );
                self.call_panic_runtime("saq_contract_fail", &message)?;
                self.label(&ok);
            }
        }
        if let Some(mark) = self.gc_mark.clone() {
            self.emit(&format!("call void @saq_gc_unroot_to(i64 {mark})"));
        }
        self.drop_all_locals()?;
        if let Some(ret_slot) = &self.ret_slot {
            let _ = writeln!(self.body, "  %retval = load {ret_ty}, ptr {ret_slot}");
            let _ = writeln!(self.body, "  ret {ret_ty} %retval");
        } else {
            let _ = writeln!(self.body, "  ret void");
        }

        out.push_str(&self.entry_allocas);
        out.push_str(&self.body);
        let _ = writeln!(out, "}}");
        Ok(out)
    }

    fn generate_erased(&mut self) -> Result<String, String> {
        let info = self
            .erased
            .clone()
            .ok_or_else(|| "missing erased context".to_string())?;
        let linkage = if self.linkonce { "linkonce_odr " } else { "" };
        let mut params = vec!["ptr %dict".to_string(), "ptr %ret".to_string()];
        for param in &self.function.params {
            params.push(format!("ptr %a{}", param.slot));
        }
        let mut out = String::new();
        let attrs = self.backend.abi.attribute_suffix();
        let _ = writeln!(
            out,
            "define {}void @{}({}){attrs} {{",
            linkage,
            self.symbol,
            params.join(", ")
        );
        let _ = writeln!(out, "entry:");
        let gc_mark = self.temp();
        let _ = writeln!(self.entry_allocas, "  {gc_mark} = call i64 @saq_gc_mark()");
        self.gc_mark = Some(gc_mark);
        for param in self.function.params.clone() {
            self.local_types.insert(param.slot, param.ty.clone());
            if erased_param_is_opaque_value(&param.ty) {
                self.locals.insert(param.slot, format!("%a{}", param.slot));
            } else {
                let abi_ty = layout::llvm_ty(self.backend.program, &param.ty, &self.subst)?;
                let loaded = self.temp();
                self.emit(&format!("{loaded} = load {abi_ty}, ptr %a{}", param.slot));
                let slot = self.alloca(&abi_ty);
                self.emit(&format!("store {abi_ty} {loaded}, ptr {slot}"));
                self.locals.insert(param.slot, slot.clone());
                self.root_gc_local(param.slot, &param.ty, &slot, true)?;
            }
        }
        let dictionary_fields = erased_dictionary_fields(self.backend.program, &self.function);
        for (index, field) in dictionary_fields.iter().enumerate() {
            let ErasedDictionaryField::RootMap { param } = field else {
                continue;
            };
            let Some(parameter) = self.function.params.get(*param) else {
                continue;
            };
            let param_slot = parameter.slot;
            let Some(count_index) = dictionary_fields.iter().position(|candidate| {
                matches!(candidate, ErasedDictionaryField::RootCount { param: other } if other == param)
            }) else {
                continue;
            };
            let roots_slot = self.temp();
            let _ = writeln!(
                self.entry_allocas,
                "  {roots_slot} = getelementptr inbounds {}, ptr %dict, i32 0, i32 {index}",
                info.dict_ty
            );
            let roots = self.temp();
            let _ = writeln!(self.entry_allocas, "  {roots} = load ptr, ptr {roots_slot}");
            let count_slot = self.temp();
            let _ = writeln!(
                self.entry_allocas,
                "  {count_slot} = getelementptr inbounds {}, ptr %dict, i32 0, i32 {count_index}",
                info.dict_ty
            );
            let count = self.temp();
            let _ = writeln!(self.entry_allocas, "  {count} = load i64, ptr {count_slot}");
            let _ = writeln!(
                self.entry_allocas,
                "  call void @saq_gc_register_frame(ptr %a{}, ptr {roots}, i64 {count})",
                param_slot
            );
        }
        if !matches!(self.function.ret, Ty::Void) && !info.return_is_generic {
            self.ret_slot = Some(info.ret_ptr.clone());
        }
        let body = self.function.body.clone();
        if let Some(body) = &body {
            for statement in &body.statements {
                self.gen_stmt(statement)?;
                if self.terminated {
                    break;
                }
            }
            if !self.terminated {
                if let Some(tail) = &body.tail {
                    self.gen_return_expr(Some(tail))?;
                }
            }
        }
        if !self.terminated {
            self.br(&self.exit_label.clone());
        }
        let _ = writeln!(self.body, "{}:", self.exit_label);
        self.terminated = false;
        for field in erased_dictionary_fields(self.backend.program, &self.function) {
            if let ErasedDictionaryField::RootMap { param } = field {
                if let Some(parameter) = self.function.params.get(param) {
                    self.emit(&format!(
                        "call void @saq_gc_unregister_frame(ptr %a{})",
                        parameter.slot
                    ));
                }
            }
        }
        if let Some(mark) = self.gc_mark.clone() {
            self.emit(&format!("call void @saq_gc_unroot_to(i64 {mark})"));
        }
        self.drop_erased_params()?;
        self.drop_all_locals()?;
        let _ = writeln!(self.body, "  ret void");
        out.push_str(&self.entry_allocas);
        out.push_str(&self.body);
        let _ = writeln!(out, "}}");
        Ok(out)
    }

    fn gen_return_expr(&mut self, expr: Option<&HirExpr>) -> Result<(), String> {
        if let Some(info) = self.erased.clone() {
            if let Some(expr) = expr {
                if info.return_is_generic {
                    let addr = self.gen_erased_value_addr(expr)?;
                    let size = self.erased_size_for_ty(&expr.ty)?;
                    self.emit(&format!(
                        "call void @llvm.memcpy.p0.p0.i64(ptr align 1 {}, ptr align 1 {addr}, i64 {size}, i1 false)",
                        info.ret_ptr
                    ));
                } else {
                    let value = self.gen_expr(expr)?;
                    let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                    self.emit(&format!("store {ty} {}, ptr {}", value.repr, info.ret_ptr));
                }
            }
            self.br(&self.exit_label.clone());
            return Ok(());
        }
        if let Some(expr) = expr {
            let value = self.gen_expr(expr)?;
            if let Some(ret_slot) = self.ret_slot.clone() {
                let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                self.emit(&format!("store {ty} {}, ptr {ret_slot}", value.repr));
            }
        }
        self.br(&self.exit_label.clone());
        Ok(())
    }

    fn gen_erased_value_addr(&mut self, expr: &HirExpr) -> Result<String, String> {
        match &expr.kind {
            HirExprKind::Local(slot) => {
                let address = self
                    .locals
                    .get(slot)
                    .cloned()
                    .ok_or_else(|| format!("unknown generic local {slot}"))?;
                self.moved_locals.insert(*slot);
                Ok(address)
            }
            _ => Err("a generic return value must be a local parameter".into()),
        }
    }

    fn erased_size_for_ty(&mut self, ty: &Ty) -> Result<String, String> {
        if let Ty::Param(name) = ty {
            let index = erased_dictionary_fields(self.backend.program, &self.function)
                .iter()
                .position(
                    |field| matches!(field, ErasedDictionaryField::Size(param) if param == name),
                )
                .ok_or_else(|| format!("unknown erased type parameter `{name}`"))?;
            let info = self
                .erased
                .clone()
                .ok_or_else(|| "missing erased context".to_string())?;
            let field = self.temp();
            self.emit(&format!(
                "{field} = getelementptr inbounds {}, ptr %dict, i32 0, i32 {}",
                info.dict_ty, index
            ));
            let size = self.temp();
            self.emit(&format!("{size} = load i64, ptr {field}"));
            Ok(size)
        } else {
            Ok(layout::layout(self.backend.program, ty, &self.subst, 0)?
                .size
                .to_string())
        }
    }

    fn generate_async(&mut self) -> Result<String, String> {
        let frame = self
            .async_frame
            .clone()
            .ok_or_else(|| "missing async frame".to_string())?;
        let subst = self.subst.clone();
        let ret_ty = layout::llvm_ty(self.backend.program, &self.function.ret, &subst)?;
        let linkage = if self.linkonce { "linkonce_odr " } else { "" };

        let _ = writeln!(
            self.entry_allocas,
            "  %frame = call ptr @saq_task_frame(ptr %task)"
        );
        self.local_types.extend(frame.local_types.clone());
        for param in self.function.params.clone() {
            let ptr = self.local_ptr(param.slot, &param.ty)?;
            self.locals.insert(param.slot, ptr);
        }
        for capture in self.function.captures.clone() {
            let ptr = self.local_ptr(capture.slot, &capture.ty)?;
            self.locals.insert(capture.slot, ptr);
        }
        let ret_slot = self.frame_field_ptr(frame.ret_index);
        self.ret_slot = Some(ret_slot.clone());
        if let Some(result_slot) = self.function.contract.result_slot {
            self.locals.insert(result_slot, ret_slot.clone());
            self.local_types
                .insert(result_slot, self.function.ret.clone());
        }

        let _ = writeln!(self.body, "init:");
        self.terminated = false;
        if self.backend.options.contracts == saq_common::ContractMode::Runtime {
            let requires = self.function.contract.requires.clone();
            for (index, requirement) in requires.iter().enumerate() {
                let value = self.gen_expr(requirement)?;
                let cond = self.to_i1(&value)?;
                let ok = self.new_label("req.ok");
                let fail = self.new_label("req.fail");
                self.cond_br(&cond, &ok, &fail);
                self.label(&fail);
                let message = format!(
                    "precondition #{} of `{}` failed",
                    index + 1,
                    self.function.name
                );
                self.call_panic_runtime("saq_contract_fail", &message)?;
                self.label(&ok);
            }
            let ensures = self.function.contract.ensures.clone();
            for ensure in &ensures {
                self.collect_old_values(ensure)?;
            }
        }
        self.br("body");
        self.label("body");

        let body = self.function.body.clone();
        let tail_value = if let Some(body) = &body {
            self.gen_block(body)?
        } else {
            None
        };
        if !self.terminated {
            if let Some(value) = tail_value {
                let ty = layout::llvm_ty(self.backend.program, &value.ty, &subst)?;
                let _ = writeln!(self.body, "  store {ty} {}, ptr {ret_slot}", value.repr);
            } else if !matches!(self.function.ret, Ty::Void) {
                let _ = writeln!(
                    self.body,
                    "  store {ret_ty} zeroinitializer, ptr {ret_slot}"
                );
            }
            self.br(&self.exit_label.clone());
        }

        let _ = writeln!(self.body, "{}:", self.exit_label);
        self.terminated = false;
        if self.backend.options.contracts == saq_common::ContractMode::Runtime {
            let ensures = self.function.contract.ensures.clone();
            for (index, ensure) in ensures.iter().enumerate() {
                let value = self.gen_expr(ensure)?;
                let cond = self.to_i1(&value)?;
                let ok = self.new_label("ens.ok");
                let fail = self.new_label("ens.fail");
                self.cond_br(&cond, &ok, &fail);
                self.label(&fail);
                let message = format!(
                    "postcondition #{} of `{}` failed",
                    index + 1,
                    self.function.name
                );
                self.call_panic_runtime("saq_contract_fail", &message)?;
                self.label(&ok);
            }
        }
        self.drop_all_locals()?;
        let _ = writeln!(
            self.body,
            "  call void @saq_task_complete(ptr %task, ptr {ret_slot}, i64 {})",
            frame.result_size
        );
        let _ = writeln!(self.body, "  ret i32 0");

        let mut entry = String::new();
        let _ = writeln!(entry, "entry:");
        entry.push_str(&self.entry_allocas);
        let _ = writeln!(
            entry,
            "  %cancelled = call i1 @saq_task_cancelled(ptr %task)"
        );
        let _ = writeln!(
            entry,
            "  br i1 %cancelled, label %cancel.exit, label %dispatch"
        );
        let _ = writeln!(entry, "dispatch:");
        let _ = writeln!(
            entry,
            "  %stateptr = getelementptr inbounds {}, ptr %frame, i32 0, i32 0",
            frame.frame_ty
        );
        let _ = writeln!(entry, "  %state = load i32, ptr %stateptr");
        let cases = self
            .await_labels
            .iter()
            .map(|(id, label)| format!("i32 {}, label %{}", id + 1, label))
            .collect::<Vec<_>>()
            .join(" ");
        if cases.is_empty() {
            let _ = writeln!(entry, "  switch i32 %state, label %init [ ]");
        } else {
            let _ = writeln!(entry, "  switch i32 %state, label %init [ {} ]", cases);
        }
        let _ = writeln!(entry, "cancel.exit:");
        let _ = writeln!(entry, "  ret i32 0");

        let mut out = String::new();
        let attrs = self.backend.abi.attribute_suffix();
        let _ = writeln!(
            out,
            "define {}i32 @{}(ptr %task){attrs} {{",
            linkage, self.symbol
        );
        out.push_str(&entry);
        out.push_str(&self.body);
        let _ = writeln!(out, "}}");
        Ok(out)
    }

    fn frame_field_ptr(&mut self, index: usize) -> String {
        let frame_ty = self
            .async_frame
            .as_ref()
            .map(|frame| frame.frame_ty.clone())
            .unwrap_or_else(|| "{}".into());
        let name = self.temp();
        let _ = writeln!(
            self.entry_allocas,
            "  {name} = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 {index}"
        );
        name
    }

    fn alloca(&mut self, ty: &str) -> String {
        let name = self.temp();
        let _ = writeln!(self.entry_allocas, "  {name} = alloca {ty}");
        name
    }

    fn root_gc_local(
        &mut self,
        slot: LocalId,
        ty: &Ty,
        addr: &str,
        entry: bool,
    ) -> Result<(), String> {
        if self.async_frame.is_some() {
            return Ok(());
        }
        let offsets = gc_roots_for_type(self.backend.program, ty, &self.subst);
        if offsets.is_empty() || !self.gc_rooted_slots.insert(slot) {
            return Ok(());
        }
        for offset in offsets {
            let field = self.temp();
            let line = format!("{field} = getelementptr inbounds i8, ptr {addr}, i64 {offset}");
            if entry {
                let _ = writeln!(self.entry_allocas, "  {line}");
                let _ = writeln!(self.entry_allocas, "  call void @saq_gc_root(ptr {field})");
            } else {
                self.emit(&line);
                self.emit(&format!("call void @saq_gc_root(ptr {field})"));
            }
        }
        Ok(())
    }

    fn local_ptr(&mut self, slot: LocalId, ty: &Ty) -> Result<String, String> {
        if let Some(frame) = &self.async_frame {
            let index = *frame
                .local_indices
                .get(&slot)
                .ok_or_else(|| format!("async local {slot} is not in the frame"))?;
            let frame_ty = frame.frame_ty.clone();
            let name = self.temp();
            let _ = writeln!(
                self.entry_allocas,
                "  {name} = getelementptr inbounds {frame_ty}, ptr {}, i32 0, i32 {index}",
                self.async_frame_ptr
            );
            Ok(name)
        } else {
            let llvm_ty = if matches!(ty, Ty::Void) {
                "i8".to_string()
            } else {
                layout::llvm_ty(self.backend.program, ty, &self.subst)?
            };
            let slot = self.alloca(&llvm_ty);
            if ty_needs_drop(self.backend.program, ty, &self.subst) {
                let _ = writeln!(
                    self.entry_allocas,
                    "  store {llvm_ty} zeroinitializer, ptr {slot}"
                );
            }
            Ok(slot)
        }
    }

    fn temp(&mut self) -> String {
        let name = format!("%t{}", self.temp_counter);
        self.temp_counter += 1;
        name
    }

    fn label_name(&mut self, prefix: &str) -> String {
        let name = format!("{}.{}", prefix, self.label_counter);
        self.label_counter += 1;
        name
    }

    fn new_label(&mut self, prefix: &str) -> String {
        self.label_name(prefix)
    }

    fn label(&mut self, name: &str) {
        let _ = writeln!(self.body, "{name}:");
        self.terminated = false;
    }

    fn emit(&mut self, line: &str) {
        let _ = writeln!(self.body, "  {line}");
    }

    fn br(&mut self, label: &str) {
        self.emit(&format!("br label %{label}"));
        self.terminated = true;
    }

    fn cond_br(&mut self, cond: &str, then_label: &str, else_label: &str) {
        self.emit(&format!(
            "br i1 {cond}, label %{then_label}, label %{else_label}"
        ));
        self.terminated = true;
    }

    fn to_i1(&mut self, value: &Value) -> Result<String, String> {
        match &value.ty {
            Ty::Bool | Ty::I8 | Ty::U8 => {
                let name = self.temp();
                self.emit(&format!(
                    "{name} = trunc {} {} to i1",
                    llvm_int_ty(&value.ty)?,
                    value.repr
                ));
                Ok(name)
            }
            Ty::I32 | Ty::Char => {
                let name = self.temp();
                self.emit(&format!("{name} = icmp ne i32 {}, 0", value.repr));
                Ok(name)
            }
            Ty::I64 | Ty::U64 | Ty::Usize => {
                let name = self.temp();
                self.emit(&format!("{name} = icmp ne i64 {}, 0", value.repr));
                Ok(name)
            }
            _ => Err(format!("expected a boolean, found `{}`", value.ty)),
        }
    }

    fn call_panic_runtime(&mut self, function: &str, message: &str) -> Result<(), String> {
        let (setup, value) = self.string_value(message)?;
        self.body.push_str(&setup);
        let pointer = self.temp();
        self.emit(&format!(
            "{pointer} = extractvalue {{ ptr, i64 }} {value}, 0"
        ));
        self.emit(&format!(
            "call void @{function}(ptr {pointer}, i64 {})",
            message.len()
        ));
        self.emit("unreachable");
        self.terminated = true;
        Ok(())
    }

    fn string_value(&mut self, content: &str) -> Result<(String, String), String> {
        let symbol = self.backend.intern_string(content);
        let data = self.temp();
        let first = self.temp();
        let second = self.temp();
        let setup = format!(
            "  {data} = call ptr @saq_str_clone(ptr {symbol}, i64 {})\n  {first} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0\n  {second} = insertvalue {{ ptr, i64 }} {first}, i64 {}, 1\n",
            content.len(),
            content.len()
        );
        Ok((setup, second))
    }

    fn string_value_emit(&mut self, content: &str) -> Result<String, String> {
        let (setup, value) = self.string_value(content)?;
        self.body.push_str(&setup);
        Ok(value)
    }

    fn collect_old_values(&mut self, expr: &HirExpr) -> Result<(), String> {
        match &expr.kind {
            HirExprKind::Old(inner) => {
                let key = inner.span.start;
                if self.old_values.contains_key(&key) {
                    return Ok(());
                }
                let value = self.gen_expr(inner)?;
                let llvm_ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                let slot = if let Some(frame) = &self.async_frame {
                    if let Some(index) = frame.old_indices.get(&key).copied() {
                        self.frame_field_ptr(index)
                    } else {
                        self.alloca(&llvm_ty)
                    }
                } else {
                    self.alloca(&llvm_ty)
                };
                self.emit(&format!("store {llvm_ty} {}, ptr {slot}", value.repr));
                self.old_values.insert(key, slot);
                self.old_types.insert(key, value.ty.clone());
                Ok(())
            }
            HirExprKind::Unary { expr, .. }
            | HirExprKind::Cast { expr }
            | HirExprKind::Borrow { expr, .. }
            | HirExprKind::Deref(expr)
            | HirExprKind::Await(expr) => self.collect_old_values(expr),
            HirExprKind::Binary { lhs, rhs, .. } => {
                self.collect_old_values(lhs)?;
                self.collect_old_values(rhs)
            }
            HirExprKind::Call { args, .. } => {
                for arg in args {
                    self.collect_old_values(arg)?;
                }
                Ok(())
            }
            HirExprKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.collect_old_values(condition)?;
                self.collect_old_block(then_block)?;
                if let Some(branch) = else_branch {
                    self.collect_old_values(branch)?;
                }
                Ok(())
            }
            HirExprKind::Match { scrutinee, arms } => {
                self.collect_old_values(scrutinee)?;
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        self.collect_old_values(guard)?;
                    }
                    self.collect_old_values(&arm.body)?;
                }
                Ok(())
            }
            HirExprKind::Block(block) => self.collect_old_block(block),
            HirExprKind::Unsafe(block) => self.collect_old_block(block),
            _ => Ok(()),
        }
    }

    fn collect_old_block(&mut self, block: &HirBlock) -> Result<(), String> {
        for statement in &block.statements {
            match &statement.kind {
                HirStmtKind::Let { init, .. } => {
                    if let Some(init) = init {
                        self.collect_old_values(init)?;
                    }
                }
                HirStmtKind::Expr(expr) => self.collect_old_values(expr)?,
                HirStmtKind::Return(expr) => {
                    if let Some(expr) = expr {
                        self.collect_old_values(expr)?;
                    }
                }
                HirStmtKind::While { condition, body } => {
                    self.collect_old_values(condition)?;
                    self.collect_old_block(body)?;
                }
                HirStmtKind::For { iter, body, .. } => {
                    self.collect_old_values(iter)?;
                    self.collect_old_block(body)?;
                }
                HirStmtKind::Loop { body } => self.collect_old_block(body)?,
                _ => {}
            }
        }
        if let Some(tail) = &block.tail {
            self.collect_old_values(tail)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // statements

    fn gen_block(&mut self, block: &HirBlock) -> Result<Option<Value>, String> {
        let mut owned = Vec::new();
        for statement in &block.statements {
            if let HirStmtKind::Let { slot, ty, .. } = &statement.kind {
                if self.needs_drop(ty) {
                    owned.push((*slot, ty.clone()));
                }
            }
            self.gen_stmt(statement)?;
            if self.terminated {
                return Ok(None);
            }
        }
        let tail = match &block.tail {
            Some(tail) => Some(self.gen_expr(tail)?),
            None => None,
        };
        if !self.terminated {
            for (slot, ty) in owned.into_iter().rev() {
                if let Some(addr) = self.locals.get(&slot).cloned() {
                    self.drop_value(&ty, &addr)?;
                }
            }
        }
        Ok(tail)
    }

    fn gen_stmt(&mut self, statement: &HirStmt) -> Result<(), String> {
        self.current_span = statement.span;
        match &statement.kind {
            HirStmtKind::Let { slot, ty, init, .. } => {
                let llvm_ty = layout::llvm_ty(self.backend.program, ty, &self.subst)?;
                let addr = self.local_ptr(*slot, ty)?;
                self.locals.insert(*slot, addr.clone());
                self.local_types.insert(*slot, ty.clone());
                if let Some(init) = init {
                    let value = self.gen_expr(init)?;
                    self.emit(&format!("store {llvm_ty} {}, ptr {addr}", value.repr));
                }
                self.root_gc_local(*slot, ty, &addr, false)?;
                Ok(())
            }
            HirStmtKind::Expr(expr) => {
                let _ = self.gen_expr(expr)?;
                Ok(())
            }
            HirStmtKind::Return(expr) => self.gen_return_expr(expr.as_ref()),
            HirStmtKind::Break => {
                let Some((break_label, _)) = self.loop_stack.last().cloned() else {
                    return Err("`break` outside loop".into());
                };
                self.br(&break_label);
                Ok(())
            }
            HirStmtKind::Continue => {
                let Some((_, continue_label)) = self.loop_stack.last().cloned() else {
                    return Err("`continue` outside loop".into());
                };
                self.br(&continue_label);
                Ok(())
            }
            HirStmtKind::While { condition, body } => {
                let head = self.new_label("while.head");
                let body_label = self.new_label("while.body");
                let exit = self.new_label("while.exit");
                self.br(&head);
                self.label(&head);
                let value = self.gen_expr(condition)?;
                let cond = self.to_i1(&value)?;
                self.cond_br(&cond, &body_label, &exit);
                self.label(&body_label);
                self.loop_stack.push((exit.clone(), head.clone()));
                let _ = self.gen_block(body)?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.br(&head);
                }
                self.label(&exit);
                Ok(())
            }
            HirStmtKind::Loop { body } => {
                let head = self.new_label("loop.head");
                let body_label = self.new_label("loop.body");
                let exit = self.new_label("loop.exit");
                self.br(&head);
                self.label(&head);
                self.br(&body_label);
                self.label(&body_label);
                self.loop_stack.push((exit.clone(), head.clone()));
                let _ = self.gen_block(body)?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.br(&head);
                }
                self.label(&exit);
                Ok(())
            }
            HirStmtKind::For {
                slot,
                mutable: _,
                element_ty,
                iter,
                kind,
                body,
                ..
            } => self.gen_for(statement.span.start, *slot, element_ty, iter, *kind, body),
        }
    }

    fn for_slot(&mut self, key: usize, field: &str, llvm_ty: &str) -> Result<String, String> {
        let index = self
            .async_frame
            .as_ref()
            .and_then(|frame| frame.for_indices.get(&key))
            .and_then(|info| info.slots.get(field))
            .copied();
        if let Some(index) = index {
            Ok(self.frame_field_ptr(index))
        } else if self.async_frame.is_some() {
            Err(format!(
                "async for loop `{key}` has no `{field}` frame slot"
            ))
        } else {
            Ok(self.alloca(llvm_ty))
        }
    }

    fn gen_for(
        &mut self,
        key: usize,
        slot: LocalId,
        element_ty: &Ty,
        iter: &HirExpr,
        kind: ForKind,
        body: &HirBlock,
    ) -> Result<(), String> {
        match kind {
            ForKind::Range { inclusive } => {
                let (start, end) = match &iter.kind {
                    HirExprKind::Range { start, end, .. } => (start.as_deref(), end.as_deref()),
                    _ => (None, None),
                };
                let element = match &iter.ty {
                    Ty::Range(element) => (**element).clone(),
                    _ => element_ty.clone(),
                };
                let llvm_ty = layout::llvm_ty(self.backend.program, &element, &self.subst)?;
                let index_slot = self.for_slot(key, "index", &llvm_ty)?;
                let end_slot = self.for_slot(key, "end", &llvm_ty)?;
                let var_slot = self.local_ptr(slot, &element)?;
                self.locals.insert(slot, var_slot.clone());
                self.local_types.insert(slot, element.clone());
                // Evaluate and store start before evaluating end: either side
                // may suspend, and the start value must live in the frame.
                let start_val = match start {
                    Some(start) => self.gen_expr(start)?,
                    None => Value {
                        repr: int_constant(0, &element)?,
                        ty: element.clone(),
                    },
                };
                self.emit(&format!(
                    "store {llvm_ty} {}, ptr {index_slot}",
                    start_val.repr
                ));
                let end_val = match end {
                    Some(end) => self.gen_expr(end)?,
                    None => Value {
                        repr: int_constant(i64::MAX as u128, &element)?,
                        ty: element.clone(),
                    },
                };
                self.emit(&format!("store {llvm_ty} {}, ptr {end_slot}", end_val.repr));
                let head = self.new_label("for.head");
                let body_label = self.new_label("for.body");
                let step = self.new_label("for.step");
                let exit = self.new_label("for.exit");
                self.br(&head);
                self.label(&head);
                let index = self.load_slot(&llvm_ty, &index_slot);
                let end = self.load_slot(&llvm_ty, &end_slot);
                let cmp = self.temp();
                let predicate = if element.is_signed() {
                    if inclusive {
                        "sle"
                    } else {
                        "slt"
                    }
                } else {
                    if inclusive {
                        "ule"
                    } else {
                        "ult"
                    }
                };
                self.emit(&format!(
                    "{cmp} = icmp {predicate} {llvm_ty} {index}, {end}"
                ));
                self.cond_br(&cmp, &body_label, &exit);
                self.label(&body_label);
                self.emit(&format!("store {llvm_ty} {index}, ptr {var_slot}"));
                self.loop_stack.push((exit.clone(), step.clone()));
                let _ = self.gen_block(body)?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.br(&step);
                }
                self.label(&step);
                let index = self.load_slot(&llvm_ty, &index_slot);
                let next = self.temp();
                let one = int_constant(1, &element)?;
                self.emit(&format!("{next} = add {llvm_ty} {index}, {one}"));
                self.emit(&format!("store {llvm_ty} {next}, ptr {index_slot}"));
                self.br(&head);
                self.label(&exit);
                Ok(())
            }
            ForKind::Array | ForKind::Slice | ForKind::String => {
                let value = self.gen_expr(iter)?;
                let element = element_ty.clone();
                let element_llvm = if kind == ForKind::String {
                    "i8".to_string()
                } else {
                    layout::llvm_ty(self.backend.program, &element, &self.subst)?
                };
                let head = self.new_label("for.head");
                let body_label = self.new_label("for.body");
                let step = self.new_label("for.step");
                let exit = self.new_label("for.exit");
                let pointer_slot = self.for_slot(key, "pointer", "ptr")?;
                let index_slot = self.for_slot(key, "index", "i64")?;
                let len_slot = match kind {
                    ForKind::Array => None,
                    _ => Some(self.for_slot(key, "len", "i64")?),
                };
                let bounds = match kind {
                    ForKind::Array => match &value.ty {
                        Ty::Array(_, ArraySize::Const(n)) => Some(*n),
                        _ => Some(0),
                    },
                    _ => None,
                };
                match kind {
                    ForKind::Array => {
                        let array_llvm =
                            layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                        let array_slot = self.for_slot(key, "value", &array_llvm)?;
                        self.emit(&format!(
                            "store {array_llvm} {}, ptr {array_slot}",
                            value.repr
                        ));
                        let ptr = self.temp();
                        self.emit(&format!(
                            "{ptr} = getelementptr inbounds {array_llvm}, ptr {array_slot}, i64 0, i64 0"
                        ));
                        self.emit(&format!("store ptr {ptr}, ptr {pointer_slot}"));
                    }
                    ForKind::Slice | ForKind::String => {
                        let slice_ty =
                            layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                        let ptr = self.temp();
                        let len = self.temp();
                        self.emit(&format!(
                            "{ptr} = extractvalue {slice_ty} {}, 0",
                            value.repr
                        ));
                        self.emit(&format!(
                            "{len} = extractvalue {slice_ty} {}, 1",
                            value.repr
                        ));
                        self.emit(&format!("store ptr {ptr}, ptr {pointer_slot}"));
                        if let Some(len_slot) = &len_slot {
                            self.emit(&format!("store i64 {len}, ptr {len_slot}"));
                        }
                    }
                    _ => unreachable!(),
                }
                let var_slot = self.local_ptr(slot, &element)?;
                self.locals.insert(slot, var_slot.clone());
                self.local_types.insert(slot, element.clone());
                self.emit(&format!("store i64 0, ptr {index_slot}"));
                self.br(&head);
                self.label(&head);
                let index = self.load_slot("i64", &index_slot);
                let bound = match &len_slot {
                    Some(len_slot) => self.load_slot("i64", len_slot.as_str()),
                    None => bounds.unwrap_or(0).to_string(),
                };
                let cmp = self.temp();
                self.emit(&format!("{cmp} = icmp ult i64 {index}, {bound}"));
                self.cond_br(&cmp, &body_label, &exit);
                self.label(&body_label);
                let base = self.load_slot("ptr", &pointer_slot);
                let element_ptr = self.temp();
                self.emit(&format!(
                    "{element_ptr} = getelementptr inbounds {element_llvm}, ptr {base}, i64 {index}"
                ));
                let loaded = self.temp();
                self.emit(&format!(
                    "{loaded} = load {element_llvm}, ptr {element_ptr}"
                ));
                if kind == ForKind::String {
                    let extended = self.temp();
                    self.emit(&format!("{extended} = zext i8 {loaded} to i32"));
                    self.emit(&format!("store i32 {extended}, ptr {var_slot}"));
                } else {
                    if kind == ForKind::Array && self.needs_drop(&element) {
                        self.drop_value(&element, &var_slot)?;
                    }
                    self.emit(&format!("store {element_llvm} {loaded}, ptr {var_slot}"));
                    if kind == ForKind::Array && self.needs_drop(&element) {
                        self.emit(&format!(
                            "store {element_llvm} zeroinitializer, ptr {element_ptr}"
                        ));
                    }
                }
                self.loop_stack.push((exit.clone(), step.clone()));
                let _ = self.gen_block(body)?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.br(&step);
                }
                self.label(&step);
                let index = self.load_slot("i64", &index_slot);
                let next = self.temp();
                self.emit(&format!("{next} = add i64 {index}, 1"));
                self.emit(&format!("store i64 {next}, ptr {index_slot}"));
                self.br(&head);
                self.label(&exit);
                Ok(())
            }
        }
    }

    fn load_slot(&mut self, ty: &str, slot: &str) -> String {
        let name = self.temp();
        self.emit(&format!("{name} = load {ty}, ptr {slot}"));
        name
    }

    // ------------------------------------------------------------------
    // expressions

    fn gen_expr(&mut self, expr: &HirExpr) -> Result<Value, String> {
        self.current_span = expr.span;
        match &expr.kind {
            HirExprKind::Int { value } => Ok(Value {
                repr: int_constant(*value, &expr.ty)?,
                ty: expr.ty.clone(),
            }),
            HirExprKind::Float { value } => Ok(Value {
                repr: float_constant(*value, &expr.ty)?,
                ty: expr.ty.clone(),
            }),
            HirExprKind::Bool(value) => Ok(Value {
                repr: if *value { "1".into() } else { "0".into() },
                ty: Ty::Bool,
            }),
            HirExprKind::Char(value) => Ok(Value {
                repr: format!("{}", *value as u32),
                ty: Ty::Char,
            }),
            HirExprKind::Str(value) => {
                let repr = self.string_value_emit(value)?;
                Ok(Value {
                    repr,
                    ty: Ty::String,
                })
            }
            HirExprKind::Unit => Ok(Value::void()),
            HirExprKind::SizeOf(ty) => {
                let layout = layout::layout(self.backend.program, ty, &self.subst, 0)?;
                Ok(Value {
                    repr: layout.size.to_string(),
                    ty: Ty::Usize,
                })
            }
            HirExprKind::Array(values) => self.gen_array(values, &expr.ty),
            HirExprKind::Local(slot) => {
                if self.erased.is_some() && matches!(expr.ty, Ty::Param(_)) {
                    return Err(
                        "a type-erased value must be borrowed, returned unchanged, or passed to a trait method"
                            .into(),
                    );
                }
                let addr = self
                    .locals
                    .get(slot)
                    .cloned()
                    .ok_or_else(|| format!("unknown local {slot}"))?;
                let value = self.load_value(&expr.ty, &addr)?;
                if self.needs_drop(&expr.ty) {
                    let llvm_ty = layout::llvm_ty(self.backend.program, &expr.ty, &self.subst)?;
                    self.emit(&format!("store {llvm_ty} zeroinitializer, ptr {addr}"));
                }
                Ok(value)
            }
            HirExprKind::Const(id) => self.gen_const(id, &expr.ty),
            HirExprKind::Field { base, index, .. } => {
                if let Some(value) = self.resilient_field_call(base, *index, expr)? {
                    return Ok(value);
                }
                let addr = self.gen_place_addr(expr)?;
                let value = self.load_value(&expr.ty, &addr)?;
                if self.needs_drop(&expr.ty) {
                    let llvm_ty = layout::llvm_ty(self.backend.program, &expr.ty, &self.subst)?;
                    self.emit(&format!("store {llvm_ty} zeroinitializer, ptr {addr}"));
                }
                Ok(value)
            }
            HirExprKind::Index { .. } | HirExprKind::Deref(_) => {
                let addr = self.gen_place_addr(expr)?;
                let value = self.load_value(&expr.ty, &addr)?;
                if self.needs_drop(&expr.ty) {
                    let llvm_ty = layout::llvm_ty(self.backend.program, &expr.ty, &self.subst)?;
                    self.emit(&format!("store {llvm_ty} zeroinitializer, ptr {addr}"));
                }
                Ok(value)
            }
            HirExprKind::Unary { op, expr: inner } => match op {
                UnaryOp::Neg => {
                    let value = self.gen_expr(inner)?;
                    let result = self.temp();
                    let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                    if value.ty.is_float() {
                        self.emit(&format!("{result} = fneg {ty} {}", value.repr));
                    } else {
                        self.emit(&format!("{result} = sub {ty} 0, {}", value.repr));
                    }
                    Ok(Value {
                        repr: result,
                        ty: value.ty,
                    })
                }
                UnaryOp::Not => {
                    let value = self.gen_expr(inner)?;
                    let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                    let result = self.temp();
                    if matches!(value.ty, Ty::Bool) {
                        self.emit(&format!("{result} = xor i8 {}, 1", value.repr));
                    } else {
                        self.emit(&format!("{result} = xor {ty} {}, -1", value.repr));
                    }
                    Ok(Value {
                        repr: result,
                        ty: value.ty,
                    })
                }
                UnaryOp::BitNot => {
                    let value = self.gen_expr(inner)?;
                    let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                    let result = self.temp();
                    self.emit(&format!("{result} = xor {ty} {}, -1", value.repr));
                    Ok(Value {
                        repr: result,
                        ty: value.ty,
                    })
                }
                UnaryOp::Deref => {
                    let pointer = self.gen_expr(inner)?;
                    self.load_value(&expr.ty, &pointer.repr)
                }
                UnaryOp::Ref | UnaryOp::RefMut => {
                    let addr = self.gen_place_addr(inner)?;
                    Ok(Value {
                        repr: addr,
                        ty: expr.ty.clone(),
                    })
                }
            },
            HirExprKind::Binary { op, lhs, rhs } => self.gen_binary(*op, lhs, rhs, &expr.ty),
            HirExprKind::Assign { target, op, value } => {
                self.gen_assign(target, *op, value)?;
                Ok(Value::void())
            }
            HirExprKind::Call { target, args } => self.gen_call(target, args, &expr.ty),
            HirExprKind::Cast { expr: inner } => self.gen_cast(inner, &expr.ty),
            HirExprKind::StructLit { struct_id, fields } => {
                self.gen_struct_lit(struct_id, fields, &expr.ty)
            }
            HirExprKind::EnumCtor {
                enum_id,
                variant,
                fields,
            } => self.gen_enum_ctor(enum_id, *variant, fields, &expr.ty),
            HirExprKind::If {
                condition,
                then_block,
                else_branch,
            } => self.gen_if(condition, then_block, else_branch.as_deref(), &expr.ty),
            HirExprKind::Match { scrutinee, arms } => self.gen_match(scrutinee, arms, &expr.ty),
            HirExprKind::Block(block) => {
                let value = self.gen_block(block)?;
                Ok(value.unwrap_or_else(Value::void))
            }
            HirExprKind::Borrow { expr: inner, .. } => {
                let addr = self.gen_place_addr(inner)?;
                Ok(Value {
                    repr: addr,
                    ty: expr.ty.clone(),
                })
            }
            HirExprKind::Await(inner) => {
                if self.async_frame.is_none() {
                    return Err("await outside an async state machine".into());
                }
                self.gen_async_await(inner, &expr.ty)
            }
            HirExprKind::Old(inner) => {
                let key = inner.span.start;
                let slot = self
                    .old_values
                    .get(&key)
                    .cloned()
                    .ok_or_else(|| "internal error: old value was not captured".to_string())?;
                self.load_value(&expr.ty, &slot)
            }
            HirExprKind::Unsafe(block) => {
                let value = self.gen_block(block)?;
                Ok(value.unwrap_or_else(Value::void))
            }
            HirExprKind::Closure { function, captures } => {
                self.gen_closure(function, captures, &expr.ty)
            }
            HirExprKind::FnRef {
                function,
                type_args,
                const_args,
            } => {
                let symbol = self
                    .backend
                    .ensure_function(function, type_args, const_args)?;
                Ok(Value {
                    repr: format!("@{symbol}"),
                    ty: expr.ty.clone(),
                })
            }
            HirExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let element = match &expr.ty {
                    Ty::Range(element) => (**element).clone(),
                    _ => Ty::I64,
                };
                let element_ty = layout::llvm_ty(self.backend.program, &element, &self.subst)?;
                let range_ty = layout::llvm_ty(self.backend.program, &expr.ty, &self.subst)?;
                let start = match start {
                    Some(start) => self.gen_expr(start)?,
                    None => Value {
                        repr: int_constant(0, &element)?,
                        ty: element.clone(),
                    },
                };
                let end = match end {
                    Some(end) => self.gen_expr(end)?,
                    None => Value {
                        repr: int_constant(0, &element)?,
                        ty: element.clone(),
                    },
                };
                let first = self.temp();
                let second = self.temp();
                let third = self.temp();
                self.emit(&format!(
                    "{first} = insertvalue {range_ty} undef, {element_ty} {}, 0",
                    start.repr
                ));
                self.emit(&format!(
                    "{second} = insertvalue {range_ty} {first}, {element_ty} {}, 1",
                    end.repr
                ));
                self.emit(&format!(
                    "{third} = insertvalue {range_ty} {second}, i8 {}, 2",
                    if *inclusive { 1 } else { 0 }
                ));
                Ok(Value {
                    repr: third,
                    ty: expr.ty.clone(),
                })
            }
        }
    }

    fn needs_drop(&self, ty: &Ty) -> bool {
        ty_needs_drop(self.backend.program, ty, &self.subst)
    }

    fn drop_erased_params(&mut self) -> Result<(), String> {
        let Some(info) = self.erased.clone() else {
            return Ok(());
        };
        let fields = erased_dictionary_fields(self.backend.program, &self.function);
        for (index, field) in fields.iter().enumerate() {
            let ErasedDictionaryField::ValueDrop { param } = field else {
                continue;
            };
            let Some(parameter) = self.function.params.get(*param) else {
                continue;
            };
            let param_slot = parameter.slot;
            if self.moved_locals.contains(&param_slot) {
                continue;
            }
            let Some(addr) = self.locals.get(&param_slot).cloned() else {
                continue;
            };
            let slot = self.temp();
            self.emit(&format!(
                "{slot} = getelementptr inbounds {}, ptr %dict, i32 0, i32 {index}",
                info.dict_ty
            ));
            let function = self.temp();
            self.emit(&format!("{function} = load ptr, ptr {slot}"));
            let done = self.new_label("drop.param.done");
            let call = self.new_label("drop.param");
            let present = self.temp();
            self.emit(&format!("{present} = icmp ne ptr {function}, null"));
            self.cond_br(&present, &call, &done);
            self.label(&call);
            self.emit(&format!("call void {function}(ptr {addr})"));
            self.br(&done);
            self.label(&done);
            self.moved_locals.insert(param_slot);
        }
        Ok(())
    }

    fn drop_value(&mut self, ty: &Ty, addr: &str) -> Result<(), String> {
        if !self.needs_drop(ty) {
            return Ok(());
        }
        if ty.contains_param() {
            // Generic parameters and aggregates containing them are dropped
            // through the erased function's dictionary ValueDrop entries.
            return Ok(());
        }
        if let Some(symbol) = self.backend.ensure_drop_symbol(ty)? {
            self.emit(&format!("call void @{symbol}(ptr {addr})"));
        }
        Ok(())
    }
    fn drop_all_locals(&mut self) -> Result<(), String> {
        let captures = self
            .function
            .captures
            .iter()
            .map(|capture| capture.slot)
            .collect::<BTreeSet<_>>();
        let mut locals = self
            .local_types
            .iter()
            .map(|(slot, ty)| (*slot, ty.clone()))
            .collect::<Vec<_>>();
        locals.sort_by_key(|(slot, _)| std::cmp::Reverse(*slot));
        for (slot, ty) in locals {
            if captures.contains(&slot)
                || self.moved_locals.contains(&slot)
                || !self.needs_drop(&ty)
            {
                continue;
            }
            let Some(addr) = self.locals.get(&slot).cloned() else {
                continue;
            };
            if self.ret_slot.as_deref() == Some(addr.as_str()) {
                continue;
            }
            self.drop_value(&ty, &addr)?;
        }
        let mut old_values = self
            .old_types
            .iter()
            .filter_map(|(key, ty)| {
                self.old_values
                    .get(key)
                    .cloned()
                    .map(|addr| (addr, ty.clone()))
            })
            .collect::<Vec<_>>();
        old_values.sort_by(|a, b| b.0.cmp(&a.0));
        for (addr, ty) in old_values {
            if self.needs_drop(&ty) {
                self.drop_value(&ty, &addr)?;
            }
        }
        Ok(())
    }

    fn gen_expr_no_move(&mut self, expr: &HirExpr) -> Result<Value, String> {
        match &expr.kind {
            HirExprKind::Local(slot) => {
                let addr = self
                    .locals
                    .get(slot)
                    .cloned()
                    .ok_or_else(|| format!("unknown local {slot}"))?;
                self.load_value(&expr.ty, &addr)
            }
            HirExprKind::Field { base, index, .. } => {
                if let Some(value) = self.resilient_field_call(base, *index, expr)? {
                    return Ok(value);
                }
                let addr = self.gen_place_addr(expr)?;
                self.load_value(&expr.ty, &addr)
            }
            HirExprKind::Index { .. } | HirExprKind::Deref(_) => {
                let addr = self.gen_place_addr(expr)?;
                self.load_value(&expr.ty, &addr)
            }
            _ => self.gen_expr(expr),
        }
    }

    fn load_value(&mut self, ty: &Ty, addr: &str) -> Result<Value, String> {
        if matches!(ty, Ty::Void) {
            return Ok(Value::void());
        }
        let llvm_ty = layout::llvm_ty(self.backend.program, ty, &self.subst)?;
        let name = self.temp();
        self.emit(&format!("{name} = load {llvm_ty}, ptr {addr}"));
        Ok(Value {
            repr: name,
            ty: ty.clone(),
        })
    }

    fn gen_place_addr(&mut self, expr: &HirExpr) -> Result<String, String> {
        match &expr.kind {
            HirExprKind::Local(slot) => self
                .locals
                .get(slot)
                .cloned()
                .ok_or_else(|| format!("unknown local {slot}")),
            HirExprKind::Field { base, index, .. } => {
                let base_addr = self.materialize_addr(base)?;
                let resolved = self.resolve_ty(&base.ty);
                if let Ty::Struct(path) = &resolved {
                    if let Some(structure) = self
                        .backend
                        .program
                        .structs
                        .get(&format!("{}::{}", path.module, path.name))
                    {
                        if structure.explicit_resilient
                            && !self
                                .backend
                                .local_module
                                .as_deref()
                                .map(|module| module == structure.module)
                                .unwrap_or(false)
                        {
                            let Some(field) = structure.fields.get(*index) else {
                                return Err("unknown resilient field".into());
                            };
                            let symbol = resilient_ref_symbol(
                                &structure.module,
                                &structure.name,
                                &field.name,
                                &path.args,
                            );
                            self.backend
                                .declarations
                                .insert(format!("declare ptr @{symbol}(ptr)"));
                            let name = self.temp();
                            self.emit(&format!("{name} = call ptr @{symbol}(ptr {base_addr})"));
                            return Ok(name);
                        }
                    }
                }
                let base_ty = layout::llvm_ty(self.backend.program, &base.ty, &self.subst)?;
                let name = self.temp();
                self.emit(&format!(
                    "{name} = getelementptr inbounds {base_ty}, ptr {base_addr}, i32 0, i32 {index}"
                ));
                Ok(name)
            }
            HirExprKind::Index { base, index } => {
                let index_value = self.gen_expr(index)?;
                let index = self.coerce_to_i64(&index_value)?;
                let base_ty = self.resolve_ty(&base.ty);
                match &base_ty {
                    Ty::Array(element, size) => {
                        let base_addr = self.materialize_addr(base)?;
                        let array_ty =
                            layout::llvm_ty(self.backend.program, &base_ty, &self.subst)?;
                        let element_ty =
                            layout::llvm_ty(self.backend.program, element, &self.subst)?;
                        let len = match size {
                            ArraySize::Const(value) => *value,
                            _ => 0,
                        };
                        self.emit_bounds_check(&index, &format!("{len}"))?;
                        let name = self.temp();
                        self.emit(&format!(
                            "{name} = getelementptr inbounds {array_ty}, ptr {base_addr}, i64 0, i64 {index}"
                        ));
                        let _ = element_ty;
                        Ok(name)
                    }
                    Ty::Slice(_) | Ty::String => {
                        let value = self.gen_expr(base)?;
                        let slice_ty =
                            layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                        let ptr = self.temp();
                        let len = self.temp();
                        self.emit(&format!(
                            "{ptr} = extractvalue {slice_ty} {}, 0",
                            value.repr
                        ));
                        self.emit(&format!(
                            "{len} = extractvalue {slice_ty} {}, 1",
                            value.repr
                        ));
                        self.emit_bounds_check(&index, &len)?;
                        let element_ty = match &base_ty {
                            Ty::String => "i8".to_string(),
                            Ty::Slice(element) => {
                                layout::llvm_ty(self.backend.program, element, &self.subst)?
                            }
                            _ => unreachable!(),
                        };
                        let name = self.temp();
                        self.emit(&format!(
                            "{name} = getelementptr inbounds {element_ty}, ptr {ptr}, i64 {index}"
                        ));
                        Ok(name)
                    }
                    other => Err(format!("cannot index `{other}`")),
                }
            }
            HirExprKind::Deref(inner) => {
                let value = self.gen_expr(inner)?;
                Ok(value.repr)
            }
            _ => {
                let value = self.gen_expr(expr)?;
                let llvm_ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                let slot = self.alloca(&llvm_ty);
                self.emit(&format!("store {llvm_ty} {}, ptr {slot}", value.repr));
                Ok(slot)
            }
        }
    }

    fn materialize_addr(&mut self, expr: &HirExpr) -> Result<String, String> {
        if expr.is_place() {
            self.gen_place_addr(expr)
        } else {
            let value = self.gen_expr(expr)?;
            let llvm_ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
            let slot = self.alloca(&llvm_ty);
            self.emit(&format!("store {llvm_ty} {}, ptr {slot}", value.repr));
            Ok(slot)
        }
    }

    fn emit_bounds_check(&mut self, index: &str, len: &str) -> Result<(), String> {
        let ok = self.temp();
        self.emit(&format!("{ok} = icmp ult i64 {index}, {len}"));
        let pass = self.new_label("bounds.ok");
        let fail = self.new_label("bounds.fail");
        self.cond_br(&ok, &pass, &fail);
        self.label(&fail);
        self.call_panic_runtime("saq_bounds_fail", "index out of bounds")?;
        self.label(&pass);
        Ok(())
    }

    fn resilient_field_call(
        &mut self,
        base: &HirExpr,
        index: usize,
        expr: &HirExpr,
    ) -> Result<Option<Value>, String> {
        let base_ty = self.resolve_ty(&base.ty);
        let Ty::Struct(path) = &base_ty else {
            return Ok(None);
        };
        let Some(structure) = self
            .backend
            .program
            .structs
            .get(&format!("{}::{}", path.module, path.name))
        else {
            return Ok(None);
        };
        if !structure.explicit_resilient
            || self
                .backend
                .local_module
                .as_deref()
                .map(|module| module == structure.module)
                .unwrap_or(false)
        {
            return Ok(None);
        }
        let Some(field) = structure.fields.get(index) else {
            return Ok(None);
        };
        let args = path.args.clone();
        if !structure.generics.is_empty() && !structure.accessor_monomorphizations.is_empty() {
            let suffix = instantiation_suffix(&args, &[]);
            if !structure
                .accessor_monomorphizations
                .iter()
                .any(|available| available == &suffix)
            {
                return Err(format!(
                    "binary generic resilient struct `{}` does not export accessor for `{suffix}`",
                    structure.name
                ));
            }
        }
        let symbol =
            resilient_accessor_symbol(&structure.module, &structure.name, &field.name, &args);
        let llvm_ty = layout::llvm_ty(self.backend.program, &expr.ty, &self.subst)?;
        self.backend
            .declarations
            .insert(format!("declare {llvm_ty} @{symbol}(ptr)"));
        let address = self.gen_place_addr(base)?;
        let result = self.temp();
        self.emit(&format!(
            "{result} = call {llvm_ty} @{symbol}(ptr {address})"
        ));
        Ok(Some(Value {
            repr: result,
            ty: expr.ty.clone(),
        }))
    }

    fn resilient_field_set(
        &mut self,
        base: &HirPlace,
        index: usize,
        op: saq_ast::AssignOp,
        value: &HirExpr,
    ) -> Result<bool, String> {
        if op != saq_ast::AssignOp::Assign {
            return Ok(false);
        }
        let base_ty = self.resolve_ty(&self.place_ty(base)?);
        let Ty::Struct(path) = &base_ty else {
            return Ok(false);
        };
        let Some(structure) = self
            .backend
            .program
            .structs
            .get(&format!("{}::{}", path.module, path.name))
        else {
            return Ok(false);
        };
        if !structure.explicit_resilient
            || self
                .backend
                .local_module
                .as_deref()
                .map(|module| module == structure.module)
                .unwrap_or(false)
        {
            return Ok(false);
        }
        let Some(field) = structure.fields.get(index) else {
            return Ok(false);
        };
        let args = path.args.clone();
        if !structure.generics.is_empty() && !structure.accessor_monomorphizations.is_empty() {
            let suffix = instantiation_suffix(&args, &[]);
            if !structure
                .accessor_monomorphizations
                .iter()
                .any(|available| available == &suffix)
            {
                return Err(format!(
                    "binary generic resilient struct `{}` does not export accessor for `{suffix}`",
                    structure.name
                ));
            }
        }
        let mut struct_subst = Subst::default();
        for (generic, arg) in structure.generics.iter().zip(&args) {
            if matches!(
                generic.kind,
                GenericKind::Type | GenericKind::Constructor(_)
            ) {
                struct_subst.types.insert(generic.name.clone(), arg.clone());
            }
        }
        let field_ty = layout::llvm_ty(
            self.backend.program,
            &field.ty.substitute(&struct_subst),
            &self.subst,
        )?;
        let setter =
            resilient_setter_symbol(&structure.module, &structure.name, &field.name, &args);
        self.backend
            .declarations
            .insert(format!("declare void @{setter}(ptr, {field_ty})"));
        let address = self.gen_place_addr_place(base)?;
        let value = self.gen_expr(value)?;
        self.emit(&format!(
            "call void @{setter}(ptr {address}, {field_ty} {})",
            value.repr
        ));
        Ok(true)
    }

    fn resolve_ty(&self, ty: &Ty) -> Ty {
        ty.substitute(&self.subst)
    }

    fn gen_array(&mut self, values: &[HirExpr], ty: &Ty) -> Result<Value, String> {
        let array_ty = layout::llvm_ty(self.backend.program, ty, &self.subst)?;
        let slot = self.alloca(&array_ty);
        let element = match ty {
            Ty::Array(element, _) => (**element).clone(),
            _ => Ty::Error,
        };
        let element_ty = layout::llvm_ty(self.backend.program, &element, &self.subst)?;
        for (index, value) in values.iter().enumerate() {
            let value = self.gen_expr(value)?;
            let ptr = self.temp();
            self.emit(&format!(
                "{ptr} = getelementptr inbounds {array_ty}, ptr {slot}, i64 0, i64 {index}"
            ));
            self.emit(&format!("store {element_ty} {}, ptr {ptr}", value.repr));
        }
        self.load_value(ty, &slot)
    }

    fn gen_const(&mut self, id: &ConstId, ty: &Ty) -> Result<Value, String> {
        let constant = self
            .backend
            .program
            .consts
            .get(id)
            .ok_or_else(|| format!("unknown constant `{id}`"))?;
        self.const_value(&constant.value, ty)
    }

    fn const_value(&mut self, value: &ConstValue, ty: &Ty) -> Result<Value, String> {
        match value {
            ConstValue::Int(value) => Ok(Value {
                repr: int_constant(*value as u128, ty)?,
                ty: ty.clone(),
            }),
            ConstValue::UInt(value) => Ok(Value {
                repr: int_constant(*value, ty)?,
                ty: ty.clone(),
            }),
            ConstValue::Float(value) => Ok(Value {
                repr: float_constant(*value, ty)?,
                ty: ty.clone(),
            }),
            ConstValue::Bool(value) => Ok(Value {
                repr: if *value { "1".into() } else { "0".into() },
                ty: Ty::Bool,
            }),
            ConstValue::Char(value) => Ok(Value {
                repr: format!("{}", *value as u32),
                ty: Ty::Char,
            }),
            ConstValue::Str(value) => {
                let repr = self.string_value_emit(value)?;
                Ok(Value {
                    repr,
                    ty: Ty::String,
                })
            }
            ConstValue::Unit => Ok(Value::void()),
            ConstValue::Array(values) => {
                let array_ty = layout::llvm_ty(self.backend.program, ty, &self.subst)?;
                let slot = self.alloca(&array_ty);
                let element = match ty {
                    Ty::Array(element, _) => (**element).clone(),
                    _ => Ty::Error,
                };
                let element_ty = layout::llvm_ty(self.backend.program, &element, &self.subst)?;
                for (index, value) in values.iter().enumerate() {
                    let value = self.const_value(value, &element)?;
                    let ptr = self.temp();
                    self.emit(&format!(
                        "{ptr} = getelementptr inbounds {array_ty}, ptr {slot}, i64 0, i64 {index}"
                    ));
                    self.emit(&format!("store {element_ty} {}, ptr {ptr}", value.repr));
                }
                self.load_value(ty, &slot)
            }
        }
    }

    fn gen_struct_lit(
        &mut self,
        struct_id: &str,
        fields: &[HirExpr],
        ty: &Ty,
    ) -> Result<Value, String> {
        let struct_ty = layout::llvm_ty(self.backend.program, ty, &self.subst)?;
        let slot = self.alloca(&struct_ty);
        for (index, field) in fields.iter().enumerate() {
            let value = self.gen_expr(field)?;
            let field_ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
            let ptr = self.temp();
            if struct_ty == "[0 x i8]" {
                continue;
            }
            self.emit(&format!(
                "{ptr} = getelementptr inbounds {struct_ty}, ptr {slot}, i32 0, i32 {index}"
            ));
            self.emit(&format!("store {field_ty} {}, ptr {ptr}", value.repr));
        }
        if let Ty::Struct(path) = ty {
            if let Some(invariant) = self.backend.ensure_invariant(struct_id, &path.args)? {
                let ok = self.temp();
                self.emit(&format!("{ok} = call i8 @{invariant}(ptr {slot})"));
                let cond = self.temp();
                self.emit(&format!("{cond} = trunc i8 {ok} to i1"));
                let pass = self.new_label("inv.ok");
                let fail = self.new_label("inv.fail");
                self.cond_br(&cond, &pass, &fail);
                self.label(&fail);
                self.call_panic_runtime("saq_contract_fail", "struct invariant violated")?;
                self.label(&pass);
            }
        }
        self.load_value(ty, &slot)
    }

    fn gen_enum_ctor(
        &mut self,
        enum_id: &str,
        variant: usize,
        fields: &[HirExpr],
        ty: &Ty,
    ) -> Result<Value, String> {
        let enum_ty = layout::llvm_ty(self.backend.program, ty, &self.subst)?;
        let slot = self.alloca(&enum_ty);
        let tag_ptr = self.temp();
        self.emit(&format!(
            "{tag_ptr} = getelementptr inbounds {enum_ty}, ptr {slot}, i32 0, i32 0"
        ));
        self.emit(&format!("store i32 {variant}, ptr {tag_ptr}"));
        if !fields.is_empty() {
            let Ty::Enum(path) = ty else {
                return Err("enum constructor has a non-enum type".into());
            };
            let enumeration = self
                .backend
                .program
                .enums
                .get(enum_id)
                .ok_or_else(|| format!("unknown enum `{enum_id}`"))?;
            let (enum_layout, _) =
                layout::enum_layout(self.backend.program, enumeration, &path.args, 0)?;
            let variant_ty =
                layout::variant_llvm_ty(self.backend.program, enumeration, variant, &path.args)?;
            let payload = self.temp();
            self.emit(&format!(
                "{payload} = getelementptr inbounds i8, ptr {slot}, i64 {}",
                enum_layout.payload_offset
            ));
            for (index, field) in fields.iter().enumerate() {
                let value = self.gen_expr(field)?;
                let field_ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                let ptr = self.temp();
                self.emit(&format!(
                    "{ptr} = getelementptr inbounds {variant_ty}, ptr {payload}, i32 0, i32 {index}"
                ));
                self.emit(&format!("store {field_ty} {}, ptr {ptr}", value.repr));
            }
        }
        self.load_value(ty, &slot)
    }

    fn gen_if(
        &mut self,
        condition: &HirExpr,
        then_block: &HirBlock,
        else_branch: Option<&HirExpr>,
        ty: &Ty,
    ) -> Result<Value, String> {
        let cond = self.gen_expr(condition)?;
        let cond = self.to_i1(&cond)?;
        let then_label = self.new_label("if.then");
        let else_label = self.new_label("if.else");
        let merge = self.new_label("if.merge");
        self.cond_br(&cond, &then_label, &else_label);
        let result_slot = if matches!(ty, Ty::Void | Ty::Never) {
            None
        } else {
            let llvm_ty = layout::llvm_ty(self.backend.program, ty, &self.subst)?;
            Some((self.alloca(&llvm_ty), llvm_ty))
        };
        self.label(&then_label);
        let then_value = self.gen_block(then_block)?;
        if !self.terminated {
            if let (Some(value), Some((slot, llvm_ty))) = (then_value, &result_slot) {
                self.emit(&format!("store {llvm_ty} {}, ptr {slot}", value.repr));
            }
            self.br(&merge);
        }
        self.label(&else_label);
        if let Some(branch) = else_branch {
            let value = self.gen_expr(branch)?;
            if !self.terminated {
                if let Some((slot, llvm_ty)) = &result_slot {
                    self.emit(&format!("store {llvm_ty} {}, ptr {slot}", value.repr));
                }
                self.br(&merge);
            }
        } else if !self.terminated {
            self.br(&merge);
        }
        self.label(&merge);
        match result_slot {
            Some((slot, llvm_ty)) => {
                let name = self.temp();
                self.emit(&format!("{name} = load {llvm_ty}, ptr {slot}"));
                Ok(Value {
                    repr: name,
                    ty: ty.clone(),
                })
            }
            None => Ok(Value::void()),
        }
    }

    fn drop_pattern_bindings(&mut self, pattern: &HirPattern) -> Result<(), String> {
        let mut bindings = Vec::new();
        collect_pattern_bindings(pattern, &mut bindings);
        for (slot, ty) in bindings.into_iter().rev() {
            if !self.needs_drop(&ty) {
                continue;
            }
            if let Some(addr) = self.locals.get(&slot).cloned() {
                self.drop_value(&ty, &addr)?;
            }
        }
        Ok(())
    }

    fn gen_match(
        &mut self,
        scrutinee: &HirExpr,
        arms: &[HirArm],
        ty: &Ty,
    ) -> Result<Value, String> {
        let value = self.gen_expr(scrutinee)?;
        let scrutinee_ty = value.ty.clone();
        let llvm_ty = layout::llvm_ty(self.backend.program, &scrutinee_ty, &self.subst)?;
        let scrutinee_slot = self.alloca(&llvm_ty);
        self.emit(&format!(
            "store {llvm_ty} {}, ptr {scrutinee_slot}",
            value.repr
        ));
        let result_slot = if matches!(ty, Ty::Void | Ty::Never) {
            None
        } else {
            let result_ty = layout::llvm_ty(self.backend.program, ty, &self.subst)?;
            Some((self.alloca(&result_ty), result_ty))
        };
        let merge = self.new_label("match.merge");
        let fail = self.new_label("match.fail");
        for arm in arms {
            let test = self.new_label("match.arm");
            let next = self.new_label("match.next");
            let body = self.new_label("match.body");
            self.br(&test);
            self.label(&test);
            self.gen_pattern(&arm.pattern, &scrutinee_slot, &scrutinee_ty, &next)?;
            if let Some(guard) = &arm.guard {
                let guard_value = self.gen_expr(guard)?;
                let guard_cond = self.to_i1(&guard_value)?;
                self.cond_br(&guard_cond, &body, &next);
            } else {
                self.br(&body);
            }
            self.label(&body);
            let body_value = self.gen_expr(&arm.body)?;
            if !self.terminated {
                if let (Some((slot, result_ty)), false) = (&result_slot, matches!(ty, Ty::Void)) {
                    self.emit(&format!(
                        "store {result_ty} {}, ptr {slot}",
                        body_value.repr
                    ));
                }
                self.drop_pattern_bindings(&arm.pattern)?;
                self.br(&merge);
            }
            self.label(&next);
            self.drop_pattern_bindings(&arm.pattern)?;
        }
        self.br(&fail);
        self.label(&fail);
        self.call_panic_runtime("saq_panic", "non-exhaustive match")?;
        self.label(&merge);
        self.drop_value(&scrutinee_ty, &scrutinee_slot)?;
        match result_slot {
            Some((slot, result_ty)) => {
                let name = self.temp();
                self.emit(&format!("{name} = load {result_ty}, ptr {slot}"));
                Ok(Value {
                    repr: name,
                    ty: ty.clone(),
                })
            }
            None => Ok(Value::void()),
        }
    }

    fn gen_pattern(
        &mut self,
        pattern: &HirPattern,
        value_slot: &str,
        value_ty: &Ty,
        fail: &str,
    ) -> Result<(), String> {
        match &pattern.kind {
            HirPatternKind::Wildcard => Ok(()),
            HirPatternKind::Binding { slot, by_ref, .. } => {
                let llvm_ty = layout::llvm_ty(self.backend.program, value_ty, &self.subst)?;
                let value = self.load_slot(&llvm_ty, value_slot);
                let addr = self.local_ptr(*slot, value_ty)?;
                self.locals.insert(*slot, addr.clone());
                self.local_types.insert(*slot, value_ty.clone());
                self.emit(&format!("store {llvm_ty} {value}, ptr {addr}"));
                if !*by_ref && self.needs_drop(value_ty) {
                    self.emit(&format!(
                        "store {llvm_ty} zeroinitializer, ptr {value_slot}"
                    ));
                }
                Ok(())
            }
            HirPatternKind::Or(alternatives) => {
                if alternatives.iter().any(|pattern| patterns_bind(pattern)) {
                    return Err("or-patterns with bindings are not supported by codegen".into());
                }
                // Evaluate each alternative into a boolean OR.
                let mut any = None::<String>;
                for alternative in alternatives {
                    let ok = self.gen_pattern_test(alternative, value_slot, value_ty, fail)?;
                    any = Some(match any {
                        None => ok,
                        Some(previous) => {
                            let next = self.temp();
                            self.emit(&format!("{next} = or i1 {previous}, {ok}"));
                            next
                        }
                    });
                }
                if let Some(any) = any {
                    let pass = self.new_label("pat.ok");
                    self.cond_br(&any, &pass, fail);
                    self.label(&pass);
                }
                Ok(())
            }
            HirPatternKind::Literal(literal) => {
                let ok = self.literal_test(literal, value_slot, value_ty)?;
                let pass = self.new_label("pat.ok");
                self.cond_br(&ok, &pass, fail);
                self.label(&pass);
                Ok(())
            }
            HirPatternKind::Enum {
                enum_id,
                variant,
                payload,
            } => {
                let Ty::Enum(path) = value_ty else {
                    return Err("enum pattern on a non-enum value".into());
                };
                let enum_ty = layout::llvm_ty(self.backend.program, value_ty, &self.subst)?;
                let tag_ptr = self.temp();
                self.emit(&format!(
                    "{tag_ptr} = getelementptr inbounds {enum_ty}, ptr {value_slot}, i32 0, i32 0"
                ));
                let tag = self.temp();
                self.emit(&format!("{tag} = load i32, ptr {tag_ptr}"));
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp eq i32 {tag}, {variant}"));
                let pass = self.new_label("enum.ok");
                self.cond_br(&ok, &pass, fail);
                self.label(&pass);
                if !payload.is_empty() {
                    let enumeration = self
                        .backend
                        .program
                        .enums
                        .get(enum_id)
                        .ok_or_else(|| format!("unknown enum `{enum_id}`"))?;
                    let (enum_layout, _) =
                        layout::enum_layout(self.backend.program, enumeration, &path.args, 0)?;
                    let variant_ty = layout::variant_llvm_ty(
                        self.backend.program,
                        enumeration,
                        *variant,
                        &path.args,
                    )?;
                    let payload_ptr = self.temp();
                    self.emit(&format!(
                        "{payload_ptr} = getelementptr inbounds i8, ptr {value_slot}, i64 {}",
                        enum_layout.payload_offset
                    ));
                    for (index, pattern) in payload.iter().enumerate() {
                        let field_ty = match &pattern.ty {
                            ty => layout::llvm_ty(self.backend.program, ty, &self.subst)?,
                        };
                        let field_ptr = self.temp();
                        self.emit(&format!(
                            "{field_ptr} = getelementptr inbounds {variant_ty}, ptr {payload_ptr}, i32 0, i32 {index}"
                        ));
                        self.gen_pattern(pattern, &field_ptr, &pattern.ty, fail)?;
                        let _ = field_ty;
                    }
                }
                Ok(())
            }
        }
    }

    fn gen_pattern_test(
        &mut self,
        pattern: &HirPattern,
        value_slot: &str,
        value_ty: &Ty,
        fail: &str,
    ) -> Result<String, String> {
        match &pattern.kind {
            HirPatternKind::Wildcard | HirPatternKind::Binding { .. } => Ok("1".into()),
            HirPatternKind::Literal(literal) => self.literal_test(literal, value_slot, value_ty),
            HirPatternKind::Enum { variant, .. } => {
                let enum_ty = layout::llvm_ty(self.backend.program, value_ty, &self.subst)?;
                let tag_ptr = self.temp();
                self.emit(&format!(
                    "{tag_ptr} = getelementptr inbounds {enum_ty}, ptr {value_slot}, i32 0, i32 0"
                ));
                let tag = self.temp();
                self.emit(&format!("{tag} = load i32, ptr {tag_ptr}"));
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp eq i32 {tag}, {variant}"));
                Ok(ok)
            }
            HirPatternKind::Or(alternatives) => {
                let mut any = None::<String>;
                for alternative in alternatives {
                    let ok = self.gen_pattern_test(alternative, value_slot, value_ty, fail)?;
                    any = Some(match any {
                        None => ok,
                        Some(previous) => {
                            let next = self.temp();
                            self.emit(&format!("{next} = or i1 {previous}, {ok}"));
                            next
                        }
                    });
                }
                let _ = fail;
                Ok(any.unwrap_or_else(|| "1".into()))
            }
        }
    }

    fn literal_test(
        &mut self,
        literal: &saq_ast::LiteralPattern,
        value_slot: &str,
        value_ty: &Ty,
    ) -> Result<String, String> {
        let llvm_ty = layout::llvm_ty(self.backend.program, value_ty, &self.subst)?;
        let value = self.load_slot(&llvm_ty, value_slot);
        match literal {
            saq_ast::LiteralPattern::Bool(expected) => {
                let ok = self.temp();
                self.emit(&format!(
                    "{ok} = icmp eq i8 {value}, {}",
                    if *expected { 1 } else { 0 }
                ));
                Ok(ok)
            }
            saq_ast::LiteralPattern::Int(expected) => {
                let constant = int_constant(*expected, value_ty)?;
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp eq {llvm_ty} {value}, {constant}"));
                Ok(ok)
            }
            saq_ast::LiteralPattern::NegativeInt(expected) => {
                let constant = int_constant(*expected, value_ty)?;
                let negative = self.temp();
                self.emit(&format!("{negative} = sub {llvm_ty} 0, {constant}"));
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp eq {llvm_ty} {value}, {negative}"));
                Ok(ok)
            }
            saq_ast::LiteralPattern::Char(expected) => {
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp eq i32 {value}, {}", *expected as u32));
                Ok(ok)
            }
            saq_ast::LiteralPattern::Str(expected) => {
                let ptr = self.temp();
                let len = self.temp();
                self.emit(&format!("{ptr} = extractvalue {llvm_ty} {value}, 0"));
                self.emit(&format!("{len} = extractvalue {llvm_ty} {value}, 1"));
                let expected_ptr = self.string_value_emit(expected)?;
                let expected_len = self.temp();
                self.emit(&format!(
                    "{expected_len} = extractvalue {{ ptr, i64 }} {expected_ptr}, 1"
                ));
                let expected_data = self.temp();
                self.emit(&format!(
                    "{expected_data} = extractvalue {{ ptr, i64 }} {expected_ptr}, 0"
                ));
                let eq = self.temp();
                self.emit(&format!(
                    "{eq} = call i32 @saq_str_eq(ptr {ptr}, i64 {len}, ptr {expected_data}, i64 {expected_len})"
                ));
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp ne i32 {eq}, 0"));
                self.emit(&format!("call void @saq_str_free(ptr {expected_data})"));
                Ok(ok)
            }
        }
    }

    fn gen_assign(
        &mut self,
        target: &HirPlace,
        op: saq_ast::AssignOp,
        value: &HirExpr,
    ) -> Result<(), String> {
        if let HirPlace::Field { base, index } = target {
            if self.resilient_field_set(base, *index, op, value)? {
                return Ok(());
            }
        }
        let addr = self.gen_place_addr_place(target)?;
        let target_ty = self.place_ty(target)?;
        let llvm_ty = layout::llvm_ty(self.backend.program, &target_ty, &self.subst)?;
        if op == saq_ast::AssignOp::Assign {
            let value = self.gen_expr(value)?;
            self.drop_value(&target_ty, &addr)?;
            self.emit(&format!("store {llvm_ty} {}, ptr {addr}", value.repr));
        } else {
            let old = self.load_value(&target_ty, &addr)?;
            let rhs = self.gen_expr(value)?;
            let binary = assign_binary(op);
            let result = self.gen_binary_values(binary, old, rhs, &target_ty)?;
            self.emit(&format!("store {llvm_ty} {}, ptr {addr}", result.repr));
        }
        self.check_place_invariant(target)?;
        Ok(())
    }

    fn root_place_owned(place: &HirPlace) -> HirPlace {
        match place {
            HirPlace::Field { base, .. } => Self::root_place_owned(base),
            HirPlace::Index { base, .. } => Self::root_place_owned(base),
            HirPlace::Local(slot) => HirPlace::Local(*slot),
            HirPlace::Deref(expr) => HirPlace::Deref(expr.clone()),
        }
    }

    fn check_place_invariant(&mut self, place: &HirPlace) -> Result<(), String> {
        let root = Self::root_place_owned(place);
        let root_ty = self.resolve_ty(&self.place_ty(&root)?);
        let Ty::Struct(path) = &root_ty else {
            return Ok(());
        };
        let struct_id = format!("{}::{}", path.module, path.name);
        let Some(structure) = self.backend.program.structs.get(&struct_id) else {
            return Ok(());
        };
        if structure.invariants.is_empty() {
            return Ok(());
        }
        let invariant = self.backend.ensure_invariant(&struct_id, &path.args)?;
        let Some(invariant) = invariant else {
            return Ok(());
        };
        let addr = self.gen_place_addr_place(&root)?;
        let ok = self.temp();
        self.emit(&format!("{ok} = call i8 @{invariant}(ptr {addr})"));
        let cond = self.temp();
        self.emit(&format!("{cond} = trunc i8 {ok} to i1"));
        let pass = self.new_label("inv.ok");
        let fail = self.new_label("inv.fail");
        self.cond_br(&cond, &pass, &fail);
        self.label(&fail);
        self.call_panic_runtime("saq_contract_fail", "struct invariant violated")?;
        self.label(&pass);
        Ok(())
    }

    fn gen_place_addr_place(&mut self, place: &HirPlace) -> Result<String, String> {
        match place {
            HirPlace::Local(slot) => self
                .locals
                .get(slot)
                .cloned()
                .ok_or_else(|| format!("unknown local {slot}")),
            HirPlace::Field { base, index } => {
                let base_addr = self.gen_place_addr_place(base)?;
                let base_ty = self.place_ty(base)?;
                if let Ty::Struct(path) = &base_ty {
                    if let Some(structure) = self
                        .backend
                        .program
                        .structs
                        .get(&format!("{}::{}", path.module, path.name))
                    {
                        if structure.explicit_resilient
                            && !self
                                .backend
                                .local_module
                                .as_deref()
                                .map(|module| module == structure.module)
                                .unwrap_or(false)
                        {
                            let Some(field) = structure.fields.get(*index) else {
                                return Err("unknown resilient field".into());
                            };
                            let symbol = resilient_ref_symbol(
                                &structure.module,
                                &structure.name,
                                &field.name,
                                &path.args,
                            );
                            self.backend
                                .declarations
                                .insert(format!("declare ptr @{symbol}(ptr)"));
                            let name = self.temp();
                            self.emit(&format!("{name} = call ptr @{symbol}(ptr {base_addr})"));
                            return Ok(name);
                        }
                    }
                }
                let llvm_ty = layout::llvm_ty(self.backend.program, &base_ty, &self.subst)?;
                let name = self.temp();
                self.emit(&format!(
                    "{name} = getelementptr inbounds {llvm_ty}, ptr {base_addr}, i32 0, i32 {index}"
                ));
                Ok(name)
            }
            HirPlace::Index { base, index } => {
                let index_value = self.gen_expr(index)?;
                let index = self.coerce_to_i64(&index_value)?;
                let base_ty = self.place_ty(base)?;
                match &base_ty {
                    Ty::Array(element, size) => {
                        let base_addr = self.gen_place_addr_place(base)?;
                        let array_ty =
                            layout::llvm_ty(self.backend.program, &base_ty, &self.subst)?;
                        let len = match size {
                            ArraySize::Const(value) => *value,
                            _ => 0,
                        };
                        self.emit_bounds_check(&index, &format!("{len}"))?;
                        let _ = element;
                        let name = self.temp();
                        self.emit(&format!(
                            "{name} = getelementptr inbounds {array_ty}, ptr {base_addr}, i64 0, i64 {index}"
                        ));
                        Ok(name)
                    }
                    Ty::Slice(_) | Ty::String => {
                        let base_value = self.gen_place_read_value(base)?;
                        let slice_ty =
                            layout::llvm_ty(self.backend.program, &base_ty, &self.subst)?;
                        let ptr = self.temp();
                        let len = self.temp();
                        self.emit(&format!(
                            "{ptr} = extractvalue {slice_ty} {}, 0",
                            base_value.repr
                        ));
                        self.emit(&format!(
                            "{len} = extractvalue {slice_ty} {}, 1",
                            base_value.repr
                        ));
                        self.emit_bounds_check(&index, &len)?;
                        let element_ty = match &base_ty {
                            Ty::String => "i8".to_string(),
                            Ty::Slice(element) => {
                                layout::llvm_ty(self.backend.program, element, &self.subst)?
                            }
                            _ => unreachable!(),
                        };
                        let name = self.temp();
                        self.emit(&format!(
                            "{name} = getelementptr inbounds {element_ty}, ptr {ptr}, i64 {index}"
                        ));
                        Ok(name)
                    }
                    other => Err(format!("cannot index `{other}`")),
                }
            }
            HirPlace::Deref(expr) => {
                let value = self.gen_expr(expr)?;
                Ok(value.repr)
            }
        }
    }

    fn gen_place_read_value(&mut self, place: &HirPlace) -> Result<Value, String> {
        let addr = self.gen_place_addr_place(place)?;
        let ty = self.place_ty(place)?;
        self.load_value(&ty, &addr)
    }

    fn place_ty(&self, place: &HirPlace) -> Result<Ty, String> {
        match place {
            HirPlace::Local(slot) => self
                .local_types
                .get(slot)
                .cloned()
                .ok_or_else(|| format!("unknown local {slot}")),
            HirPlace::Field { base, index } => {
                let base_ty = self.place_ty(base)?;
                let Ty::Struct(path) = base_ty.substitute(&self.subst) else {
                    return Err("field base is not a struct".into());
                };
                let structure = self
                    .backend
                    .program
                    .structs
                    .get(&format!("{}::{}", path.module, path.name))
                    .ok_or_else(|| "unknown struct".to_string())?;
                let subst = layout::type_subst(&structure.generics, &path.args);
                let field = structure
                    .fields
                    .get(*index)
                    .ok_or_else(|| "unknown field".to_string())?;
                Ok(field.ty.substitute(&subst))
            }
            HirPlace::Index { base, .. } => {
                let base_ty = self.place_ty(base)?;
                Ok(match base_ty.substitute(&self.subst) {
                    Ty::Array(element, _) | Ty::Slice(element) => *element,
                    Ty::String => Ty::U8,
                    other => return Err(format!("cannot index `{other}`")),
                })
            }
            HirPlace::Deref(expr) => match self.resolve_ty(&expr.ty) {
                Ty::Ref { inner, .. } | Ty::Ptr(inner) => Ok(*inner),
                other => Err(format!("cannot dereference `{other}`")),
            },
        }
    }

    fn gen_async_await(&mut self, inner: &HirExpr, result_ty: &Ty) -> Result<Value, String> {
        let frame = self
            .async_frame
            .clone()
            .ok_or_else(|| "await outside async frame".to_string())?;
        let child = self.gen_expr(inner)?;
        let child_ptr = self.frame_field_ptr(1);
        self.emit(&format!("store ptr {}, ptr {child_ptr}", child.repr));
        let id = self.await_counter;
        self.await_counter += 1;
        let check = format!("await.check.{id}");
        let suspend = format!("await.suspend.{id}");
        let resume = format!("await.resume.{id}");
        self.await_labels.insert(id, check.clone());
        self.br(&check);
        self.label(&check);
        let child_value = self.temp();
        self.emit(&format!("{child_value} = load ptr, ptr {child_ptr}"));
        let status = self.temp();
        self.emit(&format!(
            "{status} = call i32 @saq_task_poll(ptr {child_value})"
        ));
        let pending = self.temp();
        self.emit(&format!("{pending} = icmp ne i32 {status}, 0"));
        self.cond_br(&pending, &suspend, &resume);
        self.label(&suspend);
        self.emit(&format!(
            "call void @saq_task_wait(ptr %task, ptr {child_value})"
        ));
        let state_ptr = self.frame_field_ptr(0);
        self.emit(&format!("store i32 {}, ptr {state_ptr}", id + 1));
        self.emit("ret i32 2");
        self.terminated = true;
        self.label(&resume);
        self.emit("call void @saq_task_wait(ptr %task, ptr null)");
        let boxed = self.temp();
        self.emit(&format!(
            "{boxed} = call ptr @saq_task_result(ptr {child_value})"
        ));
        if matches!(result_ty, Ty::Void) {
            self.emit(&format!("call void @saq_task_destroy(ptr {child_value})"));
            return Ok(Value::void());
        }
        let llvm_ty = layout::llvm_ty(self.backend.program, result_ty, &self.subst)?;
        let loaded = self.temp();
        self.emit(&format!("{loaded} = load {llvm_ty}, ptr {boxed}"));
        self.emit(&format!("call void @saq_task_destroy(ptr {child_value})"));
        let _ = frame;
        Ok(Value {
            repr: loaded,
            ty: result_ty.clone(),
        })
    }

    fn gen_binary(
        &mut self,
        op: saq_ast::BinaryOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
        result_ty: &Ty,
    ) -> Result<Value, String> {
        if matches!(op, saq_ast::BinaryOp::And | saq_ast::BinaryOp::Or) {
            let left = self.gen_expr(lhs)?;
            let left_i1 = self.to_i1(&left)?;
            let other_label = self.new_label("bool.rhs");
            let merge = self.new_label("bool.merge");
            let result_slot = self.alloca("i8");
            let short_label = self.new_label("bool.short");
            if matches!(op, saq_ast::BinaryOp::And) {
                self.cond_br(&left_i1, &other_label, &short_label);
            } else {
                self.cond_br(&left_i1, &short_label, &other_label);
            }
            self.label(&short_label);
            let short_value = if matches!(op, saq_ast::BinaryOp::And) {
                "0"
            } else {
                "1"
            };
            self.emit(&format!("store i8 {short_value}, ptr {result_slot}"));
            self.br(&merge);
            self.label(&other_label);
            let right = self.gen_expr(rhs)?;
            if !self.terminated {
                self.emit(&format!("store i8 {}, ptr {result_slot}", right.repr));
                self.br(&merge);
            }
            self.label(&merge);
            let value = self.temp();
            self.emit(&format!("{value} = load i8, ptr {result_slot}"));
            return Ok(Value {
                repr: value,
                ty: Ty::Bool,
            });
        }
        let left = self.gen_expr(lhs)?;
        let right = self.gen_expr(rhs)?;
        self.gen_binary_values(op, left, right, result_ty)
    }

    fn gen_binary_values(
        &mut self,
        op: saq_ast::BinaryOp,
        left: Value,
        right: Value,
        result_ty: &Ty,
    ) -> Result<Value, String> {
        use saq_ast::BinaryOp::*;
        let ty = left.ty.clone();
        let llvm_ty = layout::llvm_ty(self.backend.program, &ty, &self.subst)?;
        if matches!(ty, Ty::String) {
            let left_ptr = self.temp();
            let left_len = self.temp();
            self.emit(&format!(
                "{left_ptr} = extractvalue {{ ptr, i64 }} {}, 0",
                left.repr
            ));
            self.emit(&format!(
                "{left_len} = extractvalue {{ ptr, i64 }} {}, 1",
                left.repr
            ));
            let right_ptr = self.temp();
            let right_len = self.temp();
            self.emit(&format!(
                "{right_ptr} = extractvalue {{ ptr, i64 }} {}, 0",
                right.repr
            ));
            self.emit(&format!(
                "{right_len} = extractvalue {{ ptr, i64 }} {}, 1",
                right.repr
            ));
            match op {
                Eq | Ne => {
                    let eq = self.temp();
                    self.emit(&format!(
                        "{eq} = call i32 @saq_str_eq(ptr {left_ptr}, i64 {left_len}, ptr {right_ptr}, i64 {right_len})"
                    ));
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = icmp {} i32 {eq}, 0",
                        if matches!(op, Eq) { "ne" } else { "eq" }
                    ));
                    let extended = self.temp();
                    self.emit(&format!("{extended} = zext i1 {result} to i8"));
                    self.emit(&format!("call void @saq_str_free(ptr {left_ptr})"));
                    self.emit(&format!("call void @saq_str_free(ptr {right_ptr})"));
                    return Ok(Value {
                        repr: extended,
                        ty: Ty::Bool,
                    });
                }
                Lt | Le | Gt | Ge => {
                    let cmp = self.temp();
                    self.emit(&format!(
                        "{cmp} = call i32 @saq_str_cmp(ptr {left_ptr}, i64 {left_len}, ptr {right_ptr}, i64 {right_len})"
                    ));
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = icmp {} i32 {cmp}, 0",
                        match op {
                            Lt => "slt",
                            Le => "sle",
                            Gt => "sgt",
                            Ge => "sge",
                            _ => unreachable!(),
                        }
                    ));
                    let extended = self.temp();
                    self.emit(&format!("{extended} = zext i1 {result} to i8"));
                    self.emit(&format!("call void @saq_str_free(ptr {left_ptr})"));
                    self.emit(&format!("call void @saq_str_free(ptr {right_ptr})"));
                    return Ok(Value {
                        repr: extended,
                        ty: Ty::Bool,
                    });
                }
                _ => return Err(format!("operator {op:?} is not defined for strings")),
            }
        }
        if matches!(op, Eq | Ne) && matches!(ty, Ty::Bool) {
            let result = self.temp();
            self.emit(&format!(
                "{result} = icmp {} i8 {}, {}",
                if matches!(op, Eq) { "eq" } else { "ne" },
                left.repr,
                right.repr
            ));
            let extended = self.temp();
            self.emit(&format!("{extended} = zext i1 {result} to i8"));
            return Ok(Value {
                repr: extended,
                ty: Ty::Bool,
            });
        }
        if ty.is_float() {
            match op {
                Add | Sub | Mul | Div | Rem => {
                    let instruction = match op {
                        Add => "fadd",
                        Sub => "fsub",
                        Mul => "fmul",
                        Div => "fdiv",
                        Rem => "frem",
                        _ => unreachable!(),
                    };
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = {instruction} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                    Ok(Value {
                        repr: result,
                        ty: ty.clone(),
                    })
                }
                Eq | Ne | Lt | Le | Gt | Ge => {
                    let predicate = match op {
                        Eq => "oeq",
                        Ne => "une",
                        Lt => "olt",
                        Le => "ole",
                        Gt => "ogt",
                        Ge => "oge",
                        _ => unreachable!(),
                    };
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = fcmp {predicate} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                    let extended = self.temp();
                    self.emit(&format!("{extended} = zext i1 {result} to i8"));
                    Ok(Value {
                        repr: extended,
                        ty: Ty::Bool,
                    })
                }
                _ => Err(format!("operator {op:?} is not defined for floats")),
            }
        } else {
            match op {
                Add | Sub | Mul => {
                    let instruction = match op {
                        Add => "add",
                        Sub => "sub",
                        Mul => "mul",
                        _ => unreachable!(),
                    };
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = {instruction} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                    Ok(Value {
                        repr: result,
                        ty: ty.clone(),
                    })
                }
                Div | Rem => {
                    // Check for zero explicitly to keep division defined.
                    let zero = int_constant(0, &ty)?;
                    let is_zero = self.temp();
                    self.emit(&format!(
                        "{is_zero} = icmp eq {llvm_ty} {}, {zero}",
                        right.repr
                    ));
                    let pass = self.new_label("div.ok");
                    let fail = self.new_label("div.fail");
                    self.cond_br(&is_zero, &fail, &pass);
                    self.label(&fail);
                    self.emit("call void @saq_div_zero()");
                    self.emit("unreachable");
                    self.terminated = true;
                    self.label(&pass);
                    let instruction = if ty.is_signed() {
                        if matches!(op, Div) {
                            "sdiv"
                        } else {
                            "srem"
                        }
                    } else {
                        if matches!(op, Div) {
                            "udiv"
                        } else {
                            "urem"
                        }
                    };
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = {instruction} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                    Ok(Value {
                        repr: result,
                        ty: ty.clone(),
                    })
                }
                Eq | Ne | Lt | Le | Gt | Ge => {
                    let predicate = match (op, ty.is_signed()) {
                        (Eq, _) => "eq",
                        (Ne, _) => "ne",
                        (Lt, true) => "slt",
                        (Le, true) => "sle",
                        (Gt, true) => "sgt",
                        (Ge, true) => "sge",
                        (Lt, false) => "ult",
                        (Le, false) => "ule",
                        (Gt, false) => "ugt",
                        (Ge, false) => "uge",
                        _ => unreachable!(),
                    };
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = icmp {predicate} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                    let extended = self.temp();
                    self.emit(&format!("{extended} = zext i1 {result} to i8"));
                    Ok(Value {
                        repr: extended,
                        ty: Ty::Bool,
                    })
                }
                BitAnd | BitOr | BitXor => {
                    let instruction = match op {
                        BitAnd => "and",
                        BitOr => "or",
                        BitXor => "xor",
                        _ => unreachable!(),
                    };
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = {instruction} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                    Ok(Value {
                        repr: result,
                        ty: ty.clone(),
                    })
                }
                Shl | Shr => {
                    let rhs = self.coerce_int_to(&right, &ty)?;
                    let instruction = if matches!(op, Shl) {
                        "shl"
                    } else if ty.is_signed() {
                        "ashr"
                    } else {
                        "lshr"
                    };
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = {instruction} {llvm_ty} {}, {rhs}",
                        left.repr
                    ));
                    Ok(Value {
                        repr: result,
                        ty: ty.clone(),
                    })
                }
                And | Or => {
                    // Non-bool And/Or is rejected by type checking; fall back to
                    // bitwise semantics for robustness.
                    let instruction = if matches!(op, And) { "and" } else { "or" };
                    let result = self.temp();
                    self.emit(&format!(
                        "{result} = {instruction} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                    Ok(Value {
                        repr: result,
                        ty: Ty::Bool,
                    })
                }
            }
        }
        .map(|value| {
            let _ = result_ty;
            value
        })
    }

    fn coerce_to_i64(&mut self, value: &Value) -> Result<String, String> {
        if matches!(value.ty, Ty::I64 | Ty::U64 | Ty::Usize) {
            return Ok(value.repr.clone());
        }
        let source = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
        let result = self.temp();
        if value.ty.is_signed() {
            self.emit(&format!("{result} = sext {source} {} to i64", value.repr));
        } else {
            self.emit(&format!("{result} = zext {source} {} to i64", value.repr));
        }
        Ok(result)
    }

    fn coerce_int_to(&mut self, value: &Value, ty: &Ty) -> Result<String, String> {
        let target = llvm_int_ty(ty)?;
        let source = llvm_int_ty(&value.ty)?;
        if source == target {
            return Ok(value.repr.clone());
        }
        let result = self.temp();
        let source_bits = int_bits(&value.ty)?;
        let target_bits = int_bits(ty)?;
        if source_bits < target_bits {
            let instruction = if value.ty.is_signed() { "sext" } else { "zext" };
            self.emit(&format!(
                "{result} = {instruction} {source} {} to {target}",
                value.repr
            ));
        } else {
            self.emit(&format!(
                "{result} = trunc {source} {} to {target}",
                value.repr
            ));
        }
        Ok(result)
    }

    fn gen_cast(&mut self, inner: &HirExpr, target: &Ty) -> Result<Value, String> {
        let source = &inner.ty;
        let value = self.gen_expr(inner)?;
        let source = source.substitute(&self.subst);
        let target = target.substitute(&self.subst);
        if source == target {
            return Ok(Value {
                repr: value.repr,
                ty: target,
            });
        }
        match (&source, &target) {
            (
                Ty::Ref {
                    inner: source_inner,
                    ..
                },
                Ty::Dyn(traits),
            ) => {
                if let Ty::Array(..) = source_inner.as_ref() {
                    return Err("cannot cast an array reference to a trait object".into());
                }
                let vtable = self.backend.ensure_vtable(traits, source_inner)?;
                let first = self.temp();
                let second = self.temp();
                self.emit(&format!(
                    "{first} = insertvalue {{ ptr, ptr }} undef, ptr {}, 0",
                    value.repr
                ));
                self.emit(&format!(
                    "{second} = insertvalue {{ ptr, ptr }} {first}, ptr {vtable}, 1"
                ));
                Ok(Value {
                    repr: second,
                    ty: target.clone(),
                })
            }
            (Ty::Dyn(source_traits), Ty::Dyn(target_traits)) => {
                let map =
                    dyn_upcast_vtable_map(self.backend.program, source_traits, target_traits)?;
                let source_ids = source_traits
                    .iter()
                    .map(|dynamic_trait| dynamic_trait.trait_id.clone())
                    .collect::<Vec<_>>();
                let source_slots = vtable_size(self.backend.program, &source_ids)?;
                let data = self.temp();
                let source_vtable = self.temp();
                self.emit(&format!(
                    "{data} = extractvalue {{ ptr, ptr }} {}, 0",
                    value.repr
                ));
                self.emit(&format!(
                    "{source_vtable} = extractvalue {{ ptr, ptr }} {}, 1",
                    value.repr
                ));
                let target_vtable = if map.is_empty() {
                    source_vtable
                } else if map.windows(2).all(|window| window[1] == window[0] + 1) {
                    let offset = map[0];
                    if offset == 0 {
                        source_vtable
                    } else {
                        let adjusted = self.temp();
                        self.emit(&format!(
                            "{adjusted} = getelementptr inbounds [{source_slots} x ptr], ptr {source_vtable}, i64 0, i64 {offset}"
                        ));
                        adjusted
                    }
                } else {
                    let (indices, key) = self.backend.ensure_vtable_remap_map(&map);
                    let remapped = self.temp();
                    self.emit(&format!(
                        "{remapped} = call ptr @saq_vtable_remap(ptr {source_vtable}, i64 {key}, ptr @{indices}, i64 {})",
                        map.len()
                    ));
                    remapped
                };
                let first = self.temp();
                let second = self.temp();
                self.emit(&format!(
                    "{first} = insertvalue {{ ptr, ptr }} undef, ptr {data}, 0"
                ));
                self.emit(&format!(
                    "{second} = insertvalue {{ ptr, ptr }} {first}, ptr {target_vtable}, 1"
                ));
                Ok(Value {
                    repr: second,
                    ty: target.clone(),
                })
            }
            (
                Ty::Ref {
                    inner: source_inner,
                    ..
                },
                Ty::Slice(_),
            ) if matches!(source_inner.as_ref(), Ty::Array(..)) => {
                let Ty::Array(element, ArraySize::Const(length)) = source_inner.as_ref() else {
                    return Err("cannot cast a non-constant array to a slice".into());
                };
                let _ = element;
                let first = self.temp();
                let second = self.temp();
                self.emit(&format!(
                    "{first} = insertvalue {{ ptr, i64 }} undef, ptr {}, 0",
                    value.repr
                ));
                self.emit(&format!(
                    "{second} = insertvalue {{ ptr, i64 }} {first}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: second,
                    ty: target.clone(),
                })
            }
            (source, target) if source.is_numeric() && target.is_numeric() => {
                let source_llvm = layout::llvm_ty(self.backend.program, source, &self.subst)?;
                let target_llvm = layout::llvm_ty(self.backend.program, target, &self.subst)?;
                let result = self.temp();
                if source.is_integer() && target.is_integer() {
                    let source_bits = int_bits(source)?;
                    let target_bits = int_bits(target)?;
                    if source_bits < target_bits {
                        let instruction = if source.is_signed() { "sext" } else { "zext" };
                        self.emit(&format!(
                            "{result} = {instruction} {source_llvm} {} to {target_llvm}",
                            value.repr
                        ));
                    } else if source_bits > target_bits {
                        self.emit(&format!(
                            "{result} = trunc {source_llvm} {} to {target_llvm}",
                            value.repr
                        ));
                    } else {
                        self.emit(&format!(
                            "{result} = bitcast {source_llvm} {} to {target_llvm}",
                            value.repr
                        ));
                    }
                } else if source.is_integer() && target.is_float() {
                    let instruction = if source.is_signed() {
                        "sitofp"
                    } else {
                        "uitofp"
                    };
                    self.emit(&format!(
                        "{result} = {instruction} {source_llvm} {} to {target_llvm}",
                        value.repr
                    ));
                } else if source.is_float() && target.is_integer() {
                    let instruction = if target.is_signed() {
                        "fptosi"
                    } else {
                        "fptoui"
                    };
                    self.emit(&format!(
                        "{result} = {instruction} {source_llvm} {} to {target_llvm}",
                        value.repr
                    ));
                } else if source == &Ty::F32 && target == &Ty::F64 {
                    self.emit(&format!("{result} = fpext float {} to double", value.repr));
                } else if source == &Ty::F64 && target == &Ty::F32 {
                    self.emit(&format!(
                        "{result} = fptrunc double {} to float",
                        value.repr
                    ));
                } else {
                    return Err(format!("unsupported numeric cast `{source}` to `{target}`"));
                }
                Ok(Value {
                    repr: result,
                    ty: target.clone(),
                })
            }
            _ => Ok(Value {
                repr: value.repr,
                ty: target,
            }),
        }
    }

    fn gen_closure(
        &mut self,
        function: &FunctionId,
        captures: &[HirCaptureInit],
        ty: &Ty,
    ) -> Result<Value, String> {
        let capture_types = captures
            .iter()
            .map(|capture| capture.source.ty.clone())
            .collect::<Vec<_>>();
        let env_ty = layout::closure_env_ty(self.backend.program, &capture_types)?;
        let env_drop = self.backend.ensure_closure_drop(&capture_types)?;
        let env_layout = {
            let mut offset = 8u64;
            let mut align = 8u64;
            for ty in &capture_types {
                let field = layout::layout(self.backend.program, ty, &self.subst, 0)?;
                align = align.max(field.align);
                offset = align_up(offset, field.align) + field.size;
            }
            align_up(offset, align).max(8)
        };
        let env = self.temp();
        self.emit(&format!(
            "{env} = call ptr @saq_alloc_zeroed(i64 {env_layout})"
        ));
        let drop_slot = self.temp();
        self.emit(&format!(
            "{drop_slot} = getelementptr inbounds {env_ty}, ptr {env}, i32 0, i32 0"
        ));
        self.emit(&format!("store ptr @{env_drop}, ptr {drop_slot}"));
        for (index, capture) in captures.iter().enumerate() {
            let value = self.gen_expr(&capture.source)?;
            let field_ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
            let ptr = self.temp();
            self.emit(&format!(
                "{ptr} = getelementptr inbounds {env_ty}, ptr {env}, i32 0, i32 {}",
                index + 1
            ));
            self.emit(&format!("store {field_ty} {}, ptr {ptr}", value.repr));
        }
        let symbol = self.backend.ensure_function(function, &[], &[])?;
        let first = self.temp();
        let second = self.temp();
        self.emit(&format!(
            "{first} = insertvalue {{ ptr, ptr }} undef, ptr @{symbol}, 0"
        ));
        self.emit(&format!(
            "{second} = insertvalue {{ ptr, ptr }} {first}, ptr {env}, 1"
        ));
        Ok(Value {
            repr: second,
            ty: ty.clone(),
        })
    }

    fn gen_erased_trait_call(
        &mut self,
        trait_id: &str,
        method: usize,
        self_ty: &Ty,
        args: &[HirExpr],
        result_ty: &Ty,
    ) -> Result<Value, String> {
        let Ty::Param(type_param) = self_ty else {
            return Err("erased trait call has a non-parameter self type".into());
        };
        let index = erased_dictionary_index(
            self.backend.program,
            &self.function,
            type_param,
            trait_id,
            method,
        )
        .ok_or_else(|| {
            format!("dictionary has no entry for `{type_param}:{trait_id}::{method}`")
        })?;
        let info = self
            .erased
            .clone()
            .ok_or_else(|| "missing erased context".to_string())?;
        let slot = self.temp();
        self.emit(&format!(
            "{slot} = getelementptr inbounds {}, ptr %dict, i32 0, i32 {index}",
            info.dict_ty
        ));
        let function = self.temp();
        self.emit(&format!("{function} = load ptr, ptr {slot}"));
        let receiver = args
            .first()
            .ok_or_else(|| "trait method call has no receiver".to_string())?;
        let mut values = Vec::new();
        if matches!(receiver.ty, Ty::Param(_)) {
            let addr = self.gen_place_addr(receiver)?;
            values.push(("ptr".to_string(), addr));
        } else {
            let value = self.gen_expr(receiver)?;
            values.push(("ptr".to_string(), value.repr));
        }
        for arg in args.iter().skip(1) {
            let value = self.gen_expr(arg)?;
            let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
            values.push((ty, value.repr));
        }
        let llvm_ret = layout::llvm_ty(self.backend.program, result_ty, &self.subst)?;
        let signature = format!(
            "{llvm_ret} ({})",
            values
                .iter()
                .map(|(ty, _)| ty.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let call_args = values
            .iter()
            .map(|(ty, repr)| format!("{ty} {repr}"))
            .collect::<Vec<_>>()
            .join(", ");
        if llvm_ret == "void" {
            self.emit(&format!("call {signature} {function}({call_args})"));
            Ok(Value::void())
        } else {
            let result = self.temp();
            self.emit(&format!(
                "{result} = call {signature} {function}({call_args})"
            ));
            Ok(Value {
                repr: result,
                ty: result_ty.clone(),
            })
        }
    }

    fn gen_erased_function_call(
        &mut self,
        function: &HirFunction,
        id: &str,
        type_args: &[Ty],
        args: &[HirExpr],
        result_ty: &Ty,
    ) -> Result<Value, String> {
        let symbol = erased_symbol(id);
        let dictionary = self.backend.ensure_erased_dictionary(function, type_args)?;
        let mut call_args = vec![format!("ptr {dictionary}")];
        let result_llvm = if matches!(result_ty, Ty::Void) {
            "void".to_string()
        } else {
            layout::llvm_ty(self.backend.program, result_ty, &self.subst)?
        };
        let result_slot = if result_llvm == "void" {
            "null".to_string()
        } else {
            let slot = self.alloca(&result_llvm);
            call_args.push(format!("ptr {slot}"));
            slot
        };
        if result_llvm == "void" {
            call_args.push("ptr null".to_string());
        }
        let mut result_registered = false;
        if result_llvm != "void" {
            let subst = self.subst.clone();
            let (roots, count) = self
                .backend
                .ensure_root_offsets_constant(result_ty, &subst)?;
            if let Some(roots) = roots {
                if count > 0 {
                    self.emit(&format!(
                        "store {result_llvm} zeroinitializer, ptr {result_slot}"
                    ));
                    self.emit(&format!(
                        "call void @saq_gc_register_frame(ptr {result_slot}, ptr @{roots}, i64 {count})"
                    ));
                    result_registered = true;
                }
            }
        }
        let mut registered_roots = Vec::new();
        for arg in args {
            let value = self.gen_expr(arg)?;
            let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
            let slot = self.alloca(&ty);
            self.emit(&format!("store {ty} {}, ptr {slot}", value.repr));
            let subst = self.subst.clone();
            let (roots, count) = self
                .backend
                .ensure_root_offsets_constant(&value.ty, &subst)?;
            if let Some(roots) = roots {
                if count > 0 {
                    self.emit(&format!(
                        "call void @saq_gc_register_frame(ptr {slot}, ptr @{roots}, i64 {count})"
                    ));
                    registered_roots.push(slot.clone());
                }
            }
            call_args.push(format!("ptr {slot}"));
        }
        self.emit(&format!("call void @{symbol}({})", call_args.join(", ")));
        for slot in registered_roots {
            self.emit(&format!("call void @saq_gc_unregister_frame(ptr {slot})"));
        }
        if result_llvm == "void" {
            Ok(Value::void())
        } else {
            let value = self.temp();
            self.emit(&format!("{value} = load {result_llvm}, ptr {result_slot}"));
            if result_registered {
                self.emit(&format!(
                    "call void @saq_gc_unregister_frame(ptr {result_slot})"
                ));
            }
            Ok(Value {
                repr: value,
                ty: result_ty.clone(),
            })
        }
    }

    fn gen_call(
        &mut self,
        target: &CallTarget,
        args: &[HirExpr],
        result_ty: &Ty,
    ) -> Result<Value, String> {
        match target {
            CallTarget::Intrinsic(intrinsic) => self.gen_intrinsic(*intrinsic, args, result_ty),
            CallTarget::Function {
                id,
                type_args,
                const_args,
            } => {
                let function = self.backend.program.functions.get(id).cloned();
                let cross_module = match (&self.backend.local_module, &function) {
                    (Some(local), Some(function)) => local != &function.module,
                    _ => false,
                };
                if let Some(function) = function {
                    if cross_module
                        && const_args.is_empty()
                        && function.is_public
                        && has_runtime_generics(&function)
                        && type_args
                            .iter()
                            .all(|ty| !ty.contains_param() && !ty.contains_infer())
                        && (erased_compatible(self.backend.program, &function)
                            || function.erased_generic)
                    {
                        return self
                            .gen_erased_function_call(&function, id, type_args, args, result_ty);
                    }
                }
                let symbol = self.backend.ensure_function(id, type_args, const_args)?;
                let extern_cc = if self
                    .backend
                    .program
                    .functions
                    .get(id)
                    .is_some_and(|function| function.abi.is_some())
                {
                    self.backend.abi.c_calling_convention
                } else {
                    ""
                };
                let mut values = Vec::new();
                for arg in args {
                    values.push(self.gen_expr(arg)?);
                }
                let llvm_ret = layout::llvm_ty(self.backend.program, result_ty, &self.subst)?;
                let params = self
                    .backend
                    .program
                    .functions
                    .get(id)
                    .map(|function| {
                        let mut call_subst =
                            subst_from_args(&function.generics, type_args, const_args);
                        add_associated_type_subst(self.backend.program, function, &mut call_subst);
                        function
                            .params
                            .iter()
                            .map(|param| {
                                layout::llvm_ty(
                                    self.backend.program,
                                    &param.ty.substitute(&call_subst),
                                    &self.subst,
                                )
                            })
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .transpose()?
                    .unwrap_or_default();
                let call_args = values
                    .iter()
                    .zip(params.iter())
                    .map(|(value, ty)| format!("{ty} {}", value.repr))
                    .collect::<Vec<_>>()
                    .join(", ");
                if llvm_ret == "void" {
                    self.emit(&format!("call {extern_cc}void @{symbol}({call_args})"));
                    Ok(Value::void())
                } else {
                    let name = self.temp();
                    self.emit(&format!(
                        "{name} = call {extern_cc}{llvm_ret} @{symbol}({call_args})"
                    ));
                    Ok(Value {
                        repr: name,
                        ty: result_ty.clone(),
                    })
                }
            }
            CallTarget::TraitMethod {
                trait_id,
                method,
                self_ty,
            } => {
                if self.erased.is_some() && matches!(self_ty, Ty::Param(_)) {
                    return self.gen_erased_trait_call(trait_id, *method, self_ty, args, result_ty);
                }
                let trait_def = self
                    .backend
                    .program
                    .traits
                    .get(trait_id)
                    .ok_or_else(|| format!("unknown trait `{trait_id}`"))?;
                let method_def = trait_def
                    .methods
                    .get(*method)
                    .ok_or_else(|| "unknown trait method".to_string())?;
                let (implementation, subst) = self
                    .backend
                    .program
                    .find_impl(trait_id, self_ty)
                    .ok_or_else(|| format!("no impl of `{trait_id}` for `{self_ty}`"))?;
                let function_id = implementation
                    .methods
                    .get(&method_def.name)
                    .ok_or_else(|| format!("missing method `{}`", method_def.name))?;
                let type_args = implementation
                    .generics
                    .iter()
                    .filter(|generic| matches!(generic.kind, GenericKind::Type))
                    .map(|generic| subst.types.get(&generic.name).cloned().unwrap_or(Ty::Error))
                    .collect::<Vec<_>>();
                let symbol = self.backend.ensure_function(function_id, &type_args, &[])?;
                let mut values = Vec::new();
                for arg in args {
                    values.push(self.gen_expr(arg)?);
                }
                let llvm_ret = layout::llvm_ty(self.backend.program, result_ty, &self.subst)?;
                let call_args = values
                    .iter()
                    .map(|value| {
                        let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                        Ok(format!("{ty} {}", value.repr))
                    })
                    .collect::<Result<Vec<_>, String>>()?
                    .join(", ");
                if llvm_ret == "void" {
                    self.emit(&format!("call void @{symbol}({call_args})"));
                    Ok(Value::void())
                } else {
                    let name = self.temp();
                    self.emit(&format!("{name} = call {llvm_ret} @{symbol}({call_args})"));
                    Ok(Value {
                        repr: name,
                        ty: result_ty.clone(),
                    })
                }
            }
            CallTarget::Dynamic { trait_id, method } => {
                let receiver = args
                    .first()
                    .ok_or_else(|| "dynamic call has no receiver".to_string())?;
                let receiver_value = self.gen_expr(receiver)?;
                let receiver_ty = receiver_value.ty.clone();
                let Ty::Dyn(traits) = receiver_ty else {
                    return Err("dynamic receiver is not `dyn`".into());
                };
                let data = self.temp();
                let vtable = self.temp();
                self.emit(&format!(
                    "{data} = extractvalue {{ ptr, ptr }} {}, 0",
                    receiver_value.repr
                ));
                self.emit(&format!(
                    "{vtable} = extractvalue {{ ptr, ptr }} {}, 1",
                    receiver_value.repr
                ));
                let trait_ids = traits
                    .iter()
                    .map(|dynamic_trait| dynamic_trait.trait_id.clone())
                    .collect::<Vec<_>>();
                let offset = vtable_offset(self.backend.program, &trait_ids, trait_id, *method)?;
                let slot = self.temp();
                self.emit(&format!(
                    "{slot} = getelementptr inbounds [{} x ptr], ptr {vtable}, i64 0, i64 {offset}",
                    vtable_size(self.backend.program, &trait_ids)?
                ));
                let function = self.temp();
                self.emit(&format!("{function} = load ptr, ptr {slot}"));
                let mut values = Vec::new();
                for arg in args.iter().skip(1) {
                    values.push(self.gen_expr(arg)?);
                }
                let llvm_ret = layout::llvm_ty(self.backend.program, result_ty, &self.subst)?;
                let mut call_args = vec![format!("ptr {data}")];
                for value in &values {
                    let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                    call_args.push(format!("{ty} {}", value.repr));
                }
                if llvm_ret == "void" {
                    self.emit(&format!("call void {function}({})", call_args.join(", ")));
                    Ok(Value::void())
                } else {
                    let name = self.temp();
                    self.emit(&format!(
                        "{name} = call {llvm_ret} {function}({})",
                        call_args.join(", ")
                    ));
                    Ok(Value {
                        repr: name,
                        ty: result_ty.clone(),
                    })
                }
            }
            CallTarget::ClosureValue(callee) => {
                let callee = self.gen_expr_no_move(callee)?;
                let function = self.temp();
                let env = self.temp();
                self.emit(&format!(
                    "{function} = extractvalue {{ ptr, ptr }} {}, 0",
                    callee.repr
                ));
                self.emit(&format!(
                    "{env} = extractvalue {{ ptr, ptr }} {}, 1",
                    callee.repr
                ));
                let mut call_args = vec![format!("ptr {env}")];
                for arg in args {
                    let value = self.gen_expr(arg)?;
                    let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                    call_args.push(format!("{ty} {}", value.repr));
                }
                let llvm_ret = layout::llvm_ty(self.backend.program, result_ty, &self.subst)?;
                if llvm_ret == "void" {
                    self.emit(&format!("call void {function}({})", call_args.join(", ")));
                    Ok(Value::void())
                } else {
                    let name = self.temp();
                    self.emit(&format!(
                        "{name} = call {llvm_ret} {function}({})",
                        call_args.join(", ")
                    ));
                    Ok(Value {
                        repr: name,
                        ty: result_ty.clone(),
                    })
                }
            }
            CallTarget::FnValue(callee) => {
                let callee = self.gen_expr_no_move(callee)?;
                let function = callee.repr;
                let mut call_args = Vec::new();
                for arg in args {
                    let value = self.gen_expr(arg)?;
                    let ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                    call_args.push(format!("{ty} {}", value.repr));
                }
                let llvm_ret = layout::llvm_ty(self.backend.program, result_ty, &self.subst)?;
                if llvm_ret == "void" {
                    self.emit(&format!("call void {function}({})", call_args.join(", ")));
                    Ok(Value::void())
                } else {
                    let name = self.temp();
                    self.emit(&format!(
                        "{name} = call {llvm_ret} {function}({})",
                        call_args.join(", ")
                    ));
                    Ok(Value {
                        repr: name,
                        ty: result_ty.clone(),
                    })
                }
            }
        }
    }

    fn gen_intrinsic(
        &mut self,
        intrinsic: Intrinsic,
        args: &[HirExpr],
        result_ty: &Ty,
    ) -> Result<Value, String> {
        match intrinsic {
            Intrinsic::Print | Intrinsic::Println => {
                let value = self.gen_expr(&args[0])?;
                self.print_value(&value)?;
                self.drop_string_value(&value)?;
                if intrinsic == Intrinsic::Println {
                    self.emit("call void @saq_print_newline()");
                }
                Ok(Value::void())
            }
            Intrinsic::FileRead => {
                let path = self.gen_expr(&args[0])?;
                let (path_ptr, path_len) = self.string_parts(&path)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_file_read(ptr {path_ptr}, i64 {path_len}, ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                self.drop_string_value(&path)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::FileWrite => {
                let path = self.gen_expr(&args[0])?;
                let contents = self.gen_expr(&args[1])?;
                let (path_ptr, path_len) = self.string_parts(&path)?;
                let (data_ptr, data_len) = self.string_parts(&contents)?;
                let status = self.temp();
                self.emit(&format!(
                    "{status} = call i32 @saq_file_write(ptr {path_ptr}, i64 {path_len}, ptr {data_ptr}, i64 {data_len})"
                ));
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp ne i32 {status}, 0"));
                let byte = self.temp();
                self.emit(&format!("{byte} = zext i1 {ok} to i8"));
                self.drop_string_value(&path)?;
                self.drop_string_value(&contents)?;
                Ok(Value {
                    repr: byte,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::FileExists => {
                let path = self.gen_expr(&args[0])?;
                let (path_ptr, path_len) = self.string_parts(&path)?;
                let status = self.temp();
                self.emit(&format!(
                    "{status} = call i32 @saq_file_exists(ptr {path_ptr}, i64 {path_len})"
                ));
                let exists = self.temp();
                self.emit(&format!("{exists} = icmp ne i32 {status}, 0"));
                let byte = self.temp();
                self.emit(&format!("{byte} = zext i1 {exists} to i8"));
                self.drop_string_value(&path)?;
                Ok(Value {
                    repr: byte,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::ThreadSpawn => {
                let worker = self.gen_expr(&args[0])?;
                let handle = self.temp();
                self.emit(&format!(
                    "{handle} = call ptr @saq_std_thread_spawn(ptr {})",
                    worker.repr
                ));
                Ok(Value {
                    repr: handle,
                    ty: Ty::Ptr(Box::new(Ty::U8)),
                })
            }
            Intrinsic::ThreadJoin => {
                let handle = self.gen_expr(&args[0])?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_thread_join(ptr {})",
                    handle.repr
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::ThreadId => {
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_thread_id()"));
                Ok(Value { repr: result, ty: Ty::I64 })
            }
            Intrinsic::ThreadYield => {
                self.emit("call void @saq_thread_yield()");
                Ok(Value::void())
            }
            Intrinsic::ThreadName => {
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_thread_name(ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::ThreadSetName => {
                let name = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&name)?;
                self.emit(&format!("call void @saq_thread_set_name(ptr {ptr}, i64 {len})"));
                self.drop_string_value(&name)?;
                Ok(Value::void())
            }
            Intrinsic::ProcessArgs => {
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_process_args(ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::ArgCount => {
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_arg_count()"));
                Ok(Value { repr: result, ty: Ty::I64 })
            }
            Intrinsic::ArgAt => {
                let index = self.gen_expr(&args[0])?;
                let index = self.coerce_to_i64(&index)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_arg_at(i64 {index}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::ThreadHandleId => {
                let handle = self.gen_expr(&args[0])?;
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_thread_handle_id(ptr {})", handle.repr));
                Ok(Value { repr: result, ty: Ty::I64 })
            }
            Intrinsic::CallI64 => {
                let func = self.gen_expr(&args[0])?;
                let value = self.gen_expr(&args[1])?;
                let value = self.coerce_to_i64(&value)?;
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_call_i64(ptr {}, i64 {value})", func.repr));
                Ok(Value { repr: result, ty: Ty::I64 })
            }
            Intrinsic::CallString => {
                let func = self.gen_expr(&args[0])?;
                let text = self.gen_expr(&args[1])?;
                let result = self.temp();
                self.emit(&format!("{result} = call {{ptr, i64}} @saq_call_string(ptr {}, {{ptr, i64}} {})", func.repr, text.repr));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::MutexNew | Intrinsic::ChannelNew => {
                let result = self.temp();
                let symbol = if intrinsic == Intrinsic::MutexNew {
                    "saq_std_mutex_new"
                } else {
                    "saq_std_channel_new"
                };
                self.emit(&format!("{result} = call ptr @{symbol}()"));
                Ok(Value {
                    repr: result,
                    ty: Ty::Ptr(Box::new(Ty::U8)),
                })
            }
            Intrinsic::MutexLock | Intrinsic::MutexUnlock => {
                let handle = self.gen_expr(&args[0])?;
                let symbol = if intrinsic == Intrinsic::MutexLock {
                    "saq_std_mutex_lock"
                } else {
                    "saq_std_mutex_unlock"
                };
                self.emit(&format!("call void @{symbol}(ptr {})", handle.repr));
                Ok(Value::void())
            }
            Intrinsic::TimeNow => {
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_std_time_now()"));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::SleepMs => {
                let ms = self.gen_expr(&args[0])?;
                let ms = self.coerce_to_i64(&ms)?;
                self.emit(&format!("call void @saq_std_sleep_ms(i64 {ms})"));
                Ok(Value::void())
            }
            Intrinsic::RandomU64 => {
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_std_random_u64()"));
                Ok(Value {
                    repr: result,
                    ty: Ty::U64,
                })
            }
            Intrinsic::PtrIsNull => {
                let ptr = self.gen_expr(&args[0])?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i32 @saq_ptr_is_null(ptr {})",
                    ptr.repr
                ));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                Ok(Value {
                    repr: extended,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::NullPtr => {
                let result = self.temp();
                self.emit(&format!("{result} = inttoptr i64 0 to ptr"));
                Ok(Value { repr: result, ty: Ty::Ptr(Box::new(Ty::U8)) })
            }
            Intrinsic::PtrOffset => {
                let ptr = self.gen_expr(&args[0])?;
                let offset = self.gen_expr(&args[1])?;
                let offset = self.coerce_to_i64(&offset)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call ptr @saq_std_ptr_offset(ptr {}, i64 {offset})",
                    ptr.repr
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::Ptr(Box::new(Ty::U8)),
                })
            }
            Intrinsic::MemCopy => {
                let dst = self.gen_expr(&args[0])?;
                let src = self.gen_expr(&args[1])?;
                let size = self.gen_expr(&args[2])?;
                let size = self.coerce_to_i64(&size)?;
                self.emit(&format!("call void @saq_mem_copy(ptr {}, ptr {}, i64 {size})", dst.repr, src.repr));
                Ok(Value::void())
            }
            Intrinsic::MemSet => {
                let dst = self.gen_expr(&args[0])?;
                let value = self.gen_expr(&args[1])?;
                let value = self.coerce_to_i64(&value)?;
                let size = self.gen_expr(&args[2])?;
                let size = self.coerce_to_i64(&size)?;
                self.emit(&format!("call void @saq_mem_set(ptr {}, i64 {value}, i64 {size})", dst.repr));
                Ok(Value::void())
            }
            Intrinsic::MemZero => {
                let dst = self.gen_expr(&args[0])?;
                let size = self.gen_expr(&args[1])?;
                let size = self.coerce_to_i64(&size)?;
                self.emit(&format!("call void @saq_mem_zero(ptr {}, i64 {size})", dst.repr));
                Ok(Value::void())
            }
            Intrinsic::MemCompare => {
                let a = self.gen_expr(&args[0])?;
                let b = self.gen_expr(&args[1])?;
                let size = self.gen_expr(&args[2])?;
                let size = self.coerce_to_i64(&size)?;
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_mem_compare(ptr {}, ptr {}, i64 {size})", a.repr, b.repr));
                Ok(Value { repr: result, ty: Ty::I64 })
            }
            Intrinsic::PtrMove => {
                let element = result_ty.clone();
                let llvm_ty = layout::llvm_ty(self.backend.program, &element, &self.subst)?;
                let ptr = self.gen_expr(&args[0])?;
                let value = self.load_value(&element, &ptr.repr)?;
                self.emit(&format!("store {llvm_ty} zeroinitializer, ptr {}", ptr.repr));
                Ok(Value { repr: value.repr, ty: element })
            }
            Intrinsic::PtrRead => {
                let element = result_ty.clone();
                let layout = layout::layout(self.backend.program, &element, &self.subst, 0)?;
                let size = layout.size.max(1);
                let llvm_ty = layout::llvm_ty(self.backend.program, &element, &self.subst)?;
                let slot = self.alloca(&llvm_ty);
                let ptr = self.gen_expr(&args[0])?;
                self.emit(&format!(
                    "call void @saq_mem_copy(ptr {slot}, ptr {}, i64 {size})",
                    ptr.repr
                ));
                let value = self.load_value(&element, &slot)?;
                Ok(Value {
                    repr: value.repr,
                    ty: element,
                })
            }
            Intrinsic::PtrWrite => {
                let value = self.gen_expr(&args[1])?;
                let element = value.ty.clone();
                let layout = layout::layout(self.backend.program, &element, &self.subst, 0)?;
                let size = layout.size.max(1);
                let llvm_ty = layout::llvm_ty(self.backend.program, &element, &self.subst)?;
                let slot = self.alloca(&llvm_ty);
                self.emit(&format!(
                    "store {llvm_ty} {}, ptr {slot}",
                    value.repr
                ));
                let ptr = self.gen_expr(&args[0])?;
                self.emit(&format!(
                    "call void @saq_mem_copy(ptr {}, ptr {slot}, i64 {size})",
                    ptr.repr
                ));
                Ok(Value::void())
            }
            Intrinsic::EnvGet => {
                let name = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&name)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_std_env_get(ptr {ptr}, i64 {len}, ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                self.drop_string_value(&name)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::EnvSet => {
                let name = self.gen_expr(&args[0])?;
                let value = self.gen_expr(&args[1])?;
                let (nptr, nlen) = self.string_parts(&name)?;
                let (vptr, vlen) = self.string_parts(&value)?;
                let status = self.temp();
                self.emit(&format!(
                    "{status} = call i32 @saq_std_env_set(ptr {nptr}, i64 {nlen}, ptr {vptr}, i64 {vlen})"
                ));
                let exists = self.temp();
                self.emit(&format!("{exists} = icmp ne i32 {status}, 0"));
                let byte = self.temp();
                self.emit(&format!("{byte} = zext i1 {exists} to i8"));
                self.drop_string_value(&name)?;
                self.drop_string_value(&value)?;
                Ok(Value {
                    repr: byte,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::OsName => {
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_std_os_name(ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::Hostname => {
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_std_hostname(ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::UnameInfo => {
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_uname_info(ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::ChannelSend => {
                let channel = self.gen_expr(&args[0])?;
                let value = self.gen_expr(&args[1])?;
                let value = self.coerce_to_i64(&value)?;
                self.emit(&format!(
                    "call void @saq_std_channel_send(ptr {}, i64 {value})",
                    channel.repr
                ));
                Ok(Value::void())
            }
            Intrinsic::ChannelRecv => {
                let channel = self.gen_expr(&args[0])?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_channel_recv(ptr {})",
                    channel.repr
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::AtomicNew => {
                let value = self.gen_expr(&args[0])?;
                let value = self.coerce_to_i64(&value)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call ptr @saq_std_atomic_new(i64 {value})"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::Ptr(Box::new(Ty::U8)),
                })
            }
            Intrinsic::AtomicLoad => {
                let atomic = self.gen_expr(&args[0])?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_atomic_load(ptr {})",
                    atomic.repr
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::AtomicStore => {
                let atomic = self.gen_expr(&args[0])?;
                let value = self.gen_expr(&args[1])?;
                let value = self.coerce_to_i64(&value)?;
                self.emit(&format!(
                    "call void @saq_std_atomic_store(ptr {}, i64 {value})",
                    atomic.repr
                ));
                Ok(Value::void())
            }
            Intrinsic::AtomicAdd | Intrinsic::AtomicSwap => {
                let atomic = self.gen_expr(&args[0])?;
                let value = self.gen_expr(&args[1])?;
                let value = self.coerce_to_i64(&value)?;
                let symbol = if intrinsic == Intrinsic::AtomicAdd {
                    "saq_std_atomic_add"
                } else {
                    "saq_std_atomic_swap"
                };
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @{symbol}(ptr {}, i64 {value})",
                    atomic.repr
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::AtomicCompareExchange => {
                let atomic = self.gen_expr(&args[0])?;
                let expected = self.gen_expr(&args[1])?;
                let desired = self.gen_expr(&args[2])?;
                let expected = self.coerce_to_i64(&expected)?;
                let desired = self.coerce_to_i64(&desired)?;
                let status = self.temp();
                self.emit(&format!(
                    "{status} = call i32 @saq_std_atomic_cas(ptr {}, i64 {expected}, i64 {desired})",
                    atomic.repr
                ));
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp ne i32 {status}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = zext i1 {ok} to i8"));
                Ok(Value {
                    repr: result,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::SandboxRun => {
                let profile = self.gen_expr(&args[0])?;
                let task = self.gen_expr(&args[1])?;
                let (ptr, len) = self.string_parts(&profile)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_sandbox_run(ptr {ptr}, i64 {len}, ptr {})",
                    task.repr
                ));
                self.drop_string_value(&profile)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::ProcessId => {
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_std_process_id()"));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::ProcessRun => {
                let command = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&command)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_process_run(ptr {ptr}, i64 {len})"
                ));
                self.drop_string_value(&command)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::SharedCreate | Intrinsic::SharedOpen => {
                let name = self.gen_expr(&args[0])?;
                let size = self.gen_expr(&args[1])?;
                let size = self.coerce_to_i64(&size)?;
                let (ptr, len) = self.string_parts(&name)?;
                let symbol = if intrinsic == Intrinsic::SharedCreate {
                    "saq_std_shm_create"
                } else {
                    "saq_std_shm_open"
                };
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call ptr @{symbol}(ptr {ptr}, i64 {len}, i64 {size})"
                ));
                self.drop_string_value(&name)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::Ptr(Box::new(Ty::U8)),
                })
            }
            Intrinsic::SharedRead => {
                let handle = self.gen_expr(&args[0])?;
                let index = self.gen_expr(&args[1])?;
                let index = self.coerce_to_i64(&index)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_shm_read(ptr {}, i64 {index})",
                    handle.repr
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::SharedWrite => {
                let handle = self.gen_expr(&args[0])?;
                let index = self.gen_expr(&args[1])?;
                let value = self.gen_expr(&args[2])?;
                let index = self.coerce_to_i64(&index)?;
                let value = self.coerce_to_i64(&value)?;
                self.emit(&format!(
                    "call void @saq_std_shm_write(ptr {}, i64 {index}, i64 {value})",
                    handle.repr
                ));
                Ok(Value::void())
            }
            Intrinsic::SharedClose => {
                let handle = self.gen_expr(&args[0])?;
                let size = self.gen_expr(&args[1])?;
                let size = self.coerce_to_i64(&size)?;
                self.emit(&format!(
                    "call void @saq_std_shm_close(ptr {}, i64 {size})",
                    handle.repr
                ));
                Ok(Value::void())
            }
            Intrinsic::SharedUnlink => {
                let name = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&name)?;
                self.emit(&format!(
                    "call void @saq_std_shm_unlink(ptr {ptr}, i64 {len})"
                ));
                self.drop_string_value(&name)?;
                Ok(Value::void())
            }
            Intrinsic::NetConnect => {
                let host = self.gen_expr(&args[0])?;
                let port = self.gen_expr(&args[1])?;
                let port = self.coerce_to_i64(&port)?;
                let (ptr, len) = self.string_parts(&host)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_net_connect(ptr {ptr}, i64 {len}, i64 {port})"
                ));
                self.drop_string_value(&host)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::NetSend => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let data = self.gen_expr(&args[1])?;
                let (ptr, len) = self.string_parts(&data)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_net_send(i64 {socket}, ptr {ptr}, i64 {len})"
                ));
                self.drop_string_value(&data)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::NetRecv => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let max = self.gen_expr(&args[1])?;
                let max = self.coerce_to_i64(&max)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_std_net_recv(i64 {socket}, i64 {max}, ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::NetClose => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                self.emit(&format!("call void @saq_std_net_close(i64 {socket})"));
                Ok(Value::void())
            }
            Intrinsic::NetListen => {
                let host = self.gen_expr(&args[0])?;
                let port = self.gen_expr(&args[1])?;
                let port = self.coerce_to_i64(&port)?;
                let (ptr, len) = self.string_parts(&host)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_net_listen(ptr {ptr}, i64 {len}, i64 {port})"
                ));
                self.drop_string_value(&host)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::NetAccept => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_net_accept(i64 {socket})"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::UdpSocket => {
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_std_udp_socket()"));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::UdpBind => {
                let host = self.gen_expr(&args[0])?;
                let port = self.gen_expr(&args[1])?;
                let port = self.coerce_to_i64(&port)?;
                let (ptr, len) = self.string_parts(&host)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_udp_bind(ptr {ptr}, i64 {len}, i64 {port})"
                ));
                self.drop_string_value(&host)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::UdpSend => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let host = self.gen_expr(&args[1])?;
                let port = self.gen_expr(&args[2])?;
                let port = self.coerce_to_i64(&port)?;
                let data = self.gen_expr(&args[3])?;
                let (host_ptr, host_len) = self.string_parts(&host)?;
                let (data_ptr, data_len) = self.string_parts(&data)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_udp_send(i64 {socket}, ptr {host_ptr}, i64 {host_len}, i64 {port}, ptr {data_ptr}, i64 {data_len})"
                ));
                self.drop_string_value(&host)?;
                self.drop_string_value(&data)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::UdpRecv => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let max = self.gen_expr(&args[1])?;
                let max = self.coerce_to_i64(&max)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_std_udp_recv(i64 {socket}, i64 {max}, ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::UdpClose => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                self.emit(&format!("call void @saq_std_udp_close(i64 {socket})"));
                Ok(Value::void())
            }
            Intrinsic::NetSetNonblocking => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let enabled = self.gen_expr(&args[1])?;
                let enabled = self.coerce_to_i64(&enabled)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_net_set_nonblocking(i64 {socket}, i64 {enabled})"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::NetWaitReadable | Intrinsic::NetWaitWritable => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let timeout = self.gen_expr(&args[1])?;
                let timeout = self.coerce_to_i64(&timeout)?;
                let writable = if intrinsic == Intrinsic::NetWaitWritable {
                    "1"
                } else {
                    "0"
                };
                let status = self.temp();
                self.emit(&format!(
                    "{status} = call i64 @saq_std_net_wait(i64 {socket}, i64 {timeout}, i64 {writable})"
                ));
                let ready = self.temp();
                self.emit(&format!("{ready} = icmp eq i64 {status}, 1"));
                let result = self.temp();
                self.emit(&format!("{result} = zext i1 {ready} to i8"));
                Ok(Value {
                    repr: result,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::NetTrySend => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let data = self.gen_expr(&args[1])?;
                let (ptr, len) = self.string_parts(&data)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_net_try_send(i64 {socket}, ptr {ptr}, i64 {len})"
                ));
                self.drop_string_value(&data)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::NetTryRecv => {
                let socket = self.gen_expr(&args[0])?;
                let socket = self.coerce_to_i64(&socket)?;
                let max = self.gen_expr(&args[1])?;
                let max = self.coerce_to_i64(&max)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_std_net_try_recv(i64 {socket}, i64 {max}, ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::NetConnectTimeout => {
                let host = self.gen_expr(&args[0])?;
                let port = self.gen_expr(&args[1])?;
                let port = self.coerce_to_i64(&port)?;
                let timeout = self.gen_expr(&args[2])?;
                let timeout = self.coerce_to_i64(&timeout)?;
                let (ptr, len) = self.string_parts(&host)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_net_connect_timeout(ptr {ptr}, i64 {len}, i64 {port}, i64 {timeout})"
                ));
                self.drop_string_value(&host)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::TlsConnect | Intrinsic::TlsConnectInsecure => {
                let host = self.gen_expr(&args[0])?;
                let port = self.gen_expr(&args[1])?;
                let port = self.coerce_to_i64(&port)?;
                let name = self.gen_expr(&args[2])?;
                let timeout = self.gen_expr(&args[3])?;
                let timeout = self.coerce_to_i64(&timeout)?;
                let (ptr, len) = self.string_parts(&host)?;
                let (name_ptr, name_len) = self.string_parts(&name)?;
                let insecure = if intrinsic == Intrinsic::TlsConnectInsecure {
                    "1"
                } else {
                    "0"
                };
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_tls_connect(ptr {ptr}, i64 {len}, i64 {port}, ptr {name_ptr}, i64 {name_len}, i64 {insecure}, i64 {timeout})"
                ));
                self.drop_string_value(&host)?;
                self.drop_string_value(&name)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::TlsServer => {
                let host = self.gen_expr(&args[0])?;
                let port = self.gen_expr(&args[1])?;
                let port = self.coerce_to_i64(&port)?;
                let path = self.gen_expr(&args[2])?;
                let password = self.gen_expr(&args[3])?;
                let (host_ptr, host_len) = self.string_parts(&host)?;
                let (path_ptr, path_len) = self.string_parts(&path)?;
                let (password_ptr, password_len) = self.string_parts(&password)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_tls_server(ptr {host_ptr}, i64 {host_len}, i64 {port}, ptr {path_ptr}, i64 {path_len}, ptr {password_ptr}, i64 {password_len})"
                ));
                self.drop_string_value(&host)?;
                self.drop_string_value(&path)?;
                self.drop_string_value(&password)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::TlsAccept => {
                let listener = self.gen_expr(&args[0])?;
                let listener = self.coerce_to_i64(&listener)?;
                let timeout = self.gen_expr(&args[1])?;
                let timeout = self.coerce_to_i64(&timeout)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_tls_accept(i64 {listener}, i64 {timeout})"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::TlsSend => {
                let handle = self.gen_expr(&args[0])?;
                let handle = self.coerce_to_i64(&handle)?;
                let data = self.gen_expr(&args[1])?;
                let (ptr, len) = self.string_parts(&data)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_std_tls_send(i64 {handle}, ptr {ptr}, i64 {len})"
                ));
                self.drop_string_value(&data)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::TlsRecv => {
                let handle = self.gen_expr(&args[0])?;
                let handle = self.coerce_to_i64(&handle)?;
                let max = self.gen_expr(&args[1])?;
                let max = self.coerce_to_i64(&max)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_std_tls_recv(i64 {handle}, i64 {max}, ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::TlsClose | Intrinsic::TlsListenerClose => {
                let handle = self.gen_expr(&args[0])?;
                let handle = self.coerce_to_i64(&handle)?;
                if intrinsic == Intrinsic::TlsClose {
                    self.emit(&format!("call void @saq_std_tls_close(i64 {handle})"));
                } else {
                    self.emit(&format!(
                        "call void @saq_std_tls_listener_close(i64 {handle})"
                    ));
                }
                Ok(Value::void())
            }
            Intrinsic::FsCapability => {
                let root = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&root)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call ptr @saq_std_fs_capability(ptr {ptr}, i64 {len})"
                ));
                self.drop_string_value(&root)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::Ptr(Box::new(Ty::U8)),
                })
            }
            Intrinsic::FsRead => {
                let capability = self.gen_expr(&args[0])?;
                let path = self.gen_expr(&args[1])?;
                let (path_ptr, path_len) = self.string_parts(&path)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_std_fs_read(ptr {}, ptr {path_ptr}, i64 {path_len}, ptr {out_len})",
                    capability.repr
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                self.drop_string_value(&path)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::FsWrite => {
                let capability = self.gen_expr(&args[0])?;
                let path = self.gen_expr(&args[1])?;
                let contents = self.gen_expr(&args[2])?;
                let (path_ptr, path_len) = self.string_parts(&path)?;
                let (data_ptr, data_len) = self.string_parts(&contents)?;
                let status = self.temp();
                self.emit(&format!(
                    "{status} = call i32 @saq_std_fs_write(ptr {}, ptr {path_ptr}, i64 {path_len}, ptr {data_ptr}, i64 {data_len})",
                    capability.repr
                ));
                let ok = self.temp();
                self.emit(&format!("{ok} = icmp ne i32 {status}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = zext i1 {ok} to i8"));
                self.drop_string_value(&path)?;
                self.drop_string_value(&contents)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::FsAllowed => {
                let capability = self.gen_expr(&args[0])?;
                let path = self.gen_expr(&args[1])?;
                let (path_ptr, path_len) = self.string_parts(&path)?;
                let status = self.temp();
                self.emit(&format!(
                    "{status} = call i32 @saq_std_fs_allowed(ptr {}, ptr {path_ptr}, i64 {path_len})",
                    capability.repr
                ));
                let allowed = self.temp();
                self.emit(&format!("{allowed} = icmp ne i32 {status}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = zext i1 {allowed} to i8"));
                self.drop_string_value(&path)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::FsClose => {
                let capability = self.gen_expr(&args[0])?;
                self.emit(&format!(
                    "call void @saq_std_fs_close(ptr {})",
                    capability.repr
                ));
                Ok(Value::void())
            }
            Intrinsic::Panic => {
                let value = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&value)?;
                self.emit(&format!("call void @saq_panic(ptr {ptr}, i64 {len})"));
                self.emit("unreachable");
                self.terminated = true;
                Ok(Value::void())
            }
            Intrinsic::Exit => {
                let value = self.gen_expr(&args[0])?;
                let code = self.coerce_to_i64(&value)?;
                let truncated = self.temp();
                self.emit(&format!("{truncated} = trunc i64 {code} to i32"));
                self.emit(&format!("call void @saq_process_exit(i32 {truncated})"));
                self.emit("unreachable");
                self.terminated = true;
                Ok(Value::void())
            }
            Intrinsic::Assert => {
                let value = self.gen_expr(&args[0])?;
                let cond = self.to_i1(&value)?;
                let pass = self.new_label("assert.ok");
                let fail = self.new_label("assert.fail");
                self.cond_br(&cond, &pass, &fail);
                self.label(&fail);
                self.call_panic_runtime("saq_assert_fail", "assertion failed")?;
                self.label(&pass);
                Ok(Value::void())
            }
            Intrinsic::Alloc => {
                let element = match result_ty {
                    Ty::Ptr(inner) => (**inner).clone(),
                    _ => Ty::U8,
                };
                let layout = layout::layout(self.backend.program, &element, &self.subst, 0)?;
                let name = self.temp();
                self.emit(&format!(
                    "{name} = call ptr @saq_alloc(i64 {})",
                    layout.size.max(1)
                ));
                Ok(Value {
                    repr: name,
                    ty: result_ty.clone(),
                })
            }
            Intrinsic::Free => {
                let value = self.gen_expr(&args[0])?;
                self.emit(&format!("call void @saq_free(ptr {})", value.repr));
                Ok(Value::void())
            }
            Intrinsic::SizeOf => Err("`size_of` is lowered as a HIR node".into()),
            Intrinsic::Len => {
                let value = self.gen_expr_no_move(&args[0])?;
                match &value.ty {
                    Ty::Array(_, ArraySize::Const(len)) => Ok(Value {
                        repr: format!("{len}"),
                        ty: Ty::Usize,
                    }),
                    Ty::Slice(_) | Ty::String => {
                        let len = self.temp();
                        self.emit(&format!(
                            "{len} = extractvalue {{ ptr, i64 }} {}, 1",
                            value.repr
                        ));
                        Ok(Value {
                            repr: len,
                            ty: Ty::Usize,
                        })
                    }
                    _ => Err(format!("`len` is not defined for `{}`", value.ty)),
                }
            }
            Intrinsic::StringEq => {
                let left = self.gen_expr(&args[0])?;
                let right = self.gen_expr(&args[1])?;
                let (left_ptr, left_len) = self.string_parts(&left)?;
                let (right_ptr, right_len) = self.string_parts(&right)?;
                let eq = self.temp();
                self.emit(&format!(
                    "{eq} = call i32 @saq_str_eq(ptr {left_ptr}, i64 {left_len}, ptr {right_ptr}, i64 {right_len})"
                ));
                let result = self.temp();
                self.emit(&format!("{result} = icmp ne i32 {eq}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {result} to i8"));
                self.drop_string_value(&left)?;
                self.drop_string_value(&right)?;
                Ok(Value {
                    repr: extended,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::StrCmp => {
                let left = self.gen_expr(&args[0])?;
                let right = self.gen_expr(&args[1])?;
                let (left_ptr, left_len) = self.string_parts(&left)?;
                let (right_ptr, right_len) = self.string_parts(&right)?;
                let cmp = self.temp();
                self.emit(&format!(
                    "{cmp} = call i32 @saq_str_cmp(ptr {left_ptr}, i64 {left_len}, ptr {right_ptr}, i64 {right_len})"
                ));
                let result = self.temp();
                self.emit(&format!("{result} = sext i32 {cmp} to i64"));
                self.drop_string_value(&left)?;
                self.drop_string_value(&right)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::StrClone => {
                let text = self.gen_expr_no_move(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_str_clone(ptr {ptr}, i64 {len})"
                ));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {len}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::StrContains => {
                let left = self.gen_expr(&args[0])?;
                let right = self.gen_expr(&args[1])?;
                let (left_ptr, left_len) = self.string_parts(&left)?;
                let (right_ptr, right_len) = self.string_parts(&right)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i32 @saq_str_contains(ptr {left_ptr}, i64 {left_len}, ptr {right_ptr}, i64 {right_len})"
                ));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                self.drop_string_value(&left)?;
                self.drop_string_value(&right)?;
                Ok(Value {
                    repr: extended,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::StrStarts => {
                let value = self.gen_expr(&args[0])?;
                let prefix = self.gen_expr(&args[1])?;
                let (value_ptr, value_len) = self.string_parts(&value)?;
                let (prefix_ptr, prefix_len) = self.string_parts(&prefix)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i32 @saq_str_starts_with(ptr {value_ptr}, i64 {value_len}, ptr {prefix_ptr}, i64 {prefix_len})"
                ));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                self.drop_string_value(&value)?;
                self.drop_string_value(&prefix)?;
                Ok(Value {
                    repr: extended,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::StrEnds => {
                let value = self.gen_expr(&args[0])?;
                let suffix = self.gen_expr(&args[1])?;
                let (value_ptr, value_len) = self.string_parts(&value)?;
                let (suffix_ptr, suffix_len) = self.string_parts(&suffix)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i32 @saq_str_ends_with(ptr {value_ptr}, i64 {value_len}, ptr {suffix_ptr}, i64 {suffix_len})"
                ));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                self.drop_string_value(&value)?;
                self.drop_string_value(&suffix)?;
                Ok(Value {
                    repr: extended,
                    ty: Ty::Bool,
                })
            }
            Intrinsic::Base64Encode | Intrinsic::Base64Decode | Intrinsic::HexEncode | Intrinsic::HexDecode | Intrinsic::UrlEncode | Intrinsic::UrlDecode => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let symbol = match intrinsic {
                    Intrinsic::Base64Encode => "saq_base64_encode",
                    Intrinsic::Base64Decode => "saq_base64_decode",
                    Intrinsic::HexEncode => "saq_hex_encode",
                    Intrinsic::HexDecode => "saq_hex_decode",
                    Intrinsic::UrlEncode => "saq_url_encode",
                    Intrinsic::UrlDecode => "saq_url_decode",
                    _ => unreachable!(),
                };
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @{symbol}(ptr {ptr}, i64 {len}, ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                self.drop_string_value(&text)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::PathJoin => {
                let a = self.gen_expr(&args[0])?;
                let b = self.gen_expr(&args[1])?;
                let (ap, al) = self.string_parts(&a)?;
                let (bp, bl) = self.string_parts(&b)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_path_join(ptr {ap}, i64 {al}, ptr {bp}, i64 {bl}, ptr {out_len})"));
                let len = self.temp();
                self.emit(&format!("{len} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {len}, 1"));
                self.drop_string_value(&a)?;
                self.drop_string_value(&b)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::PathDirname | Intrinsic::PathBasename | Intrinsic::PathExtension | Intrinsic::DirList => {
                let path = self.gen_expr(&args[0])?;
                let (pp, pl) = self.string_parts(&path)?;
                let symbol = match intrinsic {
                    Intrinsic::PathDirname => "saq_path_dirname",
                    Intrinsic::PathBasename => "saq_path_basename",
                    Intrinsic::PathExtension => "saq_path_extension",
                    Intrinsic::DirList => "saq_dir_list",
                    _ => unreachable!(),
                };
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @{symbol}(ptr {pp}, i64 {pl}, ptr {out_len})"));
                let len = self.temp();
                self.emit(&format!("{len} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {len}, 1"));
                self.drop_string_value(&path)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::DirCreate | Intrinsic::DirRemove | Intrinsic::FileRemove | Intrinsic::IsDir => {
                let path = self.gen_expr(&args[0])?;
                let (pp, pl) = self.string_parts(&path)?;
                let symbol = match intrinsic {
                    Intrinsic::DirCreate => "saq_dir_create",
                    Intrinsic::DirRemove => "saq_dir_remove",
                    Intrinsic::FileRemove => "saq_file_remove",
                    Intrinsic::IsDir => "saq_is_dir",
                    _ => unreachable!(),
                };
                let result = self.temp();
                self.emit(&format!("{result} = call i32 @{symbol}(ptr {pp}, i64 {pl})"));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                self.drop_string_value(&path)?;
                Ok(Value { repr: extended, ty: Ty::Bool })
            }
            Intrinsic::FileRename => {
                let old = self.gen_expr(&args[0])?;
                let new = self.gen_expr(&args[1])?;
                let (op, ol) = self.string_parts(&old)?;
                let (np, nl) = self.string_parts(&new)?;
                let result = self.temp();
                self.emit(&format!("{result} = call i32 @saq_file_rename(ptr {op}, i64 {ol}, ptr {np}, i64 {nl})"));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                self.drop_string_value(&old)?;
                self.drop_string_value(&new)?;
                Ok(Value { repr: extended, ty: Ty::Bool })
            }
            Intrinsic::FileAppend => {
                let path = self.gen_expr(&args[0])?;
                let data = self.gen_expr(&args[1])?;
                let (pp, pl) = self.string_parts(&path)?;
                let (dp, dl) = self.string_parts(&data)?;
                let result = self.temp();
                self.emit(&format!("{result} = call i32 @saq_file_append(ptr {pp}, i64 {pl}, ptr {dp}, i64 {dl})"));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                self.drop_string_value(&path)?;
                self.drop_string_value(&data)?;
                Ok(Value { repr: extended, ty: Ty::Bool })
            }
            Intrinsic::ParseF64 => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let result = self.temp();
                self.emit(&format!("{result} = call double @saq_parse_f64(ptr {ptr}, i64 {len})"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::F64 })
            }
            Intrinsic::F64ToString => {
                let value = self.gen_expr(&args[0])?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_f64_to_string(double {}, ptr {out_len})", value.repr));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::Compress | Intrinsic::Decompress => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let symbol = if intrinsic == Intrinsic::Compress { "saq_compress" } else { "saq_decompress" };
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @{symbol}(ptr {ptr}, i64 {len}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::StrFromBytes => {
                let ptr = self.gen_expr(&args[0])?;
                let len = self.gen_expr(&args[1])?;
                let len = self.coerce_to_i64(&len)?;
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_str_clone(ptr {}, i64 {len})", ptr.repr));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {len}, 1"));
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::Sha256 | Intrinsic::Sha512 => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let symbol = if intrinsic == Intrinsic::Sha256 { "saq_sha256" } else { "saq_sha512" };
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @{symbol}(ptr {ptr}, i64 {len}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::HmacSha256 => {
                let key = self.gen_expr(&args[0])?;
                let data = self.gen_expr(&args[1])?;
                let (kptr, klen) = self.string_parts(&key)?;
                let (dptr, dlen) = self.string_parts(&data)?;
                let out_len = self.alloca("i64");
                let result_data = self.temp();
                self.emit(&format!("{result_data} = call ptr @saq_hmac_sha256(ptr {kptr}, i64 {klen}, ptr {dptr}, i64 {dlen}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {result_data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&key)?;
                self.drop_string_value(&data)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::StrFindByte => {
                let text = self.gen_expr(&args[0])?;
                let byte = self.gen_expr(&args[1])?;
                let byte = self.coerce_to_i64(&byte)?;
                let (ptr, len) = self.string_parts(&text)?;
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_str_find_byte(ptr {ptr}, i64 {len}, i64 {byte})"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::I64 })
            }
            Intrinsic::StrLine => {
                let text = self.gen_expr(&args[0])?;
                let index = self.gen_expr(&args[1])?;
                let index = self.coerce_to_i64(&index)?;
                let (ptr, len) = self.string_parts(&text)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_str_line(ptr {ptr}, i64 {len}, ptr {out_len}, i64 {index})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::BufferAppend => {
                let buf = self.gen_expr(&args[0])?;
                let text = self.gen_expr(&args[1])?;
                let (ptr, len) = self.string_parts(&text)?;
                self.emit(&format!("call void @saq_buffer_append(ptr {}, ptr {ptr}, i64 {len})", buf.repr));
                self.drop_string_value(&text)?;
                Ok(Value::void())
            }
            Intrinsic::StrHash => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_str_hash(ptr {ptr}, i64 {len})"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::U64 })
            }
            Intrinsic::HttpGet => {
                let url = self.gen_expr(&args[0])?;
                let (up, ul) = self.string_parts(&url)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_http_get(ptr {up}, i64 {ul}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&url)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::HttpPost => {
                let url = self.gen_expr(&args[0])?;
                let body = self.gen_expr(&args[1])?;
                let (up, ul) = self.string_parts(&url)?;
                let (bp, bl) = self.string_parts(&body)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_http_post(ptr {up}, i64 {ul}, ptr {bp}, i64 {bl}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&url)?;
                self.drop_string_value(&body)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::HttpServe => {
                let port = self.gen_expr(&args[0])?;
                let port = self.coerce_to_i64(&port)?;
                let handler = self.gen_expr(&args[1])?;
                self.emit(&format!("call void @saq_http_serve(i64 {port}, ptr {})", handler.repr));
                Ok(Value::void())
            }
            Intrinsic::HashBytes => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_hash_bytes(ptr {ptr}, i64 {len})"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::U64 })
            }
            Intrinsic::Dlopen => {
                let path = self.gen_expr(&args[0])?;
                let (pp, pl) = self.string_parts(&path)?;
                let result = self.temp();
                self.emit(&format!("{result} = call ptr @saq_dlopen(ptr {pp}, i64 {pl})"));
                self.drop_string_value(&path)?;
                Ok(Value { repr: result, ty: Ty::Ptr(Box::new(Ty::U8)) })
            }
            Intrinsic::Dlsym => {
                let handle = self.gen_expr(&args[0])?;
                let symbol = self.gen_expr(&args[1])?;
                let (sp, sl) = self.string_parts(&symbol)?;
                let result = self.temp();
                self.emit(&format!("{result} = call ptr @saq_dlsym(ptr {}, ptr {sp}, i64 {sl})", handle.repr));
                self.drop_string_value(&symbol)?;
                Ok(Value { repr: result, ty: Ty::Ptr(Box::new(Ty::U8)) })
            }
            Intrinsic::Dlclose => {
                let handle = self.gen_expr(&args[0])?;
                let result = self.temp();
                self.emit(&format!("{result} = call i64 @saq_dlclose(ptr {})", handle.repr));
                Ok(Value { repr: result, ty: Ty::I64 })
            }
            Intrinsic::Dlerror => {
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_dlerror(ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::IpIsIpv4 | Intrinsic::IpIsIpv6 | Intrinsic::IpIsLoopback | Intrinsic::IpIsPrivate | Intrinsic::IpIsMulticast => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let symbol = match intrinsic {
                    Intrinsic::IpIsIpv4 => "saq_ip_is_ipv4",
                    Intrinsic::IpIsIpv6 => "saq_ip_is_ipv6",
                    Intrinsic::IpIsLoopback => "saq_ip_is_loopback",
                    Intrinsic::IpIsPrivate => "saq_ip_is_private",
                    Intrinsic::IpIsMulticast => "saq_ip_is_multicast",
                    _ => unreachable!(),
                };
                let result = self.temp();
                self.emit(&format!("{result} = call i32 @{symbol}(ptr {ptr}, i64 {len})"));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                Ok(Value { repr: extended, ty: Ty::Bool })
            }
            Intrinsic::DnsResolve => {
                let host = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&host)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_dns_resolve(ptr {ptr}, i64 {len}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&host)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::StrToUpper | Intrinsic::StrToLower | Intrinsic::StrTrim => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let symbol = match intrinsic {
                    Intrinsic::StrToUpper => "saq_str_to_upper",
                    Intrinsic::StrToLower => "saq_str_to_lower",
                    Intrinsic::StrTrim => "saq_str_trim",
                    _ => unreachable!(),
                };
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @{symbol}(ptr {ptr}, i64 {len}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::StrSubstring => {
                let text = self.gen_expr(&args[0])?;
                let start = self.gen_expr(&args[1])?;
                let start = self.coerce_to_i64(&start)?;
                let length = self.gen_expr(&args[2])?;
                let length = self.coerce_to_i64(&length)?;
                let (ptr, len) = self.string_parts(&text)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_str_substring(ptr {ptr}, i64 {len}, i64 {start}, i64 {length}, ptr {out_len})"));
                let out_length = self.temp();
                self.emit(&format!("{out_length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {out_length}, 1"));
                self.drop_string_value(&text)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::StrReplace => {
                let text = self.gen_expr(&args[0])?;
                let from = self.gen_expr(&args[1])?;
                let to = self.gen_expr(&args[2])?;
                let (tp, tl) = self.string_parts(&text)?;
                let (fp, fl) = self.string_parts(&from)?;
                let (top, tol) = self.string_parts(&to)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_str_replace(ptr {tp}, i64 {tl}, ptr {fp}, i64 {fl}, ptr {top}, i64 {tol}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&text)?;
                self.drop_string_value(&from)?;
                self.drop_string_value(&to)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::StrCopyTo => {
                let dst = self.gen_expr(&args[0])?;
                let text = self.gen_expr(&args[1])?;
                let (ptr, len) = self.string_parts(&text)?;
                self.emit(&format!("call void @saq_str_copy_to(ptr {}, ptr {ptr}, i64 {len})", dst.repr));
                self.drop_string_value(&text)?;
                Ok(Value::void())
            }
            Intrinsic::StrConcat => {
                let a = self.gen_expr(&args[0])?;
                let b = self.gen_expr(&args[1])?;
                let (ap, al) = self.string_parts(&a)?;
                let (bp, bl) = self.string_parts(&b)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_str_concat(ptr {ap}, i64 {al}, ptr {bp}, i64 {bl}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&a)?;
                self.drop_string_value(&b)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::NetInterfaces => {
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @saq_net_interfaces(ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::NetInterfaceAddresses | Intrinsic::NetInterfaceMac => {
                let name = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&name)?;
                let symbol = if intrinsic == Intrinsic::NetInterfaceAddresses { "saq_net_interface_addresses" } else { "saq_net_interface_mac" };
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!("{data} = call ptr @{symbol}(ptr {ptr}, i64 {len}, ptr {out_len})"));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!("{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"));
                let result = self.temp();
                self.emit(&format!("{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"));
                self.drop_string_value(&name)?;
                Ok(Value { repr: result, ty: Ty::String })
            }
            Intrinsic::NetInterfaceIsUp => {
                let name = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&name)?;
                let result = self.temp();
                self.emit(&format!("{result} = call i32 @saq_net_interface_is_up(ptr {ptr}, i64 {len})"));
                let byte = self.temp();
                self.emit(&format!("{byte} = icmp ne i32 {result}, 0"));
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i1 {byte} to i8"));
                self.drop_string_value(&name)?;
                Ok(Value { repr: extended, ty: Ty::Bool })
            }
            Intrinsic::ParseI64 => {
                let text = self.gen_expr(&args[0])?;
                let (ptr, len) = self.string_parts(&text)?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_parse_i64(ptr {ptr}, i64 {len})"
                ));
                self.drop_string_value(&text)?;
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::I64ToString => {
                let value = self.gen_expr(&args[0])?;
                let value = self.coerce_to_i64(&value)?;
                let out_len = self.alloca("i64");
                let data = self.temp();
                self.emit(&format!(
                    "{data} = call ptr @saq_i64_to_string(i64 {value}, ptr {out_len})"
                ));
                let length = self.temp();
                self.emit(&format!("{length} = load i64, ptr {out_len}"));
                let pair = self.temp();
                self.emit(&format!(
                    "{pair} = insertvalue {{ ptr, i64 }} undef, ptr {data}, 0"
                ));
                let result = self.temp();
                self.emit(&format!(
                    "{result} = insertvalue {{ ptr, i64 }} {pair}, i64 {length}, 1"
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::String,
                })
            }
            Intrinsic::Sin | Intrinsic::Cos | Intrinsic::Tan | Intrinsic::Exp | Intrinsic::Log => {
                let value = self.gen_expr(&args[0])?;
                let result = self.temp();
                let function = match intrinsic {
                    Intrinsic::Sin => "sin",
                    Intrinsic::Cos => "cos",
                    Intrinsic::Tan => "tan",
                    Intrinsic::Exp => "exp",
                    Intrinsic::Log => "log",
                    _ => unreachable!(),
                };
                self.emit(&format!("{result} = call double @{function}(double {})", value.repr));
                Ok(Value { repr: result, ty: Ty::F64 })
            }
            Intrinsic::PowF64 => {
                let base = self.gen_expr(&args[0])?;
                let exp = self.gen_expr(&args[1])?;
                let result = self.temp();
                self.emit(&format!("{result} = call double @pow(double {}, double {})", base.repr, exp.repr));
                Ok(Value { repr: result, ty: Ty::F64 })
            }
            Intrinsic::Sqrt | Intrinsic::Floor | Intrinsic::Ceil | Intrinsic::Abs => {
                let value = self.gen_expr(&args[0])?;
                let ty = value.ty.clone();
                let llvm_ty = layout::llvm_ty(self.backend.program, &ty, &self.subst)?;
                let name = self.temp();
                let intrinsic_name = match (intrinsic, ty.is_float()) {
                    (Intrinsic::Sqrt, true) => "llvm.sqrt",
                    (Intrinsic::Floor, true) => "llvm.floor",
                    (Intrinsic::Ceil, true) => "llvm.ceil",
                    (Intrinsic::Abs, true) => "llvm.fabs",
                    (Intrinsic::Abs, false) => {
                        let negative = self.temp();
                        self.emit(&format!(
                            "{negative} = icmp slt {llvm_ty} {}, 0",
                            value.repr
                        ));
                        let negated = self.temp();
                        self.emit(&format!("{negated} = sub {llvm_ty} 0, {}", value.repr));
                        let result = self.temp();
                        self.emit(&format!(
                            "{result} = select i1 {negative}, {llvm_ty} {negated}, {llvm_ty} {}",
                            value.repr
                        ));
                        return Ok(Value { repr: result, ty });
                    }
                    _ => return Err(format!("intrinsic {intrinsic:?} is not numeric")),
                };
                self.emit(&format!(
                    "{name} = call {llvm_ty} @{intrinsic_name}.{}({llvm_ty} {})",
                    if ty == Ty::F32 { "f32" } else { "f64" },
                    value.repr
                ));
                Ok(Value { repr: name, ty })
            }
            Intrinsic::YieldNow => {
                let task = self.temp();
                self.emit(&format!("{task} = call ptr @saq_task_yield()"));
                Ok(Value {
                    repr: task,
                    ty: result_ty.clone(),
                })
            }
            Intrinsic::AllocBalance => {
                let value = self.temp();
                self.emit(&format!("{value} = call i64 @saq_live_allocations()"));
                Ok(Value {
                    repr: value,
                    ty: Ty::I64,
                })
            }
            Intrinsic::TaskPoll => {
                let value = self.gen_expr_no_move(&args[0])?;
                let task = match &value.ty {
                    Ty::Ref { .. } => {
                        let task = self.temp();
                        self.emit(&format!("{task} = load ptr, ptr {}", value.repr));
                        task
                    }
                    _ => value.repr,
                };
                let status = self.temp();
                self.emit(&format!("{status} = call i32 @saq_task_poll(ptr {task})"));
                let extended = self.temp();
                self.emit(&format!("{extended} = sext i32 {status} to i64"));
                Ok(Value {
                    repr: extended,
                    ty: Ty::I64,
                })
            }
            Intrinsic::TaskCancel => {
                let reference = self.gen_expr(&args[0])?;
                let task = self.temp();
                self.emit(&format!("{task} = load ptr, ptr {}", reference.repr));
                self.emit(&format!("call void @saq_task_cancel(ptr {task})"));
                Ok(Value::void())
            }
            Intrinsic::RcNew | Intrinsic::GcNew => {
                let value = self.gen_expr(&args[0])?;
                let inner = match result_ty {
                    Ty::Rc(inner) | Ty::Gc(inner) => (**inner).clone(),
                    _ => return Err("smart pointer result type mismatch".into()),
                };
                let llvm_ty = layout::llvm_ty(self.backend.program, &inner, &self.subst)?;
                let slot = self.alloca(&llvm_ty);
                self.emit(&format!("store {llvm_ty} {}, ptr {slot}", value.repr));
                let size = layout::layout(self.backend.program, &inner, &self.subst, 0)?.size;
                let drop = self.backend.ensure_smart_drop(&inner, &self.subst)?;
                let drop_ref = if drop == "null" {
                    "null".to_string()
                } else {
                    format!("@{drop}")
                };
                let result = self.temp();
                let function = if intrinsic == Intrinsic::RcNew {
                    "saq_rc_new"
                } else {
                    "saq_gc_new"
                };
                self.emit(&format!(
                    "{result} = call ptr @{function}(i64 {size}, ptr {drop_ref}, ptr {slot})"
                ));
                if ty_needs_drop(self.backend.program, &inner, &self.subst) {
                    self.emit(&format!("store {llvm_ty} zeroinitializer, ptr {slot}"));
                }
                Ok(Value {
                    repr: result,
                    ty: result_ty.clone(),
                })
            }
            Intrinsic::RcClone | Intrinsic::RcGet | Intrinsic::RcCount | Intrinsic::GcGet => {
                let reference = self.gen_expr(&args[0])?;
                let payload = self.temp();
                self.emit(&format!("{payload} = load ptr, ptr {}", reference.repr));
                match intrinsic {
                    Intrinsic::RcClone => {
                        let result = self.temp();
                        self.emit(&format!(
                            "{result} = call ptr @saq_rc_retain(ptr {payload})"
                        ));
                        Ok(Value {
                            repr: result,
                            ty: result_ty.clone(),
                        })
                    }
                    Intrinsic::RcCount => {
                        let result = self.temp();
                        self.emit(&format!("{result} = call i64 @saq_rc_count(ptr {payload})"));
                        Ok(Value {
                            repr: result,
                            ty: Ty::I64,
                        })
                    }
                    Intrinsic::GcGet => {
                        let result = self.temp();
                        self.emit(&format!("{result} = call ptr @saq_gc_get(ptr {payload})"));
                        Ok(Value {
                            repr: result,
                            ty: result_ty.clone(),
                        })
                    }
                    _ => Ok(Value {
                        repr: payload,
                        ty: result_ty.clone(),
                    }),
                }
            }
            Intrinsic::GcCollect
            | Intrinsic::GcCollectConcurrent
            | Intrinsic::GcLive
            | Intrinsic::GcMoves
            | Intrinsic::GcMarkers
            | Intrinsic::GcParallelCollections => {
                let result = self.temp();
                let function = match intrinsic {
                    Intrinsic::GcCollect => "saq_gc_collect",
                    Intrinsic::GcCollectConcurrent => "saq_gc_collect_concurrent",
                    Intrinsic::GcLive => "saq_gc_live",
                    Intrinsic::GcMarkers => "saq_gc_markers",
                    Intrinsic::GcParallelCollections => "saq_gc_parallel_collections",
                    _ => "saq_gc_moves",
                };
                self.emit(&format!("{result} = call i64 @{function}()"));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::GcStress => {
                let threads = self.gen_expr(&args[0])?;
                let iterations = self.gen_expr(&args[1])?;
                let result = self.temp();
                self.emit(&format!(
                    "{result} = call i64 @saq_gc_stress(i64 {}, i64 {})",
                    threads.repr, iterations.repr
                ));
                Ok(Value {
                    repr: result,
                    ty: Ty::I64,
                })
            }
            Intrinsic::Min | Intrinsic::Max => {
                let left = self.gen_expr(&args[0])?;
                let right = self.gen_expr(&args[1])?;
                let ty = left.ty.clone();
                let llvm_ty = layout::llvm_ty(self.backend.program, &ty, &self.subst)?;
                let predicate = if ty.is_float() {
                    if intrinsic == Intrinsic::Min {
                        "olt"
                    } else {
                        "ogt"
                    }
                } else if ty.is_signed() {
                    if intrinsic == Intrinsic::Min {
                        "slt"
                    } else {
                        "sgt"
                    }
                } else {
                    if intrinsic == Intrinsic::Min {
                        "ult"
                    } else {
                        "ugt"
                    }
                };
                let cmp = self.temp();
                if ty.is_float() {
                    self.emit(&format!(
                        "{cmp} = fcmp {predicate} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                } else {
                    self.emit(&format!(
                        "{cmp} = icmp {predicate} {llvm_ty} {}, {}",
                        left.repr, right.repr
                    ));
                }
                let result = self.temp();
                self.emit(&format!(
                    "{result} = select i1 {cmp}, {llvm_ty} {}, {llvm_ty} {}",
                    left.repr, right.repr
                ));
                Ok(Value { repr: result, ty })
            }
        }
    }

    fn string_parts(&mut self, value: &Value) -> Result<(String, String), String> {
        if !matches!(value.ty, Ty::String) {
            return Err(format!("expected string, found `{}`", value.ty));
        }
        let ptr = self.temp();
        let len = self.temp();
        self.emit(&format!(
            "{ptr} = extractvalue {{ ptr, i64 }} {}, 0",
            value.repr
        ));
        self.emit(&format!(
            "{len} = extractvalue {{ ptr, i64 }} {}, 1",
            value.repr
        ));
        Ok((ptr, len))
    }

    fn drop_string_value(&mut self, value: &Value) -> Result<(), String> {
        if !matches!(value.ty, Ty::String) {
            return Ok(());
        }
        let (ptr, _) = self.string_parts(value)?;
        self.emit(&format!("call void @saq_str_free(ptr {ptr})"));
        Ok(())
    }

    fn print_value(&mut self, value: &Value) -> Result<(), String> {
        match &value.ty {
            Ty::String => {
                let (ptr, len) = self.string_parts(value)?;
                self.emit(&format!("call void @saq_print_str(ptr {ptr}, i64 {len})"));
            }
            Ty::Bool => {
                let extended = self.temp();
                self.emit(&format!("{extended} = zext i8 {} to i64", value.repr));
                self.emit(&format!("call void @saq_print_bool(i64 {extended})"));
            }
            Ty::I64 | Ty::U64 | Ty::Usize => {
                let runtime = if matches!(value.ty, Ty::I64) {
                    "saq_print_i64"
                } else {
                    "saq_print_u64"
                };
                self.emit(&format!("call void @{runtime}(i64 {})", value.repr));
            }
            Ty::I8 | Ty::I16 | Ty::I32 => {
                let llvm_ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                let extended = self.temp();
                self.emit(&format!(
                    "{extended} = sext {llvm_ty} {} to i64",
                    value.repr
                ));
                self.emit(&format!("call void @saq_print_i64(i64 {extended})"));
            }
            Ty::U8 | Ty::U16 | Ty::U32 => {
                let llvm_ty = layout::llvm_ty(self.backend.program, &value.ty, &self.subst)?;
                let extended = self.temp();
                self.emit(&format!(
                    "{extended} = zext {llvm_ty} {} to i64",
                    value.repr
                ));
                self.emit(&format!("call void @saq_print_u64(i64 {extended})"));
            }
            Ty::F32 => {
                let extended = self.temp();
                self.emit(&format!(
                    "{extended} = fpext float {} to double",
                    value.repr
                ));
                self.emit(&format!("call void @saq_print_f64(double {extended})"));
            }
            Ty::F64 => {
                self.emit(&format!("call void @saq_print_f64(double {})", value.repr));
            }
            Ty::Char => {
                self.emit(&format!("call void @saq_print_char(i32 {})", value.repr));
            }
            other => return Err(format!("cannot print `{other}`")),
        }
        Ok(())
    }
}

fn collect_pattern_bindings(pattern: &HirPattern, out: &mut Vec<(LocalId, Ty)>) {
    match &pattern.kind {
        HirPatternKind::Binding { slot, .. } => out.push((*slot, pattern.ty.clone())),
        HirPatternKind::Enum { payload, .. } => {
            for pattern in payload {
                collect_pattern_bindings(pattern, out);
            }
        }
        HirPatternKind::Or(alternatives) => {
            for pattern in alternatives {
                collect_pattern_bindings(pattern, out);
            }
        }
        _ => {}
    }
}

fn patterns_bind(pattern: &HirPattern) -> bool {
    match &pattern.kind {
        HirPatternKind::Binding { .. } => true,
        HirPatternKind::Enum { payload, .. } => payload.iter().any(patterns_bind),
        HirPatternKind::Or(alternatives) => alternatives.iter().any(patterns_bind),
        _ => false,
    }
}

fn dyn_upcast_vtable_map(
    program: &HirProgram,
    source: &[saq_semantic::ty::DynTrait],
    target: &[saq_semantic::ty::DynTrait],
) -> Result<Vec<usize>, String> {
    saq_semantic::hir::dyn_upcast_map(program, source, target)
        .ok_or_else(|| "target traits are not a subset of the source vtable".into())
}

fn vtable_size(program: &HirProgram, traits: &[String]) -> Result<usize, String> {
    let mut size = 0usize;
    for trait_id in traits {
        size += program
            .traits
            .get(trait_id)
            .ok_or_else(|| format!("unknown trait `{trait_id}`"))?
            .methods
            .len();
    }
    Ok(size.max(1))
}

fn vtable_offset(
    program: &HirProgram,
    traits: &[String],
    trait_id: &str,
    method: usize,
) -> Result<usize, String> {
    let mut offset = 0usize;
    for id in traits {
        let definition = program
            .traits
            .get(id)
            .ok_or_else(|| format!("unknown trait `{id}`"))?;
        if id == trait_id {
            return Ok(offset + method);
        }
        offset += definition.methods.len();
    }
    Err(format!(
        "trait `{trait_id}` is not part of the trait object"
    ))
}

fn assign_binary(op: saq_ast::AssignOp) -> saq_ast::BinaryOp {
    use saq_ast::AssignOp::*;
    match op {
        Add => saq_ast::BinaryOp::Add,
        Sub => saq_ast::BinaryOp::Sub,
        Mul => saq_ast::BinaryOp::Mul,
        Div => saq_ast::BinaryOp::Div,
        Rem => saq_ast::BinaryOp::Rem,
        BitAnd => saq_ast::BinaryOp::BitAnd,
        BitOr => saq_ast::BinaryOp::BitOr,
        BitXor => saq_ast::BinaryOp::BitXor,
        Shl => saq_ast::BinaryOp::Shl,
        Shr => saq_ast::BinaryOp::Shr,
        Assign => saq_ast::BinaryOp::Add,
    }
}

fn subst_from_args(generics: &[GenericInfo], types: &[Ty], consts: &[u64]) -> Subst {
    let mut subst = Subst::default();
    let mut type_index = 0;
    let mut const_index = 0;
    for generic in generics {
        match generic.kind {
            GenericKind::Type | GenericKind::Constructor(_) => {
                if let Some(ty) = types.get(type_index) {
                    subst.types.insert(generic.name.clone(), ty.clone());
                }
                type_index += 1;
            }
            GenericKind::Const(_) => {
                if let Some(value) = consts.get(const_index) {
                    subst.consts.insert(generic.name.clone(), *value);
                }
                const_index += 1;
            }
            GenericKind::Lifetime => {}
        }
    }
    subst
}

fn llvm_int_ty(ty: &Ty) -> Result<String, String> {
    Ok(match ty {
        Ty::Bool | Ty::I8 | Ty::U8 => "i8".into(),
        Ty::I16 | Ty::U16 => "i16".into(),
        Ty::I32 | Ty::U32 | Ty::Char => "i32".into(),
        Ty::I64 | Ty::U64 | Ty::Usize => "i64".into(),
        Ty::Error => return Err("type error".into()),
        other => return Err(format!("`{other}` is not an integer")),
    })
}

fn int_bits(ty: &Ty) -> Result<u32, String> {
    Ok(match ty {
        Ty::Bool | Ty::I8 | Ty::U8 => 8,
        Ty::I16 | Ty::U16 => 16,
        Ty::I32 | Ty::U32 | Ty::Char => 32,
        Ty::I64 | Ty::U64 | Ty::Usize => 64,
        other => return Err(format!("`{other}` is not an integer")),
    })
}

fn int_constant(value: u128, ty: &Ty) -> Result<String, String> {
    match ty {
        Ty::Bool => Ok(if value != 0 { "1".into() } else { "0".into() }),
        Ty::I8 | Ty::U8 => Ok(format!("{}", value as u8)),
        Ty::I16 | Ty::U16 => Ok(format!("{}", value as u16)),
        Ty::I32 | Ty::U32 | Ty::Char => Ok(format!("{}", value as u32)),
        Ty::I64 | Ty::U64 | Ty::Usize => Ok(format!("{}", value as u64)),
        Ty::Error => Err("type error".into()),
        other => Err(format!("`{other}` is not an integer type")),
    }
}

fn float_constant(value: f64, ty: &Ty) -> Result<String, String> {
    match ty {
        Ty::F32 => Ok(format!("{:.9e}", value as f32)),
        Ty::F64 => Ok(format!("{:.17e}", value)),
        other => Err(format!("`{other}` is not a float type")),
    }
}

fn resilient_accessor_symbol(module: &str, name: &str, field: &str, args: &[Ty]) -> String {
    let base = format!(
        "saq_resilient_get_{}_{}_{}",
        mangle_module(module),
        sanitize(name),
        sanitize(field)
    );
    if args.is_empty() {
        base
    } else {
        let suffix = instantiation_suffix(args, &[]);
        format!(
            "{base}_g{}",
            &saq_common::hash_bytes(suffix.as_bytes())[..8]
        )
    }
}

fn resilient_ref_symbol(module: &str, name: &str, field: &str, args: &[Ty]) -> String {
    let base = format!(
        "saq_resilient_ref_{}_{}_{}",
        mangle_module(module),
        sanitize(name),
        sanitize(field)
    );
    if args.is_empty() {
        base
    } else {
        let suffix = instantiation_suffix(args, &[]);
        format!(
            "{base}_g{}",
            &saq_common::hash_bytes(suffix.as_bytes())[..8]
        )
    }
}

fn resilient_setter_symbol(module: &str, name: &str, field: &str, args: &[Ty]) -> String {
    let base = format!(
        "saq_resilient_set_{}_{}_{}",
        mangle_module(module),
        sanitize(name),
        sanitize(field)
    );
    if args.is_empty() {
        base
    } else {
        let suffix = instantiation_suffix(args, &[]);
        format!(
            "{base}_g{}",
            &saq_common::hash_bytes(suffix.as_bytes())[..8]
        )
    }
}
