---
name: am-setup
description: Configure Auto Memory for Claude Code by registering a vault, selecting a default project, and connecting the local MCP server.
---

# Set Up Auto Memory for Claude Code

Use this when the user asks to set up Auto Memory, or when the session-start hook
reports that no project is configured. Explain the actions and get confirmation
before registering/indexing a vault or editing Claude Code settings.

## 1. Find the local binary and index

Check that `auto-memory` is on `PATH` and run `auto-memory doctor`. If it is not
on `PATH`, ask the user where the binary is installed; do not guess machine paths.
The default index is `~/.local/share/auto-memory/memory.db`. The user config can
select another index with `auto-memory config set index <path>`.

## 2. Register a vault

Ask which Markdown vault to register and what project name to use. Explain that
`auto-memory project add <name> <vault-path>` scans and indexes Markdown files,
but does not rewrite the notes. Run it only after the user confirms the chosen
vault and project. Set a default when appropriate:

```sh
auto-memory project add <name> <absolute-vault-path> --default
```

For an existing project, use its permalink/name rather than registering it again.
Confirm the selected project with `auto-memory project list` and `auto-memory status
--project <name>`.

## 3. Connect the MCP server

The plugin asks for the binary, vault, index, and registered project when
installed; Claude Code stores those values in plugin configuration and starts the
bundled MCP server. Claude Code also exposes the values to hook processes as
`CLAUDE_PLUGIN_OPTION_*`; the launchers forward `project` and `index` so hooks
use the same index as the server. Hook scripts use the configured binary unless
`AUTO_MEMORY_BIN` overrides it. If the user installed the plugin before
registering a vault, ask them to configure/reinstall it with the correct values
(`claude plugin configure auto-memory-rs@auto-memory`). Verify with
`claude mcp list`; the server should be running and its tools available.

For manual testing without the plugin-provided server, add one with:

```sh
claude mcp add --scope user auto-memory-rs -- \
  auto-memory mcp --vault <absolute-vault-path> --project <project-name>
```

Add `--index <absolute-index-path>` when the non-default index is needed.

## 4. Pin capture preferences (optional)

The hook resolves a project from the plugin's `project` option, a mapping in
Claude Code settings, or `default_project` in the auto-memory user config — so a
working plugin install needs no separate mapping. Add an `autoMemory` block when
the user wants per-repository capture settings (folder, recall window, placement
conventions) or routing keys for the `am-*` skills. Ask before editing project
`.claude/settings.json` or user `~/.claude/settings.json`, and merge this block
without replacing existing settings:

```json
{
  "autoMemory": {
    "primaryProject": "<project-name>",
    "captureFolder": "sessions/<repo-name>",
    "checkpointOnCompact": true
  }
}
```

Do not tell the user to put this mapping in `.claude/settings.local.json` unless
they specifically want local-only settings: the current hook loader reads
`settings.json`, and supports `settings.local.json` as a project-level source.

## 5. Enable the capture reflexes (optional)

Ask whether the user wants the `auto-memory` output style. It teaches Claude to
search Auto Memory before recall questions, capture material decisions as typed
`decision` notes, and cite permalinks. Enable it by setting
`"outputStyle": "auto-memory-rs:auto-memory"` at the root of the same settings
file (not inside `autoMemory`), or select the `auto-memory` style via `/config`.
It is opt-in because it changes Claude's default behavior; the `am-*` skills work
without it.

## 6. Verify the hooks

Start a new Claude Code session in the vault. The plugin's `SessionStart` hook
should return a brief (or a first-run setup nudge if no project is selected).
After a compaction, the resumed brief reflects the extractive checkpoint that
`PreCompact` wrote; there is no separate post-compaction checkpoint request.

If configuration is incomplete, do not invent a project or silently write a
note. Ask the user to choose the target project.
