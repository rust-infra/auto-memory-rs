---
name: am-status
description: Show the Auto Memory plugin's current state for this project — configured project, capture folders, hook health, recent checkpoints, and active tasks.
disable-model-invocation: true
---

# Auto Memory status

Report the plugin's current state for this project, then present a concise
summary. This is a quick diagnostic — gather the facts and lay them out; do not
over-investigate.

## Gather

1. **CLI reachability.** Run `auto-memory --version`. If it does not resolve,
   report the CLI as unavailable and continue with the MCP and config checks.
   The hooks fail open, so a missing binary disables them without interrupting a
   session.

2. **Configuration.** Read `$CLAUDE_CONFIG_DIR/settings.json` when that variable
   is set, otherwise `~/.claude/settings.json`; then the nearest project
   `.claude/settings.json` and `.claude/settings.local.json`; project values
   override user-level values. Read the `autoMemory` block (a file without that
   key contributes nothing). Report:
   - `primaryProject` (or note none is pinned — the plugin's `project` option or
     the default project supplies it)
   - `teamProjects` — the share targets for `am-share`
   - `captureFolder` (default `sessions`)
   - `rememberFolder` (default `sessions/remember`)
   - `recallTimeframe` (default `3d`)
   - `focus`
   - `sessionProfile` (default `general`) and `repository` (coding only)
   - `checkpointOnCompact` — accepted for configuration parity, but it does not
     gate Claude Code's extractive checkpoint; when a project is pinned,
     `PreCompact` writes that checkpoint regardless
   - `captureEvents` (default on)
   - `placementConventions`

   `secondaryProjects` is not read by this port; say so rather than presenting
   it as configured. From the **root** settings object (not under `autoMemory`),
   report whether `outputStyle` is `auto-memory-rs:auto-memory` — the capture
   reflexes are on.

3. **Core hook health.** Run
   `auto-memory hook status --harness claude --project-dir <project-root>`.
   Report its inbox path, pending envelopes, archived envelopes, last flush,
   settings state, resolved primary project, session profile, repository,
   checkpoint-on-compact, capture-events, capture folder, auto-memory version,
   and uv version. Inbox counts are global across supported harnesses; do not
   attribute a backlog solely to Claude. Treat the command's settings resolution
   as canonical for hook behavior; if it disagrees with the manually merged
   config, show the mismatch.

4. **Plugin and MCP health.** Run `auto-memory doctor --json` and report the
   `config`, `index`, `projects`, `project` (when a project is pinned),
   `claude_mcp`, and `claude_hooks` checks. `doctor` exits non-zero when a check
   fails; the JSON report is still valid. `claude_hooks` should report that
   `SessionStart` supplies the brief and `PreCompact` writes the extractive
   checkpoint. If `claude_mcp` is not ok, the `am-*` skills will fail on their
   first tool call.

5. **Recent checkpoints.** Call `search_notes` with
   `metadata_filters={"type": "session"}`, `page_size` 5, scoped to
   `primaryProject` when one is pinned. When `sessionProfile` is `coding`, also
   query `metadata_filters={"type": "coding_session", "repository":
   "<configured repository>"}`, then merge, deduplicate, sort newest first, and
   keep the newest five. List them by title and permalink. Never run an
   unscoped coding-session query when the repository is missing.

6. **Active work.** Call `search_notes` with
   `metadata_filters={"type": "task", "status": "active"}` and
   `metadata_filters={"type": "decision", "status": "open"}`; report the counts.

When scoping these queries to `primaryProject`, pass it as `project`.

## Present

Lay it out like this, writing "—" or a short note for anything you could not
determine rather than failing the whole report:

```text
## Auto Memory status

- CLI:                  auto-memory <version or unavailable>
- Project:              <primaryProject, or "default project (not pinned)">
- Share targets:        <teamProjects keys joined, or "none">
- Capture folder:       <captureFolder>
- Remember folder:      <rememberFolder>
- Recall timeframe:     <recallTimeframe>
- Focus:                <focus or none>
- Session profile:      <general | coding>
- Repository:           <owner/name or none>
- Checkpoint on compact: <on | off> (configuration only)
- PreCompact:           extractive checkpoint (pinned project and usable transcript)
- Event capture:        <on | off>
- Output style:         <enabled | not enabled>
- Hook inbox:           <path or unavailable>
- Pending envelopes:    <count or unavailable>
- Archived envelopes:   <count or unavailable>
- Last flush:           <timestamp, never, or unavailable>
- Hook settings:        <found | not found> (<path>)
- Plugin MCP:           <ok | issue>
- Plugin hooks:         <ok | issue>
- Recent checkpoints:   <n>
    - <title> — <permalink>
    ...
- Active tasks:         <n>
- Open decisions:       <n>
```

If there are no checkpoints yet, say "none yet" and remind the user that
`PreCompact` writes an extractive checkpoint automatically, while `am-checkpoint`
writes a deliberate, authored handoff on request. A pinned project (or the
plugin's `project` option) is required for either one to land.

Warn when event capture is enabled and pending envelopes are accumulating or the
last flush is `never`, while noting that another harness may contribute to the
shared counts. Do not warn about an empty inbox when capture is disabled.
