# 04 — Build system

## Manifest

```toml
[package]
name = "demo"
version = "0.1.0"
entry = "src/main.saq"

[build]
optimization = "O2"          # O0/O1/O2/O3/debug/release
contracts = "runtime"        # runtime/static/off
target = "arm64-apple-darwin" # optional; default host
allowed_effects = []         # empty => all allowed
denied_effects = []
shared_abi = false           # opt in to cross-version object reuse (ABI_VERSION key)

[registry]
url = "https://127.0.0.1:7878"   # or SAQ_REGISTRY_URL
mirrors = ["https://mirror:7878"] # ordered fallback index/download sources
ca_cert = "ca.pem"                # private CA PEM for HTTPS (or SAQ_REGISTRY_CA)
token_file = ".registry-token"    # bearer token file (or token_env)
public_key = "..."                # legacy single Ed25519 public key (hex)
trusted_keys = [                  # multi-region pinned key ring
  { id = "eu-2026", public_key = "..." },
  { id = "us-2026", public_key = "..." },
]
root_keys = [                     # trust anchors for signed key manifests
  { id = "root-2026", public_key = "..." },
]
vendor = "vendor"                 # optional, default vendor/

[dependencies]
mathlib = { version = "^1.2" }                  # registry dependency
stringlib = { version = "=0.3.1", checksum = "..." } # pinned checksum
local = { path = "../local", version = "0.1.0" }    # path dependency
```

Dependency packages are loaded recursively from their own `saq.toml`; their
`src` roots participate in module lookup. Duplicate module names are rejected.
Cycles in the import graph are rejected.

## Registry dependencies, semver and lockfiles

Registry bundles are deterministic JSON:

```json
{ "name": "mathlib", "version": "1.2.0", "files": {
    "saq.toml": "...", "src/lib.saq": "..."
} }
```

The registry protocol is HTTP or HTTPS. When `auth_token` is configured on the
server, every request needs `Authorization: Bearer <token>`:

- `GET /v1/packages/<name>` → `{name, versions:[{version, checksum, signature, yanked}]}`
- `GET /v1/packages/<name>/<version>` → bundle bytes
- `GET /v1/discovery` → mirrors, regions and region keys
- `GET /v1/keys` → distributed `{regions, keys}`
- `POST /v1/packages` → publish `{name, version, bundle, signature, key_id}`

The client tries the configured `url` and each `mirrors` entry for both index
and download requests. It also calls `/v1/discovery` on the primary or configured
mirrors and merges advertised `mirrors` and named `regions` URLs into the source
set for the discovery TTL. `GET /v1/keys` and `/v1/discovery` distribute a
root-signed `key_manifest` with a monotonic `generation`, active/revoked key
IDs and regions. Clients with `root_keys` verify the manifest signature, reject
rollbacks/equivocation, trust only active manifest keys, and reject revoked
keys. Without `root_keys`, keys remain pinned via `trusted_keys` (or legacy
`public_key`). Package indexes carry a `key_id`, and a bundle signed by an
untrusted/revoked region key fails with `B116`. Each source has in-process health state
(failures, latency, cooldown):
failed endpoints are demoted, retried with exponential backoff/cooldown, and
re-promoted after a success. Empty index responses from one mirror do not stop
the search; the next source is queried. A mirror response is still checked against the
index checksum and Ed25519 signature, so a stale or tampered mirror cannot inject
different package bytes. The lockfile keeps the logical primary source; lockfile
reuse also uses mirror fallback.

Resolution:

1. Start from root and path-package requirements.
2. Parse each `version` as a semver requirement.
3. Fetch the index for each package name, filter yanked versions, and choose
   the highest version satisfying **all** constraints for that package.
4. Download, checksum, verify the optional Ed25519 signature, extract the
   bundle, and add its registry dependencies to the requirement set.
5. Repeat until the closure is stable (bounded iterations catch conflicts).

