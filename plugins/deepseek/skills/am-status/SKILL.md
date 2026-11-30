---
name: am-status
description: Report the Auto Memory for DeepSeek Harness configuration, index and MCP health, recent DeepSeek checkpoints, active tasks, and open decisions.
---

# Auto Memory for DeepSeek Harness status

Gather a concise diagnostic for this repository. Do not over-investigate.

## Gather

1. **CLI reachability.** Run `auto-memory --version`. If it does not resolve,
   report the CLI as unavailable and continue with the MCP and config checks.
   The hooks fail open, so a missing binary disables them without interrupting a
   session.

2. **Plugin config.** Read `$DSH_HOME/auto-memory.json` when `DSH_HOME` is set,
   otherwise `~/.dsh/auto-memory.json`; then the nearest project
   `.dsh/auto-memory.json`. Project keys override user keys. Read the
   `autoMemory` block when present, otherwise the top-level keys. Report:
   - `primaryProject` (or note none is pinned — the default project is used)
   - `captureFolder` (default `deepseek/<repo-name>`)
   - `rememberFolder` (default `deepseek/remember`)
   - `recallTimeframe` (default `7d`)
   - `focus`
   - `sessionProfile` (default `general`) and `repository` (coding only)
   - `checkpointOnCompact` (default on; honoured only by a hook host)
   - `captureEvents` (default on; honoured only by a hook host)
   - `placementConventions`

   `secondaryProjects` is not read by this port; say so rather than presenting
   it as configured. A malformed file fails closed: capture and checkpointing
   are disabled rather than merged partially.

3. **Core hook health.** Run
   `auto-memory hook status --harness deepseek --project-dir <repo-root>`.
   Report its inbox path, pending envelopes, archived envelopes, last flush,
   settings state, resolved primary project, session profile, repository,
   checkpoint-on-compact, capture-events, capture folder, auto-memory version,
   and uv version. Inbox counts are global across supported harnesses; do not
   attribute a backlog solely to DeepSeek.

   DSH is not a command-hook host today: the engine's inbox fields describe the
   shared lifecycle trace, but a DSH session does not produce envelopes and does
   not receive the post-compaction authored-checkpoint request. Say so plainly
   instead of implying the hooks ran.

4. **MCP health.** Run `auto-memory doctor --json` and report the `config`,
   `index`, `projects`, and `project` checks (this port has no DeepSeek-specific
   doctor check). `doctor` exits non-zero when a check fails; the JSON report is
   still valid. The DSH bundle mounts `auto-memory mcp` over stdio, so tools
   appear as `mcp__memory__*`; verify that the host lists them. The skills are
   installed through the bundle or one of DSH's skill roots
   (`$DSH_HOME/skills`, `~/.agents/skills`, `.dsh/skills`, `.agents/skills`).

5. **Auto Memory queries.** Scope each query to `primaryProject` when one is
   pinned:
   - recent checkpoints: `metadata_filters={"type": "deepseek_session"}`,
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
Auto Memory for DeepSeek Harness
- CLI: <version or unavailable>
- Project: <primaryProject or "default project (not pinned)">
- Capture folder: <captureFolder>
- Remember folder: <rememberFolder>
- Recall timeframe: <recallTimeframe>
- Focus: <focus or none>
- Session profile: <general | coding>
- Repository: <owner/name or none>
- Checkpoint on compact: <on | off> (configuration only)
- Event capture: <on | off> (configuration only)
- Hook inbox: <path or unavailable>
- Pending envelopes: <count or unavailable>
- Archived envelopes: <count or unavailable>
- Last flush: <timestamp, never, or unavailable>
- Hook settings: <found | not found> (<path>)
- MCP server: <mcp__memory__* listed | missing or unavailable>
- Hooks: not run by DSH; use am-orient and am-checkpoint on demand
- Recent checkpoints: <n>
    - <title> — <permalink>
    ...
- Active tasks: <n>
- Open decisions: <n>
```

If there are no checkpoints yet, say "none yet" and remind the user that on DSH
the authored handoff is written by running `am-checkpoint` deliberately; there is
no automatic `PreCompact` request until a hook host runs the shipped hooks. Do
not present pending-envelope counts as DSH activity.
