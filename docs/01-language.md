# 01 — Language reference (Saq v0.1)

This document describes the language as implemented. The original design
constraints are in `draft/language_specs.md`; commands in this repository are
the executable specification.

## Modules and imports

```saq
module app.main;

import app.math;
import std.io as io;

export fn main() -> i64 {
    io.println_i64(app.math.add(20, 22));
    return 0;
}
```

- Every file has exactly one `module path;` declaration at the top.
- `import path;` binds the last path segment as an alias. `as name` overrides it.
- `import package.vector as vector;` uses the same mechanism.
- `export` (and `pub`) marks public API. Private items are only visible in the
  declaring module.
- A module may also be referenced by its full name (`std.io.println`).
- Imported types can be used by their short name if unambiguous; otherwise use
  the module-qualified path.

## Values and types

```saq
let x: i64 = 100;
let mut counter: i64 = 0;
let inferred = 100;              // i32
const LIMIT: usize = 1024;

let values: [i64; 4] = [1, 2, 3, 4];
let slice: []i64 = cast<[]i64>(&values);
let reference: &i64 = &x;
let mutable_reference: &mut i64 = &mut counter;
let raw: *i64 = alloc<i64>();
```

- No implicit conversions. Use `cast<T>(value)`.
- Literal suffixes select integer/float types: `1i64`, `3u8`, `2.5f32`.
- Integer literals default to `i32` when no suffix or expected type is present;
  floats default to `f64`.
- Unary minus on a literal is range-checked (`-9223372036854775808i64` works).
- Arrays are fixed-size; slices are `{ data pointer, length }`.
- `char` is a Unicode scalar (32-bit); char literals are `'a'`, `'\n'`,
  `'\u{1F600}'`. Type annotations use `char`.
- Type aliases: `type Bin = fn(i64, i64) -> i64;`.

## Structs and enums

```saq
struct Point {
    x: f64;
    y: f64;
}

enum Status {
    Idle,
    Value(i64),
    Pair { a: i64, b: i64 },
}
```

Struct construction requires every field exactly once:

```saq
let p = Point { x: 1.0, y: 2.0 };
```

Struct invariants run at construction and after assignments that touch fields:

```saq
struct Account { balance: i64; }
invariant { balance >= 0; }
```

`enum` is a tagged union. Unit, tuple and struct variants are supported.

## Functions, generics and traits

```saq
fn add(a: i64, b: i64) -> i64 effect pure {
    return a + b;
}

fn identity<T>(value: T) -> T effect pure { return value; }

struct Pair<T> { first: T; second: T; }

trait Comparable {
    fn compare(a: &Self, b: &Self) -> i64;
}

impl Comparable for i64 {
    fn compare(a: &i64, b: &i64) -> i64 effect pure {
        if *a < *b { return -1; }
        if *a > *b { return 1; }
        return 0;
    }
}

fn maximum<T: Comparable>(a: T, b: T) -> T effect pure {
    if Comparable.compare(&a, &b) > 0 { return a; }
    return b;
}
```

- Generic functions/structs/enums are monomorphized inside their defining module.
- Cross-module calls to dictionary-safe generic functions use a stable
  type-erased entry point with a runtime size/align/trait-method dictionary;
  other generic bodies fall back to cross-module monomorphization.
- Const generics: `fn first<const N: usize>(values: [i64; N]) -> i64`
  can be called with explicit `first<4>(values)` or inferred `first(values)`;
  `where N > 0` is checked at each instantiation and reports `T130` when
  the statically evaluated constraint is false or cannot be evaluated.
- Trait method calls can be written `Trait.method(receiver, ...)` or
  `receiver.method(...)`.
- Trait methods may provide a default body. Missing impl methods are
  materialized from the trait body for static and `dyn` dispatch.
