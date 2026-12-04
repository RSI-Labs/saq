# 07 — Decisions, limitations and roadmap

## Decisions

### Textual LLVM IR + clang

Why: no hard dependency on a particular `libLLVM` version; works with the
installed Xcode/Homebrew clang; IR is inspectable; per-module `.o` and LTO are
still available through clang.

Trade-off: IR text is larger than bitcode; ThinLTO requires an explicit link
step (future).

### Poll-based async state machine

`async fn` lowers to:

```text
wrapper(args) -> ptr              // allocate heap frame + Task
poll(ptr task) -> i32             // state dispatch + body + await resume labels
```

Each await stores the child task, suspends the parent with state = resume id,
and returns pending; a later poll dispatches directly to the await check. The
runtime `block_on` drains waiting children recursively. The public ABI only sees
an opaque `ptr` Task handle; the frame/state layout never crosses a module.

Why: explicit state machine lowering without compiler/LLVM-version-specific
coroutine intrinsics, stable ABI, inspectable IR and deterministic cooperative
scheduling/cancellation.

### NLL region solver

The borrow checker builds a CFG and gives every loan a non-lexical region
derived from the points that can reach one of its uses. Reborrows carry parent
loans, so `&mut *r` can be used while the parent is reserved, but using the
parent while the child is live is rejected. Places include field/index
projections, allowing disjoint field borrows; dynamic indexes are treated
conservatively. Reference values flow through locals, branches, loops and
closures, and returned references are summarized back to argument loans at
call sites.

### Hybrid generics

Module-local generic calls are monomorphized. Cross-module calls to the safe
dictionary subset use a stable erased entry (`void(ptr dict, ptr ret, ptr args...)`)
with size/align/trait-method entries, so callers do not depend on instantiation
layouts. Unsupported bodies keep the previous `linkonce_odr` monomorphization
fallback with deterministic symbols. This preserves language coverage while
providing a stable cross-module generic ABI.

### Source-less binary module packages

A package can ship `.saq/bin/manifest.json` with per-module interface JSON and
precompiled objects. Consumers generate declaration-only stubs from the stable
interface, validate ABI version and target, and link the object without reading
the library source. The symbol hash is derived from the same module/function ID
as the defining build. This covers non-generic functions, erased-ABI generic functions, generic and
non-generic trait declarations with associated types, associated-type
constructors and supertraits, generic frozen structs, generic resilient structs
with exported per-instance getter/setter/ref accessors (including nested field
paths), generic and non-generic enums, and exported consts (with serialized
values). Non-erased generic functions are supported through an
exported-monomorphization ABI: the defining object contains concrete
instantiations reachable from its own module, the interface lists their stable
spellings, and consumers may only call those exported instances.

### Struct ABI policy

Public structs record `resilient` (default) or `frozen` in the module
interface. Frozen structs expose a stable declaration-order layout and can be consumed
from source-less binary modules. Explicitly annotated resilient structs expose scalar, Copy and non-Copy
fields through stable `saq_resilient_get_*`/`saq_resilient_set_*` accessors for
cross-module and binary reads/writes. Non-Copy getters move the field and zero
the source; setters drop the old field. Default-resilient structs remain opaque
and are rejected at the binary boundary until annotated. Unknown policies are
rejected with `S059`.

### FileSystem capability

`std.fs.FileSystem` is an explicit capability created from a root path. Secure
file APIs require `&FileSystem` and reject `..` or absolute paths outside the
root with a lexical sandbox; effect policy can additionally deny `io`. This is
compile-time capability checking plus a runtime path check, not a full OS
sandbox or namespace isolation.

### Source-level effect policy

Modules may declare `effect_policy { allow [...] ; deny [...] ; }`. The policy
is enforced per function/module with `E006`/`E007`; unknown effect names report
`S033`. Manifest-level allow/deny settings remain an additional project-wide
layer. Capability types and runtime sandboxing are not yet implemented.

### Custom Drop

