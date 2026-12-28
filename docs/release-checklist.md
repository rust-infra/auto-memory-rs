# Release Checklist

What has to be true before tagging a release of the local core. Every item is meant to be run,
not reasoned about; the compatibility evidence lives in `tests/golden/` and is summarized per
phase in `reference.md`.

## 1. Quality gates

The same gates run in CI on every push and pull request
(`.github/workflows/ci.yml`), so a red gate should never reach a tag:

```bash
cargo fmt --all -- --check
cargo check --offline --all-targets
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
cargo doc --offline --no-deps
sh scripts/check-dsh-plugin.sh
sh scripts/check-claude-plugin.sh
```

All Rust gates must be clean, and `cargo test` must report no failures. Plugin gates need the relevant host CLI installed; the Claude package check runs `claude plugin validate --strict` and detects drift in shared skills.

The DSH check covers the bundle in `dsh-plugin/`, which cargo never sees. It
checks that the packaged `skills/` and `schemas/` still match `plugins/deepseek`
(fix drift with `sh scripts/sync-dsh-plugin.sh`), that `package.json` still
declares `dsh.bundle.patch` with a complete `files[]`, and that every row the
bundle contributes is under `- insert:` — a bare `- id:` row is rejected at load
with `entry "…" not found`. CI additionally runs `dsh-bundle`, which packs the
tarball, installs it into a throwaway profile with the published DSH CLI, and
resolves the skill root the way the Loader does. The Claude package gate validates
`.claude-plugin/marketplace.json` and `plugins/claude/.claude-plugin/plugin.json`
with the installed `claude` CLI and checks shared-skill drift. Ignored tests are
only the opt-in benchmarks (`tests/benchmarks.rs`); any other `#[ignore]` needs
written justification in `reference.md` or the test itself.

## 1b. Shipping

`./scripts/install.sh` is the user-facing install path and is worth running with `--dry-run`
against a real release before announcing it. Pushing the tag runs
`.github/workflows/release.yml`, which builds six targets, writes `SHA256SUMS`, and attaches
the archives to the release:

| Target | Runner |
|---|---|
| `x86_64-unknown-linux-gnu` | `ubuntu-latest` |
| `x86_64-unknown-linux-musl` | `ubuntu-latest` |
| `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` |
| `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` |
| `aarch64-apple-darwin` | `macos-latest` |
| `x86_64-pc-windows-msvc` | `windows-latest` |

The musl archives are statically linked and so carry no glibc floor; the gnu ones need a host
glibc at least as new as the runner's (Ubuntu 24.04 → 2.39). `scripts/install.sh` still maps
Linux to `unknown-linux-gnu`, so musl is the manual download for now.

**Semantic search does not work on the musl artifacts.** ONNX Runtime is published only as a
glibc-linked `.so`, and a static musl binary cannot `dlopen` it (measured against 1.29.0:
`failed to load from …: dlopen failed`); `--vector` and `--hybrid` are therefore unavailable
there, while text search, context, schema and the MCP server are not affected. `doctor` reports
`onnx_runtime: ok` on such a host because the search path only locates the file — it does not
try to load it — so do not read that check as "semantic search works".