- Associated types:
  ```saq
  trait Source {
      type Item;
      fn get(self: &Self) -> Self.Item;
      fn twice(self: &Self) -> Self.Item { return self.get(); }
  }
  impl Source for Number {
      type Item = i64;
      fn get(self: &Number) -> i64 { return self.value; }
  }
  ```
  Associated types are resolved through the concrete impl for static calls,
  default methods and generic projections (`T.Item`). Associated-type bounds
  (`type Item: Label`) allow method calls on projections. Methods whose
  signatures contain unresolved associated types are not available through
  `dyn Trait` yet.
- Generic associated types (GATs) add type parameters to an associated type:
  ```saq
  trait Maker {
      type Item<T>;
      fn make_i64(self: &Self, value: i64) -> Self.Item<i64>;
  }
  impl Maker for Box2 {
      type Item<T> = Pair<T>;
      fn make_i64(self: &Box2, value: i64) -> Pair<i64> { ... }
  }
  fn make_one<M: Maker>(maker: &M, value: i64) -> M.Item<i64> { ... }
  ```
  Projections with arguments are represented separately from plain type
  parameters and are instantiated from impl-provided templates (`Item<T>`).
  GAT parameters support type, lifetime and const parameters:
  ```saq
  trait Buffer { type Array<const N: usize>; fn make3(self: &Self) -> Self.Array<3>; }
  impl Buffer for Buf { type Array<const N: usize> = [i64; N]; }
  ```
  Projections with const arguments (`Self.Array<3>`, `T.Array<N>`) are
  instantiated from the impl template and lowered to arrays. Function-level
  higher-kinded constructor parameters are supported separately below.
