# Antigravity CLI adapter — feature playbook

Goal: adapt `auto-memory-rs` to the Antigravity CLI (`agy`) so an Antigravity plugin can
deliver a SessionStart brief from the local index, expose the `am-*` skills, and mount the
MCP server. Smallest change: one new harness identity in the existing profile/settings
engine plus one new plugin package; no core storage/search changes.

## Architect sketch (accepted)

Two shapes were on the table:

| Shape | What it is | Verdict |
|---|---|---|
| A. Profile-table extension | `Harness::Antigravity` + `ANTIGRAVITY` profile + a `SessionStartOutput` dialect field; settings loader reuses `load_agent_dir_settings` with separate user/project directory names; one plugin package. | Chosen. One owner per difference, no duplicated engine, existing tests keep working. |
| B. Standalone Antigravity hook module | Separate normalization/output/settings code beside `src/hooks/*`. | Rejected. Duplicates the brief/checkpoint engine and drifts from every harness fix. |

Accepted contract (verified against the installed `agy` binary):

- `--harness antigravity`, source id `antigravity`, note type `antigravity_session`.
- stdin is camelCase: `conversationId` → session id, `transcriptPath`, `modelName`; no trigger,
  no turn id.
- SessionStart stdout is strict protojson: `{"injectSteps":[{"systemMessage":{"systemMessage":"…"}}]}`.
  Unknown keys fail open, so raw text would silently drop the brief.
- No PreCompact event exists; `checkpoint_after_compaction` stays false and the package ships
  no pre-compact shim. Checkpoints are written by `am-checkpoint` on request.
- Mapping: user `~/.gemini/config/auto-memory.json`; project nearest
  `<root>/.agents/auto-memory.json`; `autoMemory` block (whole-document fallback).
- Native plugin layout: root `plugin.json`, root `hooks.json`, `skills/`, `mcp_config.json`;
  install with `agy plugin install <dir>`, which copies to `~/.gemini/config/plugins/<dir>`.

## Throughput checkpoint

- **Blocking first steps.** The wire contract (stdin field names, strict stdout shape, plugin
  layout) is fixed before either writer starts. Done with the real `agy` binary.
- **Independent workstreams.** Engine (`src/hooks/{profiles,event,settings}.rs`, `src/main.rs`,
  `tests/hook.rs`) is the lead's. Package + docs (`plugins/antigravity/**`, README,
  docs/hooks.md, docs/integration-guide.md, docs/README.md, specs/config-discovery-spec.md)
  is a delegate's. Disjoint file sets.
- **Shared mutable state.** None: the delegate does not run cargo, touch git, or write engine
  files; the lead does not write package/doc files while the delegate runs. Worktree is
  skipped for the package slice because the file sets are disjoint and a fresh worktree would
  rebuild the fastembed/ort dependency tree; the delegate works in this checkout and the lead
  reviews the diff.
- **Smallest safe decomposition.** Two workers. Engine changes are one coupled unit; package
  and docs are mechanical copies with host-specific prose. No further split.

## Playbook steps (verbatim from `playbooks/feature.md`)

1. Trace the affected subsystem. — done.
2. `architect` for the shape. — done; sketch above.
3. Write the throughput checkpoint as four todo items. — done above.
4. Delegate code-writing with a specific scope (file paths, data shape, success criteria).
   — attempted: one `pstack:poteto-agent` (sonnet) owned the package + docs slice while the
   lead owned the engine. The agent's model channel failed authentication
   (`403 … OpenCode Go subscription … has ended`) and produced no files, so the lead
   finished the slice as a labelled single pass. Independent review is recorded below.
5. Verify on the matching surface.
6. Rebase into small, ordered commits. — skip: the user did not ask to commit or push.
7. If the design is contested, `interrogate` before shipping. — skip: not contested; the
   contract was measured against the real `agy` binary.
8. Run Opening a PR. — skip: the user did not ask for a PR.

## Verification plan

- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --all-targets --locked` (or the targeted subsets while iterating).
- `agy plugin validate plugins/antigravity --json` (real loader, zero errors).
- End-to-end: feed a captured real Antigravity SessionStart payload to
  `auto-memory hook session-start --harness antigravity` and parse the JSON output.

## Review

- Independent review: BLOCKED for the delegated implementation (the subagent model channel
  returned 403). The lead reviewed the diff, and the real `agy` loader validates the package.
  Re-run an independent review when the subagent provider is available.
