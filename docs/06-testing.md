# 06 — Testing and stability

## Test layers

### 1. Unit tests

- `saq-common`: spans, line/column mapping, hashing determinism, diagnostics,
  optimization parsing, target.
- `saq-lexer`: literals, ranges vs floats, comments, operators, spans, error
  recovery.
- `saq-ast`/`saq-parser`: declarations, generics, contracts, effects, patterns,
  literals, closures, attributes, extern blocks, malformed input and recovery.
- `saq-semantic`: type inference/unification, substitution, display, Copy rules.
- `saq-codegen`: type layout and runtime symbol presence.

### 2. Fuzz / totality

- 2,000 random ASCII/alphabet inputs through the lexer; always terminates with
  `Eof`.
- 1,500 random token sequences through the parser; no panic.
- 600 truncation/mutation cases of a valid program; no panic.
- Item-level parser recovery has an explicit progress guarantee so a bad token
  cannot loop forever.

### 3. Conformance programs

`tests/cases/*.saq` are compiled to native executables and run; expected stdout
and exit codes are declared in comments:

```saq
// expect: 42
// exit: 0
```

Covered cases: arithmetic/control flow, structs/enums/match, enum struct
variants, generics/trait bounds, generic const params, trait default methods,
trait associated types, supertraits with inherited/default methods, dynamic
dispatch (single and multi-trait), explicit lifetime parameters/return
relationships, transitive `'a: 'b` and type-parameter `T: 'a` bounds on
function and named-type instantiation, struct/type-path lifetime arguments and
field substitution, NLL borrow
expiry/reborrows/disjoint fields and reference-returning calls, contracts/old,
async/cancellation, closures (by value
and `&mut` capture), type aliases, arrays/slices, unsafe allocation, FFI,
strings, stdlib, recursion, invariants, contract failure, bounds failure, and
a multi-feature integration program. Async cases include a real yield/resume
state machine, three sequential awaits, await in a `while` loop/`if`, cancellation
before and after suspension, await of a cancelled task, nested await in binary/call/
struct/array/short-circuit expressions, multiple awaits in one expression,
await in `if`/`match`/`while` conditions, for-loop header/body suspension for
range/array/slice/string loops, and async contract/`old(...)` awaits. Trait
cases cover default methods calling overridden/default methods, default methods
in generic impls, associated types in static/default calls, `T.Item` generic
projections including supertrait-associated types and associated-type bounds,
and `dyn` dispatch of default/supertrait methods that do not depend on an
unresolved associated type. There are 63 `.saq` cases plus an `@test`-function
file; `saq test .` reports 64 passing programs. The drop-glue case compares `alloc_balance()` before/after
string, closure, task, struct/enum/array and match-binding scopes and requires
zero net allocations.

Cross-module drop coverage compiles a `lib.shapes` module with a concrete
`Holder`, `Maybe`, and generic `Box<T>`, then builds `app.main` against it. It
checks the interface `drops` metadata, `drop_arg:0` in the erased dictionary
layout, `linkonce_odr @saq_drop_*` definitions, dictionary-based generic drop
dispatch, and `alloc_balance()` returning to baseline for concrete, erased
`T`, erased `Box<T>`, identity/return transfers, and a cross-module
`Rc<Holder>` payload drop. A driver test also proves
same-named types from different modules get distinct module-qualified symbols.

Parallel GC coverage (`gc_parallel.saq` and the build integration
`parallel_gc_markers_and_concurrent_mutator_stress`) sets `SAQ_GC_MARKERS=4`,
checks the effective marker count, forces multiple collections while four
mutator threads allocate and update roots, verifies `gc_parallel_collections`,
and keeps a rooted `Gc<i64>` alive across relocation to confirm handle stability
and allocation-balance cleanup. The same executable is also run with
`SAQ_GC_MARKERS=1` to validate the single-marker fallback.

