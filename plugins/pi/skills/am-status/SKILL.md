---
name: am-status
description: Report the Auto Memory for Pi configuration, hook health, recent Pi checkpoints, active tasks, and open decisions.
---

# Auto Memory for Pi status

Gather a concise diagnostic for this repository. Do not over-investigate.

## Gather

1. **CLI reachability.** Run `auto-memory --version`. If it does not resolve,
   report the CLI as unavailable and continue with the config checks. The hooks
   fail open, so a missing binary disables them without interrupting a session.

2. **Plugin config.** Read the nearest project `.pi/auto-memory.json`; keys are
   top-level. Report:
   - `project` / `projectId` (or note none is pinned — the default project is used)
   - `captureFolder` (default `pi/sessions`)
   - `recallTimeframe` (default `7d`)
   - `captureEvents` (default off)
   - `autoRecall` (default on, but blocked until mapped and trusted)
   - `autoCapture` (default on, but blocked until mapped and trusted)
   - `useHookFlow` (default on)
   - `captureMinChars` (default 80)
   - `mcpEnabled` (default on, but registration requires a trusted Pi project)
   - `mcpExposure` (default `deferred`; `direct` or `codemode`)
   - `rememberFolder`, when present (default `pi/remember` for `am-remember`)

   A malformed file fails closed in the extension: automatic recall and capture
   are disabled rather than merged partially. Pi has no user-level mapping file
   in this port, and `secondaryProjects` is not read; say so rather than
   presenting them as configured.

3. **Core hook health.** Run
   `auto-memory hook status --harness pi --project-dir <repo-root>`.
   Report its inbox path, pending envelopes, archived envelopes, last flush,
   settings state, resolved primary project, capture-events state, capture
   folder, auto-memory version, and uv version. Inbox counts are global across
   supported harnesses; do not attribute a backlog solely to Pi.

4. **Workspace trust and extension status.** `/am-status` shows the Pi package's
   project mapping and effective automation state. Automatic recall/capture run
   when Pi trusts the project (`ctx.isProjectTrusted()`) or when
   `AUTO_MEMORY_PI_TRUST_WORKSPACE=1` is set; without either trust source those
   features report `blocked (workspace not trusted)`, while manual `/am-recall`
   and `/am-capture` remain available with an explicit mapping.

5. **MCP and diagnostics.** Run `auto-memory doctor --json` and report the
   `config`, `index`, `projects`, and `project` checks (this port has no
   Pi-specific doctor check). `doctor` exits non-zero when a check fails; the
   JSON report is still valid. When `mcpEnabled` is on (default), the extension
   registers the native Pi MCP server `auto-memory` on session start/config
   refresh if the project is trusted (`ctx.isProjectTrusted()`) and Pi exposes
   `pi.registerMcpServer`; args pin the configured project or fall back to
   `default_project`, with `mcpExposure`. Confirm the server in `/mcp` inside Pi
   (source: the extension), or say `pi mcp list` only shows file-configured
   servers because shell commands do not load extensions. A `.pi/mcp.json` or
   user-level entry named `auto-memory` overrides the extension registration.
   The extension itself calls the `auto-memory` CLI for lifecycle hooks, recall,
   and capture; MCP tools are separate.

6. **Auto Memory queries.** Scope each query to the configured project when one
   is pinned:
   - recent Pi checkpoints: `metadata_filters={"type": "pi_session"}`,
     `page_size` 5
   - active tasks: `metadata_filters={"type": "task", "status": "active"}`
   - open decisions: `metadata_filters={"type": "decision", "status": "open"}`

## Present

Use this shape, writing "—" or a short note for anything you could not
determine rather than failing the whole report:

```text
Auto Memory for Pi
- CLI: <version or unavailable>
- Project: <project/projectId or "default project (not pinned)">
- Capture folder: <captureFolder>
- Recall timeframe: <recallTimeframe>
- Event capture: <on | off>
- Auto recall: <on | blocked (no project mapping / workspace not trusted) | off>
- Auto capture: <on | blocked (no project mapping / workspace not trusted) | off>
- Hook flow: <on | off>
- Workspace trust: <on (Pi project trust or env) | off>
- MCP server: <registered by extension (exposure: ...) | off (mcpEnabled: false) | not registered (untrusted project / Pi lacks registerMcpServer / config error) | file entry (pi mcp list)>
- MCP exposure: <mcpExposure>
- Hook inbox: <path or unavailable>
- Pending envelopes: <count or unavailable>
- Archived envelopes: <count or unavailable>
- Last flush: <timestamp, never, or unavailable>
- Hook settings: <found | not found> (<path>)
- Recent checkpoints: <n>
    - <title> — <permalink>
    ...
- Active tasks: <n>
- Open decisions: <n>
```

If there are no checkpoints yet, say "none yet" and remind the user that the
Pi extension writes an extractive `pi_session` checkpoint on compaction/settle
when automatic capture is enabled and trusted, and `am-checkpoint` writes an
authored checkpoint on request. Warn when event capture is enabled and pending
envelopes are accumulating or the last flush is `never`, while noting that
another harness may contribute to the shared counts. Do not warn about an empty
inbox when capture is disabled.
