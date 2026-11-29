#!/bin/sh
# Claude Code SessionStart launcher for Auto Memory.
# Keep the hook fail-open so a missing local index never interrupts a session.
bin="${AUTO_MEMORY_BIN:-${CLAUDE_PLUGIN_OPTION_BINARY:-auto-memory}}"
command -v "$bin" >/dev/null 2>&1 || exit 0
"$bin" hook session-start --harness claude || exit 0
exit 0