Trait coherence coverage (`trait_coherence.saq` and the build integration
`cross_module_trait_coherence_and_specialization`) selects a three-level
specialization chain (`Pair<A,B>` -> `Pair<T,T>` -> `Pair<i64,i64>`) from a
consumer module and checks deterministic maximal-impl selection without relying
on declaration order. Negative cases cover equivalent blanket impls and
incomparable `Pair<T,i64>` / `Pair<U,U>` overlaps, both reporting `S057`
across the whole program.

Non-contiguous upcast coverage (`trait_upcast_noncontiguous.saq` and the build
integration `non_contiguous_trait_upcast_remaps_vtable`) casts
`dyn Child + Extra` to `dyn Extra + Child`, checks reordered target slots for
`extra`, `child`, and inherited `base`, and asserts the generated IR contains a
`.saq_vtable_map_*` index array and `saq_vtable_remap` call. Negative coverage
rejects a target set containing a trait absent from the source with `T065`.

GAT coverage (`trait_gat.saq` and the build integration
`generic_associated_types_cross_modules_and_interface_metadata`) declares
`type Item<T>`, implements it as `Pair<T>`, calls a generic projection
`M.Item<i64>` from another module, and checks `associated_type_params` in the
module interface. HKT coverage (`hkt_type_constructor.saq` and the build
integration `cross_module_higher_kinded_type_constructors`) parses `F<_>`,
applies `F<T>`, resolves a concrete `Box` constructor, lowers to `Box<i64>`,
and checks `constructor_params`/`generics` interface metadata; wrong kind,
unapplied constructors and application arity report `T129`. `hkt_trait.saq`
and the same build integration add `trait Mapper<F<_>>` /
`impl Mapper<Box>`, exercising trait/impl-position constructor arguments,
trait method signature matching and static dispatch. Const GAT coverage
(`gat_const.saq` and the build integration `cross_module_const_gat_parameters`)
uses `type Array<const N: usize> = [i64; N]`, projects `Self.Array<3>` /
`T.Array<3>`, lowers to `[i64; 3]` and checks `associated_type_consts`; const GAT
arity errors report `S058`. Associated type-constructor coverage
(`cross_module_associated_type_constructors` and
`associated_type_constructor_projection`) declares `type Apply<F<_>, G<_>>`,
implements it as `F<G<i64>>`, projects `T.Apply<Box, Box>`, lowers the nested
application to `Box<Box<i64>>`, and checks `associated_type_constructors`.
Higher-rank coverage (`cross_module_higher_rank_hkt_projections` and
`higher_rank_and_bound_resolved_hkt_projection`) passes constructor parameters
through `T.Apply<F, G>`, instantiates `passthrough<Identity, Box, Box>`, and
checks nested lowering. Bound-directed kind resolution distinguishes two traits
with same-named `Apply` but different kinds, and resolves `Parent::Apply`
through `Child: Parent` supertrait closure. Partial application coverage
(`cross_module_partial_hkt_and_supertrait_kinds` and
`partial_hkt_application_and_supertrait_closure`) uses `Pair<i64>` as a unary
constructor, lowers `F<G<i64>>` to `Pair<i64, Box<i64>>`, and exercises
supertrait-bound associated projections. Non-constructor arguments, bare
constructors used as type arguments, full/over-application in constructor
position, wrong constructor arity, and a constructor under a type-kinded bound
report `T129`/`S024`. Cross-module lifetime coverage builds `lib.lifetime` with
`borrow<'a>`, `outlives<'a, 'b: 'a>` and `Borrowed<'a>`, then calls them from an
explicit-lifetime consumer. The interface fields `param_lifetimes`,
`return_lifetimes`, `return_from_params`, `param_has_reference`, `field_lifetimes` and `abi_version=19`
are asserted, and `cross_module_lifetime_contracts_are_consumed_and_checked`
tampers with a return-source map to require `B126`. Elided/higher-ranked
coverage (`cross_module_elided_and_higher_ranked_lifetimes`) calls `borrow`
with anonymous reference lifetimes, validates inferred return sources, checks
`higher_ranked_params` for `for<'a> fn(&'a i64) -> &'a i64`, and records
`_`/binder counts in the interface. Trait-method lifetime coverage
(`cross_module_trait_method_lifetimes` and
`cross_module_trait_method_lifetime_summaries_are_checked`) checks
`method_lifetimes` for `trait Borrowing { fn read(&self) -> &i64; }` and
`trait Getter<'a> { fn get(&self) -> &'a i64; }`, exercises static and `dyn`
dispatch, and verifies that clearing the method return-source map or passing a
non-reference receiver reports `B126`. Flow-sensitive interface coverage
(`cross_module_flow_sensitive_return_sources` and
`return_sources_are_body_inferred_for_elided_and_unified_lifetimes`) checks
that `first_ref`/`second_ref` publish `[0]`/`[1]`, `forward_second` propagates
the inferred `[1]` through an intermediate call, and the single-lifetime
`choose<'a>` publishes `[1]`; a cross-module caller can mutate `first` while
the returned `second` borrow is live. Path-sensitive coverage
(`cross_module_path_sensitive_return_sources` and
`path_sensitive_return_sources_merge_branches_and_loops`) checks that
`branch_second(flag, first, second)` publishes `[1, 2]` and
`loop_second(first, second)` publishes `[0, 1]` because the loop may execute
zero times, while `direct_second` remains `[1]`; cross-module callers that
mutate either possible alias while the result is live report `B004`. Field and
constant-condition coverage (`cross_module_field_and_condition_sensitive_return_sources`
and `field_and_constant_condition_return_sources`) checks `Pair { left, right
}.left` -> `[0]`, `pair.left = right` -> `[1]`, nested `Outer.inner.value` ->
`[1]`, `if true` / `if 1 < 2` -> `[1]`, and unknown `flag_branch` / conditional
`maybe_left` -> `[1, 2]`; negative cross-module callers mutating a possible
alias report `B004`. Predicate-sensitive coverage
(`cross_module_predicate_sensitive_return_sources` and
`runtime_predicate_sensitive_return_sources`) checks
`conditional_return_from_params` for `pick` (`true -> [1]`, `false -> [2]`) and
`chosen` (`true -> [2]`, `false -> [1]`), proves literal `true`/`false` call
arguments select the matching source while unknown flags fall back to the
merged set, and verifies wrong-source mutations report `B004`. Compound/non-bool
coverage (`cross_module_compound_predicate_return_sources` and
`compound_and_non_boolean_predicate_return_sources`) checks
`flag && other`, `count > 0`, and `count >= 10 && flag` predicates, verifies
literal calls select the correct source, and verifies unknown counts fall back
to the merged set with `B004` on wrong-source mutation. Symbolic call-site
coverage (`cross_module_symbolic_predicate_reasoning` and
`symbolic_predicate_reasoning_for_non_constant_arguments`) calls `choose(flag)`
inside `if flag`/`else` and `choose_count(count)` inside `if count > 0`/`else`,
allows mutation of the non-selected source, and reports `B004` when mutating the
symbolically selected source. Helper/loop coverage
(`cross_module_helper_and_loop_predicate_reasoning` and
`helper_and_loop_carried_predicate_reasoning`) checks `return_predicate` for
`identity_flag`, `negate_flag`, and `is_positive`, resolves helper calls in
conditions, uses `while current` body/exit facts, and reports `B004` when a
helper- or loop-selected source is mutated. Multi-level/break coverage
(`cross_module_multihelper_and_break_loop_predicates` and
`multihelper_and_break_continue_predicate_reasoning`) composes
`forward_flag -> identity_flag`, `forward_not -> negate_flag`, and
`forward_positive -> is_positive`, then intersects condition-false and `break`
exit snapshots; both break and continue loops prove `current == false` after
the loop, and wrong-source mutations report `B004`. Trait/invariant coverage
(`cross_module_trait_and_invariant_predicates` and
`trait_and_fixed_point_predicate_reasoning`) publishes
`method_predicates` for `Check::ready` and `Check::positive`, uses them for
static and `dyn` calls, and checks a body-established `ready = true` invariant
after a break-capable loop; wrong-source mutations report `B004`. Generic/multi-
iteration coverage (`cross_module_generic_trait_and_iteration_predicates` and
`generic_trait_and_iteration_predicate_reasoning`) uses `T: Check` generic
dispatch and a three-iteration loop (`iterations` reaching 3) to prove
`ready == true` after the loop; static/generic and loop-selected wrong-source
mutations report `B004`. Numeric fixed-point coverage
(`cross_module_numeric_loop_fixed_point` and
`numeric_loop_fixed_point_reasoning`) iterates `i = i + 1` until `i == 3` and
`count = count + 1` until `count == 4`, proving `ready == true` and `count == 4`
after the loops; wrong-source mutations report `B004`. Partial constructor
parameter coverage (`cross_module_partial_constructor_parameters` and
`partial_constructor_parameter_application`) declares `F<_, _>`, projects
`T.Apply<F<i64>, G>`, substitutes `F=Pair`/`G=Box`, lowers to
`Pair<i64, Box<i64>>`, and asserts `constructor_params` and `F<i64>` interface
strings. Full/over application and type-parameter application report `T129`.
Relational/unbounded coverage (`cross_module_relational_loop_facts` and
`relational_unbounded_loop_and_predicate_reasoning`) runs
`while i < bound { i = i + 1 }` with runtime bounds and zero-iteration inputs,
proves `i >= bound` after the loop, and publishes/consumes `at_least` as
`compare_params(left=0,right=1,op="ge")`; wrong-source mutations report
`B004`. Relational fixed-point coverage (`cross_module_relational_fixed_point`
and `relational_loop_fixed_point_reasoning`) guards `i <= bound`, iterates
`i = i + 1` under `i < bound`, combines the entry/body invariant with the
`i >= bound` exit, and proves `i == bound` (including zero-iteration and
guard-false cases); wrong-source mutations report `B004`. Non-affine step
coverage (`cross_module_non_affine_step_fixed_point` and
`non_affine_step_loop_fixed_point_reasoning`) narrows a runtime `step` with
`step >= 1 && step <= 1`, iterates `i = i + step`, and proves `i == bound`; a
weaker `step >= 1` guard must not prove equality and reports `B004`.
Symbolic-step bound coverage (`cross_module_symbolic_step_bounds` and
`symbolic_step_bound_reasoning`) starts at `i = 10`, uses a runtime
`step >= 1`, and preserves `i >= 10` through `i = i + step` and zero-iteration
exits; the symmetric `i = i - step` case preserves `i <= 10`. Strict bounds
(`i >= 11` / `i <= 9`) are not proven and report `B004`. Multi-local
difference-bound coverage (`cross_module_difference_bound_invariants` and
`multi_local_difference_bound_reasoning`) keeps `i - j <= 5` across a loop that
increments both locals, proves the same bound after zero and multiple
iterations, and rejects the strengthened bound `i - j <= -1` with `B004`.
Three-local matrix coverage (`cross_module_three_local_difference_matrix` and
`three_local_difference_matrix_reasoning`) establishes `i <= j` and `j <= k`,
updates all three locals in the loop, and proves `i <= k` through transitive
difference closure; the strengthened `i + 1 <= k` is rejected with `B004`.
Symbolic-offset four-local coverage
(`cross_module_symbolic_offset_difference_matrix` and
`symbolic_offset_four_local_difference_matrix`) uses `offset: i64 = 5` in
`i - j <= offset`, `j - k <= offset`, `k - l <= offset`, updates all four
locals, and proves `i - l <= 15` through closure; `i - l <= 14` is rejected.
Parameterized-offset five-local coverage
(`cross_module_parameterized_offset_five_local_matrix` and
`parameterized_offset_five_local_matrix_reasoning`) uses a runtime
`offset: i64` with `offset <= 5`, five chained differences
`i - j <= offset` ... `l - m <= offset`, updates all five locals, and proves
`i - m <= 20`; `i - m <= 19` is rejected. Six-local
difference-of-differences coverage (`cross_module_six_local_diff2_matrix` and
`six_local_difference_of_differences_reasoning`) chains five pairwise bounds
and a `i - j <= k - l` four-local constraint across six updated locals; it
proves both `i - j <= k - l` and the transitive `i - n <= 15`, while
`i - j <= k - l - 1` is rejected.
Registry key rotation/revocation coverage
(`hosted_registry_key_rotation_revocation_and_transparency`) starts generation
1 with an old key, rotates to generation 2 signed by a pinned root key, publishes
packages signed by old/new region keys, verifies `/v1/keys` exposes the signed
manifest, accepts the new key, and rejects the revoked old key and an untrusted
root signature with `B116`. General-affine coverage
(`cross_module_affine_loop_invariants` and
`general_affine_loop_invariant_reasoning`) uses a symbolic coefficient local
`coeff = 2` in `coeff * i - 3 * j + k <= 4`, updates `i += 3` and `j += 2`,
preserves the three-term affine invariant, and rejects the strengthened
`<= 3` with `B004`. Heap-contract coverage
(`static_heap_postcondition_verification`) verifies
`ensures *value == old(*value) + 1` for `*value = *value + 1` across an
exported library function, and rejects the incorrect `+ 2` postcondition with
`T125`. `static_heap_swap_with_old_snapshots` verifies a two-reference swap
against `old(*a)`/`old(*b)` and rejects the wrong snapshot postcondition.
`static_linear_implication_contract_verification` exercises the
Fourier-Motzkin linear solver through a cross-module `requires a + 1 <= c`
check guarded by `a <= b && b + 1 <= c`, plus a negative unguarded call. The
solver unit tests include a nine-local chain
(`proves_chain_with_seven_plus_locals`). Interval-product coverage
(`static_interval_product_contract_verification`) proves bounds for
`result = k * x` with `k in [2,4]`, `x in [0,10]`, and rejects `result <= 39`;
it also checks a mixed-sign `k in [-4,-2]` interval.
Static-contract coverage (`static_precondition_verification`,
`static_postcondition_verification`, `static_loop_invariant_contract_verification`)
verifies non-constant cross-module preconditions at call sites (guarded dynamic
argument accepted; constant-false and unguarded dynamic calls report `T124`),
postconditions on both `if` returns (`result >= 0` accepted; strict `result > 0`
for zero input reports `T125`), and a loop invariant (`requires n >= 0`,
`while i < n { i = i + 1 }`, `ensures result == n`), including negative call and
postcondition mutations.
Associated-projection predicate coverage
(`cross_module_associated_predicate_summaries` and
`associated_type_predicate_summaries`) uses `Self.Input` as a bool-method
parameter, `Self.Output = bool` as a return projection, and a generic `judge<T:
Judge>` wrapper; trait/function `method_predicates`/`return_predicate` are
checked and wrong-source mutations report `B004`. Projected-bool-return
coverage (`cross_module_projected_bool_predicates` and
`projected_bool_predicate_return`) has `fn is_ready<T: Flagged>(...) ->
T.Output`, publishes `BoolParam(index=1)` only when all impls make `Output =
bool`, and suppresses the predicate for a mixed bool/i64 trait; wrong-source
mutations report `B004`. Nested aggregate coverage
(`cross_module_nested_aggregate_lifetimes` and
`nested_elided_lifetime_sources_are_tracked_and_enforced`) hides `&i64` inside
`Inner`/`Outer` and `Holder<'a>`/`Envelope<'a>`, recursively collects field
lifetimes (with lifetime substitution), validates elided and explicit
return-source flows, and asserts `param_has_reference`; clearing the nested
return-source map reports `B126`. Lifetime GAT coverage (`trait_gat_lifetime.saq`) uses
`type Item<'a> = &'a i64`, a trait lifetime and `V.Item<'a>` from a generic
function; interface `associated_type_lifetimes` is checked. An arity mismatch
reports `S058`.

