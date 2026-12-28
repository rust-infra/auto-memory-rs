#!/bin/sh
# Validate the seven agent plugin packages against the engine they wrap.
#
# Cargo never sees these files, yet each package is the host-facing contract:
# eight skills, four schemas, one hook config, and a manifest. The packages are
# near-copies, so the failure mode is a copy that kept its source host's
# identity — a `dsh` command in the Antigravity package, a `--harness tact`
# shim under Codex, a mapping path that belongs to a sibling.
#
# This checks the invariants that are data, not prose:
#   1. exactly the canonical eight skill directories, each with matching frontmatter;
#   2. the manifest and hook config exist, and the host's session schema is present;
#   3. every `--harness` in a launcher names that package's own harness;
#   4. the package mentions its own mapping path and note type;
#   5. hook scripts carry no sibling host's environment token;
#   6. no package invokes another host's `plugin`/`mcp` CLI;
#   7. the known foreign remnants are gone.
#
# Exit 0 when clean. Runs in CI and from `scripts/check-rust.sh`.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

fail=0
say() { printf '%s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*" >&2; fail=1; }

SKILLS='am-checkpoint am-decide am-orient am-remember am-setup am-share am-status am-writing'

# check_pkg <package> <harness> <own-cli> <note-type> <session-schema>
#           <manifest> <hook-config> <mapping-path>...
check_pkg() {
  pkg=$1
  harness=$2
  own_cli=$3
  note_type=$4
  schema=$5
  manifest=$6
  hook_config=$7
  shift 7
  mappings=$*

  if [ ! -d "plugins/$pkg" ]; then
    bad "$pkg: plugins/$pkg is missing"
    return
  fi

  # 1. Canonical skills, no extras, frontmatter name matches the directory.
  expected=$(printf '%s\n' $SKILLS | sort)
  actual=$(find "plugins/$pkg/skills" -mindepth 1 -maxdepth 1 -type d \
    -exec basename {} \; 2>/dev/null | sort)
  if [ "$actual" != "$expected" ]; then
    bad "$pkg: skills/ must contain exactly the canonical eight am-* directories"
  fi
  for skill in $SKILLS; do
    file="plugins/$pkg/skills/$skill/SKILL.md"
    if [ ! -f "$file" ]; then
      bad "$pkg: $file is missing"
    elif ! grep -q "^name: $skill$" "$file"; then
      bad "$pkg: $file does not declare 'name: $skill'"
    fi
  done

  # 2. Manifest, hook config, and the host's own session schema.
  [ -f "plugins/$pkg/$manifest" ] || bad "$pkg: $manifest is missing"
  [ -f "plugins/$pkg/$hook_config" ] || bad "$pkg: $hook_config is missing"
  [ -f "plugins/$pkg/schemas/$schema" ] || bad "$pkg: schemas/$schema is missing"
  if [ "$pkg" = antigravity ] && [ ! -f "plugins/$pkg/mcp_config.json" ]; then
    bad "$pkg: mcp_config.json is missing"
  fi

  # 3. Launchers pass this package's harness, never a sibling's.
  for script in "plugins/$pkg"/hooks/*.sh; do
    [ -e "$script" ] || continue
    tokens=$(grep -o -- '--harness [A-Za-z0-9_-]*' "$script" || true)
    if [ -z "$tokens" ]; then
      bad "$pkg: $script never passes --harness"
      continue
    fi
    for token in $tokens; do
      case $token in
        --harness) ;;
        *)
          if [ "$token" != "$harness" ]; then
            bad "$pkg: $script passes --harness $token (expected $harness)"
          fi
          ;;
      esac
    done
    printf '%s\n' "$tokens" | grep -qx -- "--harness $harness" \
      || bad "$pkg: $script never passes --harness $harness"

    # 5. Environment tokens that belong to another host.
    if [ "$pkg" != claude ] && grep -q 'CLAUDE_PLUGIN_' "$script"; then
      bad "$pkg: $script uses a Claude plugin environment token"
    fi
    if [ "$pkg" != deepseek ] && grep -q 'DSH_HOME' "$script"; then
      bad "$pkg: $script uses DSH_HOME"
    fi
    for token in CODEX_HOME ANTIGRAVITY_HOME GEMINI_HOME TACT_HOME; do
      if grep -q "$token" "$script"; then
        bad "$pkg: $script uses foreign environment token $token"
      fi
    done
  done

  # 4. The package names its own mapping path and note type.
  for mapping in $mappings; do
    if ! grep -rqF "$mapping" "plugins/$pkg"; then
      bad "$pkg: no reference to its mapping path $mapping"
    fi
  done
  if ! grep -rq "$note_type" "plugins/$pkg"; then
    bad "$pkg: no reference to its note type $note_type"
  fi

  # 6. No sibling host's plugin/MCP CLI. `tact-ui` is a different binary and
  # does not match the `tact ` prefix.
  for other in claude codex dsh agy tact; do
    if [ "$other" = "$own_cli" ]; then
      continue
    fi
    if grep -rqE "(^|[^[:alnum:]_-])$other (plugin|mcp)([^[:alnum:]_-]|$)" "plugins/$pkg"; then
      bad "$pkg: invokes the $other plugin/mcp CLI"
    fi
  done

  say "ok   $pkg ($harness)"
}

check_pkg agents codex codex codex_session codex-session.md \
  .codex-plugin/plugin.json hooks/hooks.json .codex/auto-memory.json
check_pkg claude claude claude session session.md \
  .claude-plugin/plugin.json hooks/hooks.json .claude/settings.json
check_pkg deepseek deepseek dsh deepseek_session deepseek-session.md \
  .codex-plugin/plugin.json hooks/hooks.json .dsh/auto-memory.json
check_pkg tact tact tact tact_session tact-session.md \
  .codex-plugin/plugin.json hooks/hooks.json .tact/auto-memory.json
check_pkg antigravity antigravity agy antigravity_session antigravity-session.md \
  plugin.json hooks.json .agents/auto-memory.json .gemini/config/auto-memory.json
check_pkg pi pi pi pi_session pi-session.md \
  package.json package.json .pi/auto-memory.json
check_pkg omp omp omp omp_session omp-session.md \
  package.json package.json .omp/auto-memory.json

# Pi ships a package-loaded TypeScript extension rather than shell hook
# launchers; pin its harness directly in the extension entry point.
if [ -d plugins/pi ]; then
  if ! grep -rqF -- '"--harness", "pi"' plugins/pi/extensions; then
    bad "pi: extensions/ never passes --harness pi"
  fi
  if grep -rqE -- '"--harness", "(claude|codex|tact|deepseek|antigravity|omp)"' plugins/pi/extensions; then
    bad "pi: extensions/ passes a sibling harness"
  fi
  if ! grep -rqF -- 'registerMcpServer' plugins/pi/extensions; then
    bad "pi: extensions/ never registers Pi's native MCP server"
  fi
fi
if [ -d plugins/omp ]; then
  if ! grep -rqF -- '"--harness", "omp"' plugins/omp/extensions; then
    bad "omp: extensions/ never passes --harness omp"
  fi
  if grep -rqE -- '"--harness", "(claude|codex|tact|deepseek|antigravity|pi)"' plugins/omp/extensions; then
    bad "omp: extensions/ passes a sibling harness"
  fi
fi

# 7. Remnants that are never legitimate, wherever they appear.
if grep -rq 'Antigravity_HOME' plugins; then
  bad "plugins: found the misspelled Antigravity_HOME remnant"
fi
for pkg in agents claude tact antigravity; do
  [ -d "plugins/$pkg" ] || continue
  if grep -rq 'dsh-mcp-client' "plugins/$pkg"; then
    bad "$pkg: found the DeepSeek dsh-mcp-client token"
  fi
done

if [ "$fail" -ne 0 ]; then
  echo
  echo "agent plugin check failed." >&2
  exit 1
fi
echo "agent plugin check passed."
