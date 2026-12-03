# 02 — Compiler implementation

## Frontend

### Lexer

- UTF-8, byte spans; ASCII identifiers plus Unicode letters.
- Line/block comments (nested), doc comments preserved for tooling.
- Integer bases 2/8/10/16, underscores, suffixes.
- Floating literals with exponents/suffixes; ranges are lexed separately
  (`1..2` is not a float).
- String/char escapes including `\u{...}`.
- Errors are collected; the lexer always emits `Eof`.

### Parser

- Hand-written recursive descent; no parser generator dependency.
- Declarations: module/import/const/struct/enum/trait/impl/fn/type alias/extern.
- Visibility `export`/`pub`; attributes.
- Generics with type/const/lifetime params and trait bounds; call-site
  `<...>` arguments accept both types and integer const values, e.g.
  `first<4>(values)`.
- `where` value constraints (`where N > 0`) are retained on the declaration
  and evaluated at each call site after const substitution.
- Effects and contracts.
- Expressions follow the draft precedence table; unary operators include
  `-`, `!`, `~`, `*`, `&` and `&mut`; struct literals are suppressed in
  `if`/`while`/`match`/`for` header positions.
- Every AST node has a source span.
- Item-level recovery skips to a synchronisation point; parse errors never
  panic. Fuzz tests cover random token soup and truncated valid programs.

## Semantic core

### Name resolution

`ProgramContext` collects modules and symbols, resolves imports and visibility,
validates duplicate modules/types/functions, and builds module scopes. Both
`std.io.println` and `io.println` resolve for `import std.io;`.

### Types

`Ty` is structural and monomorphism-friendly:

```text
Bool I8..I64 U8..U64 Usize F32 F64 Char String Void
Struct(TypePath) Enum(TypePath) Array(Ty, ArraySize) Slice(Ty)
Ref{mutable,inner} Ptr(Ty) Fn{params,ret} Closure{params,ret}
Dyn([TraitId]) Task(Ty) Range(Ty) Param(String) Infer(u32) Never Error
```

`Subst` maps type parameters and const parameters. `Inference` is a small
union-find-style table with occurs check.

### Bounds and traits

- `HirTrait` stores method signatures with `Self` represented as `Param("Self")`,
  associated-type names/bounds in `associated_types`, and resolved supertraits in
  `supertraits`.
- `HirImpl` stores `trait_id`, self type, generics, associated-type mappings and
  method `FunctionId`s.
- Default trait methods are synthesized as concrete impl methods with the
  concrete self type, so static lookup, vtable slot order, monomorphization and
  effect checking use one code path.
- `Self.Item` is represented as `Param("Self.Item")` in trait signatures and
  substituted from the impl associated-type map before body checking/codegen.
- Generic projections `T.Item` are represented as `Param("T.Item")` and mapped
  at instantiation by consulting the concrete impl of every trait in the bound
  closure (`add_associated_type_subst`).
- GAT projections `T.Item<U>` / `T.Item<'a>` use
  `Ty::Assoc { base, name, args, lifetimes }`. Impl values retain their own type
  and lifetime generics; `Subst.assoc` stores parameterized templates and
  applies `Item<U> = Pair<U>` / `Item<'a> = &'a i64` / `Item<3> = [i64; 3]`
  during substitution. Trait interface metadata exposes
  `associated_type_params`, `associated_type_lifetimes` and
  `associated_type_consts`.
- Associated-type generic arity (type + lifetime + const) is checked against
  the trait declaration (`S058`).
