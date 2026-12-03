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

Expected native evidence:

```text
windows native smoke: all green
```

with `evidence.json` recording tool versions, `saq test .` output, the targeted
smoke case logs, and the `hello.exe` output.
