# 00 — Overview and draft traceability

Saq v0.1 implements the draft as a native compiler plus a global build
infrastructure. The implementation is split so that each stage has a stable
input/output boundary and can be cached independently.

## Pipeline

| Stage | Crate | Output |
|---|---|---|
| Lexing | `saq-lexer` | token stream + spans + lex diagnostics |
| Parsing | `saq-parser` | `saq-ast::Module` + parser diagnostics |
| Collection/name resolution | `saq-semantic::program` | module scopes, symbols, `HirProgram` skeleton |
| Type checking | `saq-semantic::checker` | checked HIR with resolved call targets/locals |
| Effects | `saq-semantic::effects` | inferred/validated effect sets, policy checks |
| Ownership | `saq-semantic::borrow` | move/borrow diagnostics |
| Interface | `saq-semantic::interface` | deterministic ABI JSON + hash |
| LLVM lowering | `saq-codegen::llvm` | textual LLVM IR |
| Native build | `saq-codegen::link` | object files and executables via clang |
| Build orchestration | `saq-build` | module graph, action cache, CAS, link |
| Global cache | `saq-server` | reference graph, GC, action queue, dashboard |

## Draft-to-implementation map

### Language

| Draft requirement | Implementation |
|---|---|
| Minimal syntax, no class/inheritance/operator overloading/implicit conversion | parser rejects these; only explicit `cast<T>` |
| Module/import/export | `module a.b; import std.io as io; export fn ...` |
| `let`, `mut`, `const`, local inference | checker + HIR locals |
| Primitive types and explicit casts | `saq-semantic::ty`, `cast<T>` lowering |
| Structs, tagged-union enums, fixed arrays, slices | AST/HIR/codegen/layout |
| Functions, async, unsafe, effects | parser + checker + runtime |
| Static trait dispatch, `dyn Trait` vtable | `HirImpl` lookup, vtable generation |
| Trait default methods + associated types | impl-specialized defaults, `Self.Item` mapping, generic associated types (GAT), function-level HKT (`F<_>`) |
| Hybrid generics + const generics | in-module monomorphization; cross-module type-erased dictionary ABI |
| Effect set propagation and policy | `effects.rs` fixed point |
| Ownership, move, borrow, references | `borrow.rs`, references are pointers but checked |
| Deterministic drop glue | strings/closures/tasks/structs/enums/arrays, module-qualified specializations, generic dictionary dispatch, idempotent move-zeroing |
| Contracts (`requires`, `ensures`, `old`, `result`, invariant) | checker + LLVM runtime checks |
| Async/await as opaque handle | heap-frame poll state machine + cooperative Task runtime |
| Exhaustive matching with bindings/guards | checker coverage + codegen |
| Explicit unsafe and FFI | unsafe depth, ABI declarations |
| Stable module ABI metadata | interface JSON with symbols/effects/layout strings |

### Build system

| Draft requirement | Implementation |
|---|---|
| Fine-grained action cache | per-module `ActionKey`, module object + IR + metadata |
| Stable module checksum | source hash + interface hash |
| Global cache folder | default `~/.saq/cache` (`SAQ_CACHE_DIR` override) |
| Build once/share everywhere | server artifact Put/Lookup/Get + local cache |
| Registry + semver + lockfile | HTTP package index/bundles, highest compatible selection, `saq.lock` |
| Vendor/offline package reuse | `saq vendor`, lockfile + vendor tree priority |
| Dependency reference graph | clients → dependencies → artifacts → transitive deps |
| Trash/pin/restore | server state + endpoints + tests |
| Cost-aware GC | reachability + cache limit + score (hits/fetch cost/age) |
| Per-client optimization/target | action key and artifact metadata include both |
| Server config/log/metrics/dashboard | `ServerConfig`, `/v1/config`, `/metrics`, `/`, `/v1/logs` |
| Native/local Docker/remote modes | client `mode` recorded; lease expiry handles unreachable clients |
| Compile queue dedup | `/v1/actions/claim` per-key ownership |
| Remote compile workers | action queue + claim/execute/complete/fail + lease requeue |
| Worker auth/transport | HTTPS PEM cert/key + bearer token |
| Resource-aware scheduling | required capabilities + capacity + resource cost |
| Distributed build execution | `saq build --remote` submits self-contained actions and fetches uploaded objects |

## Deliberate v0.1 choices

1. **Textual LLVM IR instead of linking libLLVM.** Reproducible across LLVM
   versions and easy to inspect. `clang` applies optimization and target codegen.
2. **Explicit poll state machine behind an opaque handle.** Each async body is
   lowered to a heap frame and a `poll(task) -> i32` CFG. `await` saves the
   resume state and returns pending when the child is not ready; `block_on`
   drives the waiting chain. The public ABI still exposes only `ptr`.
3. **CFG-based NLL region solver.** Borrows create loans with places and
   parent reborrow links. A loan region is the intersection of points reachable
   from its creation and points that can reach one of its uses, so borrows end
   at their last use on each control-flow path. Explicit lifetimes and `'a: 'b`
   bounds survive HIR/interface serialization and participate in return checks;
   type-parameter bounds (`T: 'a`) are checked at generic call sites and named
   type lifetime arguments substitute into field types. `for<'a> fn(...)` types
   and `Trait<'a>` / `for<'a> Trait<'a>` paths preserve their binders and lifetime
   arguments in HIR/interface metadata; HR function types drive return-loan
   propagation and trait-bound lifetimes participate in method substitution.
   `dyn Trait<'a>` stores lifetime arguments in `DynTrait`, keeps vtable slot
   selection by trait id, and substitutes trait lifetimes in dynamic methods.
   Disjoint field/index places and function-reference summaries are supported;
   coherent concrete-over-blanket impl specialization with structural
   overlap diagnostics, deterministic maximal-impl selection, and contiguous or
   reordered-subset trait-object upcasting (with runtime vtable remapping) are
   implemented. Whole-program propagation across external crates remains
   conservative.
4. **Registry dependencies with a local trust policy.** Semver resolution,
   lockfile pinning, BLAKE3 checksums, optional Ed25519 signatures and vendor
   trees are implemented over HTTP/HTTPS with bearer auth. `saq-server` exposes
   `/v1/discovery` mirror advertisements; clients merge discovered mirrors and
   demote failed sources with exponential cooldown. Public hosted deployment and
   global key distribution remain operational work.
5. **Deterministic drops plus opt-in smart pointers.** Strings, closures,
   tasks, aggregates and `Rc<T>` have deterministic drop glue. Every concrete
   named type gets a module-qualified `saq_drop_<hash>` specialization recorded
   in its interface; generic calls pass per-argument drop pointers through the
   dictionary. `Rc<T>` uses a
   reference-counted header; `Gc<T>` uses stable handles plus a semispace
   moving/compacting collector with precise compiler-generated roots for stack
   locals, aggregate fields and async-frame offsets. Marking runs on parallel
   marker threads while mutators allocate/update roots; a short stop-the-world
   re-scan plus evacuation updates handles and moves live payloads.
   `gc_collect_concurrent` runs the same collector from a worker thread and
   `gc_stress` exercises concurrent mutator/collector execution. Erased generic
   calls carry per-parameter root-offset arrays in their dictionary, so
   `Gc<T>` and aggregates containing `Gc` survive cross-module generic calls.
   Raw
   `alloc<T>()/free(ptr)` and `*T` remain explicit unsafe APIs.