- Module interfaces expose stable lifetime summaries: `lifetime_params`,
  `param_lifetimes` (with `_` for elided), `return_lifetimes`,
  `return_from_params`, `param_has_reference`, `higher_ranked_params`, plus
  `field_lifetimes`/`variant_lifetimes`. Lifetime collection walks nested
  struct/enum fields with type and lifetime substitution, so aggregate returns
  expose elided references hidden inside fields. `saq build` validates those
  summaries and checks explicit, elided and higher-ranked cross-module calls
  against them, reporting `B126` when a return lifetime is not carried by its
  source argument, an elided return has no reference-bearing source, or an HR
  binder count mismatches. Trait and dynamic calls use per-method
  `method_lifetimes` summaries; trait lifetime parameters are treated as
  external inputs because `Self` may carry them, and dynamic receivers are
  normalized to a synthetic reference before checking. The NLL return-flow
  tracer is exposed as `inferred_return_sources`; for functions with one
  returned lifetime the interface replaces the type-directed source set with
  the body-inferred set, so elided aliases such as
  `fn second(a: &i64, b: &i64) -> &i64 { b }` publish `[1]` rather than
  `[0, 1]`. Summary environments are merged at `if`/`match` joins and iterated
  to a fixed point for `while`/`for`/`loop`, so a mutable alias selected on only
  one branch or assigned inside a possibly-zero-iteration loop publishes both
  entry and body sources instead of being unsoundly narrowed to one path.
  Alias environments are trees keyed by struct field/index: struct literals,
  field reads and field assignments preserve per-field origins, so
  `Pair { left: a, right: b }.left` is `[0]` and `pair.left = b` only updates
  `left`. Constant `bool` locals and literal comparisons are evaluated, so
  `if true` / `if 1 < 2` analyze only the taken branch; unknown predicates still
  merge both paths. Unknown `if` conditions are normalized into a predicate
  tree (`bool_param`, integer comparisons, `not`/`and`/`or`); the summary is
  re-run over representative parameter values for each predicate, and an
  interface `conditional_return_from_params` entry records the true/false source
  sets. Call sites evaluate the predicate against literal/constant arguments;
  when an argument is a non-constant local, symbolic path facts from the
  enclosing `if`/`else` (bool locals and integer comparison facts, including
  negated else facts) select the matching branch. Unknown arguments use the
  merged map. Symbolic facts are intersected at control-flow joins and cleared
  on local assignment. Bool-returning helpers publish a `return_predicate`
  summarizing their result as a predicate over parameters; call-site symbolic
  evaluation resolves helper calls (`identity_flag(flag)`,
  `is_positive(count)`) and applies the resulting facts to the caller's locals.
  Helper predicate summaries compose recursively through calls
  (`forward_positive -> is_positive`). Impl methods returning bool publish the
  same predicate metadata; static trait calls use the concrete impl summary and
  dynamic calls use the trait-level `method_predicates` summary, so
  `widget.ready(flag)` and `dyn Check::ready(flag)` refine the caller's `flag`.
  Generic `T: Check` calls use the trait-level predicate when no concrete impl
  can be selected during generic checking. The initial-condition-true body-exit
  invariant remains valid when the loop executes an arbitrary number of
  iterations.
  Loop bodies assume the loop condition true. When the condition is initially
  true, body-exit facts become the loop-exit invariant candidate; otherwise
  entry/body exits are intersected. Every `break` path snapshot is intersected
  at the exit, while `continue` paths remain part of the loop back edge.
  Assignments to bool/integer locals record constant facts for these
  intersections. A value-dependent loop solver iterates numeric/boolean states
  (`i = i + 1`, comparisons, branch-local assignments, break/continue paths)
  to a bounded fixed point and supplies the resulting exit facts. Relational
  facts between locals (`i < bound`, `i >= bound`) are also tracked on
  assumption/exit edges, so unbounded loops publish `i >= bound` at the exit
  even when the loop can execute zero times. The loop state also carries
  relational facts across iterations: an entry guard `i <= bound`, condition
  `i < bound`, and body increment `i = i + 1` preserve `i <= bound`, which
  combined with the false exit `i >= bound` proves `i == bound`. The loop state
  retains integer comparison facts from guards, so a runtime `step` narrowed by
  `step >= 1 && step <= 1` yields a known increment for `i = i + step`; the
  delta-aware relation shift then proves equality. With a weaker `step >= 1`
  guard the step is unknown, relations involving `i` are dropped, and only the
  exit `i >= bound` fact survives. Numeric facts are now interval bounds rather
  than equality-only: a symbolic `i = i + step` updates the lower/upper bound
  from the step bounds (and `i = i - step` symmetrically), and branch/exit
  intersections keep the weaker common bound. Thus `i = 10`,
  `step >= 1`, `i = i + step` preserves `i >= 10` even with zero iterations,
  while `i >= 11` is not claimed. A pairwise difference domain tracks
  `left - right op offset`; assignments shift the offset for the updated side,
  so `i - j <= 5` survives `i = i + 1; j = j + 1` and is intersected with
  zero-iteration exits. Difference facts are closed transitively (Floyd-Warshall
  over local pairs), so `i <= j` plus `j <= k` yields `i <= k` for three-local
  loop invariants. A local whose value is exactly known can serve as a symbolic
  offset during guard parsing: `offset = 5` plus three `<= offset` edges yields
  `i - l <= 15` across four updated locals. If the offset is a runtime local
  bounded from above (`offset <= 5`), the same parser uses its upper bound and
  five chained edges prove `i - m <= 20` across five updated locals. The loop
  state also records difference-of-differences facts
  `(a - b) op (c - d) + offset`; offsets shift with each updated side, so
  `i - j <= k - l` survives six synchronous increments alongside the pairwise
  chain `i - n <= 15`. A general affine fact stores a coefficient map plus an
  inequality RHS; assignments substitute the assigned expression and shift the
  RHS by the coefficient times the assigned constant. This handles
  `coeff * i - 3 * j + k <= 4` with a symbolic coefficient local that resolves
  to an exact constant, and preserves the fact under `i += 3; j += 2`.
  Relational helper predicates use
  `compare_params` summaries across modules. Trait predicate collection follows
  associated-type parameters (`Self.Input`) and associated-type bool returns
  (`Self.Output = bool`); all implementations must agree before a trait-level
  predicate is published. Generic functions whose return type is the projection
  itself (`fn is_ready<T: Flagged>(...) -> T.Output`) publish a predicate only
  when every impl resolves that associated type to `bool`. Loops whose bounds remain symbolic preserve the
  conservative entry/body intersection. Dynamic indices and
  assignments through dereferences fall back to conservative root-origin
  unions.

