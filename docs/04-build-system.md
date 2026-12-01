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

[dependencies]
mathlib = { path = "../mathlib", version = "0.1.0" }
```

Dependency packages are loaded recursively from their own `saq.toml`; their
`src` roots participate in module lookup. Duplicate module names are rejected.
Cycles in the import graph are rejected.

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
optimization, target, contract mode and compiler version.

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
- heartbeat at the end.

Test evidence: after clearing the local cache, rebuilding the same project
reports `remote_hits == 2`, `compiled == 0`.

## CLI

```bash
saq check examples/project
saq build examples/project            # uses global cache
saq build examples/project --server http://127.0.0.1:7878
saq run examples/project
saq test .                            # runs tests/cases/**
saq abi examples/project
```

## Fault handling

- Missing imports → `B108`/`B109`.
- Invalid manifest → `B101`.
- Duplicate modules → `B104`.
- Import cycles → `B107`.
- Compiler/link failures → `B111`/`B112` with raw clang stderr.
- Cache locks have a 120s wait before proceeding without the lock (avoids
  permanent deadlock after a crashed process).
