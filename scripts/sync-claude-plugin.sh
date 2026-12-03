#!/bin/sh
# Sync the host-neutral/common skills and schemas into the Claude Code plugin.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
mode=${1:-}
[ -z "$mode" ] || [ "$mode" = "--check" ] || {
  printf 'usage: %s [--check]\n' "$0" >&2
  exit 2
}

# These skills are shared conceptually but contain host-specific filesystem and
# session wording, so transform from the canonical Codex copy in one place.
for name in am-decide am-remember am-share am-writing; do
  source="plugins/agents/skills/$name/SKILL.md"
  target="plugins/claude/skills/$name/SKILL.md"
  tmp=$(mktemp)
  sed -e 's/Codex/Claude Code/g' \
      -e 's/auto-memory.json/settings.json/g' \
      -e 's|~/.codex/|~/.claude/|g' \
      -e 's|\.codex/|.claude/|g' \
      -e 's|\.claude/settings.json`; project keys override user keys:|.claude/settings.json`; read routing keys under `autoMemory`, with project\n   values overriding user-level values:|' \
      -e 's|\.claude/settings.json`; project keys override user keys\. Resolve:|.claude/settings.json`; read routing keys under `autoMemory`, with project\n   values overriding user-level values. Resolve:|' \
      -e 's/codex\//sessions\//g' \
      -e 's/"codex"/"claude-code"/g' \
      -e 's/agent: codex/agent: claude-code/g' \
      -e 's/agent=codex/agent=claude-code/g' "$source" > "$tmp"
  if [ "$mode" = "--check" ]; then
    if ! cmp -s "$tmp" "$target"; then
      rm -f "$tmp"
      printf 'FAIL %s drifted from %s\n' "$target" "$source" >&2
      exit 1
    fi
    rm -f "$tmp"
  else
    mkdir -p "$(dirname "$target")"
    mv "$tmp" "$target"
  fi
done

for name in decision task; do
  source="plugins/agents/schemas/$name.md"
  target="plugins/claude/schemas/$name.md"
  if [ "$mode" = "--check" ]; then
    cmp -s "$source" "$target" || {
      printf 'FAIL %s drifted from %s\n' "$target" "$source" >&2
      exit 1
    }
  else
    cp "$source" "$target"
  fi
done

for required in \
  plugins/claude/skills/am-checkpoint/SKILL.md \
  plugins/claude/skills/am-orient/SKILL.md \
  plugins/claude/skills/am-setup/SKILL.md \
  plugins/claude/skills/am-status/SKILL.md \
  plugins/claude/schemas/coding-session.md \
  plugins/claude/schemas/session.md; do
  [ -f "$required" ] || { printf 'FAIL missing %s\n' "$required" >&2; exit 1; }
done

if grep -rnE 'Codex|codex_session|codex_turn_id|~/.codex|\.codex/|basicMemory' \
  plugins/claude/skills plugins/claude/schemas/session.md; then
  printf 'FAIL Claude package contains Codex-only wording in host-specific files\n' >&2
  exit 1
fi
