---
name: am-status
description: Report the Auto Memory for Antigravity configuration, index and MCP health, recent Antigravity checkpoints, active tasks, and open decisions.
---

# Auto Memory for Antigravity status

Gather a concise diagnostic for this repository. Do not over-investigate.

## Gather

1. **CLI reachability.** Run `auto-memory --version`. If it does not resolve,
   report the CLI as unavailable and continue with the MCP and config checks.
   The hooks fail open, so a missing binary disables them without interrupting a
   session.

2. **Plugin config.** Read `~/.gemini/config/auto-memory.json`, then the nearest
   project `.agents/auto-memory.json`; project keys override user keys. Read the
   `autoMemory` block when present, otherwise the top-level keys. Report:
   - `primaryProject` (or note none is pinned — the default project is used)
   - `captureFolder` (default `antigravity/<repo-name>`)
   - `rememberFolder` (default `antigravity/remember`)
   - `recallTimeframe` (default `7d`)
   - `focus`
   - `sessionProfile` (default `general`) and `repository` (coding only)
   - `checkpointOnCompact` (configuration only — Antigravity has no compaction
     event, so nothing fires)
   - `captureEvents` (default on; effective for the SessionStart hook)
   - `placementConventions`

   `secondaryProjects` is not read by this port; say so rather than presenting
   it as configured. A malformed file fails closed: capture and checkpointing
   are disabled rather than merged partially.

3. **Core hook health.** Run
   `auto-memory hook status --harness antigravity --project-dir <repo-root>`.
   Report its inbox path, pending envelopes, archived envelopes, last flush,
   settings state, resolved primary project, session profile, repository,
   checkpoint-on-compact, capture-events, capture folder, auto-memory version,
   and uv version. Inbox counts are global across supported harnesses; do not
   attribute a backlog solely to Antigravity.

   Antigravity runs the SessionStart hook: the engine's inbox fields describe
   the shared lifecycle trace, and a session writes a SessionStart envelope when
   `captureEvents` is on. Antigravity has no PreCompact event, so it never
   delivers the post-compaction authored-checkpoint request; say that plainly
   instead of implying a checkpoint was requested.

4. **MCP health.** Run `auto-memory doctor --json` and report the `config`,
   `index`, `projects`, and `project` checks (this port has no Antigravity-specific
   doctor check). `doctor` exits non-zero when a check fails; the JSON report is
   still valid. The plugin mounts `auto-memory mcp` over stdio, so the host lists
   its tools (it may prefix them with `mcp_`). The shipped row passes no
   `--project`, so confirm `default_project` is set in
   `~/.config/auto-memory/config.json` or that the installed `mcp_config.json`
   names the project; a missing project is the usual reason the client connects
   with no tools. The skills load from the plugin's `skills/`, or from
   `.agents/skills/` / `~/.gemini/config/skills/` when hand-wired.

5. **Auto Memory queries.** Scope each query to `primaryProject` when one is
   pinned:
   - recent checkpoints: `metadata_filters={"type": "antigravity_session"}`,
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
Auto Memory for Antigravity
- CLI: <version or unavailable>
- Project: <primaryProject or "default project (not pinned)">
- Capture folder: <captureFolder>
- Remember folder: <rememberFolder>
- Recall timeframe: <recallTimeframe>
- Focus: <focus or none>
- Session profile: <general | coding>
- Repository: <owner/name or none>
- Checkpoint on compact: <on | off> (configuration only; no compaction event)
- Event capture: <on | off> (SessionStart only)
- Hook inbox: <path or unavailable>
- Pending envelopes: <count or unavailable>
- Archived envelopes: <count or unavailable>
- Last flush: <timestamp, never, or unavailable>
- Hook settings: <found | not found> (<path>)
- MCP server: <Auto Memory tools listed | missing or unavailable>
- Hooks: SessionStart brief active; no automatic checkpoint request
- Recent checkpoints: <n>
    - <title> — <permalink>
    ...
- Active tasks: <n>
- Open decisions: <n>
```

If there are no checkpoints yet, say "none yet" and remind the user that on
Antigravity the authored handoff is written by running `am-checkpoint`
deliberately; there is no automatic compaction request. Inbox counts are shared
across harnesses, so do not present a pending-envelope count as Antigravity
activity without checking.
