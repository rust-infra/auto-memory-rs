# Auto Memory for Claude Code

A Claude Code plugin that connects the local `auto-memory-rs` MCP server and
adds Claude-specific `SessionStart` / `PreCompact` hooks. It briefs each session
from the configured knowledge graph and asks Claude to write an authored,
immutable checkpoint after compaction.

## Install from this repository's marketplace

From a terminal:

```sh
claude plugin validate ./plugins/claude --strict
claude plugin validate .
claude plugin marketplace add .
claude plugin install auto-memory-rs@auto-memory \
  --config binary=/absolute/path/to/auto-memory \
  --config vault=/absolute/path/to/vault \
  --config index=/absolute/path/to/memory.db \
  --config project=my-project
```

Restart Claude Code (or run `/reload-plugins` in an open session). Verify with
`claude plugin list`; the skills appear as `/auto-memory-rs:am-orient`,
`/auto-memory-rs:am-checkpoint`, and the other `am-*` commands. Change the
installation values later with `claude plugin configure auto-memory-rs@auto-memory`
(the full `plugin@marketplace` id is required).

To try it without installing:

```sh
claude --plugin-dir "$PWD/plugins/claude"
```

The repository includes a native Claude Code marketplace at
`.claude-plugin/marketplace.json`. The existing `.agents/plugins/marketplace.json`
is for Codex-compatible hosts and is not Claude Code's marketplace catalog.

## Configure the MCP server and hooks

The plugin asks for the auto-memory executable, vault, index, and project during
installation. Set `binary` to `auto-memory` if it is on `PATH`, otherwise give its
absolute path. The bundled MCP server runs with `--vault`, `--index`, and
`--project`. Claude Code also exports those options to hook processes as
`CLAUDE_PLUGIN_OPTION_*`; the launchers forward `project` and `index` to
`auto-memory hook`, so briefs and checkpoints read the same index and project as
the MCP server. The hooks use `AUTO_MEMORY_BIN`, then the plugin's `binary`, then
`auto-memory` on `PATH`.

If the vault is not registered yet, register it before installing (or reinstall /
reconfigure the plugin afterwards):

```sh
auto-memory project add my-project /absolute/path/to/vault --default
```

`--default` also writes `default_project`, so a hook invocation outside the
plugin resolves the same project. Check the server with `claude mcp list`. The
plugin skills expect those MCP tools to be available.

## Configuration and data

Hook settings are read from `~/.claude/settings.json`,
`<repo>/.claude/settings.json`, and `<repo>/.claude/settings.local.json` under an
`autoMemory` object. The plugin's `project` option already supplies the project
for the MCP server and hooks; add `autoMemory` to customize capture and to give
the `am-*` skills routing keys such as `primaryProject` and `teamProjects`. For
example:

```json
{
  "autoMemory": {
    "primaryProject": "my-project",
    "captureFolder": "sessions/my-project",
    "recallTimeframe": "7d",
    "checkpointOnCompact": true,
    "placementConventions": "Put decisions in decisions/."
  }
}
```

Keep secrets out of this file. An MCP server entry belongs in Claude Code's
`mcpServers` configuration, not in the `autoMemory` mapping.

The hook commands are fail-open: if the binary is unavailable or indexing is
not configured, Claude Code continues without a briefing. Hook stdin and stdout
follow Claude Code's native hook contract. `PreCompact` captures the event; the
checkpoint request is delivered by the subsequent `SessionStart(trigger=compact)`.

## Package contents

- `.claude-plugin/plugin.json`: native Claude Code plugin metadata.
- `hooks/hooks.json`: Claude Code session and compaction hooks.
- `hooks/*.sh`: thin launchers into `auto-memory hook --harness claude`; they
  forward the plugin's `project` and `index` options and use `AUTO_MEMORY_BIN` or
  the plugin's `binary` option to select the executable.
- `skills/`: Claude-specific orientation, checkpoint, decision, remember, share,
  and writing workflows.
- `schemas/`: frontmatter schema references.

The skills and schemas are maintained as a host-specific copy of the shared
Codex-compatible package. Run `sh scripts/check-claude-plugin.sh` after changing
either tree; CI checks for drift.

## Uninstall

```sh
claude plugin uninstall auto-memory-rs@auto-memory
```

This removes the plugin installation. It does not remove the index, vault, MCP
configuration, or hook-captured notes.
