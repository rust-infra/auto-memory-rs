#!/bin/sh
# Validate the Claude Code plugin, its marketplace, and synced shared content.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

sh scripts/sync-claude-plugin.sh --check
claude plugin validate plugins/claude --strict
claude plugin validate . --strict
