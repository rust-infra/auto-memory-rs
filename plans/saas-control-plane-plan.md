# SaaS Control Plane — Execution Plan

- **Status:** proposed (2026-12-28)
- **Decision:** Auto Memory note
  `1m/decision-saas-control-plane-stays-separate-while-the-core-stays-agpl`
  (`tact/decisions/Decision - SaaS control plane stays separate while the core stays AGPL.md`)
- **Related:** [`docs/licensing.md`](../docs/licensing.md) §3, §6;
  [`docs/release-checklist.md`](../docs/release-checklist.md)
- **Slice rule:** every slice lands runnable and tested. For the new control-plane repo the
  gates are `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`. The core stays on `./scripts/check-rust.sh` and keeps its golden corpus.

## 0. Shape

One tenant is one workspace: one vault directory, one SQLite index, one project, one
backend process. The control plane is a *new* service in its own repository
(`auto-memory-cloud`, binary `amc`) that owns the tenant registry, the API keys, the
supervisor and the public MCP edge. It never links the core crate: it only runs the
`auto-memory` binary (or its container image) and speaks MCP over HTTP to it.

```text
MCP client (Claude / Codex / Cursor / any MCP client)
   │  POST|GET|DELETE /mcp   Authorization: Bearer <tenant api key>
   ▼
auto-memory-cloud  (new repo, separate licence — may stay closed)
   ├─ edge        POST|GET|DELETE /mcp → authenticate key → pick tenant → stream-proxy
   ├─ registry    control DB (SQLite, WAL): tenants, api_keys, instances, usage_events
   ├─ supervisor  Runtime driver: process (dev/test) or docker (prod), lazy start,
   │              idle stop, rescan (restart), reconcile on boot
   ├─ admin API   /admin/* behind the admin token (loopback/VPN), `amc` CLI wraps it
   └─ ops         backups (vault tar), metering, healthz/readyz
        │  per-instance token, backend only on loopback/bridge network
        ▼
tenant backend: auto-memory mcp --http --project <slug> --vault <tenant>/vault
                --index <tenant>/index/memory.db --auth-token-file <tenant>/.instance-token
                --model-cache <shared model cache> [--read-only]
   (AGPL core, unchanged; source published)
```

Tenant data on the host: `<root>/<tenant-uuid>/{vault,index,.instance-token}` (mode 0700).
The tenant UUID is server-generated; no client-supplied string ever becomes a path.

### Boundary rules (non-negotiable, checked in CI)

1. `auto-memory-cloud` has no `auto_memory` dependency (no path, git or version dependency),
   does not copy files from `src/`, and does not re-derive core contracts (tool names, error
   strings, schema formats). CI runs a script that fails on a dependency in
   `cargo tree` or on a copied `src/` tree.
2. The control plane never opens a tenant's `memory.db` directly. Everything that reads or
   writes a vault goes through the tenant backend's MCP HTTP endpoint; the control plane
   only manages the vault directory as an opaque tree (mkdir, tar for backup, move, delete).
3. Core changes are allowed only when additive and compatibility-preserving. **Slice 0–4
   need none**: `--project` sets `constrained=true`, `--auth-token-file` supplies the
   per-instance bearer token, `--read-only` hides mutating tools, `--model-cache`/`--no-embeddings`
   control the runtime, and startup already runs `ensure_project` (upsert project row +
   reconcile). Optional later additive core items are listed in §5.
4. Every tenant backend runs with `--project <slug>` (`constrained=true`), so
   `create_memory_project`, `delete_project` and `list_memory_projects` are refused and the
   vault is the only scope.
5. A tenant backend listens only on loopback or a private Docker bridge, never on a public
   interface. The control plane is the only client.
6. The hosted service must offer the corresponding source of the exact core build it runs
   (including any local modifications), and ship `LICENSE` + copyright notice — AGPL §13,
   see `docs/licensing.md` §5. The control-plane source itself need not be published.

## 1. Slices

### Slice 0 — Skeleton and boundary check

1. New repository/crate `auto-memory-cloud` (Rust, edition 2024, `axum` + `tokio` +
   `rusqlite` or `sqlx` — pick one and record it), binary `amc`.
2. `README.md` states the boundary rules above and the AGPL §13 obligation of a hosted
   deployment.