Saq intentionally resolves one version per package name; two incompatible
constraints fail with `B115` instead of creating duplicate module names.

The run writes `saq.lock`:

```toml
version = 1

[[package]]
name = "mathlib"
version = "1.2.0"
source = "http://127.0.0.1:7878"
checksum = "..."
signature = "..."
requirements = ["^1.0"]
dependencies = ["stringlib@0.3.1"]
```

The lockfile pins exact versions/checksums/signatures and the dependency
closure. On the next build, Saq first tries the lockfile: if every requirement
still matches and the package is available in the vendor tree, package cache or
bundle cache, it avoids the index entirely. Missing/mismatched locks trigger a
fresh semver resolution.

`saq publish <dir> --registry <url> --key <pkcs8.der> [--key-id <region-key-id>] [--token ...]
[--ca-cert ...]` builds a deterministic bundle from the package directory, signs
it with an Ed25519 PKCS#8 key, and publishes over HTTPS/auth. `saq vendor` copies
every resolved package to `vendor/<name>-<version>`.
Vendor trees are trusted local inputs; a marker checksum is still checked when
present. This supports offline builds after vendoring.

Signature verification uses Ed25519 over the exact bundle bytes. The public key
comes from `[registry].public_key`; without a key, checksum integrity is still
enforced. Test-only publishing generates a keypair with `ring`.

Project-local package state:

```text
<project>/.saq/packages/<name>-<version>/   extracted sources + marker
<project>/.saq/registry/<name>-<version>.saqpkg
<project>/vendor/<name>-<version>/          optional vendored copy
<project>/saq.lock
```

## Module graph

1. Scan project and dependency source roots for `.saq`.
2. Parse each file's module name; build `module -> path` and `imports`.
3. Start at the manifest entry module.
4. DFS over imports with cycle detection; order is dependency-first.
5. Add standard-library modules on demand (`std.io`, `std.math`, `std.option`,
   `std.result`, `std.string`).

## Action identity

For each module:

```text
source_hash = BLAKE3(path, bytes)
interface_hash = BLAKE3(canonical module interface JSON)
action_key = BLAKE3(
    "saq-module-v1",
    compiler_version,
    module,
    source_hash,
    interface_hash,
    optimization,
    target,
    contract_mode,
    allowed_effects,
    denied_effects,
    sorted(transitive dependency source hashes)
)
```

The transitive source hash is conservative: changing any implementation in a
dependency invalidates dependents, which is necessary for fallback generic
instances and dictionary method pointers. Independent modules remain cached;
erased generic definitions themselves are cached with their defining module.

## Cache layout

Default global cache: `~/.saq/cache` (`SAQ_CACHE_DIR` overrides).

```text
~/.saq/cache/
  modules/<action_key>/
    module.o
    module.ll
    metadata.json
    locks/<action_key>.lock
  cas/xx/<content-hash>       # deduplicated object bytes
  runtime/saq_runtime.c
  runtime/saq_runtime.o
```

`metadata.json` records module, source/interface/action hashes, object hash,
optimization, target, contract mode and compiler version. Each module uses the
`[build] optimization` of the package that defines it, so a path or registry
dependency can build at `O0` while the root package builds at `O3`; the
optimization is part of the module action key and both artifacts are cached
independently. The final link uses the root package's optimization. With
`shared_abi = true`, the compiler-version component is replaced by the stable
module `ABI_VERSION`, so ABI-compatible objects can be reused across compiler
releases; source/interface hashes and the remote interface check still apply.

Standard-library modules are included only when reachable from explicit
`import` edges, so unused platform-specific APIs do not enter the codegen/link
closure.

## Compilation and reuse

- Cache lookup checks `module.o`; a hit requires no parser/typechecker restart
  for correctness? The build still analyzes the source graph to compute
  interfaces, then reuses objects.