- Function, trait and impl generics support higher-kinded constructor
  parameters `F<_>` (`GenericKind::Constructor`). `F<T>` lowers to `Ty::Apply`;
  concrete constructor arguments resolve to `Ty::Ctor { template }`, and
  substitution reduces applications to `Box<T>`/`Enum<T>`. Trait paths preserve
  constructor args (`impl Mapper<Box>`), method signatures are matched after
  substituting F, and kind/application arity is checked (`T129`). Associated
  types may also take constructor parameters (`type Apply<F<_>, G<_>>`).
  Projections such as `T.Apply<Box, Box>` resolve the arguments through the
  declared associated-type kinds, substitute them into the impl template
  (`F<G<i64>>`), and lower the resulting applied type. Associated-type kinds
  are looked up through the base parameter's trait bounds and their full
  supertrait closure (`T: Child` where `Child: Parent`), not a global
  associated-name table, so same-named associated types with different kinds
  remain distinct. Constructor parameters may flow through a projection
  (`T.Apply<F, G>` with `F<_>`/`G<_>`), and explicit instantiation substitutes
  them before layout/codegen. A concrete constructor can be partially applied
  (`Pair<i64>` becomes unary with template `Pair<i64, $ctor0>`), and a generic
  constructor parameter can be partially applied too: `F<_, _>` with `F<i64>`
  becomes a unary `Ty::Ctor` whose template is `F<i64, $ctor0>`. Substitution
  rewrites the constructor name/template, so `F=Pair` lowers to
  `Pair<i64, Box<i64>>`. Supplying all arguments in a constructor position is
  rejected. Missing arguments, wrong arity, and non-constructor arguments
  report `T129`.