- Function generics may declare higher-kinded type constructors:
  ```saq
  fn pass<F<_>, T>(value: F<T>) -> F<T> { return value; }
  struct Box<T> { value: T; }
  let boxed = pass<Box, i64>(Box { value: 7i64 });
  ```
  `F<T>` is a type-constructor application. Function calls supply concrete
  generic struct/enum constructors (`Box`) and kind/arity errors report
  `T129`. Trait and impl positions also accept constructors:
  ```saq
  trait Mapper<F<_>> { fn map_i64(self: &Self, value: F<i64>) -> F<i64>; }
  impl Mapper<Box> for Identity { ... }
  ```
  Associated types can also be constructors:

  ```saq
  trait Nested {
      type Apply<F<_>, G<_>>;
      fn make(self: &Self) -> Self.Apply<Box, Box>;
  }
  impl Nested for Identity {
      type Apply<F<_>, G<_>> = F<G<i64>>;
  }
  fn use_it<T: Nested>(value: &T) -> T.Apply<Box, Box> { value.make() }
  ```

  This projects nested applications such as `Box<Box<i64>>`.

  The projection arguments may themselves be constructor parameters:

  ```saq
  fn passthrough<T: Nested, F<_>, G<_>>(
      value: T.Apply<F, G>,
  ) -> T.Apply<F, G> { value }
  ```

  Calling `passthrough<Identity, Box, Box>(...)` substitutes the constructor
  parameters and lowers the same nested `Box<Box<i64>>` type.

  Constructors can be partially applied: `Pair<i64>` is a unary constructor
  whose remaining argument is supplied by the projection. Constructor
  parameters can also be partially applied: `F<_, _>` with `F<i64>` yields a
  unary constructor, so `T.Apply<F<i64>, G>` is valid and interface strings
  retain `F<i64>`. Associated-type kinds are resolved through the full
  supertrait closure, so a child trait inherits constructor/type parameter
  kinds from its parents.

  Interface metadata records `constructor_params` on functions and traits and
  `associated_type_constructors` on traits. Dynamic trait objects carry
  constructor arguments too:
  ```saq
  let mapper: dyn Mapper<Box> = cast<dyn Mapper<Box>>(&identity);
  let boxed = mapper.map_i64(Box { value: 7i64 });
  ```
  Vtable selection matches `impl Mapper<Box>` and dynamic method signatures
  substitute `F = Box`.

  Lifetime metadata follows references through nested struct/enum fields, so
  elided lifetimes in aggregate returns (`fn wrap(&i64) -> Outer`) remain
  visible to cross-module validation.

  Trait methods expose the same lifetime metadata (`method_lifetimes`), so
  static and `dyn` dispatch across modules validate elided and explicit return
  flows; trait lifetime parameters such as `trait Getter<'a> { fn get(&self) ->
  &'a i64; }` are treated as inputs carried by `Self`.

  Return-source metadata is body-inferred when a function has one returned
  lifetime, so `fn second(a: &i64, b: &i64) -> &i64 { b }` aliases only `b`
  across module boundaries instead of conservatively aliasing both arguments.

  Branch and loop flows are path-sensitive: a selected reference assigned only
  inside an `if` branch, or inside a loop that may execute zero times, is
  reported as aliasing both possible sources; later mutations through either
  source are rejected until the result's borrow ends.

  Alias summaries are field-sensitive for local aggregates
  (`Pair { left: a, right: b }.left` aliases only `a`, and assigning
  `pair.left = b` updates only that field), and statically decidable branch
  conditions such as `if true` or `if 1 < 2` select one path. Runtime predicates
  still merge both branch environments.

  Runtime predicates are also summarized: `fn pick(flag: bool, a: &mut i64, b:
  &mut i64) -> &mut i64 { if flag { return a; } return b; }` publishes
  `when_true: [a]` / `when_false: [b]`. Conditions can be compound
  (`flag && other`) or non-boolean (`count >= 10`), and a call with literal
  arguments uses the selected source instead of the merged set.

  Call sites also reason symbolically from the enclosing branch. Inside
  `if flag`, `pick(flag, a, b)` selects `a`; inside the `else`, it selects `b`.
  Integer comparisons work the same way: inside `if count > 0`,
  `pick_count(count, a, b)` selects the true branch source. The caller may then
  mutate the non-selected argument while the result is live.

  Predicate facts flow through helper functions: `fn identity_flag(flag) -> bool
  { flag }` lets `if identity_flag(flag) { pick(flag, a, b) }` select `a`, and
  `fn is_positive(count) -> bool { count > 0 }` does the same for integer
  predicates. These summaries compose through multiple helpers
  (`forward_flag -> identity_flag`, `forward_not -> negate_flag`,
  `forward_positive -> is_positive`). Trait methods that return bool publish the
  same predicate information, so both `widget.ready(flag)` and dynamic
  `dyn Check` calls refine the caller's `flag`; the metadata appears as
  `method_predicates` on the trait interface.

  Generic code bounded by `T: Check` uses the same trait-level predicate, so a
  generic helper can refine `flag` through `value.ready(flag)`. Loop conditions contribute facts too:
  inside `while current { ... }` the body knows `current == true`; at the exit,
  the condition-false path is intersected with every `break` path, and
  `continue` paths still lead to the condition check. A loop whose `break` paths
  all establish `current = false` therefore proves `current == false` after the
  loop.

  Numeric loop state is solved to a fixed point: assignments such as
  `i = i + 1`, comparisons such as `i < 3` / `count == 4`, and branch-local
  assignments are iterated until the exit condition is known. A loop that
  increments `i` from 0 to 3 proves `i == 3` and any flag set at that point
  after the loop.

  Relational facts between locals are tracked as well. For an unbounded loop
  `while i < bound { i = i + 1 }`, the exit edge implies `i >= bound` even when
  the bound is a runtime parameter or the loop executes zero times. When the
  entry guard proves `i <= bound`, the loop fixed point combines that invariant
  with the exit condition and proves `i == bound` after the loop. The solver
  also handles non-constant step expressions such as `i = i + step`: integer
  guard facts are retained, so `step >= 1 && step <= 1` narrows `step` to 1 and
  the same fixed point proves `i == bound`; with only `step >= 1` the equality
  is correctly not claimed. Symbolic steps still preserve proven constant
  bounds: starting at `i = 10`, `step >= 1` and `i = i + step` keep `i >= 10`
  across iterations and zero-iteration exits; `i = i - step` symmetrically keeps
  `i <= 10`. Strict bounds (`i >= 11` / `i <= 9`) remain unproven. Pairwise
  difference bounds such as `i - j <= 5` survive loops that update both locals
  with the same delta, including zero-iteration exits. Difference facts are
  closed transitively, so `i <= j && j <= k` also proves `i <= k` after loops
  updating all three locals. Four-local symbolic offsets are supported too:
  with `offset = 5`, guards `i - j <= offset`, `j - k <= offset`,
  `k - l <= offset` imply `i - l <= 15` across updates of all four locals.
  A runtime offset local with an upper bound works too: `offset <= 5` plus five
  chained `local - local <= offset` guards proves `i - m <= 20` for five
  updated locals. Difference-of-differences constraints such as
  `i - j <= k - l` are tracked across six updated locals together with pairwise
  chain closure (`i - n <= 15`). The affine domain also tracks multi-term
  linear facts with symbolic coefficient locals that resolve to exact values,
  such as `coeff * i - 3 * j + k <= 4`; with `coeff = 2`, `i += 3` and
  `j += 2`, the fact is preserved across the loop. Bool helpers
  can publish relational predicates: `fn at_least(a, b) -> bool { a >= b }`
  publishes `compare_params(left=0, right=1, op="ge")`, usable across modules.

  Predicate summaries cross associated-type projections too:
  `fn positive(self, value: Self.Input) -> bool` publishes the predicate over
  the projected parameter, and a trait method returning `Self.Output` publishes
  a predicate when all impls resolve `Output` to `bool` (for example
  `type Output = bool`). Generic wrappers such as
  `fn judge<T: Judge>(value: &T, input: T.Input) -> bool` reuse the trait
  predicate.

  A generic function may return the projected boolean directly:
  `fn is_ready<T: Flagged>(value: &T, flag: bool) -> T.Output` publishes
  `flag` as its predicate when every `Flagged` impl resolves `Output` to `bool`.
  A mixed trait where some impls use `i64` publishes no predicate.
