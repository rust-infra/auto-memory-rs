# Auto Memory for Antigravity (`plugins/antigravity`)

An Antigravity CLI (`agy`) plugin package that wires a local `auto-memory-rs`
index into the agent lifecycle: **brief** a session from the knowledge graph on
start, and expose the `am-*` skills so decisions, tasks, and handoffs survive
across sessions.

This is the **Antigravity** package. Its siblings are `plugins/agents` (Codex),
`plugins/claude` (Claude Code), `plugins/tact` (Tact), `plugins/deepseek`
(DeepSeek Harness), `plugins/pi` (Pi), and `plugins/omp` (omp) — same workflow
skills, different harness identity (`.agents/` + `~/.gemini/config/` mapping
paths, `--harness antigravity`, `antigravity_session` note type). Install one
package per host.

## What Antigravity supports today

Antigravity is a native plugin host with a lifecycle hook contract that differs
from Claude Code's in two ways that drive the whole integration:

| Capability | Codex / Tact / DeepSeek | Antigravity |
|---|---|---|
| Plugin format | `.codex-plugin/plugin.json`, `hooks/hooks.json` | root `plugin.json`, root `hooks.json`, `skills/`, `mcp_config.json` |
| Hook stdin | `session_id`, `transcript_path`, `trigger`, `turn_id`, `model` | `conversationId`, `transcriptPath`, `modelName` (camelCase) |
| `SessionStart` stdout | raw text (or `hookSpecificOutput`) | strict protojson: `{"injectSteps":[{"systemMessage":{"systemMessage":"…"}}]}` |
| Compaction hook | `PreCompact` | **none** |
| MCP config | plugin manifest / `cordis.patch.yml` | plugin root `mcp_config.json` |

The consequence: the session brief is delivered as an `injectSteps`
`systemMessage`. Raw text would be parsed as an invalid hook result and dropped
(fail open), which is why the shim emits `{}` when the binary is missing.

There is **no `PreCompact` event** on Antigravity, so `checkpointOnCompact` has
no effect and the plugin ships no pre-compact shim. Authored checkpoints are
written deliberately with `am-checkpoint`; there is no automatic
post-compaction request. `captureEvents` does work: the SessionStart hook writes
one lifecycle envelope per session to the local inbox until
`auto-memory hook flush` archives it.

## Layout

```
plugins/antigravity/
├── plugin.json                 # native manifest (name auto-memory)
├── hooks.json                  # named SessionStart hook → shim
├── hooks/session_start.sh      # → auto-memory hook session-start --harness antigravity
├── mcp_config.json             # auto-memory mcp over stdio (server id memory)
├── skills/                     # am-checkpoint, am-orient, am-decide, …
└── schemas/                    # antigravity_session, coding_session, decision, task
```

## Install

`agy plugin install` takes a local plugin directory (or a
`plugin[@marketplace]` reference). From this repository:

```sh
agy plugin install /absolute/path/to/auto-memory-rs/plugins/antigravity
agy plugin list
```

The package is copied to `~/.gemini/config/plugins/auto-memory` (the
installed id is the manifest `name`). Enable or disable it with
`agy plugin enable auto-memory` / `agy plugin disable auto-memory`. A
workspace can instead vendor the directory under
`.agents/plugins/antigravity/` for the whole team.

The manifest `name` is the install id, and it also prefixes every MCP tool the
plugin exposes (`mcp_auto-memory_memory_<tool>`), so it stays short and
host-neutral instead of repeating the directory name.

The shim resolves the engine from `AUTO_MEMORY_BIN` or `auto-memory` on `PATH`.
The hook is fail-open end to end: the engine exits 0 on every error path, and
the shim prints `{}` rather than a malformed payload.

## Configure

Project mapping is read from JSON, project keys overriding user keys:

1. `~/.gemini/config/auto-memory.json` (global customization root)
2. `<nearest ancestor>/.agents/auto-memory.json` (workspace customization root)

```json
{
  "autoMemory": {
    "primaryProject": "my-project",
    "captureFolder": "antigravity/my-repo",
    "recallTimeframe": "7d",
    "captureEvents": true,
    "placementConventions": "Put decisions in antigravity/decisions/."
  }
}
```

`primaryProject` is the project **permalink**, not the display name. The engine
reads `primaryProject`, `captureFolder`, `recallTimeframe`, `recallPrompt`,
`focus`, `placementConventions`, `sessionProfile`, `repository`,
`checkpointOnCompact` (parsed, but inert on this host), and `captureEvents`. A
malformed file **fails closed** (recall and capture disabled) rather than merging
a partial route.

The `.agents/` root is shared with Antigravity's own skills, plugins, and rules;
only `auto-memory.json` is read, and a `.agents/` directory without that file is
not a project root.

### Where the index and project come from

The shim passes no `--index` and no `--project`, so the hook resolves both from
files. Highest precedence first:

- **Index:** `--index` → `$AUTO_MEMORY_INDEX` → the user config file → the
  built-in default (`~/.local/share/auto-memory/memory.db`).
- **Project:** `--project` → the mapping file's `primaryProject` → `default_project`
  in the user config file.

The user config file is `~/.config/auto-memory/config.json`:

```json
{ "index": "~/.local/share/auto-memory/memory.db", "default_project": "my-project" }
```

Keys there are **snake_case** (`default_project`), unlike the mapping files'
camelCase (`primaryProject`).

## MCP server

The plugin root ships `mcp_config.json`, mounted while the plugin is enabled:

```json
{
  "mcpServers": {
    "memory": {
      "command": "auto-memory",
      "args": ["mcp"]
    }
  }
}
```

With no arguments, `auto-memory mcp` resolves the index and `default_project`
from `~/.config/auto-memory/config.json` and the vault from the registered
project row. **`default_project` must be set** (or the row must pass
`--project`), or the server starts with no project and the host lists no tools.
Set it with `auto-memory project default <permalink>`, or edit the installed
plugin's `mcp_config.json` (under
`~/.gemini/config/plugins/auto-memory/`) to add
`"--project", "<permalink>", "--vault", "<vault-path>"` to `args`.

If the app cannot find `auto-memory` on its `PATH`, replace `command` with an
absolute path in the same file.

The manual route is the same server, registered globally:

```sh
agy mcp add memory auto-memory mcp
agy mcp list
```

The skills call the `write_note`, `search_notes`, `read_note`, `build_context`,
and related tools. Antigravity may namespace plugin MCP tools; use the names the
host lists in the session.

## Verify

The hook payload and output can be checked without starting a session:

```sh
echo '{"conversationId":"c1","cwd":"/abs/repo","hookEventName":"SessionStart","modelName":"gemini-4-neon-high","transcriptPath":""}' \
  | auto-memory hook session-start --harness antigravity --index "$INDEX" --project my-project
```

Expected shape (the brief is one `systemMessage`):

```json
{"injectSteps":[{"systemMessage":{"systemMessage":"# Auto Memory — session context\n…"}}]}
```

Validate the package the way the loader reads it:

```sh
agy plugin validate plugins/antigravity
```

Check the mapping the hook resolved:

```sh
auto-memory hook status --harness antigravity --project-dir "$(git rev-parse --show-toplevel)"
```

## Isolation

Antigravity stamps `agent: antigravity` and writes `antigravity_session` notes.
It recalls only what it writes, so another host's `codex_session` or
`tact_session` checkpoint cannot silently become Antigravity context. The
mapping sources also never overlap: `.agents/auto-memory.json` and
`~/.gemini/config/auto-memory.json` are read by this harness only, and Codex,
Tact, and DeepSeek ignore them.
