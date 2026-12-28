# Using `auto-memory-rs`

Local-first Rust knowledge base, behavior-compatible with the reference implementation's 0.24.1
local-first surface. The 0.23.2 golden corpus is kept as an independent oracle; what 0.24 changed
is recorded in [alignment-0.24.md](alignment-0.24.md). There is
no Web UI and no cloud sync: **Obsidian is the management interface**, the vault of markdown files
is the only durable state, and everything else (the SQLite index, the embeddings) is derived.

## 1. Install

Prebuilt binaries are attached to each release; the installer picks the asset for this
platform, verifies its SHA-256 against the release's `SHA256SUMS`, and drops the binary
into `~/.local/bin` (override with `--prefix` or `$PREFIX`):

```bash
./scripts/install.sh                    # latest release
./scripts/install.sh --version v1.0.3   # a specific tag
./scripts/install.sh --with-embeddings  # also ONNX Runtime, the model, and the vector index
./scripts/install.sh --dry-run          # say what it would do
```

The release archive is the binary alone: semantic search needs an ONNX Runtime and the
quantized model cache, which the binary discovers at run time. `--with-embeddings` installs
the runtime beside the binary (`<prefix>/lib`), downloads the model into
`~/.cache/auto-memory/models`, and runs `reindex --embeddings`. It needs Python 3.11+ with
`pip`, or `uv` (used to fetch a managed Python 3.12 when the system `python3` is older;
ONNX Runtime 1.29 publishes 3.11+ wheels only). When `huggingface.co` is unreachable the
script retries through `hf-mirror.com`; set `HF_ENDPOINT` to pin a different mirror (for
example `HF_ENDPOINT=https://hf-mirror.com`).

A public repository needs no credential. If the repository is private, set `GITHUB_TOKEN`
(or `GH_TOKEN`) to a token with `Contents: Read`; the script then resolves the asset through
the API, which is the only route that works for a private repository. Without a token it uses
the public path and reports the failure rather than guessing.

### Build from source

```bash
cargo build --release            # add --offline when the registry cache is warm
./target/release/auto-memory --version
```

To put the binary on `PATH` in one step:

```bash
cargo install --path .           # → ~/.cargo/bin/auto-memory
```

`--path .` is not optional: cargo no longer treats the working directory as an implicit source,
so a bare `cargo install --bin auto-memory` is rejected. The release build pulls `fastembed` /
`ort` / `tokenizers`, so the first one is slow — `cargo install --path . --debug` is much faster
if you only want a runnable binary, and `--root <dir>` installs elsewhere without touching
`~/.cargo/bin`.

Either way, the first thing to run afterwards is `auto-memory doctor`, which reports
whether the index, the embedding runtime, and the model cache are usable.

The embedding runtime (`search --vector` / `--hybrid`, `reindex --embeddings`) needs the fastembed
cache and the ONNX Runtime shared library; text search, context, schema, and the MCP server work
without either. See `plans/auto-memory-rs-execution-plan.md` Phase 8b for the model details.

## 2. The vault

Point `--vault` at any directory of markdown files — typically the folder Obsidian already opens.
Notes are ordinary markdown:

```markdown
---
title: Ada Lovelace
type: person
tags: [person, history]
---

# Ada Lovelace

- [fact] First programmer
- [role] Mathematician
- works_at [[organizations/analytical-engine]]

See also [[people/grace-hopper]].
```

`[category] content` lines become observations, `[[wikilinks]]` (and `relation_type [[target]]`
lines) become relations, and frontmatter is normalized the way the reference does.

## 3. Projects and the index

A *project* is a registered vault: a name, a permalink, and the vault path. The index (one
SQLite file) can hold several of them. The index lives **outside** the vault, so it never shows
up in Obsidian:

```bash
auto-memory project add oracle ~/vault --index ~/.local/share/auto-memory/memory.db
auto-memory project list           --index ~/.local/share/auto-memory/memory.db
auto-memory project ls --name oracle --index ~/.local/share/auto-memory/memory.db
auto-memory project info oracle --json --index ~/.local/share/auto-memory/memory.db
auto-memory project move oracle ~/new-vault --index ~/.local/share/auto-memory/memory.db
auto-memory project remove oracle  --index ~/.local/share/auto-memory/memory.db
```