- Supertrait bounds are flattened depth-first (`trait_closure`): generic calls
  can resolve inherited methods, `dyn Child` contains base-trait method slots,
  and erased dictionaries include supertrait method pointers.
- Associated-type bounds are recorded on `HirTrait::associated_types`; projection
  method lookup consults those bounds and impl checking reports `S047` when the
  concrete associated type does not satisfy them.
- Impl checking requires an impl of each supertrait (`S049`) and detects
  supertrait cycles (`S046`) and unknown supertraits/bounds (`S045`/`S048`).
- Generic calls create fresh variables for type params, unify argument/return
  types, and require `find_impl` for each bound.
- Dynamic dispatch creates a vtable in the backend; the method slot order is the
  trait declaration order, with each trait's own methods before its supertraits,
  flattened depth-first.

### Effects

Effects are inferred by a fixed point over HIR:

- explicit sets are fixed;
- private omitted sets accumulate effects of direct calls, trait methods,
  intrinsics, indirect calls with a matching function/closure signature, and
  `unsafe` blocks;
- public omitted functions with non-empty inferred effects are rejected (`E002`);
- explicit functions are checked for undeclared callee effects (`E001`);
- effect policy allow/deny is enforced (`E003`/`E004`);
- trait implementations must stay within explicitly declared trait effects.

### Ownership/borrow checker

The checker builds a small per-function CFG while walking HIR. A loan records:

```text
place (root local + field/index projections), mutable?, parent loans
```

Reference values carry sets of possible loans through locals, branches, loops,
closures and calls. After building the graph, each loan gets an NLL region:

```text
live(loan) = reachable-from-creation ∩ can-reach-a-use
```

Conflicts are checked only against loans live at the current CFG point. This
lets a borrow end at its last use, permits a mutable reborrow to outlive the
parent use, rejects using the parent while the child is live, and tracks
disjoint fields/indexes precisely (dynamic indexes overlap conservatively).
Reference parameters start with an external loan, and function summaries
propagate returned references back to the caller's argument loans. Explicit
lifetimes are stored in `Ty::Ref` (`Lifetime`) and named-type lifetime arguments
are stored in `TypePath::lifetimes`; both survive substitution and interface
serialization. Resolution rejects undeclared lifetime names (`S050`), checks
lifetime-argument arity (`S051`) and validates lifetime bounds (`S052`). The
borrow checker builds a transitive outlives relation from `GenericInfo
.lifetime_bounds` (including where-clause bounds); an explicit return lifetime
must be satisfied by every returned loan's parameter origin, otherwise `B014` is
reported. Generic call sites infer a mapping from callee lifetime names to
argument lifetimes and check type-parameter bounds such as `T: 'a` (`B015`);
named-type instantiations use the same relation against their declared generic
lifetime arguments.
Named-type lifetime arguments are substituted into struct field/enum payload
types through `Subst::lifetimes`. `Ty::Fn` carries `binders: Vec<Lifetime>` for
`for<'a> fn(...)` types; function items with explicit lifetime generics derive
matching binders. `Path.lifetimes` carries trait-path lifetime arguments. `GenericInfo` stores
parallel `bound_lifetimes` plus `higher_ranked_bounds` entries containing the
binder names, trait id and lifetime arguments. `HirImpl` stores the impl trait's
lifetime arguments and validates arity/name rules (`S054`/`S055`). Trait-bound
lifetime arguments are substituted through `Subst::lifetimes` when resolving
method signatures, so `T: Borrow<'x>` and `T: for<'a> Borrow<'a>` expose methods
with the correct lifetime relationships. Interface metadata records normal
`trait_bounds`, higher-ranked bounds, and trait generic lifetime parameters.
`Ty::Dyn(Vec<DynTrait>)` stores each trait id with its lifetime and constructor arguments.
Vtable layout/slot lookup still uses the trait-id sequence, while dynamic method
calls substitute the corresponding `DynTrait::lifetimes` into trait method
signatures before type/NLL checking. Casting `&T` to `dyn Trait<'a>` preserves
the underlying loan, so dynamic method results participate in NLL. Impl lookup
uses structural subsumption: an impl whose self type can instantiate another
impl's pattern is strictly more specific. Whole-program coherence unifies every
pair of same-trait self types; equivalent or incomparable overlaps report
`S057`, while strict specialization chains are accepted. Maximal-impl selection
is deterministic and independent of module/declaration order. Supertrait
trait-object upcasts preserve the data pointer. A target subset whose slots are
contiguous in the source vtable uses a GEP pointer offset; reordered or
non-contiguous subsets call `saq_vtable_remap`, which builds and caches a target
vtable by indexing the source slots. Casts whose target contains a trait not in
the flattened source set (downcasts/missing traits) are rejected with `T065`.
Repeat/arity mismatches are rejected
during unification and at ABI metadata boundaries. The borrow checker uses the binder names to map a
higher-ranked call's returned reference to the correct argument loan, rather than
conservatively retaining every argument loan. Type compatibility intentionally
ignores lifetime names because actual regions are inferred by the NLL pass. Branch joins merge moved/ref states; loops
merge the pre-state with the body state.

