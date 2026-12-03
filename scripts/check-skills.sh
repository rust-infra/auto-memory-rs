#!/bin/sh
# Validate the generic `skills/` library without needing an agent host.
#
# The library is a port of the reference `skills/` directory, so the things that
# can rot silently are structural: a directory without SKILL.md, frontmatter whose
# name drifts from its directory, or a skill missing from the README inventory.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

fail=0
bad() { printf 'FAIL %s\n' "$*" >&2; fail=1; }

[ -d skills ] || { bad "skills/ is missing"; exit 1; }

for dir in skills/*/; do
  [ -f "$dir/SKILL.md" ] || { bad "$dir has no SKILL.md"; continue; }
  name=$(awk '/^name:[[:space:]]*/{sub(/^name:[[:space:]]*/, ""); print; exit}' "$dir/SKILL.md")
  expected=$(basename "$dir")
  [ "$name" = "$expected" ] || bad "$dir/SKILL.md declares name '$name', expected '$expected'"
  grep -q '^description:[[:space:]]*[^[:space:]]' "$dir/SKILL.md" \
    || bad "$dir/SKILL.md has no description"
  grep -q "\*\*$expected\*\*" skills/README.md \
    || bad "skills/README.md does not list $expected"
done

if [ "$fail" -eq 0 ]; then
  printf 'skills check passed\n'
fi
exit "$fail"