- Supertraits:
  ```saq
  trait Base { fn base(self: &Self) -> i64; }
  trait Scaled: Base { fn scaled(self: &Self) -> i64; }
  ```
  An impl of `Scaled` requires an impl of every supertrait. Supertrait methods
  are available through generic bounds, static calls, and `dyn Scaled`; the
  vtable places the trait's own methods first, then supertraits in declaration
  order. Associated types declared by supertraits are inherited by projections
  on the subtrait bound.
- Lifetime/outlives metadata is part of the module interface. Exported
  functions record lifetime parameters, per-parameter lifetime sets, return
  lifetimes and the parameters each return lifetime may borrow from; structs
  record field lifetime sets. `saq build` validates explicit-lifetime
  cross-module calls against this contract and reports `B126` on a mismatch.

- Static generic bounds require a matching `impl`.
- Dynamic dispatch is explicit:

```saq
let item = cast<dyn Comparable>(&x);
let result = item.compare(&y);
```

`dyn Trait` values are `{ data pointer, vtable pointer }`. Multiple traits
(`dyn A + B`) are supported by concatenating method slots in declaration order.

## Control flow and pattern matching

```saq
for i in 0i64..10i64 { print(i); }

while counter < 10 { counter += 1; }

let label = if x > 0 { "positive" } else { "other" };

match status {
    Status.Idle => { print("idle"); },
    Status.Value(v) => { print(v); },
    Status.Pair { a: width, b: height } => { print(width + height); },
}
```

- `for` iterates integer ranges, arrays, slices and strings (UTF-8 bytes as
  `char` values).
- `match` must be exhaustive. Guards (`n if n > 0`) and or-patterns are
  supported; or-patterns cannot bind variables in v0.1.
- `if` is an expression. `match` is an expression; `return` and `panic` diverge.

## Ownership and references

- Primitive values, pointers, references, function values and arrays of copy
  values are `Copy`.
- Structs, enums, `string` and slices are move-only.
- Borrows use non-lexical lifetimes: a loan's region is derived from the CFG
  and expires at the last use on each path. Mutable borrows can be reborrowed
  (`&mut *r`), and disjoint field/index places can be borrowed independently.
