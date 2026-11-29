#!/bin/sh
# Claude Code PreCompact launcher for Auto Memory.
# The hook engine records the lifecycle event; the compact SessionStart delivers
# the checkpoint request after compaction. Keep this hook fail-open.
bin="${AUTO_MEMORY_BIN:-${CLAUDE_PLUGIN_OPTION_BINARY:-auto-memory}}"
command -v "$bin" >/dev/null 2>&1 || exit 0
"$bin" hook pre-compact --harness claude || exit 0
exit 0