Erased generic root-map coverage (`erased_generic_root_maps_keep_gc_values_alive`)
builds a cross-module `identity_after_collect<T>` and
`consume_after_collect<T>`. It passes a `Gc<i64>` and a `Holder { handle:
Gc<i64>; text: string }` through the erased ABI, runs `gc_collect()` inside the
callee, verifies the returned handle still resolves and the aggregate field is
alive, and checks interface `roots_arg`/`root_count_arg` metadata plus caller
and callee `saq_gc_register_frame` IR. Both scopes return to allocation
baseline and `gc_live() == 0`.

### 4. Error diagnostics

`crates/saq-driver/tests/errors.rs` exercises 97 stable diagnostics:

- type mismatch, unknown type/variable/field, arg count, array length;
- use after move, alias/borrow conflicts, immutable assignment, mutable borrow
  of immutable value, dangling return, conflicting/parent-used reborrows, move
  while borrowed, a borrow that outlives its local storage, unknown lifetime
  names (`S050`), lifetime-argument arity (`S051`), unknown lifetime bounds
  (`S052`), return lifetimes not tied to a matching parameter (`B014`), and
  type-argument lifetime-bound failures (`B015`), duplicate higher-ranked
  binders (`S053`), malformed higher-ranked types (`P025`), unknown trait-bound
  lifetimes (`S054`), trait lifetime-argument arity (`S055`), ambiguous
  equivalent/incomparable impl overlaps (`S057`), invalid trait-object downcasts and missing target-trait upcasts (`T065`), GAT arity (`S058`), HKT kind/arity errors (`T129`), malformed
  `Rc<T>` arity (`S056`), smart-pointer intrinsic mismatches (`T128`), and
  use-after-move of `Rc<T>` (`B001`);