- Explicit lifetimes are supported on functions and reference types:
  ```saq
  fn first<'a>(left: &'a i64, right: &'a i64) -> &'a i64 {
      return left;
  }
  ```
  Lifetime names are preserved in HIR and ABI interface metadata. An explicit
  return lifetime must be tied to a parameter with that lifetime (or to
  `'static`); unknown names are rejected. Outlives bounds are supported:
  ```saq
  fn borrow<'a, 'b: 'a>(value: &'b i64) -> &'a i64 { return value; }
  fn borrow_where<'a, 'b>(value: &'b i64) -> &'a i64 where 'b: 'a { ... }
  ```
  Lifetime arguments on named types are preserved (`Borrowed<'a>`), substitute
  into struct field types, and a bounded parameter lifetime may satisfy a
  shorter return lifetime. Type-parameter bounds such as `T: 'a` are checked
  at generic function calls and named-type instantiations.
- Higher-ranked function types bind lifetimes locally:
  ```saq
  fn apply(callback: for<'a> fn(&'a i64) -> &'a i64, value: &i64) -> &i64 {
      return callback(value);
  }
  ```
  Function items with lifetime parameters are usable as higher-ranked function
  values. Generic parameters may also carry a higher-ranked trait-bound binder:
  ```saq
  fn call<T: for<'a> Borrow>(value: T) -> i64 { ... }
  ```
  The binder is preserved in HIR/ABI and the underlying trait bound is checked.
  Traits may carry lifetime parameters and bounds may bind them:
  ```saq
  trait Borrow<'a> { fn borrow(self: &'a Self) -> &'a i64; }
  impl<'a> Borrow<'a> for Sample { ... }
  fn call<T: for<'a> Borrow<'a>>(value: T) -> i64 { ... }
  ```
  Trait lifetime arguments participate in impl arity/name validation and method
  signature substitution. Trait objects preserve lifetime arguments:
  ```saq
  let object: dyn Borrow<'a> = cast<dyn Borrow<'a>>(value);
  let reference = object.borrow();
  ```
  The vtable is selected by trait id while dynamic method signatures use the
  trait-object lifetime arguments.
- Concrete-over-blanket specialization is supported:
  ```saq
  impl<T> Describe for T { fn describe(self: &T) -> i64 { return 1; } }
  impl Describe for i64 { fn describe(self: &i64) -> i64 { return 42; } }
  ```
  Static method lookup and vtable construction choose the unique maximal impl
  by structural subsumption, not declaration order. Impl pairs are unified to
  detect overlap: strictly more-specific impls are allowed, while equivalent or
  incomparable overlaps report `S057` during whole-program coherence checking.
  This negative reasoning also prevents a blanket impl from being selected when
  a concrete specialization applies.
- Trait objects can be upcast to any subset of their flattened trait set,
  including reordered and non-contiguous subsets:
  ```saq
  let source: dyn Child + Extra = cast<dyn Child + Extra>(&value);
  let target: dyn Extra + Child = cast<dyn Extra + Child>(source);
  ```
  The data pointer is unchanged. Contiguous target slots use a pointer offset
  into the source vtable; non-contiguous/reordered slots use a runtime remapped
  vtable adapter cached by source vtable and target layout. Casts whose target
  contains a trait not present in the source are rejected with `T065`.
- Rules enforced:
  - use after move;
  - move while borrowed;
  - mutable and shared borrow conflicts;
  - assignment to immutable locals;
  - `&mut` of an immutable place;
  - writing through `&`;
  - using a parent reference while a reborrow is live;
  - returning a reference to a local or letting a reference outlive its local storage;
  - moving out of a reference when the value is not Copy.
- `unsafe { ... }` is required for raw pointer dereference and FFI calls.
- `string`, closure environments, `Task` handles and struct/enum/array
  aggregates have deterministic drop glue at block/function exit. Moved values
  are zeroed at the source so drops are idempotent.
