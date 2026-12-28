# Auto Memory for Pi (`plugins/pi`)

A native Pi package that wires a local `auto-memory-rs` index into Pi:
**brief** a session from the knowledge graph, write **extractive checkpoints**
when work settles or compacts, and expose the `am-*` workflow skills plus a
deliberate `am-checkpoint` path.

This is the **Pi** package. Its siblings are `plugins/agents` (Codex),
`plugins/claude` (Claude Code), `plugins/tact` (Tact), `plugins/deepseek`
(DeepSeek Harness), `plugins/antigravity` (Antigravity CLI), and `plugins/omp`
(omp) — same workflow skills, different harness identity
(`.pi/auto-memory.json`, `--harness pi`, `pi_session` note type). Install one
package per host.

## What Pi supports today

| Capability | Pi |
|---|---|
| Package manifest | `package.json` with `pi.extensions` and `pi.skills`; install with `pi install` |
| Canonical skills | `skills/am-checkpoint`, `am-decide`, `am-orient`, `am-remember`, `am-setup`, `am-share`, `am-status`, `am-writing` |
| Lifecycle events | extension subscribes to `session_start`, `before_agent_start`, `session_before_compact`, `agent_settled` |
| Hook bridge | runs `auto-memory hook session-start|pre-compact --harness pi --project-dir <cwd>` |
| Commands | `/am-status`, `/am-recall [topic]`, `/am-capture [title]` |
| Tools | `am_recall`, `am_capture` |
| Mapping file | nearest project `.pi/auto-memory.json` (top-level keys; no user-level Pi file in this port) |
| Note type | `pi_session` (tags `pi`, `session`, `checkpoint`) |
| Native MCP | extension registers `auto-memory` with `pi.registerMcpServer` (Pi built-in MCP); exposure configurable; `.pi/mcp.json` entry of the same name overrides it; no `pi-mcp-adapter` |

The extension is a thin bridge: all lifecycle logic (brief building, payload
normalization, checkpoint extraction, inbox capture, project resolution) lives
in `auto-memory hook`, not in the TypeScript wrapper.

## Install

From this checkout:

```sh
pi install /absolute/path/to/auto-memory-rs/plugins/pi
pi list
```

Or install from npm once published:

```sh
pi install npm:@rust-infra/auto-memory-pi
```

The extension resolves the engine from `AUTO_MEMORY_BIN` when set, otherwise
`auto-memory` on `PATH`. A missing binary disables hooks without breaking Pi.

## Configure

Pi reads one explicit project-local file, `.pi/auto-memory.json` (nearest
ancestor of the workspace). Top-level keys:

```json
{
  "project": "my-project",
  "captureFolder": "pi/sessions",
  "recallTimeframe": "7d",
  "captureEvents": false,
  "autoRecall": true,
  "autoCapture": true,
  "useHookFlow": true,
  "captureMinChars": 80,
  "mcpEnabled": true,
  "mcpExposure": "deferred"
}
```

- `project` / `projectId`: route to a registered project permalink (`projectId`
  wins when both are set). Never changed automatically; there is no ambient
  default-project write.
- `captureFolder`: folder for Pi checkpoints, default `pi/sessions`.
- `recallTimeframe`: Pi checkpoint recall window, default `7d`.
- `captureEvents`: write lifecycle envelopes to the local hook inbox, default
  **off** for Pi; set `true` to opt in. Envelopes are archived by
  `auto-memory hook flush` and never become graph notes.
- `autoRecall` / `autoCapture`: extension automation, default on but **blocked**
  until a project mapping exists and the workspace is trusted (Pi project trust
  or `AUTO_MEMORY_PI_TRUST_WORKSPACE=1`).
- `useHookFlow`: use the `auto-memory hook` front end for automatic recall and
  capture (default on). Set `false` to use direct CLI search/write calls.
- `captureMinChars`: minimum settled thread text before automatic capture,
  default `80`.
- `mcpEnabled`: register Pi's native MCP server through the extension, default
  **on**. Set `false` to disable the extension-owned registration.
- `mcpExposure`: how Pi's native MCP support exposes the server's tools —
  `direct`, `deferred` (default), or `codemode`. The extension also registers
  the `am_recall`/`am_capture` tools directly.

A malformed file fails closed in the extension: automatic recall and capture
are disabled rather than merging a partial configuration.

### Workspace trust

Automatic recall and capture require both an explicit project mapping and
workspace trust. In a Pi-trusted project, Pi's native project trust
(`ctx.isProjectTrusted()`) is sufficient; `AUTO_MEMORY_PI_TRUST_WORKSPACE=1`
remains an explicit override for older Pi builds or contexts without the trust
method:

```sh
AUTO_MEMORY_PI_TRUST_WORKSPACE=1 pi
```

Without either trust source, `/am-recall`, `/am-capture`, `am_recall`, and
`am_capture` remain available manually with an explicit mapping, while the
automatic lifecycle hooks report `blocked (workspace not trusted)` in
`/am-status`. Automatic checkpoints are written to the charted project only.
Native MCP registration uses the same project-trust gate: it registers when Pi
reports the project as trusted through `ctx.isProjectTrusted()` (or, on older
Pi builds without that method, when the workspace-trust variable is set).
With the mapping in place and the project trusted, `autoRecall` and
`autoCapture` trigger automatically without setting the environment variable.

### Where the index and project come from

The extension passes `--project-dir <cwd>` to `auto-memory hook`; the engine
resolves the mapping file's `project`/`projectId` and the user config/index
chain:

