#!/usr/bin/env bash
set -euo pipefail
ulimit -c 0 || true
cd "$(dirname "$0")/.."
export SAQ_CACHE_DIR="$PWD/.saq/cache"

echo "== build =="
cargo build --workspace

echo "== workspace tests =="
cargo test --workspace -- --test-threads=1

echo "== conformance programs =="
cargo run -q -p saq-cli -- test .

echo "== multi-module project =="
cargo run -q -p saq-cli -- build examples/project
examples/project/project-demo

echo "== single-file example =="
cargo run -q -p saq-cli -- build examples/hello.saq -o /tmp/saq-hello
/tmp/saq-hello

echo "== ABI metadata =="
cargo run -q -p saq-cli -- abi examples/project > /tmp/saq-interfaces.json
head -c 200 /tmp/saq-interfaces.json
echo

echo "check: all green"
