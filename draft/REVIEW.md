# Saq Repository Review

Date: 2026-12-04  
Scope: full workspace (`crates/*`), build system, runtime, server, CLI, tests, docs.  
Environment: macOS (Apple Silicon), Rust stable toolchain, clang available.

## 1. Baseline

- `cargo build --workspace`: **passed** (dev profile).
- `cargo test --workspace`: **passed** (all workspace test suites; exit code 0).
- `scripts/check.sh`: **passed** (build, workspace tests, `saq test .` conformance, multi-module project, single-file example, ABI metadata).
- `cargo fmt --check`: **passed**.
- `cargo clippy --workspace --all-targets`: **failed** because a deny-level lint triggers in `saq-lexer` tests:
  - `crates/saq-lexer/src/lib.rs:1006`: `3.14` is flagged as `clippy::approx_constant`.
  - This is a test-only value, but it prevents `clippy` from completing successfully.

## 2. High-priority findings

### H1. Clippy deny-level lint failure in lexer tests

- Location: `crates/saq-lexer/src/lib.rs:1006`
- Evidence: `cargo clippy --workspace --all-targets` ends with:
  - `error: approximate value of f{32, 64}::consts::PI found`
  - `error: could not compile saq-lexer (lib test)`
- Impact: any CI gate running clippy with default deny settings fails before producing a full report.
- Recommendation: use a non-PI-like float in the test (for example `3.14159` is still flagged; choose `2.71` or `1.234`), or annotate the test with `#[allow(clippy::approx_constant)]`.

### H2. Source-less binary package paths are not contained

- Location: `crates/saq-build/src/binary.rs`, `load()`
- Evidence:
  - `interface_path = bin_root.join(&entry.interface);`
  - `object_path = bin_root.join(&entry.object);`
  - No canonicalization or containment check against `bin_root`.
- Impact: a malicious or corrupted `.saq/bin/manifest.json` can point `interface`/`object` at arbitrary files outside the package, causing arbitrary JSON reads and arbitrary object-file linking.
- Recommendation: validate that both resolved paths are within `bin_root` (canonicalize or reject `..`, absolute paths, and separators), and reject entries whose module name is not a valid module path.

### H3. Server has no request-body or connection limits

- Location: `crates/saq-server/src/lib.rs`, `handle_connection()`
- Evidence:
  - `content_length` is parsed with `unwrap_or(0)` but is otherwise unbounded.
  - Body read loop allocates until `content_length` is reached.
  - Header limit is 64 KiB, but body size and connection duration are not limited.
- Impact: memory/CPU exhaustion (slowloris or large-body DoS) against a shared build server.
- Recommendation: enforce a maximum body size, read timeouts, and maximum connections per client.

## 3. Medium-priority findings

### M1. FileSystem capability is lexical only

- Location: `crates/saq-codegen/src/runtime.c`, `saq_path_is_within_root()` and `saq_fs_full_path()`
- Evidence:
  - Path checks reject `..` and absolute paths outside root.
  - No symlink resolution or TOCTOU protection.
- Impact: documented as a lexical sandbox, but callers may assume stronger isolation. Symlinked paths inside the root can escape it.
- Recommendation: either resolve/canonicalize paths before checking, or document clearly that the capability is lexical-only and not an OS sandbox. The docs already state this partially, but runtime behavior should match wording.

### M2. Path check is overly broad but not bypassable

- Location: `crates/saq-codegen/src/runtime.c`, `saq_path_is_within_root()`
- Evidence: `if (strstr(path, "..") != NULL) return 0;`
- Impact: legitimate file names containing `..` (for example `foo..bar`) are rejected. Not a security bypass, but a usability limitation.
- Recommendation: reject path components equal to `..`, not every substring.

### M3. Cache lock can be dropped by the wrong owner

- Location: `crates/saq-build/src/lib.rs`, `CacheLock::lock()` and `Drop`
- Evidence:
  - After 120 seconds, `lock()` returns a `CacheLock` without owning the file.
  - `Drop` unconditionally removes the lock file.
- Impact: under contention or stale locks, one process can delete another process's lock and allow concurrent compilation of the same action.
- Recommendation: track ownership (for example store and compare PID) and only remove the file if this process created it.