- Built-in smart pointers:
  ```saq
  let shared: Rc<i64> = rc_new(42i64);
  let copy = rc_clone(&shared);
  print(*rc_get(&shared));
  print(rc_count(&copy));

  let tracked: Gc<string> = gc_new("tracked");
  gc_collect();
  print(gc_live());
  ```
  `Rc<T>` is reference-counted and releases its payload when the last handle
  drops. `Gc<T>` allocates from a mark-sweep heap; `gc_collect()` returns the
  number of collected objects. The compiler registers direct and aggregate
  `Gc` fields, and async wrappers register frame-relative root maps for the
  lifetime of the task, so suspended async frames keep their `Gc` values alive.
  `gc_collect()` uses parallel marker threads, then a stop-the-world re-scan and
  evacuation; `gc_collect_concurrent()` runs the same path from an independent
  collector thread. `gc_markers()` reports the configured marker count,
  `gc_parallel_collections()` counts collections that started parallel workers,
  and `gc_stress(threads, iterations)` drives concurrent mutator/collector
  stress from OS threads. Erased generic calls pass concrete per-parameter root
  offsets through the dictionary, so `Gc<T>` and aggregate `Gc` fields remain
  rooted across module boundaries. Move/compaction count is exposed by
  `gc_moves()`.
- `alloc<T>()`/`free(ptr)` remain explicit raw memory APIs
  or smart-pointer layer yet.

## Effects

Effects are part of the function ABI:

```saq
fn read_file(path: string) -> string effect [io] { ... }
fn fetch() -> Bytes effect [network, io] { ... }
fn add(a: i64, b: i64) -> i64 effect pure { return a + b; }
```

Built-ins: `pure`, `io`, `network`, `state`, `alloc`, `process`, `unsafe`,
`time`, `random`, `ffi`, `thread`, `sync`.

- Private functions may omit effects and are inferred from the call graph.
- Public module-level functions with effectful behavior must declare them. `main`
  and trait/inherent method implementations are inferred because their ABI
  effect set is fixed by the trait signature/implementation.
- `pure` means no effects.
- Contracts and effect policy are included in interface metadata.
- Source modules can declare:

```saq
effect_policy {
    allow [io, network];
    deny [process, unsafe];
}
```

  The policy applies to functions in that module. An empty `allow` list means
  all effects are allowed; `deny` always wins. Violations report `E007`
  (not allowed) or `E006` (denied); unknown names report `S033`. Manifest
  `allowed_effects`/`denied_effects` are an additional, independent layer.
- Capability types are explicit values: `std.fs.FileSystem` is created with
  `std.fs.open(root)` and required by `std.fs.read_file/write_file/is_allowed`.
  The capability enforces a lexical root sandbox (`..` and paths outside the
  root are rejected); APIs require `&FileSystem`, so callers cannot perform
  sandboxed I/O without a capability.
- Build manifests can allow/deny effects (`allowed_effects`, `denied_effects`).

### Bounded quantified contracts

Static contracts support bounded universal and existential quantifiers:

```saq
fn bounded(value: i64) -> i64
    contract {
        requires value >= 2;
        ensures forall i in 0..3: value >= i;
    }
{ return value; }
```

`forall i in a..b: P(i)` and `exists i in a..b: P(i)` require compile-time
integer bounds, expand up to 64 elements, and can range over scalar locals,
symbolic heap cells (`forall i in 0..3: *value >= i`), array elements
(`values[i] >= i`), struct fields (`items[i].value >= i`) and nested
quantifiers. An empty `forall` is true and an empty `exists` is false.
Non-static bounds report `T141`; an unprovable quantified postcondition
reports `T125`.

### Custom Drop

A struct may opt into custom destruction through a restricted `Drop` interface:

```saq
trait Drop {
    fn drop(self: &mut Self) -> void effect [io];
}

struct Resource { value: i64; }
impl Drop for Resource {
    fn drop(self: &mut Resource) -> void effect [io] {
        print("releasing\n");
    }
}
```

