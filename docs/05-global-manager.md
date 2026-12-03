# 05 — Global build manager

The manager is a zero-dependency Rust HTTP server backed by a JSON state file
and content-addressed artifact directory. It is intentionally operable from a
browser and from agents.

## Start

```bash
saq server --bind 127.0.0.1:7878 --root ~/.saq/global
# or
saq server --config ~/.saq/server.toml
```

`ServerConfig` fields:

| Field | Meaning |
|---|---|
| `bind` | listen address |
| `root` | artifact/state root |
| `cache_size_bytes` | GC high-water mark |
| `log_size` | maximum retained log entries |
| `default_optimization` | advertised default profile |
| `pin_enabled` | whether pins protect artifacts |
| `trash_enabled` | move evicted artifacts to trash vs delete |
| `lease_seconds` / `lease_grace_seconds` | client heartbeat lifetime |
| `max_concurrent_compiles` | action claim limit |

## HTTP API

### Clients

- `POST /v1/clients/register` → `{client, lease_seconds}`
- `POST /v1/clients/<id>/heartbeat`
- `DELETE /v1/clients/<id>` → releases dependencies and GCs
- `GET /v1/clients`
- `POST /v1/clients/<id>/dependencies` (dependency/checksum metadata)
- `DELETE /v1/clients/<id>/dependencies/<name>`

Clients have `mode` (`native`, `local_docker`, `remote`), repo path, host and
capabilities. Expired leases release references and pins owned by that client.
The build client reconciles its module references after each successful build:
dependencies that disappeared are removed with
`DELETE /v1/clients/<id>/dependencies/<name>`, allowing GC to trash the
artifact immediately instead of waiting for lease expiry.

### Artifacts and references

- `POST /v1/artifacts/lookup` → `{hit, size}`
- `PUT /v1/artifacts/<key>` (binary body; optional `X-Saq-Deps` header)
- `GET /v1/artifacts/<key>/data`
- `GET /v1/artifacts/<key>/metadata`
- `POST /v1/artifacts/<key>/deps`
- `POST /v1/artifacts/<key>/pin` `{client}`
- `POST /v1/artifacts/<key>/unpin` `{client}`
- `GET /v1/artifacts`, `GET /v1/references`
- `GET /v1/trash`, `POST /v1/trash/restore/<key>`

### Package registry

The same HTTP server can host source packages for the build system's registry
protocol:

- `POST /v1/packages` → publish `{name, version, bundle, signature}`;
- `GET /v1/packages` → list package names;
- `GET /v1/packages/<name>` → version index with checksum/signature;
- `GET /v1/packages/<name>/<version>` → deterministic JSON bundle bytes.

Bundles are stored under `<server-root>/packages/<name>/<version>.saqpkg`;
metadata is stored next to them as `<version>.json`. The server validates that
the bundle header matches the publish request and computes the BLAKE3 checksum.
Signature verification is a client policy (`[registry].public_key`); the server
stores the detached Ed25519 signature without needing the private key.
The package endpoints obey the same TLS/bearer-token policy as the rest of
`/v1/*`. Clients can publish with `saq publish` and configure ordered
`[registry].mirrors`; `GET /v1/discovery` advertises additional mirrors, and the
resolver health-ranks discovered/static sources for index/download and
still enforces the selected checksum/signature.

### Actions / workers

- `POST /v1/actions/claim` `{key, client}` → `{acquired}` (legacy single-flight)
- `POST /v1/actions/<key>/complete`
- `GET /v1/actions`
- `POST /v1/workers/register` `{id, capabilities, capacity}`
- `POST /v1/workers/<id>/heartbeat`
- `GET /v1/workers`

Workers execute the compile queue only for actions whose required capabilities
they advertise and whose resource cost fits their capacity. The scheduler
orders eligible actions by priority then submission time, tracks
`current_actions`, and requeues all actions owned by an expired worker lease.

All `/v1/*` endpoints require `Authorization: Bearer <auth_token>` when
`auth_token` is configured. TLS is enabled with `tls_cert`/`tls_key`; clients
trust a private CA through `--ca-cert`.

### Remote compile queue

- `POST /v1/compile/actions` `{client, action}` → queued/completed record
- `GET /v1/compile/actions` → queue snapshot
- `POST /v1/compile/actions/claim` `{worker}` → next action or null
- `GET /v1/compile/actions/<key>` → status (`queued/running/completed/failed`)
- `POST /v1/compile/actions/<key>/complete` `{worker, deps}`
- `POST /v1/compile/actions/<key>/fail` `{worker, error}`

Actions carry the full source-unit set and compiler options, so workers execute
without client filesystem access. A successful complete verifies the uploaded
artifact, clears the worker's lease, and inserts the artifact into the submitting
client's dependency set. Running actions whose worker lease expires are requeued
automatically on the next claim. The queue is capped by `max_concurrent_compiles`
and ordered by priority then submission time.

### Operations

- `GET /v1/status`
- `GET /v1/config`, `PUT /v1/config`
- `GET /v1/logs?limit=N`
- `POST /v1/gc` `{dry_run}`
- `GET /metrics` (Prometheus text)
- `GET /` dashboard

## Reference graph and GC

Roots are:

1. client dependency checksums/names;
2. pinned artifacts when `pin_enabled`;
3. all artifacts transitively reachable through `Artifact.deps`.

GC candidates are unreferenced artifacts or, when cache bytes exceed
`cache_size_bytes`, unreferenced/unprotected or lower-score artifacts. Score:

```text
hits * 100 + fetch_cost * 10 - age_seconds / 60
```

Eviction moves to `trash/` if enabled (restorable) or deletes. Pin ownership is
per client; removing a client removes its pins.

Cost-aware behavior is intentionally transparent in metadata: `hits`,
`last_access`, `fetch_cost`, `pinned_by`, `deps`. A future extension can add
rarity/network-fetch estimates without changing the HTTP shape.

## Dashboard

`GET /` serves a self-contained dashboard with status cards and live views of
clients, artifacts, trash, actions and logs. It supports GC (including dry run),
refresh, and (through the JSON API) pin/unpin, dependency edits, config changes.

## Security posture

- Key names are sanitized to prevent path traversal.
- The default bind is loopback.
- HTTPS (`tls_cert`/`tls_key`) and bearer-token auth (`auth_token`) are supported.
- Workers still compile untrusted source with clang; run them under OS-level
  sandboxing. Effect metadata is a contract, not a proof.