### M4. Large `Result` error variants

- Location: multiple crates; clippy reports `the Err-variant returned from this function is very large`.
- Impact: stack growth and copying overhead in error paths; not a correctness bug.
- Recommendation: box large error payloads or split error types.

### M5. Production `unwrap()`/`expect()` invariants

- Locations include:
  - `crates/saq-semantic/src/interface.rs` (serialization expects)
  - `crates/saq-semantic/src/program.rs` (module lookup expects)
  - `crates/saq-semantic/src/borrow/contracts.rs` (checked body expect)
  - `crates/saq-codegen/src/layout.rs`, `crates/saq-build/src/cas.rs`, `crates/saq-build/src/binary.rs`, `crates/saq-server/src/lib.rs`
- Impact: malformed internal state or unexpected input can panic instead of returning a diagnostic. Many remaining `unwrap()` calls are inside test code and are acceptable.
- Recommendation: convert production invariants to typed errors/diagnostics where the input is externally supplied.

### M6. Parser recursion can stack-overflow on deeply nested input

- Location: `crates/saq-parser/src/lib.rs` recursive-descent parser.
- Impact: a maliciously nested source file can crash the compiler process (DoS) instead of producing a diagnostic.
- Recommendation: add a nesting-depth limit or convert recursive productions to iterative parsing.

### M7. Runtime allocation paths abort on OOM

- Location: `crates/saq-codegen/src/runtime.c`, `saq_alloc()` and `saq_alloc_zeroed()`
- Evidence: allocation failure calls `saq_process_abort()`.
- Impact: out-of-memory conditions terminate the process rather than returning an error. Acceptable for a systems language runtime, but should be documented as a policy.
- Recommendation: document the abort-on-OOM policy; consider checked allocation APIs for FFI-facing or untrusted workloads.

## 4. Low-priority / hygiene findings

### L1. Clippy warning volume

- `cargo clippy` reports numerous style warnings (field reassignment, needless conditionals, large argument counts, missing `#[must_use]`, complex types, etc.).
- These do not block correctness, but they reduce signal from static analysis.

### L2. Pedantic lint findings

- Additional pedantic/nursery warnings include:
  - casting `u64` to `f64` may lose precision;
  - casting `u64` to `usize` may truncate on 32-bit targets;
  - functions with more than 7 arguments;
  - very long functions.
- Recommendation: fix the truncation-relevant casts first, then optionally enable a smaller lint set in CI.

### L3. Dependency vulnerability scan not performed

- `cargo audit` and `cargo deny` are not installed in this environment.
- Recommendation: run `cargo audit` in CI and track `Cargo.lock` updates.

### L4. TLS/registry defaults

- Registry clients support both `http://` and `https://`.
- HTTPS requires an explicit CA certificate (`registry.ca_cert` or `SAQ_REGISTRY_CA`).
- Impact: plaintext registries are acceptable for local development but should not be used for untrusted networks. This is already documented, but a warning when using `http://` for non-loopback hosts would harden defaults.

### L5. Server dashboard XSS hardening

- Location: `crates/saq-server/src/dashboard.rs`
- Evidence: dashboard inserts JSON-derived values into `innerHTML` without escaping.
- Impact: currently values are numeric counts, so practical risk is low, but future fields could introduce stored XSS.
- Recommendation: render through `textContent` or escape HTML.

## 5. Areas reviewed with no issues found

- Workspace builds successfully.
- All workspace tests pass.
- `scripts/check.sh` passes end-to-end.
- Formatting check passes.
- Lockfile checksum tampering is detected and repaired (see `crates/saq-build/tests/build.rs`).
- Registry TLS uses rustls with an explicit root store (no `danger_accept_invalid_certs` found).
- No raw `unsafe` blocks in Rust production code except tests and C runtime boundaries.

## 6. Suggested next steps

1. Fix H1 so clippy can run cleanly in CI.
2. Add containment validation for binary package paths (H2).
3. Add server request/body limits and timeouts (H3).
4. Decide whether FileSystem sandbox should be canonicalizing or remain explicitly lexical (M1).
5. Run `cargo audit`/`cargo deny` in CI (L3).
6. Track clippy warnings as non-blocking initially, then promote selected lints to deny.