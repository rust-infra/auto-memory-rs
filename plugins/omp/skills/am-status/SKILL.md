---
name: am-status
description: Report the Auto Memory for omp configuration, hook health, recent omp checkpoints, active tasks, and open decisions.
---

# Auto Memory for omp status

Gather a concise diagnostic for this repository. Do not over-investigate.

## Gather

1. **CLI reachability.** Run `auto-memory --version`. If it does not resolve,
   report the CLI as unavailable and continue with the config checks. The hooks
   fail open, so a missing binary disables them without interrupting a session.

2. **Plugin config.** Read the nearest project `.omp/auto-memory.json`; keys are
   top-level. Report:
   - `project` / `projectId` (or note none is pinned — the default project is used)
   - `captureFolder` (default `omp/sessions`)
   - `recallTimeframe` (default `7d`)
   - `captureEvents` (default off)
   - `autoRecall` (default on, but blocked until mapped and trusted)
   - `autoCapture` (default on, but blocked until mapped and trusted)
   - `useHookFlow` (default on)
   - `captureMinChars` (default 80)
   - `rememberFolder`, when present (default `omp/remember` for `am-remember`)

   A malformed file fails closed in the extension: automatic recall and capture
   are disabled rather than merged partially. omp has no user-level mapping file
   in this port, and `secondaryProjects` is not read; say so rather than
   presenting them as configured.

3. **Core hook health.** Run
   `auto-memory hook status --harness omp --project-dir <repo-root>`.
   Report its inbox path, pending envelopes, archived envelopes, last flush,
   settings state, resolved primary project, capture-events state, capture
   folder, auto-memory version, and uv version. Inbox counts are global across
   supported harnesses; do not attribute a backlog solely to omp.

4. **Workspace trust and extension status.** `/am-status` shows the omp plugin's
   project mapping and effective automation state. `AUTO_MEMORY_OMP_TRUST_WORKSPACE=1`
   is required for automatic recall/capture; without it those features report
   `blocked (workspace not trusted)`, while manual `/am-recall` and `/am-capture`
   remain available with an explicit mapping.

5. **MCP and diagnostics.** Run `auto-memory doctor --json` and report the
   `config`, `index`, `projects`, and `project` checks (this port has no
   omp-specific doctor check). `doctor` exits non-zero when a check fails; the
   JSON report is still valid. Confirm `/mcp list` shows the `auto-memory` server
   when native MCP was configured (`.omp/mcp.json`, user
   `~/.omp/agent/mcp.json`, or the package's `.mcp.json`). The extension itself
   calls the `auto-memory` CLI for lifecycle hooks, recall, and capture.

6. **Auto Memory queries.** Scope each query to the configured project when one
   is pinned:
   - recent omp checkpoints: `metadata_filters={"type": "omp_session"}`,
     `page_size` 5
   - active tasks: `metadata_filters={"type": "task", "status": "active"}`
   - open decisions: `metadata_filters={"type": "decision", "status": "open"}`

## Present

Use this shape, writing "—" or a short note for anything you could not
determine rather than failing the whole report:

```text
Auto Memory for omp
- CLI: <version or unavailable>
- Project: <project/projectId or "default project (not pinned)">
- Capture folder: <captureFolder>
- Recall timeframe: <recallTimeframe>
- Event capture: <on | off>
- Auto recall: <on | blocked (no project mapping / workspace not trusted) | off>
- Auto capture: <on | blocked (no project mapping / workspace not trusted) | off>
- Hook flow: <on | off>
- Hook inbox: <path or unavailable>
- Pending envelopes: <count or unavailable>
- Archived envelopes: <count or unavailable>
- Last flush: <timestamp, never, or unavailable>
- Hook settings: <found | not found> (<path>)
- MCP server: <configured via native MCP | not configured>
- Recent checkpoints: <n>
    - <title> — <permalink>
    ...
- Active tasks: <n>
- Open decisions: <n>
```

If there are no checkpoints yet, say "none yet" and remind the user that the
omp extension writes an extractive `omp_session` checkpoint before compaction
and when an agent run settles (when automatic capture is enabled and trusted),
and `am-checkpoint` writes an authored checkpoint on request. Warn when event
capture is enabled and pending envelopes are accumulating or the last flush is
`never`, while noting that another harness may contribute to the shared counts.
Do not warn about an empty inbox when capture is disabled.