3. A boundary check script (run in CI and locally): fails if `cargo tree` lists
   `auto-memory`, or if any tracked file is a copy of the core's `src/`.
4. Config from flags/env: `--data-root`, `--listen`, `--admin-listen` (default loopback),
   `--admin-token-file`, `--core-bin`, `--runtime process|docker`, `--image`, `--idle-ttl`.

**Done when** `cargo test` runs with a smoke test and the boundary check fails on a planted
violation.

### Slice 1 — Registry and admin surface

1. Control DB (its own SQLite file under `--data-root`, WAL, `schema_version` table):
   - `tenants(id TEXT PK uuid, slug TEXT UNIQUE, name, status, created_at, suspended_at)`
   - `api_keys(id TEXT PK, tenant_id, prefix TEXT UNIQUE, hash BLOB, scope TEXT,
     created_at, revoked_at)`
   - `instances(tenant_id, kind, handle, port, state, updated_at)` — `kind` is
     `write|readonly` so slice 5 can add a second instance per tenant.
   - `usage_events(id INTEGER PK AUTOINCREMENT, tenant_id, key_id, method, status, ts,
     bytes_in, bytes_out)`
2. Tenant API key format `amk_<8-char prefix>_<base64url 32 random bytes>`. Store only the
   prefix and the SHA-256 digest; compare digests in constant time; return the plaintext
   once at creation. A lookup by prefix that misses, or a digest mismatch, both produce the
   same 401.
3. Admin authentication: one admin token (`--admin-token-file`), compared in constant time,
   required on `/admin/*`. Admin listener binds loopback by default; `--admin-listen`
   widens it explicitly.
4. Admin API (JSON):
   - `POST /admin/tenants` `{slug?, name?}` → creates row, allocates dirs, starts backend
     (slice 2), returns tenant + initial key (one-time plaintext).
   - `GET /admin/tenants`, `GET /admin/tenants/:id`
   - `POST /admin/tenants/:id/suspend`, `POST /admin/tenants/:id/resume`
   - `DELETE /admin/tenants/:id` (soft-delete row, stop backend; directory removal is an
     explicit `?purge=true`)
   - `POST /admin/tenants/:id/keys` `{scope}`, `DELETE /admin/keys/:id`
   - `POST /admin/tenants/:id/rescan` — stop the backend and start it again; startup runs
     `ensure_project` → `reconcile`, which picks up files changed outside MCP in slice 0–4.
5. Minimal `amc` CLI that calls the admin API (`amc tenant create|list|show|suspend|resume|delete`,
   `amc key create|revoke`, `amc rescan`). It holds no DB access of its own.

**Done when** the DB holds no plaintext tenant keys; a revoked key is refused on the next
request; admin routes reject requests without the admin token.

### Slice 2 — Process runtime and tenant provisioning

1. `Runtime` trait: `start(spec) -> Handle`, `stop(handle)`, `health(handle)`. Process driver
   spawns the configured `auto-memory` binary:
   `mcp --http --host 127.0.0.1 --port <p> --vault <dir>/vault --index <dir>/index/memory.db
   --project <slug> --auth-token-file <dir>/.instance-token [--no-embeddings] [--model-cache <dir>]`.
2. Per-tenant instance token: 32 random bytes in `<tenant-dir>/.instance-token` (0600), read
   by the proxy on demand; only its SHA-256 goes in the registry if an audit record is needed.
3. Port allocation: bind `127.0.0.1:0`, keep the port, close, start, retry on collision.
4. Readiness probe: `POST /mcp` `initialize` JSON-RPC with the instance token until HTTP 200
   or timeout (default 30 s). This pays one reconcile for a large vault, so the timeout is
   configurable.
5. Lifecycle: create → mkdirs + token file → start → ready → `state=running`; suspend/delete →
   SIGTERM, wait, SIGKILL. On control-plane boot, for each active tenant either adopt a
   healthy backend (process alive + ready) or start it fresh.