- non-exhaustive match;
- hidden/public effects, FFI without unsafe, raw deref without unsafe;
- generic inference failures, trait-bound failures, missing trait methods
  (`S016`), missing/unknown associated types (`S043`/`S044`), unknown supertraits
  (`S045`), supertrait cycles (`S046`), unsatisfied associated-type bounds
  (`S047`), missing supertrait impls (`S049`), and `dyn` methods with unresolved
  associated returns (`T093`);
- contract `result` misuse, await outside async, `?`, tuple rejection, missing
  module, break outside loop.

### 5. Stress and scalability

- 20-module import chain built as separate objects.
- Generated 120-function/40-struct program compiled and run.
- 80-level nested expression (test thread uses a larger stack; compiler uses
  native recursion).
- many generic instantiations (`Box<i64>`, `Box<i32>`, `Box<string>`);
- nested await lowering IR test: multiple `await.check.*` labels, `switch i32 %state`,
  `saq_task_wait` and `saq_task_complete` in the generated poll function.
- 4 concurrent builds shared an action cache.

### 6. Build system

- first build compiles 2 modules; second build 0 compiled/2 cached;
- changing `main` compiles 1 / caches 1;
- adding a public function to `math` invalidates dependents;
- `force` recompiles everything;
- path dependency package links and runs;
- effect policy denial is reported;
- server-backed build after local cache deletion: `compiled=0`, `remote_hits=2`;
- registry semver: publishes mathlib 1.0.0/1.1.0/2.0.0 and stringlib
  0.2.0/0.2.1, selects `^1.0` + transitive `^0.2`, writes a lockfile with
  checksums/signatures, reuses lock/cache, materializes from bundle cache, and
  vendors for offline builds after stopping the server;