Checked errors include use-after-move, move/borrow conflicts, reading while
mutably borrowed, immutable assignment, `&mut` of immutable place, dangling
local reference returns, write through `&`, move-out-of-reference, conflicting
reborrows, parent use while a reborrow is live, references whose live region
extends past the referenced local's storage (`B013`), and explicit return
lifetimes that are not tied to a matching parameter (`B014`).

### Contracts and invariants

- `requires` is type-checked in parameter scope.
- `ensures` is checked with a synthetic `result` local and may contain `old`.
- Struct invariants are checked as boolean expressions over an implicit `self`
  reference. A synthetic `__invariant` function is generated and called by the
  backend at construction and after field assignment.
- Contract mode `off` suppresses runtime checks in codegen.
- Contract mode `static` runs a small abstract interpreter after borrow
  analysis. It binds call arguments to callee formals and proves non-constant
  `requires` (`T124` when a call site cannot establish them), checks every
  return path against `ensures` with `result`/`old` bindings (`T125` when a
  postcondition is not proved), and reuses the loop fixed-point solver for
  loop-exit invariants. Facts include boolean values, integer equalities,
  interval bounds (including sound mixed-sign interval multiplication),
  local-local relations, and linear inequalities. A small
  Fourier-Motzkin decision procedure proves implications that need several
  facts to combine (for example `a <= b` and `b + 1 <= c` imply
  `a + 1 <= c`), including equalities derived from opposite inequalities and
  chains over nine or more locals.
  Call-site queries rename callee parameters to fresh slots and substitute the
  caller's affine arguments, avoiding `LocalId` capture. The procedure returns
  `unknown` on nonlinear terms, disequalities, overflow, or an oversized
  constraint set; static mode then rejects the contract instead of assuming it.
- Custom `Drop` impls for concrete structs are called by the generated
  `type_drop_symbol` glue before field drops; user `Drop::drop` methods are
  link-normal functions, so cross-module drops resolve through their stable
  function symbols.
- Bounded `forall` contract expressions are desugared into a conjunction with
  integer literals before HIR construction; the static solver then reuses its
  affine/heap-cell reasoning for each expansion. Bounds must be compile-time
  integers and expansion is capped at 64 elements.
- Heap predicates are lowered to symbolic heap cells for reference parameters:
  `*value` and `old(*value)` become tracked locals, and a `&mut` cell is related
  to its entry snapshot. This proves contracts such as
  `ensures *value == old(*value) + 1` for `*value = *value + 1` and
  `ensures *a == old(*b)` for a two-reference swap. Facts that mention an
  assigned cell are invalidated on non-invertible writes (`*b = tmp`), while
  invertible self-updates (`*a = *a + 1`) are propagated. Arbitrary alias
  graphs and quantified heap predicates still fall back conservatively.

