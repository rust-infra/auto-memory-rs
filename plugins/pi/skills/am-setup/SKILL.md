---
name: am-setup
description: Set up Auto Memory for Pi in the current workspace by mapping a project, configuring automation, seeding schemas, and connecting native MCP.
---

# Auto Memory for Pi setup

Set up the current repository so Pi can orient from Auto Memory and checkpoint
work back into it. Keep the interview short, but always ask before choosing
where data will be written.

## Preconditions

Confirm Auto Memory is reachable before changing files:

1. Call `list_memory_projects` through Pi's native MCP when connected, or run
   `auto-memory --version`.
2. If neither works, stop and tell the user to install `auto-memory`, install
   the Pi package with `pi install /absolute/path/to/auto-memory-rs/plugins/pi`,
   and connect the server.
3. Run `auto-memory project list --json` and `auto-memory doctor --json` to see
   the registered projects, the index in use, and what is already configured.

## Interview

Ask the user to choose the mapping. Do not infer a write target from the
repository, the default project, the current directory, or previous local state.

- **Project:** an existing registered project or a new vault to register. For a
  new vault, run `auto-memory project add <name> <absolute-vault-path>` only
  after the user confirms both the vault and the name.
- **Capture folder:** default `pi/sessions`. Ask only for an explicit override.
- **Automation:** whether automatic recall and automatic capture should be on
  when the workspace is trusted. Both default on in the extension, but run only
  with an explicit project mapping and workspace trust.
- **Event capture:** whether lifecycle envelopes go to the local hook inbox
  (`captureEvents`). Default off; an explicit JSON boolean `true` opts in.
  Envelopes stay in the local inbox until `auto-memory hook flush` archives
  them; they never become graph notes.
- **Hook flow:** whether automatic recall/capture use `auto-memory hook` (the
  default) or direct CLI calls.
- **Native MCP:** whether the extension registers Pi's native `auto-memory`
  MCP server (default on) and its exposure (`deferred` default, `direct`, or
  `codemode`). Registration follows Pi project trust and does not require the
  workspace automation variable. A `.pi/mcp.json` or user-level entry named
  `auto-memory` takes precedence if one already exists.

Never change the user's global Auto Memory default project.

## Configure

Pi reads one project-local mapping file, `.pi/auto-memory.json`; project keys
are top-level. Write it only after the user confirms the project and options:

```json
{
  "project": "<project-permalink>",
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

Use `projectId` instead of `project` only when an exact project identifier is
needed. Preserve unrelated keys already in the file.

Automatic recall and capture require the explicit project mapping **and** a
trusted workspace. Pi project trust (`ctx.isProjectTrusted()`) is sufficient;
`AUTO_MEMORY_PI_TRUST_WORKSPACE=1` is an explicit override for older Pi builds
or contexts without the trust method. Without either trust source, manual
`/am-recall` and `/am-capture` still work with the explicit mapping, while
automatic hooks stay blocked.

## Native MCP

The extension registers Pi's native MCP server `auto-memory` automatically on
`session_start` and config refresh when `mcpEnabled` is on (default), the Pi
project is trusted, and Pi exposes `pi.registerMcpServer()`. It passes a pinned
`project`/`projectId` as `--project`, or leaves the argument off so
`auto-memory mcp` uses `default_project`, and applies `mcpExposure` (`deferred`
default). No `pi mcp add` command is required for this path.

Tell the user to inspect `/mcp` inside Pi: `auto-memory` should list the
extension as its source, and the entry can be reconnected or its session
exposure adjusted there. `pi mcp list` is a shell command that does not load
extensions, so it only reports file-configured servers. If the user already has
an `auto-memory` entry in `.pi/mcp.json` or `~/.pi/agent/mcp.json`, that file
entry overrides the extension registration; use its explicit `--project` if the
workspace has no pinned mapping and no `default_project`. Manual fallback for
older Pi builds without `registerMcpServer` or when MCP is disabled in config:

```sh
pi mcp add auto-memory --local --exposure deferred -- auto-memory mcp \
  --project <project-permalink>
```

Do not install the retired `pi-mcp-adapter`: a config with
`transport: "mcp"` fails with migration guidance, and the extension registers
the server through Pi's built-in MCP support instead of an adapter listener.

## Seed schemas

Read the schema files from the plugin package (`<plugin-root>/schemas/`). Seed
the Pi session schema when missing, then seed `decision.md` and `task.md`:

- `pi-session.md` for `pi_session` checkpoints
- `decision.md` for decisions
- `task.md` for tasks

Write each with `write_note`: `directory="schemas"`, `note_type="schema"`,
schema frontmatter as metadata, and the markdown body as content. Do not paste
the YAML frontmatter into the content.

## Verify

Before closing, prove the mapping works:

- Run `auto-memory hook status --harness pi --project-dir <repo-root>` and
  confirm it finds `.pi/auto-memory.json` and reports the selected project,
  capture folder, recall window, and capture-events state.
- Run `/am-status` in Pi and confirm the project and workspace trust state.
- Run `auto-memory doctor --json` and report the `config`, `index`, `projects`,
  and `project` checks; this port has no Pi-specific doctor check.
- Confirm `/mcp` inside Pi shows the extension-registered `auto-memory` server
  (when `mcpEnabled` is on and the project is trusted), or `pi mcp list` shows
  the server if the user intentionally configured a file entry instead.
- Do not write a test checkpoint without user consent.

Finish with the project mapping, config choices, schemas seeded or skipped,
MCP status, workspace trust status, and verification result.