- registry failure modes: no matching version (`B115`) and bad Ed25519
  signature (`B116`);
- async cancellation/unawaited drop: `task_poll` starts a task with an owned
  frame string, cancellation drops frame locals, and an unawaited completed task
  drops its owned string result; `alloc_balance()` returns to baseline;
- remote worker execution: start a real worker thread against the server,
  build two modules with `--remote` (`remote_executions=2`, `compiled=0`), run
  the linked executable, verify both actions are `completed`, objects were
  uploaded, queue counters are zero, and the worker reports two completions;
- remote worker lease expiry: a claimed action is requeued after the worker
  lease expires, another worker can claim it, and the attempt count increments;
- HTTPS + bearer auth: openssl-generated CA/server certificate, wrong token gets
  `401`, two TLS workers execute a two-module remote build with distinct worker
  IDs and the program runs;
- resource-aware scheduling: capability filters skip ineligible workers,
  capacity limits concurrent actions, and a resource-cost-too-large action stays
  queued;
- registry TLS/auth/mirror: authenticated Ed25519 publish over HTTPS, dead
  primary + live mirror fallback, `/v1/discovery` advertised mirror resolution
  through a dead primary, health/cooldown source ordering, empty-index mirror
  continuation, lockfile regeneration after a tampered
  checksum, and bad-signature rejection (`B116`);
