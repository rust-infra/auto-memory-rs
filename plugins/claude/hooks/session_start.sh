#!/bin/sh
# Claude Code SessionStart launcher for Auto Memory.
# Keep the hook fail-open so a missing local index never interrupts a session.
bin="${AUTO_MEMORY_BIN:-${CLAUDE_PLUGIN_OPTION_BINARY:-auto-memory}}"
command -v "$bin" >/dev/null 2>&1 || exit 0

# Claude Code exports plugin userConfig values as CLAUDE_PLUGIN_OPTION_<KEY>.
# Forward the ones the hook understands so the brief queries the same index and
# project the bundled MCP server was configured with.
set -- hook session-start --harness claude
if [ -n "${CLAUDE_PLUGIN_OPTION_PROJECT:-}" ]; then
  set -- "$@" --project "$CLAUDE_PLUGIN_OPTION_PROJECT"
fi
if [ -n "${CLAUDE_PLUGIN_OPTION_INDEX:-}" ]; then
  set -- "$@" --index "$CLAUDE_PLUGIN_OPTION_INDEX"
fi
"$bin" "$@" || exit 0
exit 0