- **Index:** `--index` → `$AUTO_MEMORY_INDEX` → `~/.config/auto-memory/config.json` → default.
- **Project:** `--project` → `.pi/auto-memory.json` `projectId`/`project` → `default_project` in the user config file.

The user config file is `~/.config/auto-memory/config.json`; its keys are
`snake_case` (`default_project`), unlike the mapping file's top-level keys.

## Native MCP

The extension registers a native Pi MCP server named `auto-memory` through
`pi.registerMcpServer()` on `session_start` and config refresh. This uses Pi's
built-in MCP support, not `pi-mcp-adapter`. When `mcpEnabled` is on (default),
the Pi project is trusted, and Pi exposes `registerMcpServer`, the extension
registers:

- `command`: `AUTO_MEMORY_BIN` when set, otherwise `auto-memory`
- `args`: `["mcp", "--project", "<project>"]` when the mapping pins `project`
  or `projectId`, otherwise `["mcp"]` (which resolves `default_project`)
- `exposure`: `mcpExposure` (`deferred` default, or `direct` / `codemode`)
- `description`: the project-note tool summary Pi lists in `/mcp` and
  tool-search results

Inside Pi, `/mcp` lists `auto-memory` with the extension as its source and lets
you inspect, reconnect, or change session exposure. `pi mcp list` is a shell
command that does not load extensions, so it only shows file-configured servers.
If a `.pi/mcp.json` or `~/.pi/agent/mcp.json` entry named `auto-memory` exists,
Pi gives the file entry precedence and `/mcp` marks the registered one as
overridden. Registering again with a changed config (project or exposure)
replaces the extension's earlier registration; disabling `mcpEnabled`, losing
trust, or hitting a config error unregisters it.

If the workspace has no project mapping, `auto-memory mcp` still needs a
resolvable default project (`auto-memory project default <permalink>`), or add
the explicit `--project` in a user/project `mcp.json` entry. For manual setup,
older Pi versions without `registerMcpServer`, or an explicit override, use
Pi's own command:

```sh
pi mcp add auto-memory --local --exposure deferred -- auto-memory mcp \
  --project <project-permalink>
```

The legacy `pi-mcp-adapter` remains retired: a config carrying
`transport: "mcp"` fails with migration guidance, and the extension does not
register an adapter listener. Lifecycle hooks and direct `/am-capture` still
invoke the `auto-memory` CLI using the selected project; MCP tool calls are
separate and are not coerced into the checkpoint path.

## Hooks and capture behavior

The extension bridges Pi events to the same hook contract as other harnesses:

- `before_agent_start` → `auto-memory hook session-start --harness pi`, injecting
  the returned brief once per session when `autoRecall` is on and the workspace
  is trusted. The payload carries `session_id`, `branch_id`, `cwd`,
  `transcript_path`, `model`, and normalized `turns`.
- `session_before_compact` → `auto-memory hook pre-compact --harness pi` with
  the compaction reason and branch entries. The engine writes an extractive
  `pi_session` checkpoint from the payload turns (no LLM call) and prints
  `Captured checkpoint: Pi session <hash>`; the note title is stable for the
  session/branch, so later captures overwrite it rather than accumulate copies.
- `agent_settled` → `auto-memory hook pre-compact --harness pi` with trigger
  `settled` when `autoCapture` is enabled, the workspace is trusted, and the
  thread exceeds `captureMinChars`; or a direct CLI `write-note` when
  `useHookFlow` is false.
- `/am-recall` searches `pi_session` notes through `auto-memory tool search-notes
  --json`; `/am-capture` writes a direct checkpoint through `auto-memory tool
  write-note --json` with the same stable session/branch title.

The engine's `--harness pi` captures events in the local inbox when
`captureEvents: true`; `auto-memory hook flush` archives them. Hooks are
fail-open: the engine exits 0 on every error path and the extension reports
failures through Pi notifications.

## Layout

```
plugins/pi/
├── package.json                # Pi package manifest (extensions + skills)
├── extensions/
│   ├── index.ts                # events, commands, and am_recall/am_capture tools
│   ├── config.ts               # .pi/auto-memory.json parsing and resolution
│   ├── cli.ts                  # auto-memory subprocess bridge
│   ├── session.ts              # Pi turn extraction and checkpoint draft
│   └── skill-prompt.ts         # /skill envelope normalization
├── skills/                     # eight canonical am-* skills
├── schemas/                    # pi_session, coding_session, decision, task
└── test/                       # Node tests for config, session, and extension
```

## Verification

Without starting Pi's TUI, exercise the engine contract:

```sh
echo '{"session_id":"p1","branch_id":"b1","cwd":"/abs/repo","source":"startup"}' \
  | auto-memory hook session-start --harness pi --index "$INDEX" --project my-project

echo '{"session_id":"p1","branch_id":"b1","cwd":"/abs/repo","trigger":"auto","turns":[{"role":"user","text":"Implement Pi support"},{"role":"assistant","text":"Added the package"}]}' \
  | auto-memory hook pre-compact --harness pi --index "$INDEX" --project my-project
# Captured checkpoint: Pi session <sha256(session_id, branch_id)>

auto-memory hook status --harness pi --project-dir "$(git rev-parse --show-toplevel)"
```

Run the package's Node tests from this directory when Node 22.19+ (or 23+) is
available:

```sh
node --test test/*.test.ts
```

## Isolation

Pi stamps `agent: pi`, writes `pi_session` notes under `pi/sessions`, and reads
only `.pi/auto-memory.json`. Codex, Tact, DeepSeek, Antigravity, and omp mapping
files never configure a Pi session, and Pi's mapping never configures those
harnesses. Install only this package for Pi; don't install the
Codex/Tact/etc packages into the same host.