- cross-module generic dictionary ABI: opaque `identity<T>` and
  `apply<T: Scale>` run through `saq_erased_*`, the caller IR contains a
  private dictionary and no erased definition, interface JSON exposes
  `erased_symbol`/`dictionary_layout`, and a contract generic falls back to
  monomorphization.

### 7. Global manager

- register + heartbeat + dependency reporting;
- PUT/lookup/GET artifact;
- deleting a client moves unreferenced artifacts to trash; restore works;
- pin protects, unpin + GC trashes;
- cache limit triggers eviction;
- 16 concurrent claims for one action → exactly one acquired;
- lease expiry removes a client;
- dashboard, metrics, logs and config endpoints.

## Run

```bash
./scripts/check.sh
```

The Rust conformance runner is marked `#[ignore]` because it executes freshly
linked binaries; the canonical native conformance run is `saq test .` inside
`scripts/check.sh`. Last verified result:

```text
cargo test --workspace -- --test-threads=1  -> 276 passed, 0 failed, 1 ignored
./target/debug/saq test .                    -> 64 passed, 0 failed
scripts/check.sh                             -> check: all green
```


`scripts/check.sh` runs:

```bash
cargo test --workspace -- --test-threads=1
cargo run -q -p saq-cli -- test .
cargo run -q -p saq-cli -- build examples/project
examples/project/project-demo
```