ONNX Runtime is not bundled (the crate builds with `ort`'s `load-dynamic`), which is what makes
the archives portable; `auto-memory doctor` tells a user whether semantic search is available.
sqlite-vec **is** statically linked into the binary, so `vec0` storage needs no separate
extension file or `load_extension` path; the 384-dim vector table is created by migrations.

## 1c. Container image

The same tag also publishes `ghcr.io/rust-infra/auto-memory-rs` from
`.github/workflows/container.yml`: `linux/amd64` and `linux/arm64`, each built on a runner of
that architecture and joined into one manifest by the `merge` job (which is what attaches the
`vX.Y.Z` and `latest` tags). Unlike the archives, the image **does** bundle semantic search, so
there is nothing to install and nothing to download at run time:

```bash
docker run --rm -p 8765:8765 \
    -v ~/vault:/vault -v auto-memory-index:/index \
    ghcr.io/rust-infra/auto-memory-rs:latest
```

- `Dockerfile` — `rust:bookworm` builds the binary; a `python:3.13-slim` stage extracts
  `libonnxruntime.so` (1.29.0) and downloads the
  `qdrant/bge-small-en-v1.5-onnx-q` snapshot in the huggingface-hub cache layout;
  `debian:bookworm-slim` carries all three. Nothing is fetched at run time.
- The bundled ONNX Runtime is the same 1.29.0 the reference captures were produced with, so
  container scores and golden scores share one runtime version. (1.30.0 was also measured to
  pass the embedding, reranker, and MCP semantic compatibility tests, but scores drift slightly
  across releases — the image deliberately pins the capture version instead.)
- Defaults: streamable HTTP on `0.0.0.0:8765` (`/mcp`), vault `/vault`, index
  `/index/memory.db`. Override the command for stdio (`docker run -i --rm … mcp --vault …`) or
  add `--read-only` to serve without writing back.
- `--model-cache` in that default command is load-bearing, not decoration: `mcp` only builds the
  embedding provider when `--model-cache`, `--onnx-runtime` or `--embedding-fixture` is passed,
  so `AUTO_MEMORY_MODEL_CACHE` alone would leave semantic search reporting itself unavailable.
- The workflow's smoke test asserts `doctor --json` reports `onnx_runtime` and `model_cache` as
  `ok`, then runs `reindex --embeddings` against a one-note vault — per architecture, against the
  pushed digest, before the tags exist. That second step proves the bundled 1.29.0 runtime can
  initialise the embedding session, not just that the files are present. The reranker model is not
  bundled (only needed for `--reranker`).
- Both halves are fetched at build time over the network (PyPI and huggingface.co), so a local
  build needs a route to them: behind a proxy,
  `docker build --network=host --build-arg HTTPS_PROXY=… --build-arg HTTP_PROXY=… .` — BuildKit
  passes the proxy build args to `RUN` without an `ARG` declaration.

## 2. Compatibility evidence

- The golden corpus is current: `python3 tools/export_reference.py --keep-workdir` regenerates
  `tests/golden/` (needs escalation; it writes only to `/tmp` and the repo). **Regeneration is not
  byte-identical**, and the drift is expected rather than suspicious:
  - the reference assigns row ids while indexing concurrently, so ordering that falls back to id
    order changes between runs — the no-text-query search goldens, `index/graph-rows.json`,
    `index/search-index.json`, and the `context/**` files (which is also why the traversal is
    replayed against the reference's own ids);
  - semantic scores move by up to ~1.2e-4 (ONNX Runtime batching/threading), which is why the
    vector/hybrid comparisons use a 5e-4 envelope while ranking and `matched_chunk` stay exact;
  - `manifest.json` / `reference-env.json` carry timestamps, durations, and hashes.
  Review the diff for changes *outside* those categories before accepting a regeneration.
- **File mtimes are restored, not inherited.** `entity.updated_at` falls back to the file
  mtime, so `list_directory`'s timestamp column and `updated_desc` ordering, and
  `recent_activity`'s recency list, encode the mtimes of the tree the capture ran against.
  Git stores no mtimes, so `tests/common::copy_fixture_vault` puts the captured values back
  from `tests/golden/index/graph-rows.json` before a session starts. A golden that renders a
  date or a recency order therefore reproduces on a fresh clone.
- **Wall-clock windows are anchored to the corpus, not to today.** `context_golden`s
  traversal replay and `mcp_golden`'s `1d` recency case compute their `since`/shift from
  timestamps recorded in the corpus; deriving them from the machine clock would make those
  assertions expire a few days after each capture.
- The MCP captures are current: `tools/dump_reference_mcp.py`, `tools/dump_reference_schema_mcp.py`,
  and `tools/dump_reference_chatgpt_mcp.py` reproduce their committed `tests/golden/mcp/*.json`.
- Pinned suites are green: parser (16 fixtures), storage projection, incremental/full convergence,
  FTS result order and membership (exact) with bm25 compared as the invariant that survives the
  `cjk_grams` rescale (non-decreasing, matched rows negative), chunking (heading and size budget,
  plus the `embeddings-0.24.json` capture that pins the entity-body vectors), vector/hybrid
  ranking (1e-4, or derived from that capture), `build_context` + traversal, note mutation, MCP
  surfaces, schema reports, and the ChatGPT adapters.
- Every deliberate divergence is listed in `specs/mcp-spec.md` §1c or `docs/usage.md` §8, and each
  one is pinned by a test rather than left implicit.
- Robustness suites are in place: `tests/hardening.rs` (path containment, malformed UTF-8,
  write/parse round trip), `tests/properties.rs` (parser, permalink, and traversal invariants over
  generated inputs), and `tests/storage_migration.rs` (schema creation, version repair, idempotent
  migration).

## 3. Offline smoke

```bash
python3 tools/smoke.py
```

It builds with `--offline`, indexes a throwaway vault, exercises `status`/`search`/`context`/
`schema`, drives the MCP server over stdio, deletes the index, rebuilds, and proves the vault
bytes are untouched. It must print `SMOKE OK` on a machine with no network access.

## 4. Performance smoke

```bash
cargo test --offline --test benchmarks -- --ignored --nocapture
```

Baseline on the development machine (debug build, 400-note generated vault): full rebuild ~450
docs/s, checksum-only reconcile of 400 notes ~54 ms, text search median ~0.6 ms / p95 ~3.4 ms,
chunking ~78k rows/s. These are smoke numbers, not a contract — a drastic change means something
structural happened.

## 5. Compatibility inputs that live outside the repo

- Reference interpreter and CLI: the reference implementation (0.23.2) (`~/.local/share/uv/tools/basic-memory`),
  recorded in `tests/golden/reference-env.json`.
- Embedding model cache: `BAAI/bge-small-en-v1.5` under
  `~/.config/basic-memory/fastembed_cache`, plus the ONNX Runtime shared library. Only the vector
  and hybrid suites need these; text search, context, schema, and MCP do not.
- Reranker model cache: `jinaai/jina-reranker-v1-tiny-en` in the same directory, needed by
  `tests/rerank_golden.rs::onnx_reranker_reproduces_the_reference_scores` (it skips without it;
  point `AUTO_MEMORY_MODEL_CACHE` at a cache that has both models to run it).

## 6. Known parked work

Nothing from the execution plan's phases is outstanding. What remains is out of scope, an
accepted internal difference, or a known gap — each is recorded in the execution plan's
`## 0. Progress` and, for behavior, in `docs/alignment-0.24.md`:

- **Write-time vector refresh (known gap)** — the reference embeds a note automatically after
  an accepted write, a watched file edit, or a plain `bm reindex`; this port writes vectors only
  from `reindex --embeddings`. Until that changes, a newly written note is absent from vector
  and hybrid search until the command runs. See `alignment-0.24.md` §3.
- **Other confirmed 0.24.1 gaps** — `docs/parity-audit-2026-11-29.md` records the source-level
  audit: non-Markdown indexing (H1) was deferred, then implemented 2026-12-14; scans historically
  ignored `.bmignore`/`.gitignore`, `write_note` overwrite dropped existing frontmatter, permalink
  collisions surfaced as raw SQL errors, semantic/hybrid filtering under-fetched, and several
  MCP/POSIX/config surfaces are incomplete. Its remediation-status section lists what the current
  tree has already fixed (ignore rules, frontmatter merge, permalink suffixing, default search
  type, valid-time semantic filters, parse semantics, directory lock preflight, journal
  edit/move, status readiness, `embed: false`) and what remains. This list supersedes any
  "every reference tool is ported" wording.
- **MCP `list_workspaces`** — the CLI (`cloud`, `workspace`, `tool list-workspaces`) has the
  cloud surface, but the MCP tool inventory stays at the pinned 26 tools; exposing
  `list_workspaces` over MCP is a separate interface decision. Web UI, `ci`, and cloud
  routing of MCP tool calls remain out of scope.
- **`update`** — self-update of the Python distribution has no meaning for this Rust binary.

### 6a. CLI surface against the reference

The compatibility contract is pinned to the **MCP tool surface** and to observable
search/parse/index behavior — the golden corpus — not to the reference's CLI verb list. The port
therefore implements the verbs its own workflows need, and the rest are deliberately absent. This
is the complete inventory, so "is it ported?" never has to be answered by diffing two `--help`
outputs.

| Reference verb | Port status | Note |
|---|---|---|
| `status` | yes | Reports readiness per stage (files, relations, embeddings) with a phase that tells a never-indexed project from an idle one, and `--json`/`--verbose`/`--wait`/`--local`. `--cloud` is refused because cloud routing is out of scope. |
| `cat`, `grep`, `ls`, `find`, `tail`, `man` | yes | The POSIX-style read verbs, sharing their logic with the MCP tools of the same names. `ls --tree` is this port's spelling of the reference's `bm tree`. |
| `recent` | port addition | CLI surface for MCP `recent_activity`: `--timeframe`, repeatable `--type`, `--depth`, `--page`, `--page-size`, and `--json` for the reference rows. |
| `prune` | yes | Removes index entries the current ignore rules exclude; `--dry-run` and `--yes`. |
| `project index` | yes | Reindexes one project (`--full` to rebuild). |
| `wiki` | yes | `status`, `validate`, `rebuild`. |
| `okf` | yes | `export`, `check`. |
| `import` | yes | `document` extracts CSV/text, PDFs through the bundled `pdf-inspector` engine in a bounded `__pdf-worker` child (per-page markers, OCR flags, extraction-identity provenance, and a page map on the run note), and Office opportunistically through `markitdown`/`pandoc`/`textutil`; a malformed PDF is an error, an unchanged identity is a no-op, a changed source/engine refreshes a pristine sidecar, and a missing Office converter produces the explicit "not extracted" sidecar. `document-enrich` applies bounded structured agent output to a raw PDF sidecar, emitting page-cited `sources`/footnotes and a `ready` or `needs_review` revision while preserving `derived_from`. `chatgpt`, `memory-json`, `claude conversations` and `claude projects` are ported. |
| `reindex` | yes | Same verb. The port adds `--vault`/`--index` and keeps `--full`/`--embeddings`. |
| `mcp` | yes | stdio, Streamable HTTP, and the legacy SSE transport (`--transport sse`: `GET /sse`, `POST /messages/`). |
| `project` | partial | Port: `add`, `list`, `remove`, `default`, `index`, `ls`, `info`, `move`, `set-cloud`, `set-local`. `add --cloud` is not ported (local add only). |
| `schema` | yes | `validate`, `infer`, `diff` — all three. |
| `hook` | yes | `session-start`, `pre-compact`, `stop`, `flush`, `status`, `install`, `remove`; SPEC-55 envelope/inbox WAL and Claude/Pi extractive checkpoints included. `install`/`remove` wire the user-level Claude and Codex configs; see `docs/hooks.md` §8. |
| `doctor` | different | Same name, different check. The port reports what is usable on this machine (index, model cache, ONNX Runtime); the reference checks file↔database consistency. |
| `inspect` | different | `chunks` and `query` are ported with reference-shaped JSON. Local freshness evidence is the stored fingerprint/readiness view rather than the reference's full file-lineage detail. |
| `orphans` | yes | Entities with no incoming or outgoing relation, as JSON (`GraphNode` fields) or text. |
| `format` | different | Runs `formatter_command` and per-extension `formatters.<ext>` commands over `.md`/`.json`/`.canvas`; supports `{file}`, extension skips and `--dry-run`. The reference's built-in Python `mdformat` fallback is not bundled; configure `formatters.md`/`formatter_command` to an installed formatter. |
| `reset` | different | Clears every derived row while keeping project registrations (the reference re-reads projects from `config.json`), then recreates the schema. `--reindex` rebuilds every project; `--yes` skips confirmation. |
| `config` | different | Same name, different file. `show`/`set`/`unset` manage this port's own `~/.config/auto-memory/config.json`: routing keys, `formatter_command`, `formatters.<ext>`, and the cloud keys (`cloud_host`, `cloud_api_key`, `default_workspace`, …). The reference's `config.json` behavior knobs are still pinned to their defaults. |
| `tool` | yes | The reference's named wrappers (`write-note`, `read-note`, `delete-note`, `edit-note`, `build-context`, `recent-activity`, `search-notes`, `list-projects`, `list-workspaces`, `schema-*`) plus `tool list`/`tool call` for any MCP tool. `list-workspaces` queries the cloud workspaces (falling back to the `personal` workspace). |
| `man` | yes | `auto-memory man [topic]`/`--list` prints the packaged manual; `man install [--dir DIR]` writes `man1/auto-memory.1` and one `man3/auto-memory-<topic>.3` per tool page, then warns when the root is absent from `manpath`. |
| `update` | n/a | Self-update of the Python distribution; meaningless for a Rust binary. |
| `cloud` | yes | Ported 2026-12-28: `login`, `logout`, `status`, `setup`, `promo`, `api-key`, `workspace`, `snapshot`, `restore`, `share`, `upload`, `pull`, `push`, `prune`, `check`, `sync`, `bisync`, `bisync-reset`, `sync-setup`. Talks to the same cloud endpoints; WebDAV and rclone transports are implemented. |
| `workspace` | yes | Redirect stub to `cloud workspace`, matching the reference. |
| `ci` | no — out of scope | Not part of the local core. |

Port-only verbs, with no reference counterpart: `parse` (dump the parse layer), `watch` (the OS
watcher — the reference watches inside its server process), and `context` / `search` (native CLI
spellings of the `build_context` and `search_notes` MCP tools, which the reference reaches only
through `bm tool`).
