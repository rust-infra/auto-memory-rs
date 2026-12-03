#!/bin/sh
# Validate the Claude Code plugin, its marketplace, and synced shared content.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

sh scripts/sync-claude-plugin.sh --check

# The Claude CLI is not on every runner; the sync check above and the launcher
# assertions below still run, so the shipped content is verified either way.
if command -v claude >/dev/null 2>&1; then
  claude plugin validate plugins/claude --strict
  claude plugin validate . --strict
else
  printf 'skipping: the claude CLI is not installed\n'
fi

# Claude Code exports plugin userConfig values to hook processes as
# CLAUDE_PLUGIN_OPTION_<KEY>. The launchers must forward project/index to the
# CLI; otherwise the brief queries the default index while the MCP server uses
# the configured one. Stub the binary and assert the exact argv.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' 0 1 2 15
cat > "$tmp/auto-memory" <<'STUB'
#!/bin/sh
printf '%s\n' "$@" > "$ARGS_FILE"
STUB
chmod +x "$tmp/auto-memory"

for entry in session_start:session-start pre_compact:pre-compact; do
  name=${entry%%:*}
  verb=${entry#*:}
  : > "$tmp/$name.args"
  ARGS_FILE="$tmp/$name.args" \
    AUTO_MEMORY_BIN="$tmp/auto-memory" \
    CLAUDE_PLUGIN_OPTION_PROJECT='my project' \
    CLAUDE_PLUGIN_OPTION_INDEX='/tmp/my index.db' \
    sh "plugins/claude/hooks/$name.sh" </dev/null
  expected=$(printf '%s\n' hook "$verb" --harness claude --project 'my project' --index '/tmp/my index.db')
  actual=$(cat "$tmp/$name.args")
  if [ "$actual" != "$expected" ]; then
    printf 'FAIL %s.sh did not forward plugin options\n--- expected ---\n%s\n--- actual ---\n%s\n' \
      "$name" "$expected" "$actual" >&2
    exit 1
  fi
done