## Smart pointers and tracing GC

- `Rc<T>`/`Gc<T>` are compiler-built-in types lowered to `ptr`.
- `rc_new` stores the payload after an `SaqRcHeader { strong, drop_fn }`.
  `rc_clone` increments the strong count; drop glue calls `saq_rc_release`, which
  invokes the generated payload drop function at zero and frees the block.
- `gc_new` returns a stable `SaqGcHandle { object, size, drop_fn, marked }`; the
  payload itself lives in a semispace arena. Root slots, aggregate fields and
  frame maps hold handles, never raw payload addresses, so relocation is
  invisible to compiled code.
- `gc_collect()` snapshots roots and an immutable handle index under the GC
  mutex, then releases it and runs a parallel marker. Marker threads share a
  work queue, claim handles with an atomic mark bit, and scan payload words
  through a pointer hash index. Mutators may run during marking; new handles are
  marked live and queued.
- After marker threads join, the collector takes the mutex again, rebuilds the
  index (including allocations made during marking), re-scans every marked
  object and current root/frame set to a fixed point, then copies live payloads
  into the other semispace, updates handle targets, drops unmarked objects,
  clears marks, and swaps arenas. `gc_moves()` reports relocation count.
- All handle/root/arena mutations use the GC mutex; mark bits and payload words
  use C11 atomics. `gc_collect_concurrent()` invokes the same path on a collector
  thread. `gc_stress(threads, iterations)` runs allocator/root-update workers
  concurrently with collection for race/leak stress.
- The backend computes byte offsets of `Gc<T>` fields recursively through
  structs/enums/arrays. In synchronous functions it emits `saq_gc_mark()` on
  entry, `saq_gc_root(&field_slot)` for every discovered field, and
  `saq_gc_unroot_to(mark)` at the single exit block.
- Async wrappers compute frame-relative root offsets and call
  `saq_gc_register_frame(frame, offsets, count)`. The runtime copies the map;
  polls update the frame in place, so no root refresh is needed. Task
  destroy/cancel call `saq_gc_unregister_frame(frame)` before freeing the
  frame. GC marks both stack slots and registered frame maps.
- Payload word scanning is conservative for nested handles; moving/compacting
  is handle-based and currently uses fixed-size 4 MiB semispaces. Marking scales
  across up to eight marker threads (`SAQ_GC_MARKERS` overrides the CPU-derived
  default); evacuation remains a short stop-the-world pass.
- `rc_count`, `rc_get`, `gc_get`, `gc_live` expose counts/borrowed payloads;
  `rc_new`/`gc_new` transfer ownership of the value into the runtime container.

## Drop glue

The backend emits deterministic drops for owned values:

- `string` values own a heap copy created from the static literal bytes;
- closure values own a refcount-free env with a hidden drop-fn header; dropping a
  closure recursively drops captures and frees the env;
- `Task` handles carry frame-drop and result-drop callbacks; cancellation drops
  partially initialized frame locals, and unawaited destruction drops a
  completed result. Await transfers result ownership before task destruction;
- `Task` handles are destroyed if still live;
- structs/enums/arrays recursively drop active fields/elements.
- Every concrete named type gets a deterministic, lifetime-erased
  `saq_drop_<hash>` specialization emitted as `linkonce_odr`. Cross-module drops
  call this symbol instead of duplicating field logic; `ModuleInterface.drops`
  records concrete symbols and marks generic definitions with their type
  parameters for consumer-side specialization.
- Erased generic functions receive one `drop_arg:<n>` function pointer per owned
  generic parameter and invoke it at exit; `identity<T>` moves ownership to the
  return slot and suppresses that drop, while `consume<T>` drops it.