6. Tests (integration, real binary via `AUTO_MEMORY_BIN`, falling back to the sibling
   checkout's `target/debug/auto-memory`): create tenant starts a healthy backend and creates
   the dirs; delete stops the child; boot reconcile restarts a dead child; readiness timeout
   surfaces as a failed create, not a hung request.

**Done when** `amc tenant create` yields a running backend that answers MCP `initialize`
on its loopback port and `amc tenant delete` leaves no process behind.

### Slice 3 — MCP edge proxy

1. Public listener: `POST|GET|DELETE /mcp` (the three methods Streamable HTTP uses).
   `GET`/`DELETE` carry `Mcp-Session-Id` and no body; forward them too.
2. Authentication: parse `Authorization: Bearer amk_…` → key/tenant; missing or unknown key
   → 401 with `WWW-Authenticate: Bearer`; suspended tenant → 403; revoked key → 401.
3. Forward to the tenant backend's `/mcp`: pass method, `Accept`, `Content-Type`,
   `Mcp-Session-Id`, `Mcp-Protocol-Version`; replace `Authorization` with the per-instance
   token; stream request and response bodies **without buffering** so SSE responses work
   (`hyper`/`reqwest` streaming body). Carry back `Mcp-Session-Id`, `Content-Type`, status.
4. If the backend is stopped (idle) → start it, wait for ready, then forward. A backend
   restart invalidates `Mcp-Session-Id`; pass the backend's 404/400 through so the client
   re-initializes instead of the proxy caching session state.
5. Limits: request body cap (default 16 MiB, configurable), per-key and per-IP in-flight
   cap; exceed → 413/429. Idle `GET` streams count as in-flight (no idle stop while open).
6. Metering: one `usage_events` row per request after completion (status, bytes; bytes are
   best-effort from content-length / counted stream).
7. Tests (real core binary, `--no-embeddings`):
   - full session through the proxy: `initialize`, `tools/list`, `write_note`,
     `search_notes`, `delete_note`;
   - **isolation:** tenant A writes a note, tenant B's `search_notes`/`list_directory` never
     see it, and B's vault contains no A file;
   - tenant key revoked mid-session → 401; suspended → 403; missing token → 401;
   - `constrained=true` is enforced: `create_memory_project` through the proxy returns the
     constrained refusal, not a new project;
   - SSE response is not buffered: response arrives with `text/event-stream` before the
     backend finishes (streamed `build_context`/search or a direct SSE probe);
   - control plane restart → an existing tenant still works after re-authentication.

**Done when** the end-to-end MCP session works through the control plane and the isolation
tests pass.

### Slice 4 — Docker runtime driver (production shape)

1. Container spec: image `ghcr.io/rust-infra/auto-memory-rs:<tag>` (configurable), labels
   `amc.tenant=<uuid>`, `amc.kind=write`, mounts `<tenant-dir>/vault:/vault`,
   `<tenant-dir>/index:/index`, `<tenant-dir>/.instance-token:/run/amc/token:ro`; read-only
   root filesystem with tmpfs `/tmp`; `--memory`, `--cpus`, `--pids-limit` set; no published
   port (control plane reaches the container IP on a dedicated bridge network) or a
   loopback-published port if the engine runs on the same host.
2. Boot reconcile adopts containers by label whose health probe passes; removes labelled
   containers it does not know.
3. Idle stop: a background ticker stops backends with zero in-flight requests for `--idle-ttl`;
   the next request starts them through slice 3's lazy start. `--idle-ttl 0` disables.
4. `amc`/deployment docs: one compose example (control plane behind Caddy/Traefik for TLS,
   volume root on the host, Docker socket or a restricted socket proxy).
5. Tests gated on `AMC_DOCKER_TESTS=1` (CI job with Docker): create tenant → container
   running, only tenant dirs mounted, restart control plane → adopted, idle TTL → stopped,
   request → restarted.

**Done when** the container driver passes its gated suite and the compose example serves a
real MCP session.

### Slice 5 — Scoped keys, quotas, and lifecycle polish

1. Read-only keys: `scope=read` routes to a per-tenant read-only backend
   (`--read-only`), started on demand, sharing the vault/index. The core hides and refuses
   mutating tools, so the control plane duplicates no tool list. Rejected alternative:
   filtering tool names in the proxy.
2. Quota: each tenant has a monthly/daily request allowance; over → 429 with `Retry-After`;
   usage read from `usage_events`. Billing integration is out of scope.
3. Suspend/resume: suspend stops the backend, refuses edge requests (403), keeps data;
   resume restarts it. Delete with purge runs backup first (slice 6) unless `?force=true`.
4. Tests: read-only key gets `tools/list` without mutating tools and a `write_note` call
   refused; quota exhaustion → 429; suspend/resume round-trip.

### Slice 6 — Operations and release

1. Backups: `amc backup <tenant>` tars `vault/` only (the index is derived; restore runs
   `ensure_project` → reconcile on the next start). Scheduled snapshot job + retention count.
2. Observability: tracing spans carry `tenant_id`/`key_id`; `/healthz` (process up) and
   `/readyz` (control DB reachable) on a separate listener; admin audit log in the control
   DB (who did what, when).
3. Security checklist: admin API loopback/VPN; tenant backends unreachable from outside;
   tenant dirs 0700 owned by the service user; secrets not logged; rate limit per key and
   IP; request body cap; no tenant id from client input reaches a path.
4. Release: private GHCR image for the control plane is fine (its source need not be public);
   publish core source/`LICENSE` for the hosted core per AGPL §13; a smoke script that
   provisions a tenant, runs a scripted MCP session, backs up, restores, and deletes.
5. Load smoke: N tenants × concurrent `search_notes`; record memory per backend with the
   bundled model; decide whether the single-process multi-tenant mode (§5) is needed.

## 2. Out of scope for this plan

- Web UI, signup and billing provider integration; OAuth/OIDC for MCP (v1 is bearer keys).
- Team/member roles per workspace — v1 models a tenant as one workspace with N keys.
- Multiple projects per tenant (the control plane schema leaves room; the backend stays
  constrained to one project).
- External file sync / watcher on the HTTP path — in v1 a vault changes only through MCP;
  `rescan` (restart) is the way to pick up out-of-band edits. A watcher inside
  `auto-memory mcp --http` would be an additive core change with its own design.
- Multi-node control plane / Postgres — SQLite control DB is single-node until measured
  otherwise.
- Single-process multi-tenant serving inside the core (changing `HttpServer` to own a map of
  `Store`s). It is compatible with the same licence boundary (the core stays AGPL) and is
  the fallback if per-tenant backend memory becomes the bottleneck; it needs its own plan
  in this repo.
- Any relicensing, clean-room rewrite, or commercial-licence negotiation (§ earlier
  discussion, recorded in the decision note).

## 3. Risks and mitigations

- **AGPL boundary drift** — CI boundary check (slice 0); code review rule: never copy core
  logic, tool definitions or error strings into the control plane.
- **Streaming proxy buffering breaks Streamable HTTP SSE** — explicit non-buffering test in
  slice 3 and a real streaming client test.
- **Session affinity after backend restart** — no session state in the proxy; pass backend
  404/400 through; clients re-initialize.
- **Per-tenant model memory** — each backend loads ONNX Runtime + bge-small; idle stop
  (slice 4) and the slice 6 load measurement decide if single-process mode is needed.
- **Core path containment is lexical only** (`is_valid_project_directory` rejects `..`,
  absolute and `~`, but file operations are `vault.join(...)` without canonicalize). In
  production the container boundary is the containment; the process driver is for dev/tests
  only unless each tenant runs as its own OS user. Hardening the core is additive and tracked
  separately, not assumed here.
- **Startup cost on large vaults** — readiness runs a reconcile; the timeout is configurable
  and lazy start keeps that latency only on the first request after idle.
- **Core SQLite lock** — one backend serializes a tenant's tool calls behind its store
  mutex; expected for v1, habitat for the single-process/multi-tenant follow-up if needed.

## 4. Definition of done for v1 (slices 0–4)

From a clean `--data-root`:

1. `amc tenant create alice` starts a backend and prints Alice's key once.
2. An MCP client pointing at `http://<control>/mcp` with Alice's key completes `initialize`,
   `tools/list`, `write_note`, `search_notes`.
3. A second tenant Bob sees none of Alice's notes or files.
4. Revoking a key or suspending a tenant takes effect on the next request.
5. Restarting the control plane leaves every active tenant working; a deleted tenant's
   process and container are gone.
6. The deployment example runs the control plane behind TLS termination with tenant
   backends unreachable from outside and the AGPL source notice in place.
