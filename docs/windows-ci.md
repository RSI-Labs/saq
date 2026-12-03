# Windows native CI

`.github/workflows/windows-native.yml` runs the compiler on `windows-latest` with
the MSVC developer environment (`ilammy/msvc-dev-cmd`) and LLVM/clang, including
`clang-cl`. The workflow:

1. builds the workspace in release mode;
2. runs `cargo test --workspace --release -- --test-threads=1`;
3. runs the full native conformance suite with `saq test .`;
4. runs targeted runtime smoke cases (FFI, async, GC, parallel GC, drop glue);
5. builds and executes `examples/hello.saq`;
6. writes logs and `evidence.json` to `artifacts/windows` and uploads the
   `windows-native-evidence` workflow artifact (also on failure).

The local, non-Windows companion is `scripts/windows-cross-check.sh`: it emits
MSVC-target LLVM IR, compiles it to COFF, compiles the `_WIN32` runtime with
Zig's MinGW CRT, and links a PE32+ executable. It proves the runtime/port and
ABI link path, but cannot replace native Windows execution; the GitHub workflow
is the native execution path.

Verified run: https://github.com/RSI-Labs/saq/actions/runs/47028609413
(`windows-latest`, clang 20.1.8 with MSVC CRT).

```text
cargo test --workspace --release -- --test-threads=1  -> 216 passed, 0 failed, 1 ignored
saq test .                                             -> 62 passed, 0 failed
runtime smoke filters                                  -> all passed
examples/hello.saq                                     -> hello, saq
```

The run uploaded `windows-native-evidence`; a copy of the evidence JSON and
logs is kept in [`evidence/windows-native/`](../evidence/windows-native/README.md).