Moves zero the source storage, so a later scope/function drop is idempotent (a
null pointer or zeroinitializer is a no-op). Locals are zero-initialized at
entry; block exits drop declarations in reverse order and function exits drop
remaining locals/parameters. `alloc_balance()` exposes the runtime allocation
ledger for leak checks.

## HIR and lowering

HIR is name-resolved and fully typed:

- every expression carries `ty` and `span`;
- calls carry concrete callee IDs, type arguments and const arguments;
- locals are numeric slots; patterns bind slots;
- generic templates retain `Ty::Param`/const params and are cloned/substituted
  by the backend;
- closures become separate HIR functions with capture slots;
- struct invariants become HIR functions.

### LLVM backend

The backend emits a textual LLVM module:

- target triple from `[build] target`, `--target` (with `--emit-ir`), or the
  host target;
- target ABI policy: known targets can emit an explicit `target datalayout`,
  C calling convention, C symbol spelling and unwind/module metadata;
- `x86_64-pc-windows-msvc` emits the COFF data layout, `win64cc` on extern
  `"C"` declarations/calls and runtime declarations, `dso_local win64cc` `main`,
  `uwtable` function attributes, and `wchar_size`/`PIC Level`/`uwtable` module
  flags;
- one private constant per string literal;
- opaque pointers (`ptr`), literal struct/array types;
- struct layouts: fields in declaration order, natural alignment;
- enums: `{ i32 tag, [N x i8] payload }`, payload aligned after the tag;
- slices: `{ ptr, i64 }`; strings: `{ ptr, i64 }`;
- trait objects/closures: `{ ptr, ptr }`;
- arrays: `[N x T]`; vectors not yet.

Functions are generated from HIR with LLVM SSA temporaries and allocas hoisted
into the entry block. Locals are allocas; aggregates are loaded/stored by value.

### Hybrid generic ABI

Module-local generic calls are still monomorphized. Instantiations are keyed by
`(function id, type args, const args)` and cross-module fallback instances use
`linkonce_odr` so duplicate copies link safely. Non-generic cross-module calls
use deterministic symbols `saq_f_<hash(id)>`.

Generic functions that satisfy the conservative dictionary subset also get a
stable erased entry point in their defining module:

```text
@saq_erased_<hash>(ptr dictionary, ptr return_slot, ptr arg0, ptr arg1, ...) -> void
dictionary = { i64 size, i64 align, ptr drop_arg0, ptr roots0,
               i64 root_count0, ptr method0, ... }
```

- Every argument and the return slot is passed by pointer; generic values are
  copied with the dictionary's runtime `size`/`align`.
- Owned parameters whose type mentions a type parameter carry a caller-selected
  drop specialization in `drop_arg:<n>`. The erased callee invokes it at exit,
  so both `consume<T>(value: T)` and `consume_box<T>(value: Box<T>)` release
  cross-module generic arguments without leaking.
- Parameters whose type mentions a type parameter also carry
  `roots_arg:<n>` (pointer to a private `[N x i64]` array of concrete GC root
  offsets) and `root_count_arg:<n>`. The caller registers its argument slot and
  the erased callee registers `%argN` as a frame root, so collections inside
  the generic body cannot reclaim `Gc<T>` handles or aggregate `Gc` fields.
  The callee also registers concrete parameter/local roots and unroots them at
  exit.
- A trait method on `T` is loaded from the dictionary and called indirectly, so
  the erased body has no concrete `T` layout or monomorphized callee.
- The dictionary is a private, deterministic constant in the caller. Its field
  order is shared with `dictionary_layout` in the module interface.
- The compatible subset currently allows opaque `T`/`&T`/`*T` parameters,
  unchanged generic returns, concrete locals/control flow/operators, and trait
  methods with a `T` receiver and concrete remaining arguments/results.
- Everything else (contracts, async, const generics, generic containers, generic
  calls inside the body) falls back to monomorphization, so the feature is a
  hybrid rather than a restriction on the language.
- The stable interface records `erased_symbol`, `erased_compatible` and
  `dictionary_layout`, allowing callers to select the erased path without
  reading the callee body.

