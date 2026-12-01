---
name: am-status
description: Report the Auto Memory for Codex configuration, hook health, recent Codex checkpoints, active tasks, and open decisions.
---

# Auto Memory for Codex status

Gather a concise diagnostic for this repository. Do not over-investigate.

## Gather

1. **CLI reachability.** Run `auto-memory --version`. If it does not resolve,
   report the CLI as unavailable and continue with the MCP and config checks.
   The hooks fail open, so a missing binary disables them without breaking a
   thread.

2. **Plugin config.** Read `~/.codex/auto-memory.json`, then the nearest project
   `.codex/auto-memory.json`; project keys override user keys. Read the
   `autoMemory` block when present, otherwise the top-level keys. Report:
   - `primaryProject` (or note none is pinned — the default project is used)
   - `captureFolder` (default `codex/<repo-name>`)
   - `rememberFolder` (default `codex/remember`)
   - `recallTimeframe` (default `7d`)
   - `focus`
   - `sessionProfile` (default `general`) and `repository` (coding only)
   - `checkpointOnCompact` (default on)
   - `captureEvents` (default on)
   - `placementConventions`

   `secondaryProjects` is not read by this port; say so rather than presenting
   it as configured. A malformed file fails closed: capture and checkpointing
   are disabled rather than merged partially.

3. **Core hook health.** Run
   `auto-memory hook status --harness codex --project-dir <repo-root>`.
   Report its inbox path, pending envelopes, archived envelopes, last flush,
   settings state, resolved primary project, session profile, repository,
   checkpoint-on-compact, capture-events, capture folder, auto-memory version,
   and uv version. Inbox counts are global across supported harnesses; do not
   attribute a backlog solely to Codex. Treat the command's settings resolution
   as canonical for hook behavior; if it disagrees with the manually merged
   config, show the mismatch.

4. **MCP and hook registration.** Run `auto-memory doctor --json` and report the
   `config`, `index`, `projects`, `project` (when a project is pinned),
   `codex_mcp`, and `codex_hooks` checks. `doctor` exits non-zero when a check
   fails; the JSON report is still valid. Codex hooks must be reviewed and
   trusted before they run, and the MCP server must be registered as
   `mcp_servers.auto-memory-rs` in `~/.codex/config.toml`; name whichever part
   `doctor` reports as missing.

5. **Auto Memory queries.** Scope each query to `primaryProject` when one is
   pinned:
   - recent checkpoints: `metadata_filters={"type": "codex_session"}`,
     `page_size` 5
   - when `sessionProfile` is `coding`, also query
     `metadata_filters={"type": "coding_session", "repository":
     "<configured repository>"}`, then merge, deduplicate, sort newest first,
     and keep the newest five. Never run an unscoped coding-session query when
     the repository is missing.
   - active tasks: `metadata_filters={"type": "task", "status": "active"}`
   - open decisions: `metadata_filters={"type": "decision", "status": "open"}`

## Present

Use this shape, writing "—" or a short note for anything you could not
determine rather than failing the whole report:

```text
Auto Memory for Codex
- CLI: <version or unavailable>
- Project: <primaryProject or "default project (not pinned)">
- Capture folder: <captureFolder>
- Remember folder: <rememberFolder>
- Recall timeframe: <recallTimeframe>
- Focus: <focus or none>
- Session profile: <general | coding>
- Repository: <owner/name or none>
- Checkpoint on compact: <on | off>
- Event capture: <on | off>
- Hook inbox: <path or unavailable>
- Pending envelopes: <count or unavailable>
- Archived envelopes: <count or unavailable>
- Last flush: <timestamp, never, or unavailable>
- Hook settings: <found | not found> (<path>)
- MCP server: <registered | missing or issue>
- Hooks: <installed; trust review required | missing or issue>
- Recent checkpoints: <n>
    - <title> — <permalink>
    ...
- Active tasks: <n>
- Open decisions: <n>
```

If there are no checkpoints yet, say "none yet" and remind the user that
`PreCompact` writes an extractive checkpoint, with the post-compaction
`SessionStart` request as the fallback; both need a pinned project and
`checkpointOnCompact` on. Warn when event capture is
enabled and pending envelopes are accumulating or the last flush is `never`,
while noting that another harness may contribute to the shared counts. Do not
warn about an empty inbox when capture is disabled.
