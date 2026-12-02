#!/usr/bin/env bash
# Cross-compile the Windows runtime + a native Saq program into a PE executable.
# This exercises the _WIN32 runtime port and the MSVC-target ABI lowering without
# requiring a Windows host. Native execution requires a Windows CI runner.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! command -v zig >/dev/null 2>&1; then
    echo "windows cross-check: zig is required (https://ziglang.org)" >&2
    exit 1
fi
if ! command -v clang >/dev/null 2>&1; then
    echo "windows cross-check: clang is required" >&2
    exit 1
fi

cargo build -q -p saq-cli --offline

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

cp tests/cases/ffi.saq "$TMP/ffi.saq"
SAQ_CACHE_DIR="$TMP/cache" ./target/debug/saq build "$TMP/ffi.saq" \
    --emit-ir --target x86_64-pc-windows-msvc >/dev/null

clang -target x86_64-pc-windows-msvc -Wno-override-module -c \
    "$TMP/ffi.ll" -o "$TMP/ffi.obj"
cp crates/saq-codegen/src/runtime.c "$TMP/saq_runtime.c"
zig cc -target x86_64-windows-gnu -O2 -c "$TMP/saq_runtime.c" \
    -o "$TMP/saq_runtime.obj"
zig cc -target x86_64-windows-gnu "$TMP/ffi.obj" "$TMP/saq_runtime.obj" \
    -o "$TMP/ffi.exe"

if [ "$(od -An -tx1 -N2 "$TMP/ffi.exe" | tr -d ' \n')" != "4d5a" ]; then
    echo "windows cross-check: output is not a PE executable" >&2
    exit 1
fi

file "$TMP/ffi.exe"
echo "windows cross-check: PE executable linked"