The test suite intentionally uses real clang/native execution for conformance.
This verifies the full pipeline instead of stopping at IR generation.

## Current test inventory (indicative)

| Suite | Tests |
|---|---|
| common | 7 |
| lexer | 12 + 2 fuzz |
| ast | 2 |
| parser | 32 + 2 fuzz |
| semantic | 5 + 4 inference |
| codegen | 3 |
| driver | native conformance (64 programs + @test file, via `saq test`) + errors (101 cases) + 1 const-generic cross-module test + 4 stress/codegen + lifetime HIR/interface + 30 lifetime-interface cross-module tests + 7 static-contract cross-module tests + 3 stdlib file/thread/sync tests + 5 custom Drop tests + 3 effect_policy tests + 3 stdlib atomic/process tests + 10 shared-memory/network tests + 4 capability tests + 9 quantified-contract tests + 4 Windows MSVC ABI/runtime tests + runtime-exit test + drop-specialization HIR/interface test |
| build | 3 unit + 59 integration + 1 cross-version integration |
| server | 12 integration |
| fmt | 6 (format/idempotence/doc-comment/all-case/options round-trip/line wrapping/literal safety) |
| lsp | 10 (diagnostics, cross-module, framing, definition/hover, definition framing, rename, workspace symbols, document symbols, formatting + unknown URI) |
| doc | 3 (render, empty/malformed, all-case render) |
| cli | 6 (fmt, fmt options, fmt wrapping, lsp, doc and cross-target IR process tests) |
| **Total test functions** | 277 Rust test functions (276 passed, 1 native-conformance runner ignored) + 64 native conformance programs + 101 diagnostic cases + fuzz |