- On miss, the module's LLVM IR is generated with `generate_module(program,
  options, Some(module))`. Cross-module symbols are declared. Dictionary-safe
  generic functions are emitted once as stable `saq_erased_*` entries and called
  through a caller-private dictionary; other generics are instantiated with
  `linkonce_odr`.
- Objects are compiled with clang and written to the action directory; then CAS
  stores the content-addressed copy.
- `force` bypasses reuse and recompiles.
- Link step compiles/caches the C runtime and links all module objects in
  dependency order.

## Source-level effect policy

A module may include `effect_policy { allow [...] ; deny [...] ; }` next to its
items. The semantic effect checker applies it to every function in that module;
`E006`/`E007` report denied/not-allowed effects and `S033` reports unknown
effects. The manifest `[build] allowed_effects`/`denied_effects` remain a
separate project-wide layer.

## Source-less binary module packages

A dependency may ship precompiled modules under `.saq/bin/`:

```text
.saq/bin/manifest.json
.saq/bin/lib.math.json      # ModuleInterface JSON
.saq/bin/lib.math.o         # precompiled object
```

The manifest records `abi_version`, `compiler_version`, `target`,
`optimization` and the module/interface/object paths. When the package source
is absent, the build:

1. validates the manifest/interface ABI version against the compiler and the
   binary target against the requested target;
2. generates a declaration-only Saq module from the interface, preserving
   function IDs and therefore the stable `saq_f_<hash>` symbols;
3. type-checks the consumer against that stub;
4. links the precompiled object instead of compiling the module.

The binary module's action key includes the interface hash, object hash,
ABI/compiler metadata, target and optimization. The current stub generator
supports non-generic functions, erased-ABI generic functions, generic and
non-generic trait declarations with associated types and supertraits,
exported consts with a serialized value, `@abi(frozen)` structs including
generic frozen structs, and explicit `@abi(resilient)` structs with
ownership-aware getter/setter accessors, including per-instantiation accessors
for generic resilient structs. Generic functions expose the erased dictionary ABI, a set of concrete
monomorphizations recorded in the interface, or a self-contained `@template`
body that consumers compile on demand for their own types. Generic and non-generic enums
are emitted with their type/lifetime/const/constructor parameters; generic
structs are emitted when frozen. Consts without a serialized value and unknown
field types are rejected with `B131`; a missing monomorphization, a generic
resilient struct, zero-arity associated-type constructor metadata and zero-arity
enum/struct constructor parameters are also rejected with `B131`. Public structs default to `resilient` in the
interface, so binary packaging requires an explicit `@abi(frozen)`.

## Concurrency

`CacheLock` creates `locks/<action_key>.lock` with `create_new`; other processes
poll until the owner removes it. After acquiring, the cache is checked again
(double-checked locking). Build tests run four concurrent builds of the same
project and verify a single shared action cache.

## Global cache server integration

`BuildOptions.server` enables:

- `POST /v1/clients/register` with a deterministic build client ID and repo path;
- `POST /v1/artifacts/lookup` before compiling;
- `GET /v1/artifacts/<key>/data` to populate the local object on a remote hit;
- `PUT /v1/artifacts/<key>` with `X-Saq-Deps` after compiling;
- `POST /v1/clients/<id>/dependencies` for the reference graph;
- `DELETE /v1/clients/<id>/dependencies/<name>` for modules removed since the
  previous successful build (the current module set is persisted in
  `.saq/client-deps`);
- registers the client as `remote` when `--remote` is active, otherwise
  `native`;
- heartbeat at the end.

Test evidence: after clearing the local cache, rebuilding the same project
reports `remote_hits == 2`, `compiled == 0`.

## Remote worker execution

`BuildOptions.remote` (CLI `--remote`) switches cache misses from local codegen
to the server's distributed action queue.

For each module the client submits a self-contained action:

```text
RemoteCompileAction {
  key, module,
  units: [{module, path, source}, ...],   # entire checked program
  options, source_hash, interface_hash, dependencies, compiler_version,
  required_capabilities, resource_cost
}
```

Workers advertise capabilities such as `native`, `compile`,
`target:<triple>`, `os:<os>`, `arch:<arch>` and `compiler:<version>`. The server
only assigns an action when every `required_capability` is advertised and
`resource_cost <= worker.capacity`; priority and submission time break ties.
A worker can hold at most `capacity` running actions; the server persists
`current_actions` so lease recovery requeues each owned action.

The worker does not read the client filesystem:

1. register/heartbeat at `/v1/workers/register`, `/v1/workers/<id>/heartbeat`;
2. `POST /v1/compile/actions/claim` atomically marks the next queued action
   running for that worker;
3. rebuild the program with `compile_units`, verify the module interface hash,
   run `generate_module`, and compile the object with clang;
4. upload the object with `PUT /v1/artifacts/<action-key>` and
   `X-Saq-Deps: <direct action keys>`;
5. `POST /v1/compile/actions/<key>/complete` updates the action record, clears
   the worker's current action, and inserts the artifact into the submitting
   client's dependency set;
6. the client polls `GET /v1/compile/actions/<key>`, downloads the object, and
   places it in the normal local module cache/CAS before linking.

Failures call `/fail` with compiler diagnostics. If a worker stops heartbeating
for `lease_seconds + lease_grace_seconds`, the next claim requeues the running
action (`attempts` is preserved). The queue is priority-ordered (higher first,
then oldest), and `max_concurrent_compiles` caps global running actions.

Action queue state is persisted in `state.json`; artifacts remain in the normal
artifact/CAS store. `GET /v1/compile/actions` exposes queued/running/completed
records, and `/v1/status` includes queue counters. This keeps remote execution
compatible with the existing reference graph, pin/trash and GC behavior.

CLI:

```bash
saq worker --server http://127.0.0.1:7878 --id worker-1 --jobs 4 --token secret
saq worker --server https://127.0.0.1:7878 --id worker-1 --token secret --ca-cert ca.pem
saq worker --server http://127.0.0.1:7878 --once
saq build examples/project --server http://127.0.0.1:7878 --remote
saq build examples/project --server https://127.0.0.1:7878 --remote \
  --token secret --ca-cert ca.pem
