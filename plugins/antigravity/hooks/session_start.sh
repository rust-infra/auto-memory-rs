#!/bin/sh
# Thin launcher for the Antigravity SessionStart hook.
#
# The logic lives in `auto-memory hook session-start`; this script only bridges
# Antigravity's strict stdout contract to it. Antigravity parses stdout as
# protojson and fails open on anything that is not a SessionStartHookResult, so
# a missing binary or an empty result still emits `{}`.
bin="${AUTO_MEMORY_BIN:-auto-memory}"
if ! command -v "$bin" >/dev/null 2>&1; then
  printf '{}\n'
  exit 0
fi
output=$("$bin" hook session-start --harness antigravity)
case "$output" in
  '{'*) printf '%s\n' "$output" ;;
  *) printf '{}\n' ;;
esac
exit 0