`project add` registers the vault **and indexes it**, which is the same work `reindex` does;
`--no-index` registers without scanning, and `--permalink` decouples the generated-permalink
prefix from the display name. `project remove` deletes the project's derived rows and leaves the
markdown alone — the vault is the source of truth, and a lifecycle command should never delete
your notes.

`project ls --name <name> [path]` recursively lists the project's files with sizes and refuses a
path that escapes the vault. `project info <name> [--json]` reports entities, observations,
relations, unresolved relations and isolated entities; `--json` carries the same values under
`statistics`. `project list` prints a `default` column (`*` marks the configured default), and
its `--json` rows carry `is_default`. `project move <name> <new-path>` updates the configured path
only — it does not move files, matching the reference.

### Where `--index` and `--vault` come from

Every command resolves them through one chain, so a flag is only needed when it differs
from what is already on disk (`specs/config-discovery-spec.md`):

`--index`, highest precedence first:

1. `--index <path>`
2. `$AUTO_MEMORY_INDEX` (still honoured, but not the way to configure the tool)
3. the user config file, `~/.config/auto-memory/config.json`
4. the built-in default, `~/.local/share/auto-memory/memory.db`

```json
// ~/.config/auto-memory/config.json — keys are snake_case, like the rest of this file
{
  "index": "~/.local/share/auto-memory/memory.db",
  "default_project": "oracle"
}
```

`--vault` (on `reindex`, `watch`, `mcp`, and the `schema` verbs) falls back to the vault the
project was registered from, so a command that follows `project add` does not repeat it. That is
also safer than the flag: a typo used to point `mcp`/`watch` reconcile at the wrong directory and
prune the project's index rows. Either way the directory is checked before anything is scanned.

