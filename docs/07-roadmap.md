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

### NLL-lite borrow checking

Loans expire after the last use of the carrying reference local. Branch joins
merge moves and loans; closures by reference tie loans to the closure variable.
This is conservative and predictable, and avoids unsound acceptance of obvious
aliasing cases.

### Hybrid generics

Module-local generic calls are monomorphized. Cross-module calls to the safe
dictionary subset use a stable erased entry (`void(ptr dict, ptr ret, ptr args...)`)
with size/align/trait-method entries, so callers do not depend on instantiation
layouts. Unsupported bodies keep the previous `linkonce_odr` monomorphization
fallback with deterministic symbols. This preserves language coverage while
providing a stable cross-module generic ABI.

### Registry, lockfile, signatures and vendor

Registry dependencies use semver resolution, a deterministic JSON bundle
protocol, BLAKE3 checksums, optional Ed25519 signatures, `saq.lock` pinning and
`saq vendor` trees. A registry bundle contains its own `saq.toml` plus sources;
the resolver recursively resolves transitive registry dependencies and picks one
version per package name. Vendored/package/bundle caches are checked before the
index, so lockfile reuse and offline builds avoid network access.

The remaining distribution work is a hosted registry, TLS/auth, mirror and
publishing policy, not the local resolution/download/vendor path.

## Explicitly deferred

- Richer await positions (nested expressions/multiple awaits per expression).
- Automatic drop glue, smart pointers and general GC.
- Tuples, classes, inheritance, operator overloading, implicit conversions,
  implicit imports (excluded by the draft).
- Trait inheritance, associated types, default methods, specialization.
- Full NLL region solver and Polonius-style reborrows.
- Remote worker execution loop, distributed scheduler, TLS/auth.
- LSP, formatter and doc generator (separate tooling).
- Windows/MSVC ABI conformance.
- Formal contract verification beyond constant folding/runtime checks.
- Cross-compiler-version binary sharing outside the stable interface boundary.

## Roadmap

1. **Language completeness**: tuple-free surfaces are intentional; add
   associated constants, trait default methods (optional), richer const eval,
   `match` on references, and `?`-free error combinators.
2. **Backend**: extend await lowering to nested expressions and multiple awaits;
   add bitcode/LTO;
   add drop glue; improve vtable deduplication.
3. **Build**: function-granular object splitting, remote worker loop, hosted
   registry/TLS/mirrors, Windows.
4. **Tooling**: LSP diagnostics/completion/definition, formatter, docs,
   coverage of @test functions.
5. **Verification**: expanded conformance matrix, cross-version interface
   fixtures, long-running concurrency stress.