The generated drop glue calls the user method before dropping the struct's
fields; locals are dropped in reverse declaration order. Only concrete struct
impls are accepted (`S061` otherwise); the trait method must be
`fn drop(self: &mut Self) -> void` (`S060`). Effects declared on `Drop::drop`
are propagated to functions that own values of the type and therefore drop
them implicitly; an explicit signature missing such an effect reports `E008`.
Inferred private functions and `main` receive the effect automatically.

### Standard library I/O, threads and synchronization

```saq
import std.io;
import std.thread;
import std.sync;

print(std.io.file_exists("/tmp/data.txt"));
print(std.io.write_file("/tmp/data.txt", "hello"));
print(std.io.read_file("/tmp/data.txt"));

fn worker() -> i64 effect pure { return 42; }
let task = std.thread.spawn(worker);
print(std.thread.join(task));

let channel = std.sync.channel();
std.sync.send(&channel, 7);
print(std.sync.recv(&channel));

let mutex = std.sync.mutex();
std.sync.lock(&mutex);
std.sync.unlock(&mutex);
```

Atomic and process APIs are also available:

```saq
import std.atomic;
import std.process;

let counter = std.atomic.new(0);
print(std.atomic.add(&counter, 5));
print(std.atomic.compare_exchange(&counter, 5, 9));

print(std.process.id() > 0);
print(std.process.run("/usr/bin/true"));
```

`std.atomic` provides `i64` load/store/add/swap/compare-exchange with `[sync]`;
`std.process` provides pid, shell command exit status and process exit with
`[process]`. Shared memory and TCP client APIs are available too:

```saq
import std.shared;
import std.net;

let memory = std.shared.create("/demo", 64);
std.shared.write(&memory, 0, 42);
std.shared.close(memory);

let socket = std.net.connect("127.0.0.1", 9000);
std.net.send(socket, "ping");
print(std.net.recv(socket, 16));
std.net.close(socket);

let listener = std.net.listen("127.0.0.1", 9000);
let client = std.net.accept(listener);
print(std.net.recv(client, 16));
std.net.send(client, "pong");
std.net.close(client);
std.net.close(listener);
```

`std.sandbox.run(profile, task)` forks a child, applies a macOS Seatbelt
profile with `sandbox_init`, then executes the zero-argument Saq task and
returns its exit code. This gives untrusted work an OS-enforced boundary for
file writes, network access and other seatbelt-controlled resources.

Projects can also declare untrusted dependencies and a Seatbelt profile:

```toml
[security]
untrusted = ["third_party"]
profile = "sandbox.sb"
```

When these declarations are present the build embeds the profile into the
entry wrapper and the generated `main` calls `sandbox_init` before user code
runs, so executing the build artifact directly is sandboxed as well. A missing
profile generates a conservative default that denies network access and file
writes outside the project root; unknown dependency names report `B133`.
`saq run --sandbox <profile>` can additionally wrap the process with
`sandbox-exec`.
`std.shared` uses POSIX `shm_open`/`mmap` and supports cross-process `i64`
slots; `std.net` provides blocking TCP client connect/send/recv/close and
server listen/accept, UDP socket/bind/send/recv/close using `getaddrinfo` and
sockets, nonblocking readiness helpers (`set_nonblocking`, `wait_readable`,
`wait_writable`, `try_send`, `try_recv`, `connect_timeout`), and TLS
client/server sessions backed by Network.framework (`tls_server`,
`tls_accept`, `tls_connect`, `tls_connect_insecure`, `tls_send`, `tls_recv`,
`tls_close`, `tls_listener_close`). TLS servers load PKCS#12 identities in
memory; verified clients evaluate the system trust chain with a bounded
handshake timeout. Closing a session or listener cancels the underlying
Network.framework connection and releases its retained objects on the TLS
callback queue. All network
APIs report `[network]`. `std.io.read_file` returns an empty string on failure; `write_file`
and `file_exists` return `bool`. Threads use the macOS/POSIX runtime
(`pthread_create`/`pthread_join`); channels are unbounded and block on receive;
mutexes are recursive-free POSIX mutexes. These APIs report `[io]`, `[thread]`
and `[sync]` effects. The current runtime is macOS/POSIX-first; Windows symbols
are link stubs only.