`default_project` is the fallback for a command that needs a project when nothing more specific
(like a plugin's `.tact/auto-memory.json`) names one; it is a **permalink**, like those mapping
files' `primaryProject`, not a display name.

An unusable config file is an error for the CLI and a warning for the hook: a broken file must
never break a session. `doctor` prints which step each value came from, which is the fastest way
to answer "why is it using *that* index".

```bash
auto-memory project add oracle ~/vault --index ~/.local/share/auto-memory/memory.db
# afterwards, neither --index nor --vault is needed:
auto-memory reindex --project oracle
auto-memory status  --project oracle
```

`reindex` is incremental (only changed files are rewritten); `--full` prunes stale rows and
rebuilds the whole project; `--embeddings` additionally refreshes the semantic chunks.

## 3b. `auto-memory doctor`

Run this first when something is missing, and after any install:

```bash
auto-memory doctor --index ~/.local/share/auto-memory/memory.db --vault ~/vault --project oracle
```

It reports the index, its schema version, the registered projects, the vault, the project's
counts, and the two pieces of semantic search that are deliberately *not* in the box — the ONNX
Runtime shared library and the fastembed model cache. Both are discovered at run time; `doctor`
prints the exact path it chose, or the list of locations it searched. Pass `--onnx-runtime PATH`
to test a specific shared library or a directory containing one, and `--model-cache DIR` to test
an explicit model cache. `--json` gives the same
report as `{ok, checks[{name, status, detail}]}`, and the exit code is non-zero when a check
*failed* — an index or vault that was named and is unusable, or a named project that is not
registered. Missing semantic search is a warning: text search, context, schema, and the MCP
server do not need it. The report also checks the Codex MCP registration in
`~/.codex/config.toml` (or `$CODEX_HOME/config.toml`). A missing registration or a
`command` that uses `auto-memory-rs` instead of the executable name `auto-memory` is a
warning with an actionable hint; this check never edits Codex configuration.
The `codex_hooks` check reads the plugin entry from `config.toml` (for example,
`[plugins."auto-memory-rs@auto-memory"] enabled = true`) to distinguish registered,
enabled, and disabled states, then verifies `hooks/hooks.json` in that plugin's installed
cache under `$CODEX_HOME/plugins/cache` (default `~/.codex/plugins/cache`). It also scans
user and current-project `hooks.json` / `config.toml` for direct hook configuration.
Marketplace source files under `.agents/plugins` only make a plugin discoverable; they do
not mean it is installed or enabled. Finding hook definitions does not prove that Codex has
trusted them. The Auto Memory package declares `SessionStart` for briefing and the
post-compaction checkpoint prompt, plus `PreCompact` (Codex ignores its stdout).

`claude_mcp` and `claude_hooks` report the same integration for Claude Code. They read
`enabledPlugins` / `pluginConfigs` from `~/.claude/settings.json` (or
`$CLAUDE_CONFIG_DIR/settings.json`) and the install records in
`~/.claude/plugins/installed_plugins.json`, then verify that the cached plugin manifest
declares an MCP server, that `hooks/hooks.json` defines `SessionStart` and `PreCompact`, and
that the configured binary and options are usable. Direct MCP entries in `~/.claude.json` or
a project `.mcp.json`, and direct hooks in `.claude/settings.json` /
`.claude/settings.local.json`, are detected too. A missing, disabled, or incomplete plugin is
a warning with an install/update/configure hint; `doctor` never edits Claude configuration.

To install the Codex plugin from this checkout, add the repository marketplace and install the
plugin from Codex's plugin browser:

```sh
codex plugin marketplace add /path/to/auto-memory-rs
```

Then run `/plugins` in Codex, choose the `auto-memory` marketplace, and install
`auto-memory-rs`. Codex copies the installed package into
`~/.codex/plugins/cache/auto-memory/auto-memory-rs/local/`; enable it for a project with:

```toml
[plugins."auto-memory-rs@auto-memory"]
enabled = true
```

Register the MCP server with `--project-dir .` so it follows the nearest
`.codex/auto-memory.json` from the Codex session cwd, matching the `SessionStart`
hook. An explicit `--project` still pins the server to one project.

## 4. Keep it current while Obsidian is open

```bash
auto-memory watch --vault ~/vault --index ~/.local/share/auto-memory/memory.db --project oracle
```

The watcher applies the reference ignore rules (dot-directories such as `.obsidian/` and
`.basic-memory/`, `node_modules`, plus `.bmignore`) and indexes both Markdown notes and
non-Markdown files as `note_type: file` entities. It waits out the 1000 ms debounce window, then
indexes. Because it pairs a delete event with the matching create event
into a *move*, renaming a note in Obsidian's file explorer keeps the note's identity and permalink
(and therefore keeps every other note's links to it working). An atomic save — a temp file
renamed over the note, which is how Obsidian writes — is a single update, not a delete plus a
create. Running `watch --once` applies one batch and exits, which is useful from a cron job or a
sync hook.

The daemon maintains the **markdown index only**. It reads `--vault`, `--index`, `--project`,
`--window-ms` and `--once`, and `--embeddings` exits with code 2 pointing at
`reindex --embeddings` rather than being accepted and ignored: vector refresh is a separate pass,
and a run that silently skipped it would look semantic when it was not.

## 5. Query

```bash
auto-memory search --index ~/.local/share/auto-memory/memory.db --project oracle "rust"
auto-memory context memory://notes/simple --index ~/.local/share/auto-memory/memory.db --project oracle
auto-memory recent --index ~/.local/share/auto-memory/memory.db --project oracle --timeframe 7d
auto-memory schema validate person --index ~/.local/share/auto-memory/memory.db --project oracle
```

`search` supports `--title`, `--permalink`, `--type`, `--tag`, `--category`, `--status`,
`--entity-type`, `--meta key=value`, `--after-date <window>`, and the vector legs `--vector` /
`--hybrid` / `--min-similarity`. A `--category` filter without `--entity-type` implicitly scopes
the search to observation rows, matching the reference.

`recent` is the CLI surface of MCP `recent_activity`: `--timeframe` (default `7d`), repeatable
`--type entity|relation|observation`, `--depth 1..5`, `--page`, `--page-size 1..100`, and
`--json` for the five-field rows. Without `--type` it lists entity rows, like the MCP tool.

### 5b. Import conversations and memory logs

```bash
auto-memory import chatgpt conversations.json --folder conversations --index "$INDEX" --project oracle
auto-memory import claude conversations conversations.json --folder conversations --index "$INDEX" --project oracle
auto-memory import claude projects projects.json --base-folder projects --index "$INDEX" --project oracle
auto-memory import memory-json memory.json --destination-folder people --index "$INDEX" --project oracle
```

`chatgpt` and `claude` write one `type: conversation` note per conversation as
`YYYYMMDD-<title>.md`, preserving the source timestamps and message roles. `memory-json` reads the
line-delimited entity/relation log and writes `[destination/]<entityType>/<name>.md`, turning
observations into `- [Note] ...` lines and relations into `- <type> [[target]]` lines. Imports go
through `NoteService`, so the new notes are indexed in the same run. `claude projects` writes each
project below `<base-folder>/<project>/`, with documents in `docs/` and an optional
`prompt-template.md`.

### 5c. Inspect, format, and call MCP tools

```bash
auto-memory orphans --index "$INDEX" --project oracle --json
auto-memory inspect chunks notes/simple.md --index "$INDEX" --project oracle --json
auto-memory inspect query rust --index "$INDEX" --project oracle --json
auto-memory tool list
auto-memory tool call search_notes --arguments '{"query":"rust","output_format":"json"}' \
    --index "$INDEX" --project oracle --json
auto-memory config set formatter_command "prettier --write {file}"
auto-memory config set formatters.md "mdformat {file}"
auto-memory format --index "$INDEX" --project oracle --dry-run
```

`orphans` returns entities with no incoming or outgoing relation. `inspect chunks` decomposes one
note into its entity/observation/relation search rows and stored vector chunks;
`inspect query` reports the retrieval stage and ranked rows for `text`, `vector`, or `hybrid`
mode (`--embedding-fixture`/`--model-cache`/`--onnx-runtime` select the semantic runtime).
`tool call` reaches the complete MCP tool surface with a JSON arguments object, so no wrapper has
to drift from the server. `format` runs the configured `formatter_command` over `.md`, `.json`,
and `.canvas` files; `--dry-run` lists them first.

`--after-date` accepts `1d`, `2 weeks ago`, `2026-09-01`, and friends. Search bounds go through the
reference's `dateparser` semantics, which are **not** the timeframe semantics the `context` and
`recent_activity` tools use: the value is read as naive local time and compared as UTC, so a
relative bound lands one UTC-offset *later* than you would expect from `context --timeframe`.

One deliberate difference from `bm tool search-notes`: there, `--title` and `--permalink` are
switches that reinterpret the positional query, while here they take the value inline
(`--title Alpha`, `--permalink 'projects/*'`). This port's flags mirror the MCP tool's parameter
names, where `title`/`permalink` are values. `context` walks the graph and prints
the reference's JSON, its `--plain` outline, or the MCP markdown (`--json`). `schema
validate|infer|diff` prints the same payloads as the reference's `bm tool schema-*` commands
(`--text` for the MCP text surface, `--strict` to exit non-zero on validation errors).

## 6. MCP clients

```bash
auto-memory mcp --vault ~/vault --index ~/.local/share/auto-memory/memory.db --project oracle
```

Newline-delimited JSON-RPC 2.0 on stdout, diagnostics on stderr. Example client configuration:

```json
{
  "mcpServers": {
    "basic-memory": {
      "command": "/path/to/auto-memory",
      "args": [
        "mcp",
        "--vault", "/home/me/vault",
        "--index", "/home/me/.local/share/auto-memory/memory.db",
        "--project", "oracle"
      ]
    }
  }
}
```

The same tools are served over the MCP **Streamable HTTP** transport:

```bash
auto-memory mcp --vault ~/vault --index ~/.local/share/auto-memory/memory.db --project oracle \
  --http --host 127.0.0.1 --port 8765 --path /mcp
```

`--host` defaults to `127.0.0.1`, `--port` to `8765`, `--path` to `/mcp`. The host defaults to
loopback because the endpoint is unauthenticated by default; pass `--host 0.0.0.0` to expose it,
and `--auth-token`/`--auth-token-file` to require a bearer token. The port
is deliberately not the reference CLI's `8000`, to avoid colliding with a running reference
server. The endpoint is the
specification's Streamable HTTP transport (JSON-RPC `POST`, `Mcp-Session-Id`, SSE responses),
served by the official `rmcp` SDK. `--read-only` hides and refuses the mutating tools on both
transports. Diagnostics go to stderr either way.

To serve HTTPS directly, pass a PEM certificate chain and its private key:

```bash
auto-memory mcp --vault ~/vault --index ~/.local/share/auto-memory/memory.db --project oracle \
  --http --host 0.0.0.0 --port 8765 --path /mcp \
  --tls-cert /etc/auto-memory/server.pem --tls-key /etc/auto-memory/server-key.pem
```

`--tls-cert` and `--tls-key` must be used together. The certificate file may contain the full
chain (leaf first), and the key may be PKCS#8, PKCS#1, or SEC1 PEM. TLS uses rustls with the
`ring` provider. Without the pair the transports keep serving plain HTTP, so a TLS-terminating
reverse proxy still works; pass `--allow-host`/`--allow-origin` for the proxy's `Host` and
`Origin` in that case. HTTPS encrypts the transport but does not authenticate clients: the
endpoint remains unauthenticated, so add authentication at the proxy (or keep it on loopback)
when exposing it.

To require a bearer token, pass it directly or put it in a file:

```bash
auto-memory mcp --http --host 0.0.0.0 --port 8765 --path /mcp \
  --auth-token-file /etc/auto-memory/mcp-token \
  --vault ~/vault --index ~/.local/share/auto-memory/memory.db --project oracle
```

Every request to the Streamable HTTP endpoint or the legacy SSE routes must carry
`Authorization: Bearer <token>`; a missing or wrong token returns `401 Unauthorized` with a
`WWW-Authenticate: Bearer` header. Both flags are available to the HTTP transports only.
Prefer `--auth-token-file` because `--auth-token` is visible in process listings; surrounding
whitespace and the trailing newline in the file are ignored. The token is read once at startup,
so rotation also needs a restart. Over plain HTTP the bearer token travels in cleartext, so pair
authentication with `--tls-cert`/`--tls-key` whenever the listener is not on loopback. Browser
`EventSource` clients cannot set the `Authorization` header; use a proxy or cookie-based
authentication for that case.

The legacy SSE transport is available for clients that still need it:

```bash
auto-memory mcp --transport sse --host 127.0.0.1 --port 8765 \
    --index ~/.local/share/auto-memory/memory.db --project oracle
```

It serves `GET /sse` (the endpoint event names `/messages/?session_id=…`) and
`POST /messages/?session_id=…` for JSON-RPC. `--http` is equivalent to
`--transport streamable-http`; both use the same tool surface and read-only predicate, and both
accept `--tls-cert`/`--tls-key`.

The note tools are upsert-shaped, like the reference's: `write_note` fills `type` from
`note_type` and merges `tags` (content frontmatter still wins), refuses to clobber an existing
note unless `overwrite=True` (or `directory` escapes the project), and `edit_note` creates the note
its identifier names when it does not exist. `delete_note(..., is_directory=True)` and
`move_note(..., is_directory=True, destination_path=...)` operate on whole folders; the default
`output_format` is `text` for all the note tools, so pass `output_format="json"` for the structured
payload.

Twenty-six tools are exposed: the note family (`write_note`, `read_note`, `view_note`,
`read_content`, `edit_note`, `move_note`, `delete_note`), search (`search_notes`, plus the
`search`/`fetch` adapters that answer only OpenAI's MCP client), graph (`build_context`),
navigation (`list_directory`), activity (`recent_activity`), the POSIX read set (`cat`,
`grep`, `ls`, `find`, `tail`, `man`), projects
(`list_memory_projects`, `create_memory_project`, `delete_project`), the schema tools
(`schema_validate`, `schema_infer`, `schema_diff`), and `auto_memory_diagnostics`. A server
started with `--project` is constrained to that project; without the flag, a call may route to
another registered project with `project` or `project_id`, and the project lifecycle tools work.
Use the CLI for indexing.

`--read-only` hides the six mutating tools (`write_note`, `edit_note`, `move_note`,
`delete_note`, `create_memory_project`, `delete_project`) and refuses them if called, leaving
20.

Add `--reranker` to rescore the top candidates with a cross-encoder
(`jinaai/jina-reranker-v1-tiny-en`, loaded from the same model cache) before the page is
sliced — the reference ships this **off by default** ("adds latency and a first-run model
download"). `--reranker-candidates N` (default 20) sets the rescored window, and
`--reranker-fixture FILE` supplies deterministic scores for tests and offline runs. The
same flags work on `auto-memory mcp`.

Semantic search types (`search_type="vector"` / `"semantic"` / `"hybrid"`) need the embedding
runtime. The server attaches it **by default** when the standard model cache and a loadable ONNX
Runtime are both discoverable: an un-typed search then defaults to `hybrid`, and accepted writes
embed their note. `--embedding-fixture FILE` (deterministic test vectors), `--model-cache DIR`
(the fastembed model, `~/.cache/auto-memory/models` by default) and `--onnx-runtime PATH` still
force a specific runtime and fail with an error when it cannot be loaded; `--onnx-runtime` accepts
either the shared-library file or the directory that contains it. `--no-embeddings` opts out of
the default, and those requests then answer with the reference's "Semantic Search Disabled"
guidance instead of falling back to text. The vector index itself is built by
`auto-memory reindex --embeddings`.

## 7. Recovery

There is nothing to recover beyond the markdown. `reset` clears every derived row while keeping
the project registry; `--reindex` rebuilds every project from its vault in the same command.

```bash
auto-memory reset --yes --index ~/.local/share/auto-memory/memory.db
auto-memory reset --reindex --yes --index ~/.local/share/auto-memory/memory.db
```

Deleting the index file still works; `reset` avoids losing the registered projects and asks for
confirmation unless `--yes` is passed.

A full rebuild reproduces the same projection the incremental index had, including links whose
target note has been deleted (they come back as unresolved links, exactly as they read in the
file). `tests/obsidian_compatibility.rs` pins the editing, renaming, deleting, and
link-before-target paths; `tests/incremental_golden.rs` pins incremental/full convergence.

## 8. Deliberate differences from the reference

- `auto-memory` creates the index file's parent directory when it is missing and
  refuses a `--vault` that is not a directory; the reference expects the first to exist and
  silently indexes nothing for the second.

- No Web UI; cloud sync and workspace management live in the CLI (`auto-memory cloud …`,
  `auto-memory workspace`) and require cloud credentials. The MCP tool `list_workspaces` is
  not advertised by this port.
- The vault is never rewritten during indexing. The reference injects `title`/`type`/`permalink`
  into files that lack frontmatter (`ensure_frontmatter_on_sync`); here Obsidian owns the files,
  so the index records what is on disk.
- `read_content` serves image bytes verbatim instead of resizing them through Pillow.
- Tool results do not carry the reference's `_meta.fastmcp.*` marker.
- Embeddings use the bundled sqlite-vec `vec0` virtual table, with the same manifest/rowid
  layout and `MATCH ... k` KNN query as the reference. `vector_index` records `sqlite-vec`;
  the migration from the older BLOB table copies existing vectors without re-embedding.
- `inspect chunks`/`inspect query` expose the local retrieval projection with reference-shaped
  JSON; the freshness detail is the stored fingerprint/readiness view, not the reference's full
  file-lineage evidence. `orphans` is ported. `auto-memory doctor` remains a different command:
  it reports the local environment (index, schema, vault, projects, ONNX Runtime, model cache).

- **The reference's CLI verb list is covered apart from `update`.** `format` runs an external
  `formatter_command`/`formatters.<ext>`; `tool` exposes the reference's named wrappers and a
  generic `tool call` for every MCP tool; `inspect chunks`/`inspect query` expose the local
  retrieval view. `import` covers
  `document`, `chatgpt`, `claude conversations`, `claude projects` and `memory-json`; `project`
  covers the local surface, including `move`, but not the cloud
  `set-cloud`/`set-local` pair.
  The `hook` group is ported, but its `install`/`remove` commands wire direct Claude
  (`~/.claude/settings.json`) and Codex hook configuration. The dedicated `plugins/claude`
  package is installed with Claude Code's native `claude plugin` commands; no Pi plugin package
  is shipped. `config` manages this port's user config file, not the reference's.
  `man install --dir DIR` writes the generated man pages; `mcp` supports stdio,
  Streamable HTTP and SSE.
  `status` shares the reference's name but reports readiness per stage rather than the
  project-index observation. The verb-by-verb inventory is `docs/release-checklist.md` §6a.

- **The reference's `config.json` is not read.** Its behavior knobs (`ensure_frontmatter_on_sync`,
  `permalinks_include_project`, `disable_permalinks`, `index_changes`,
  `update_permalinks_on_move`) are pinned to their reference defaults — that is the other half of
  the "the vault is never rewritten" bullet above — and per-run settings come from CLI flags and
  the harness mapping. A `~/.config/basic-memory/config.json` that changes one of those defaults is
  ignored. `auto-memory`'s **own** user config file, `~/.config/auto-memory/config.json`, *is* read
  (§3) for the routing keys `index` and `default_project`, plus `formatter_command` and
  `formatters.<ext>` used by `format`.

Everything else is pinned against captured reference behavior; see `docs/reference.md` for the
per-phase evidence and `tests/golden/README.md` for the corpus.