The formatter is token-based over `saq-lexer` spans and preserves doc comments.
`saq fmt --check` exits non-zero on unformatted files; the fmt tests assert
parse round-trip and idempotence across every `tests/cases/*.saq` file.
Formatter options cover 1-8 space indentation, tab indentation, LF/CRLF line
endings, suppressing the final newline, and `--max-width` layout wrapping at
commas and spaced binary operators. Wrapping is disabled with `--max-width 0`,
is idempotent, and is exercised on a long signature/expression plus invalid
width rejection; a separate case confirms wrapping never splits string or
char literals. The LSP `textDocument/formatting` request returns a
full-document `TextEdit` workspace edit, honors `tabSize`/`insertSpaces`,
returns an empty edit list for already formatted documents, and null for an
unknown URI. The LSP `textDocument/documentSymbol` request returns file symbols
with kind, signature detail, container module and source range; unknown URIs
return null.
The LSP server supports full-document sync, diagnostics (including diagnostics
from other project modules), identifier/keyword completion, and go-to-definition
and hover for local and imported symbols, local/cross-module rename edits, and
workspace symbol search; its tests drive the JSON-RPC framing through both the
library and the `saq lsp` process. The `saq doc` generator renders per-module
Markdown from doc comments and item signatures, and the doc tests render every
conformance case. Windows ABI/runtime coverage (`crates/saq-driver/tests/windows_abi.rs`,
the CLI cross-target test and `crates/saq-driver/tests/runtime_exit.rs`)
compiles extern `"C"` plus trait/async programs for
`x86_64-pc-windows-msvc`, asserts `win64cc` C declarations/calls, raw COFF
symbols, `dso_local win64cc main`, MSVC data layout/`uwtable`/module flags,
feeds the generated IR to `clang -target x86_64-pc-windows-msvc -c` to verify
COFF object emission, and cross-links a PE executable with the `_WIN32` runtime
via Zig/MinGW. `scripts/windows-cross-check.sh` is the repeatable CI path; the
native process-exit intrinsic is verified by `runtime_exit.rs`.

Registry distribution coverage (`multi_region_registry_key_distribution_and_failover`)
starts a regional registry with `registry_keys`/`registry_regions`, checks
`GET /v1/discovery` and `GET /v1/keys`, publishes packages signed by different
region keys, verifies the client selects the trusted `key_id`, and fails with
`B116` when a package is signed by an untrusted region key. The existing
discovery/health/TLS tests continue to cover mirror failover. Cross-version
coverage (`cross_version.rs`) pins the stable ABI, executes a remote action
tagged with an older compiler version when `shared_abi` is enabled, and verifies
that the same action is rejected without the opt-in.

## Windows native CI

`.github/workflows/windows-native.yml` runs on `windows-latest` with the MSVC
developer environment and LLVM/clang. It executes `cargo test --workspace
--release -- --test-threads=1`, `saq test .`, targeted runtime smoke filters
(`ffi`, `async_chain`, `gc_tracing`, `gc_parallel`, `drop_glue`, `async_drop`),
and builds/runs `examples/hello.saq`. `scripts/windows-native-smoke.ps1` writes
logs plus `evidence.json` under `artifacts/windows`; the workflow uploads the
`windows-native-evidence` artifact even on failure. The first successful run
(47028609413) is summarized in `evidence/windows-native/`; it reports
`saq test . -> 62 passed, 0 failed` and a successful `hello.exe`. See
`docs/windows-ci.md`.

The conformance and error tables expand to hundreds of compiled/checked program
cases.
