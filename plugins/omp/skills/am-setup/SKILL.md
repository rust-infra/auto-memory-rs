---
name: am-setup
description: Set up Auto Memory for omp in the current workspace by mapping a project, configuring automation, seeding schemas, and connecting native MCP.
---

# Auto Memory for omp setup

Set up the current repository so omp can orient from Auto Memory and checkpoint
work back into it. Keep the interview short, but always ask before choosing
where data will be written.

## Preconditions

Confirm Auto Memory is reachable before changing files:

1. Call `list_memory_projects` through omp's native MCP when connected, or run
   `auto-memory --version`.
2. If neither works, stop and tell the user to install `auto-memory`, install
   the omp plugin with `omp plugin install /absolute/path/to/auto-memory-rs/plugins/omp`,
   and connect the MCP server (the package ships `.mcp.json`).
3. Run `auto-memory project list --json` and `auto-memory doctor --json` to see
   the registered projects, the index in use, and what is already configured.

## Interview

Ask the user to choose the mapping. Do not infer a write target from the
repository, the default project, the current directory, or previous local state.

- **Project:** an existing registered project or a new vault to register. For a
  new vault, run `auto-memory project add <name> <absolute-vault-path>` only
  after the user confirms both the vault and the name.
- **Capture folder:** default `omp/sessions`. Ask only for an explicit override.
- **Automation:** whether automatic recall and automatic capture should be on
  when the workspace is trusted. Both default on in the extension, but run only
  with an explicit project mapping and workspace trust.
- **Event capture:** whether lifecycle envelopes go to the local hook inbox
  (`captureEvents`). Default off; an explicit JSON boolean `true` opts in.
  Envelopes stay in the local inbox until `auto-memory hook flush` archives
  them; they never become graph notes.
- **Hook flow:** whether automatic recall/capture use `auto-memory hook` (the
  default) or direct CLI calls.

Never change the user's global Auto Memory default project.

## Configure

omp reads one project-local mapping file, `.omp/auto-memory.json`; project keys
are top-level. Write it only after the user confirms the project and options:

```json
{
  "project": "<project-permalink>",
  "captureFolder": "omp/sessions",
  "recallTimeframe": "7d",
  "captureEvents": false,
  "autoRecall": true,
  "autoCapture": true,
  "useHookFlow": true,
  "captureMinChars": 80
}
```

Use `projectId` instead of `project` only when an exact project identifier is
needed. Preserve unrelated keys already in the file.

Automatic recall and capture require the explicit project mapping **and**
workspace trust. Tell the user to set `AUTO_MEMORY_OMP_TRUST_WORKSPACE=1` in the
environment that launches omp. Without that flag, manual `/am-recall` and
`/am-capture` still work with the explicit mapping, while automatic hooks stay
blocked.

## Native MCP

omp discovers MCP servers from `.omp/mcp.json` (project) and
`~/.omp/agent/mcp.json` (user), plus the `.mcp.json` shipped by the installed
plugin. For normal memory tools, confirm `/mcp list` shows `auto-memory`; if
`auto-memory mcp` has no default project, add a project-local `.omp/mcp.json`
entry with explicit args (or set `default_project` in
`~/.config/auto-memory/config.json`):

```json
{
  "mcpServers": {
    "auto-memory": {
      "command": "auto-memory",
      "args": ["mcp", "--project", "<project-permalink>"]
    }
  }
}
```

Run `/mcp reload` after editing the file.

## Seed schemas

Read the schema files from the plugin package (`<plugin-root>/schemas/`). Seed
the omp session schema when missing, then seed `decision.md` and `task.md`:

- `omp-session.md` for `omp_session` checkpoints
- `decision.md` for decisions
- `task.md` for tasks

Write each with `write_note`: `directory="schemas"`, `note_type="schema"`,
schema frontmatter as metadata, and the markdown body as content. Do not paste
the YAML frontmatter into the content.

## Verify

Before closing, prove the mapping works:

- Run `auto-memory hook status --harness omp --project-dir <repo-root>` and
  confirm it finds `.omp/auto-memory.json` and reports the selected project,
  capture folder, recall window, and capture-events state.
- Run `/am-status` in omp and confirm the project and workspace trust state.
- Run `auto-memory doctor --json` and report the `config`, `index`, `projects`,
  and `project` checks; this port has no omp-specific doctor check.
- Confirm `/mcp list` shows the `auto-memory` server when MCP was configured,
  and `/extensions` lists the installed plugin's extension and skills.
- Do not write a test checkpoint without user consent.

Finish with the project mapping, config choices, schemas seeded or skipped,
MCP status, workspace trust status, and verification result.
