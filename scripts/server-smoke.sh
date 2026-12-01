#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$(mktemp -d)"
PORT=17879
cargo build -q -p saq-cli
./target/debug/saq server --bind "127.0.0.1:$PORT" --root "$ROOT/global" >"$ROOT/server.log" 2>&1 &
SERVER=$!
trap 'kill $SERVER 2>/dev/null || true; rm -rf "$ROOT"' EXIT
sleep 1
rm -rf examples/project/.saq "$ROOT/cache1" "$ROOT/cache2"
SAQ_CACHE_DIR="$ROOT/cache1" ./target/debug/saq build examples/project --server "http://127.0.0.1:$PORT"
SAQ_CACHE_DIR="$ROOT/cache2" ./target/debug/saq build examples/project --server "http://127.0.0.1:$PORT"
examples/project/project-demo
echo "server smoke: all green"
