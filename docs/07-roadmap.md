# 07 — Decisions, limitations and roadmap

## Decisions

### Textual LLVM IR + clang

Why: no hard dependency on a particular `libLLVM` version; works with the
installed Xcode/Homebrew clang; IR is inspectable; per-module `.o` and LTO are
still available through clang.

Trade-off: IR text is larger than bitcode; ThinLTO requires an explicit link
step (future).

### Stackful async

`async fn` lowers to:

```text
body(args) -> T
runner(ptr ctx) -> ptr
wrapper(args) -> ptr   // saq_task_spawn(runner)
```

`await` joins the task and loads the boxed result. The public ABI only sees `ptr`.

Why: deterministic cross-module behavior, no Future layout leakage, quickly
auditable runtime. A future backend can replace wrapper/await with a real state
machine without touching the semantic interface.

### NLL-lite borrow checking

Loans expire after the last use of the carrying reference local. Branch joins
merge moves and loans; closures by reference tie loans to the closure variable.
This is conservative and predictable, and avoids unsound acceptance of obvious
aliasing cases.

### Monomorphization + linkonce_odr

Generic instances are emitted in the module that uses them. Deterministic
symbols plus `linkonce_odr` allow duplicate instances across module objects.
This avoids a whole-program pre-instantiation pass, at the cost of some duplicate
code in separate objects (linker folds it).

### Path dependencies first

The manifest/lockfile/interface machinery is in place; the downloader and
registry protocol are not. This keeps the v0.1 build path deterministic and
offline-friendly.

## Explicitly deferred

- True LLVM coroutine/state-machine lowering for async.
- Automatic drop glue, smart pointers and general GC.
- Tuples, classes, inheritance, operator overloading, implicit conversions,
  implicit imports (excluded by the draft).
- Trait inheritance, associated types, default methods, specialization.
- Full NLL region solver and Polonius-style reborrows.
- Complete semver registry, signing, vendor bundle protocol.
- Remote worker execution loop, distributed scheduler, TLS/auth.
- LSP, formatter and doc generator (separate tooling).
- Windows/MSVC ABI conformance.
- Formal contract verification beyond constant folding/runtime checks.
- Cross-compiler-version binary sharing outside the stable interface boundary.

## Roadmap

1. **Language completeness**: tuple-free surfaces are intentional; add
   associated constants, trait default methods (optional), richer const eval,
   `match` on references, and `?`-free error combinators.
2. **Backend**: replace stackful async with state machines; add bitcode/LTO;
   add drop glue; improve vtable deduplication.
3. **Build**: function-granular object splitting, remote worker loop, semver
   registry, lockfiles, signed artifacts, Windows.
4. **Tooling**: LSP diagnostics/completion/definition, formatter, docs,
   coverage of @test functions.
5. **Verification**: expanded conformance matrix, cross-version interface
   fixtures, long-running concurrency stress.