### Async lowering

Async functions are lowered to an explicit **poll state machine**, not a
thread/stackful runtime and not compiler-internal coroutine layout:

```text
@f(args...) -> ptr                 wrapper: allocate zeroed frame + Task
@f.poll(ptr task) -> i32           state machine (0=done, 1=pending, 2=waiting)
```

The heap frame contains:

- `state: i32`, `child: ptr`, every persistent local, and the result slot;
- the layout is compiler-private; only the opaque `ptr` Task crosses modules.

`poll` starts with a dispatch block:

```llvm
switch i32 %state, label %init [ i32 1, label %await.check.0, ... ]
```

- state 0 executes `init` (contracts) then the body;
- an `await` stores the child task, branches to a check block, polls the child,
  and on pending calls `saq_task_wait`, stores its resume state, and returns
  `2`; on ready it loads the child result, destroys the child, and continues at
  `await.resume.N`;
- resuming dispatches directly to `await.check.N`, so control flow and all
  locals survive suspension;
- normal completion calls `saq_task_complete(task, result, size)` and returns
  `0`.

The runtime `saq_task_block_on` drives a task and recursively drains any
`waiting` child. Cancellation is cooperative: `Task.cancel()` marks the task
and its waiting chain cancelled, frees the frame, and zeros the result buffer;
awaiting a cancelled task yields its zeroed result.

Before codegen, async bodies are normalized by an ANF-style await lowering pass.
Arbitrary expressions are rewritten so every suspension point is a statement:
`f(await a, await b)` becomes temporaries plus a final call, and `&&`/`||` become
`if` expressions so short-circuiting is preserved. Earlier operands are spilled
to frame locals whenever a later operand can suspend; this preserves
left-to-right evaluation order and keeps live values out of LLVM SSA across a
poll. Nested awaits in binary/call/struct/enum/array/index/if/match/while
conditions and assignment values are supported.

`for` loop state (range index/end, array storage/pointer, slice/string pointer
and length) is allocated in the async frame, so awaits are allowed in loop
headers and bodies. Async `requires`/`ensures` clauses and `old(...)` snapshots
are ANF-lowered like the body and may also suspend.

A mutable reference may not live across an await (`T126`).

### Closures

Closure values are `{ fn ptr, env ptr }`. Environment layout is a struct of
capture types. Captures by value copy; `&`/`&mut` captures store pointers.
Closure functions receive a hidden first `ptr %env` parameter and initialize
capture slots from it.

### Runtime

`saq-codegen/src/runtime.c` provides print functions (integers/floats/bool/
char/UTF-8 strings), panic/assert/contract/bounds/divide-by-zero failures,
`malloc`-backed alloc/free, string equality/ordering, cooperative Task
state-machine scheduling/cancel/yield, and math helpers. Clang links it into
every executable.

The runtime has a portability layer for threads and synchronization. POSIX
uses `pthread_*`/`sched_yield`/`sysconf`; `_WIN32` uses
`SRWLOCK`/`CONDITION_VARIABLE`, `_beginthreadex`, `GetSystemInfo`,
`SwitchToThread`/`Sleep` and CRT process exit/abort wrappers. `_fltused` is
defined for MSVC-target objects. `saq_process_exit` is the stable runtime entry
used by the `exit` intrinsic, so process termination goes through the same ABI
on both platforms. The `scripts/windows-cross-check.sh` path compiles the runtime
with Zig's MinGW CRT and links a PE32+ executable; native execution is left to a
Windows CI runner.

## Diagnostics

Stable code families:

- `P***` lexer/parser;
- `S***` module/name/signature;
- `T***` types, effects, contracts, unsafe, inference;
- `B***` ownership/borrow;
- `E***` effect propagation/policy;
- `G***` LLVM lowering/codegen;
- `B1xx` build system.

Diagnostics carry spans, file paths when known, notes and help text. `saq check`
renders source snippets.