## Contracts

```saq
fn divide(a: i64, b: i64) -> i64
    effect pure
    contract {
        requires b != 0;
        ensures result == a / b;
    }
{
    return a / b;
}

fn increment(value: &mut i64) -> i64
    effect pure
    contract { ensures result == old(*value) + 1; }
{
    *value += 1;
    return *value;
}
```

- `requires` runs at entry; `ensures` runs before every return.
- `result` is the return value; `old(expr)` snapshots at entry.
- Contract mode: `runtime` (default), `off` via `--contracts off`, or `static`.
  Static mode uses a lightweight abstract-interpretation verifier: it checks
  call-site `requires`, each return against `ensures`, and loop-exit invariants
  using numeric/bool path facts and the same fixed-point solver as borrow
  analysis. Contract expressions over `*reference` parameters are lowered to
  symbolic heap cells, including `old(*reference)` snapshots for postconditions
  such as `ensures *value == old(*value) + 1`. Distinct `&mut` parameters are
  tracked as distinct cells, so a two-reference swap can be checked against
  `old(*a)`/`old(*b)`. The verifier includes a small Fourier-Motzkin decision
  procedure for conjunctions of linear inequalities (transitivity, strict
  bounds, and equality derived from opposite inequalities). Nonlinear terms,
  disjunctions, quantified invariants, and arbitrary alias graphs remain
  outside the fragment and are rejected rather than assumed. Bounded interval
  multiplication is evaluated conservatively for integer products, so contracts
  over `k * x` can be checked when both operands have known ranges.
- Struct invariants run at construction and after field assignment.

## Async and closures

```saq
async fn compute(x: i64, y: i64) -> i64 effect pure { return x + y; }

async fn main() -> i64 {
    let task = compute(20, 22);
    let value = await task;
    print(value);
    return 0;
}
```

- `async fn` is callable from sync or async code; it returns an opaque `Task<T>`.
- `await` is allowed only in async functions.
- Task ABI is `ptr`; the poll state machine and heap frame are module-private.
- Closures use explicit capture lists:

```saq
let factor = 10;
let mul = fn[factor](x: i64) -> i64 { return x * factor; };

let mut count = 0;
let inc = fn[&mut count]() -> void { count += 1; };
inc();
inc();
print(count); // 2
```

Captures are by value unless prefixed with `&`/`&mut`. A `mut` capture copies a
mutable value into the environment. A `&mut` capture stores a pointer to the
outer local, so mutations are visible after the closure call. Task handles are
non-Copy; `task.cancel()` cancels a running task.

## FFI

```saq
extern "C" {
    fn labs(value: i64) -> i64;
}

fn main() -> i64 {
    let value = unsafe { labs(-42) };
    print(value);
    return 0;
}
```

FFI functions default to `effect [ffi]`; calls require `unsafe`.

## Attributes

`@inline`, `@noinline`, `@cold`, `@deprecated("...")`, `@test` (`saq test`
synthesizes a main for `@test fn` declarations when a file has no `main`),
`@abi(frozen)`, `@abi(resilient)` select a struct's stable ABI policy.
Public structs default to `resilient`; `@abi(frozen)` explicitly fixes field
order and layout for source-less binary consumption. An explicitly annotated
`@abi(resilient)` struct exposes scalar, Copy non-scalar and non-Copy fields
through stable getter/setter functions across modules (`saq_resilient_get_*` /
`saq_resilient_set_*`), including source-less binary modules. A non-Copy getter
is destructive (moves the field and zeroes the source slot); a setter drops the
old field before storing the new value. Reading a moved field again is rejected
by the borrow checker. A default resilient struct without the explicit annotation is still
rejected at the binary boundary with `B131`. Unknown ABI policies report
`S059`. Other
attributes are retained for optimization/tooling and do not change semantics
yet.
