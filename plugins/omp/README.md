# Auto Memory for omp (`plugins/omp`)

A native omp (Oh My Pi) plugin that wires a local `auto-memory-rs` index into
omp: **brief** a session from the knowledge graph, write **extractive checkpoints**
when work settles or compacts, and expose the `am-*` workflow skills plus a
deliberate `am-checkpoint` path.

This is the **omp** package. Its siblings are `plugins/agents` (Codex),
`plugins/claude` (Claude Code), `plugins/tact` (Tact), `plugins/deepseek`
(DeepSeek Harness), `plugins/antigravity` (Antigravity CLI), and `plugins/pi`
(Pi) — same workflow skills and schemas, different harness identity
(`.omp/auto-memory.json`, `--harness omp`, `omp_session` note type). Install one
package per host.

## What omp supports today

| Capability | omp |
|---|---|
| Plugin manifest | `package.json` with `omp.extensions`; install with `omp plugin install <path>` |
| Canonical skills | `skills/am-checkpoint`, `am-decide`, `am-orient`, `am-remember`, `am-setup`, `am-share`, `am-status`, `am-writing` (discovered from the package's `skills/`) |
| Extension events | `session_start`, `before_agent_start`, `session_before_compact`, `agent_end` |
| Hook bridge | runs `auto-memory hook session-start|pre-compact --harness omp --project-dir <cwd>` |
| Commands | `/am-status`, `/am-recall [topic]`, `/am-capture [title]` |
| Tools | `am_recall`, `am_capture` (registered with `pi.zod` schemas) |
| Mapping file | nearest project `.omp/auto-memory.json` (top-level keys; no user-level omp file in this port) |
| Note type | `omp_session` (tags `omp`, `session`, `checkpoint`) |
| Native MCP | package `.mcp.json` server `auto-memory` (`auto-memory mcp`); project/user `.omp/mcp.json` can override or add explicit project args |

The extension is a thin bridge: lifecycle logic (brief building, payload
normalization, checkpoint extraction, inbox capture, project resolution) lives
in `auto-memory hook`, not in the TypeScript wrapper. The extension skips
automatic hooks in omp subagents (`ctx.agent.kind === "sub"`).

## Install

From this checkout:

```sh
omp plugin install /absolute/path/to/auto-memory-rs/plugins/omp
omp plugin list
```

A local path is linked, so edits in the checkout take effect on the next omp
restart. Alternatively use `omp plugin link <path>`. The installed plugin loads
the extension from `package.json#omp.extensions`, discovers `skills/`, and adds
the packaged `.mcp.json` MCP server. Restart omp after installing hooks/tools;
`/reload keep` refreshes skills and MCP servers.

The extension resolves the engine from `AUTO_MEMORY_BIN` when set, otherwise
`auto-memory` on `PATH`. A missing binary disables hooks without breaking omp.

## Configure

omp reads one explicit project-local file, `.omp/auto-memory.json` (nearest
ancestor of the workspace). Top-level keys:

```json
{
  "project": "my-project",
  "captureFolder": "omp/sessions",
  "recallTimeframe": "7d",
  "captureEvents": false,
  "autoRecall": true,
  "autoCapture": true,
  "useHookFlow": true,
  "captureMinChars": 80
}
```

- `project` / `projectId`: route to a registered project permalink (`projectId`
  wins when both are set). Never changed automatically; there is no ambient
  default-project write.
- `captureFolder`: folder for omp checkpoints, default `omp/sessions`.
- `recallTimeframe`: omp checkpoint recall window, default `7d`.
- `captureEvents`: write lifecycle envelopes to the local hook inbox, default
  **off**; set `true` to opt in. Envelopes are archived by
  `auto-memory hook flush` and never become graph notes.
- `autoRecall` / `autoCapture`: extension automation, default on but **blocked**
  until a project mapping exists and the workspace is trusted.
- `useHookFlow`: use the `auto-memory hook` front end for automatic recall and
  capture (default on). Set `false` to use direct CLI search/write calls.
- `captureMinChars`: minimum settled thread text before automatic capture,
  default `80`.

A malformed file fails closed in the extension: automatic recall and capture
are disabled rather than merging a partial configuration.

### Workspace trust

Automatic recall and capture require both an explicit project mapping and
workspace trust:

```sh
AUTO_MEMORY_OMP_TRUST_WORKSPACE=1 omp
```

Without that variable, `/am-recall`, `/am-capture`, `am_recall`, and
`am_capture` remain available manually with an explicit mapping, while automatic
lifecycle hooks report `blocked (workspace not trusted)` in `/am-status`.

### Where the index and project come from

The extension passes `--project-dir <cwd>` to `auto-memory hook`; the engine
resolves the mapping file's `project`/`projectId` and the user config/index
chain:

- **Index:** `--index` → `$AUTO_MEMORY_INDEX` → `~/.config/auto-memory/config.json` → default.
- **Project:** `--project` → `.omp/auto-memory.json` `projectId`/`project` → `default_project` in the user config file.

The user config file is `~/.config/auto-memory/config.json`; its keys are
`snake_case` (`default_project`), unlike the mapping file's top-level keys.

## Native MCP

The plugin ships a `.mcp.json` with:

```json
{
  "mcpServers": {
    "auto-memory": {
      "command": "auto-memory",
      "args": ["mcp"]
    }
  }
}
```

`auto-memory mcp` with no arguments needs a resolvable default project; set one
with `auto-memory project default <permalink>` or override the server in project
`.omp/mcp.json` with explicit `--project`/`--vault`/`--index` args. Use `/mcp
list` to confirm `auto-memory` is connected, `/mcp reload` after editing config,
and `/mcp add` for additional servers.

## Hooks and capture behavior

The extension bridges omp events to the same hook contract as other harnesses:

- `before_agent_start` → `auto-memory hook session-start --harness omp` once per
  session when `event.reason === "prompt"`, `autoRecall` is on, and the
  workspace is trusted. The returned brief is injected with
  `customType: "auto-memory-omp"`. Subagents and `"revive"` events are skipped.
- `session_before_compact` → `auto-memory hook pre-compact --harness omp` with
  trigger `auto` and the branch entries. The engine writes an extractive
  `omp_session` checkpoint from the payload turns (no LLM call) and prints
  `Captured checkpoint: OMP session <hash>`. The title is stable for the
  session/branch, so later captures overwrite it rather than accumulate copies.
- `agent_end` (terminal settle only) → `auto-memory hook pre-compact --harness
  omp` with trigger `settled` when `autoCapture` is enabled, the workspace is
  trusted, and the thread exceeds `captureMinChars`; or a direct CLI `write-note`
  when `useHookFlow` is false. `willContinue` and `awaitingAsyncWork` runs are
  skipped.
- `/am-recall` searches `omp_session` notes through `auto-memory tool
  search-notes --json`; `/am-capture` writes a direct checkpoint through
  `auto-memory tool write-note --json` with the same stable session/branch title.

The engine's `--harness omp` captures events in the local inbox when
`captureEvents: true`; `auto-memory hook flush` archives them. Hooks are
fail-open: the engine exits 0 on every error path and the extension reports
failures through omp notifications.

## Layout

```
plugins/omp/
├── package.json                # omp plugin manifest (extensions + metadata)
├── .mcp.json                   # native MCP server definition
├── extensions/
│   ├── index.ts                # events, commands, and am_recall/am_capture tools
│   ├── config.ts               # .omp/auto-memory.json parsing and resolution
│   ├── cli.ts                  # auto-memory subprocess bridge
│   ├── session.ts              # omp turn extraction and checkpoint draft
│   └── skill-prompt.ts         # /skill envelope normalization
├── skills/                     # eight canonical am-* skills
├── schemas/                    # omp_session, coding_session, decision, task
└── test/                       # Node tests for config, session, and extension
```

## Verification

Without starting omp's TUI, exercise the engine contract:

```sh
echo '{"session_id":"o1","branch_id":"ob1","cwd":"/abs/repo","source":"startup"}' \
  | auto-memory hook session-start --harness omp --index "$INDEX" --project my-project

echo '{"session_id":"o1","branch_id":"ob1","cwd":"/abs/repo","trigger":"auto","turns":[{"role":"user","text":"Implement omp support"},{"role":"assistant","text":"Added the package"}]}' \
  | auto-memory hook pre-compact --harness omp --index "$INDEX" --project my-project
# Captured checkpoint: OMP session <sha256(session_id, branch_id)>

auto-memory hook status --harness omp --project-dir "$(git rev-parse --show-toplevel)"
omp plugin list --json
```

Run the package's Node tests from this directory when Node 22.19+ (or 23+) is
available:

```sh
node --test test/*.test.ts
```

## Isolation

omp stamps `agent: omp`, writes `omp_session` notes under `omp/sessions`, and
reads only `.omp/auto-memory.json`. Pi, Codex, Tact, DeepSeek, and Antigravity
mapping files never configure an omp session, and omp's mapping never configures
those harnesses. Install only this package for omp.
