# Windows native evidence

GitHub Actions run: https://github.com/RSI-Labs/saq/actions/runs/47028609413

- Runner: `windows-latest` (Microsoft Windows 10.0.26100)
- Compiler: clang 20.1.8 / clang-cl 20.1.8 with MSVC developer environment
- `cargo test --workspace --release -- --test-threads=1`: `216 passed, 0 failed, 1 ignored`
- `saq test .`: `62 passed, 0 failed (62 total)`
- Runtime smoke filters: `ffi`, `async_chain`, `gc_tracing`, `gc_parallel`,
  `drop_glue`, `async_drop` all passed
- `examples/hello.saq`: `hello, saq`

The artifact uploaded by the workflow is named `windows-native-evidence`.