```

HTTPS is enabled by setting `tls_cert`/`tls_key` in the server config. With
`auth_token` set, every `/v1/*` request must carry
`Authorization: Bearer <token>`. Clients use `--token`/`--ca-cert` (or
`SAQ_SERVER_TOKEN`); the CA PEM is required for a private/self-signed test CA.

A remote worker needs a working `clang`. In strict mode it also needs the same
compiler version; with `shared_abi = true`, an older-version action is accepted
when its interface hash and ABI version match. Source hashes and interface
hashes are always rechecked before upload.

Security boundary: a worker runs the compiler and clang over source supplied by
the submitting client. TLS protects transport and the bearer token gates the
API, but workers still need OS-level sandboxing/isolation before accepting
untrusted source. Per-client authorization scopes and quotas remain future work.

## CLI

```bash
saq check examples/project
saq build examples/project            # uses global cache
saq build examples/project --server http://127.0.0.1:7878
saq run examples/project
saq test .                            # runs tests/cases/**
saq vendor examples/project           # copy registry deps to vendor/
saq worker --server URL --id w1       # remote compile worker
saq build examples/project --server URL --remote
saq abi examples/project
```

## Fault handling

- Missing imports → `B108`/`B109`.
- Invalid manifest → `B101`.
- Duplicate modules → `B104`.
- Import cycles → `B107`.
- Compiler/link failures → `B111`/`B112` with raw clang stderr.
- Remote action compile/upload/wait failure → `B123`; `--remote` without a
  server → `B124`.
- Registry no matching version → `B115`; fetch/index/download failures →
  `B114`; invalid checksum/signature/bundle → `B116`; conflicting registry
  sources → `B118`; path dependencies inside registry packages → `B119`.
- Cache locks have a 120s wait before proceeding without the lock (avoids
  permanent deadlock after a crashed process).
