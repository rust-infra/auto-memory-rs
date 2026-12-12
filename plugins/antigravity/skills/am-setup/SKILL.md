---
name: am-setup
description: Set up Auto Memory for Antigravity at user or project level by mapping a project, seeding schemas, and preparing the MCP server and checkpoint policy.
---

# Auto Memory for Antigravity setup

Set up the current repository so Antigravity can orient from Auto Memory
and write checkpoints back into it. Keep the interview short, but always ask
before choosing where data will be written.

## Preconditions

Confirm Auto Memory is reachable before changing files:

1. Call `list_memory_projects` through the MCP server (the plugin mounts it; the
   host may prefix its tools with `mcp_`).
2. If the MCP tools are not available, run `auto-memory --version`.
3. If neither works, stop and tell the user to install `auto-memory` and the
   plugin package first:
   `agy plugin install /absolute/path/to/auto-memory-rs/plugins/antigravity`.
4. Run `auto-memory project list --json` and `auto-memory doctor --json` to see
   the registered projects, the index in use, and what is already configured.

## Interview

Ask the user to choose the mapping. Do not infer a write target from the
repository, the default project, the current directory, or previous local state.

- **Config level:** user-level `~/.gemini/config/auto-memory.json` or
  project-level `.agents/auto-memory.json`. Ask explicitly and recommend user
  level. Project settings override user settings key by key.
- **Project:** an existing registered project or a new vault to register. For a
  new vault, run `auto-memory project add <name> <absolute-vault-path>` only
  after the user confirms both the vault and the name.
- **Focus:** code/dev, research, writing, planning, or mixed. This is optional.
- **Session profile:** `coding` or `general`. Recommend `coding` for code/dev.
  Do not infer `coding` merely because the directory is a Git checkout; for
  mixed use, ask whether this repository should carry Git and pull-request
  context.
- **Capture folder:** default `antigravity/<repo-dir>`, derived from the Git
  top-level directory. Ask only for an explicit override.
- **Remember folder:** default `antigravity/remember`.
- **Placement conventions:** a short note about where decisions, tasks, and
  research notes go. Default decisions to `antigravity/decisions`.
- **Checkpoint on compact:** accepted for parity with other hosts but has no
  effect on Antigravity, which exposes no compaction lifecycle event. Default
  `true`; checkpoints are written deliberately with `am-checkpoint`.
- **Capture events:** whether lifecycle envelopes go to the local hook inbox.
  Default `true`; the SessionStart hook writes one per session and envelopes
  stay in the local inbox until `auto-memory hook flush` archives them. They
  never become graph notes.

For the `coding` profile, verify the directory is inside a Git repository.
Resolve a stable `repository` identifier such as `owner/name` from
`gh repo view --json nameWithOwner -q .nameWithOwner` or the origin remote, show
it to the user, and ask for confirmation. Do not guess when the remote is
missing or ambiguous. Coding checkpoints carry required repository, branch, SHA,
and working-directory metadata, plus pull-request fields when a PR exists.

For an existing project, inspect a few notes before summarizing its real
conventions. For a new or empty project, suggest a light convention instead of
creating empty folders.

## Apply

After confirming the plan, merge the `autoMemory` block into the chosen file.
Preserve unrelated keys and never overwrite the whole file:

```json
{
  "autoMemory": {
    "primaryProject": "<project-permalink>",
    "focus": "<focus>",
    "sessionProfile": "<general-or-coding>",
    "rememberFolder": "antigravity/remember",
    "recallTimeframe": "7d",
    "checkpointOnCompact": true,
    "captureEvents": true,
    "placementConventions": "Put decisions in antigravity/decisions/ and work checkpoints in antigravity/<repo-dir>/."
  }
}
```

Omit `captureFolder` to use `antigravity/<repo-dir>`; persist it only for an
explicit override. Persist `checkpointOnCompact` and `captureEvents` as JSON
booleans.

For a user-level coding setup, omit `sessionProfile` and `repository` from the
shared user file and keep both in the project file, so neither affects other
repositories. For a project-level setup, keep them in the same project file.

The plugin's `mcp_config.json` mounts `auto-memory mcp` over stdio and its
`skills/` directory publishes these skills, so no manual server entry is needed
when the plugin is installed. The shipped row passes no `--project`, so
`auto-memory mcp` resolves the project from `default_project` in
`~/.config/auto-memory/config.json`. After choosing the project:

- if this project should be the machine default, run
  `auto-memory project default <permalink>` (or register a new vault with
  `auto-memory project add <name> <vault> --default`);
- otherwise edit the installed
  `~/.gemini/config/plugins/auto-memory-agy/mcp_config.json` and add
  `"--project", "<permalink>", "--vault", "<vault-path>"` to the `memory` server's
  `args`.

A missing default and no `--project` is the usual reason a client connects but
shows no tools. If the user hand-wires instead, add the server with
`agy mcp add memory auto-memory mcp` (or a `mcpServers` entry in
`~/.gemini/config/mcp_config.json`) and place the skills under `.agents/skills/`
or `~/.gemini/config/skills/`.

Do not write another harness's settings file.

## Seed schemas

Read the schema files from the package (`<package-root>/schemas/`; this skill is
at `<package-root>/skills/am-setup/SKILL.md`, so the directory is two levels up).
Seed the session schema for the selected profile if it is missing:

- `coding-session.md` for `sessionProfile: coding`
- `antigravity-session.md` for `sessionProfile: general`

Then seed `decision.md` and `task.md` for both profiles. Write each with
`write_note`: `directory="schemas"`, `note_type="schema"`, schema frontmatter as
metadata, and the markdown body as content. Do not paste the YAML frontmatter
into the content.

Before seeding, restate the exact target project and ask for confirmation if it
differs from the selected primary project or routing is ambiguous.

## Verify

Before closing, prove the mapping works:

- Search the primary project for `type=schema`, page size 10; confirm the session
  schema is present.
- Run `auto-memory hook status --harness antigravity --project-dir <repo-root>` and
  confirm it finds this repository's settings and reports the selected project,
  session profile, repository, checkpoint-on-compact, and capture-events states.
  Its inbox fields describe the shared lifecycle trace; Antigravity writes a
  SessionStart envelope when `captureEvents` is on, but never delivers a
  post-compaction checkpoint request.
- Run `auto-memory doctor --json` and confirm the `config`, `index`, `projects`,
  and `project` checks; this port has no Antigravity-specific doctor check.
- Confirm the selected project is the default (`auto-memory project list` marks
  it) or that the installed `mcp_config.json` names it with `--project`; then
  confirm the host lists the Auto Memory MCP tools and the `am-*` skills.

Finish with the project mapping, schemas seeded or skipped, checkpoint policy,
capture choice, MCP status, and the verification result.