A restricted `Drop` trait is supported for concrete structs. Generated drop
glue runs the user method before field destruction, then drops fields in
declaration order; locals drop in reverse declaration order. Generic and enum
Drop impls are rejected (`S061`), as is a non-`&mut Self`/non-void interface
(`S060`). Effects from `Drop::drop` propagate through implicit scope-exit
drops; explicit functions missing them report `E008`.

### Standard library I/O and synchronization

`std.io` provides file existence/read/write. `std.thread` provides
`spawn(fn() -> i64)`/`join`; `std.sync` provides unbounded channels and POSIX
mutexes. File operations return empty strings/bools on failure. These APIs use
the macOS/POSIX runtime and expose `[io]`, `[thread]` and `[sync]` effects.
Atomic `i64` operations, process id/run/exit, POSIX shared memory and blocking
TCP client/server connect/send/recv/close/listen/accept, blocking UDP
socket/bind/send/recv/close, nonblocking readiness helpers and TLS
client/server sessions (Network.framework, PKCS#12 server identities, system
trust verification, handshake timeouts) are implemented on macOS. OS-level
sandboxing is available through `std.sandbox.run(profile, task)`, which applies
a Seatbelt profile in a forked child before running a Saq task, and through
`[security] untrusted`/`profile` with an embedded entry-wrapper sandbox for
whole-process isolation.

### Registry, lockfile, signatures and vendor

Registry dependencies use semver resolution, a deterministic JSON bundle
protocol, BLAKE3 checksums, optional Ed25519 signatures, `saq.lock` pinning and
`saq vendor` trees. A registry bundle contains its own `saq.toml` plus sources;
the resolver recursively resolves transitive registry dependencies and picks one
version per package name. Vendored/package/bundle caches are checked before the
index, so lockfile reuse and offline builds avoid network access.

TLS/bearer auth, authenticated publish, Ed25519 signatures, lockfile pinning,
hosted `saq-server` registry endpoints, `/v1/discovery` mirror advertisement and
health/cooldown failover are implemented. The remaining distribution work is
public multi-region deployment, global key distribution and operational mirror
policy, not the local resolution/download/vendor path.

## Explicitly deferred

- Tuples, classes, inheritance, operator overloading, implicit conversions,
  implicit imports (excluded by the draft).
- General nonlinear affine invariants and unknown/interval coefficient
  symbols beyond bounded interval multiplication. Bounded `forall`/`exists`
  over scalar locals, symbolic heap cells, array elements, struct fields and
  nested quantifiers is covered.
- Comment reflow (ordinary comments are skipped by the lexer) and LSP code
  actions/workspace-wide refactors beyond rename and formatting.
- Public hosted registry deployment operations, multi-tenant key ceremonies,
  and transparency-log gossip beyond the signed per-registry key manifest.
- Additional Windows targets and long-running MSVC CRT soak coverage. Native
  x86-64 Windows CI is green (run 47028609413): full Rust tests, `saq test .`
  (62/62), runtime smoke filters, and `hello.exe`. See `docs/windows-ci.md`.
- Full SMT/theorem-prover contract verification beyond the built-in linear
  Fourier-Motzkin fragment and symbolic cells (nonlinear arithmetic,
  disjunctive loop invariants and arbitrary alias graphs). Bounded
  `forall`/`exists` over scalars, heap cells, array elements, struct fields
  and nested quantifiers is covered, together with linear inequality
  combination, cross-module affine call-site checks and two-reference swap
  contracts.
- Cross-version sharing beyond the stable interface/ABI boundary (e.g. generic
  layout or async-state-machine changes).

## Roadmap

1. **Language completeness**: tuple-free surfaces are intentional; add
   associated constants, richer const eval, `match` on references, and `?`-free
   error combinators.
2. **Backend**: bitcode/LTO, drop glue, improved vtable deduplication, native
   Windows execution.
3. **Build**: function-granular object splitting, advanced multi-region/quotas,
   public multi-region registry deployment, Windows linking.
4. **Tooling**: comment reflow, LSP code actions, and coverage of @test
   functions.
5. **Verification**: expanded conformance matrix, cross-version interface
   fixtures, long-running concurrency stress.
