---
name: am-status
description: Report the Auto Memory for Tact configuration, hook health, recent Tact checkpoints, active tasks, and open decisions.
---

# Auto Memory for Tact status

Gather a concise diagnostic for this repository. Do not over-investigate.

## Gather

1. **CLI reachability.** Run `auto-memory --version`. If it does not resolve,
   report the CLI as unavailable and continue with the MCP and config checks.
   The hooks fail open, so a missing binary disables them without interrupting a
   session.

2. **Plugin config.** Read `~/.tact/auto-memory.json`, then the nearest project
   `.tact/auto-memory.json`; project keys override user keys. Read the
   `autoMemory` block when present, otherwise the top-level keys. Report:
   - `primaryProject` (or note none is pinned — the default project is used)
   - `captureFolder` (default `tact/<repo-name>`)
   - `rememberFolder` (default `tact/remember`)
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
   `auto-memory hook status --harness tact --project-dir <repo-root>`.
   Report its inbox path, pending envelopes, archived envelopes, last flush,
   settings state, resolved primary project, session profile, repository,
   checkpoint-on-compact, capture-events, capture folder, auto-memory version,
   and uv version. Inbox counts are global across supported harnesses; do not
   attribute a backlog solely to Tact. Treat the command's settings resolution
   as canonical for hook behavior; if it disagrees with the manually merged
   config, show the mismatch.

4. **Plugin, MCP, and hook registration.** Run `auto-memory doctor --json` and
   report the `config`, `index`, `projects`, and `project` checks (this port has
   no Tact-specific doctor check). `doctor` exits non-zero when a check fails;
   the JSON report is still valid. When `tact-ui` is on `PATH`, run
   `tact-ui plugin list` and `tact-ui hooks list`; report whether
   `auto-memory-tact` is installed and whether its hooks are trusted. An
   untrusted hook never runs. The MCP server is declared in the user-level
   `~/.tact/.mcp.json` under `mcpServers.auto-memory-rs`; say whether that entry
   exists.

5. **Auto Memory queries.** Scope each query to `primaryProject` when one is
   pinned:
   - recent checkpoints: `metadata_filters={"type": "tact_session"}`,
     `page_size` 5. Also query `metadata_filters={"type": "codex_session"}`
     and merge it as legacy checkpoints from a shared vault, then deduplicate
     and sort newest first.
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
Auto Memory for Tact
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
- Plugin: <installed | missing | unavailable>
- Hooks: <trusted | needs review | unavailable>
- MCP server: <registered in ~/.tact/.mcp.json | missing>
- Recent checkpoints: <n>
    - <title> — <permalink>
    ...
- Active tasks: <n>
- Open decisions: <n>
```

If there are no checkpoints yet, say "none yet" and remind the user that the
post-compaction `SessionStart` asks for an authored `am-checkpoint`; that request
needs a pinned project and `checkpointOnCompact` on. Warn when event capture is
enabled and pending envelopes are accumulating or the last flush is `never`,
while noting that another harness may contribute to the shared counts. Do not
warn about an empty inbox when capture is disabled.
