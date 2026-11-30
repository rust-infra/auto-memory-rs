#!/bin/sh
# Claude Code PreCompact launcher for Auto Memory.
# The hook engine records the lifecycle event; the compact SessionStart delivers
# the checkpoint request after compaction. Keep this hook fail-open.
bin="${AUTO_MEMORY_BIN:-${CLAUDE_PLUGIN_OPTION_BINARY:-auto-memory}}"
command -v "$bin" >/dev/null 2>&1 || exit 0

# Keep the checkpoint on the same index/project the plugin configured; see
# session_start.sh for the CLAUDE_PLUGIN_OPTION_* contract.
set -- hook pre-compact --harness claude
if [ -n "${CLAUDE_PLUGIN_OPTION_PROJECT:-}" ]; then
  set -- "$@" --project "$CLAUDE_PLUGIN_OPTION_PROJECT"
fi
if [ -n "${CLAUDE_PLUGIN_OPTION_INDEX:-}" ]; then
  set -- "$@" --index "$CLAUDE_PLUGIN_OPTION_INDEX"
fi
"$bin" "$@" || exit 0
exit 0
