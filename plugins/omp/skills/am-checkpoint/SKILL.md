---
name: am-checkpoint
description: Create an immutable omp handoff in Auto Memory and return an exact am-orient resume command.
---

# Checkpoint omp Work

Create a durable, immutable handoff note for current omp work. Use this when
the user asks to checkpoint, wrap up, hand off, remember the work state, or
before a context compaction when the omp extension is not already capturing one.

## Gather

Read the nearest project `.omp/auto-memory.json`; top-level keys apply:

- `project` / `projectId`, with `projectId` winning when both are set
- `captureFolder`, default `omp/sessions`

Apply the `am-writing` skill before drafting the note.

Gather repo evidence:

- the original objective that started the thread and why it mattered
- the latest user intent, including corrections or scope changes that supersede
  the original objective
- the approach taken and why it solves the problem
- the current system state and practical impact
- tradeoffs, sharp edges, useful simplifications, and intentionally parked work
- `git status --short`
- current branch, repository root, current working directory, and Git SHA
- current pull request number, title, URL, state, base, and head when one exists
- changed files you touched
- tests or checks actually run
- failures or skipped checks
- decisions made in this thread
- unresolved blockers
- next action
- current username, hostname, and timestamp
- host-provided `session_id`, `agent`, `omp_branch_id`, `trigger`, and `model`
  values when available; treat them as opaque identity data and preserve exact
  non-empty values

Use direct, read-only evidence for repository and pull-request state. Do not
claim a test passed unless you ran it or the user supplied the result.

## Write

A checkpoint is a durable handoff, not a status dump or commit-by-commit
changelog. Every invocation creates a new checkpoint. Never edit, replace, or
append to an earlier checkpoint, even when the topic is unchanged.

Use the title:

`omp checkpoint - <UTC YYYY-MM-DDTHH-MM-SSZ> - <short topic>`

The UTC timestamp is part of the immutable checkpoint identity and avoids
filename-unsafe colons. If `write_note` reports a title collision, retry with
the smallest available numeric suffix such as ` - 2`. Never resolve a collision
by modifying the existing note.

Call `write_note` with the configured project, `overwrite=False`, and
`output_format="json"` on every attempt. When no project is configured, leave
the project argument unset so Auto Memory uses its default project. The
frontmatter `project` field is descriptive metadata and does not replace the
tool's project argument. Only accept a successful result with
`action: created`; treat `action: conflict` or `NOTE_ALREADY_EXISTS` as the
title collision above, and stop on any other action or error.

Write a note with:

- `title`: the timestamped checkpoint title above
- `directory`: configured `captureFolder` (default `omp/sessions`)
- `tags`: `["omp", "checkpoint"]`
- frontmatter:
  - `type: omp_session`
  - `status: open`
  - `project: <configured project if known>`
  - `cwd: <current cwd>`
  - `started: <current timestamp>`
  - `username: <current username>`
  - `hostname: <current hostname>`
  - `capture: deliberate`
  - `agent: omp`
  - `session_id: <host-provided omp session id>`, when supplied
  - `omp_branch_id: <host-provided omp branch id>`, when supplied
  - `trigger: <host-provided trigger>`, when supplied
  - `model: <host-provided model slug>`, when supplied

When a previous checkpoint for the same `agent: omp` and `session_id` exists,
add `- continues [[Exact previous checkpoint title]]` under `## Relations`.
Never infer same-chat lineage from repository, branch, topic, or timestamps
alone, and do not edit the previous immutable checkpoint.

Begin the body with `# <exact note title>`. Use these sections, omitting
optional ones that add no value:

- `## Summary`: one concrete sentence that does not merely repeat the title
- `## Story`: original objective -> latest user intent -> approach -> current
  state and impact in substantive prose
- `## Working State`: separate durable state from machine-local or fragile state
- `## Changed Files`, when paths are useful for resuming
- `## Verification`, for checks actually run and their outcomes
- `## References`, for verified repository, commit, pull-request, issue, spec,
  or documentation links
- `## Observations`
- `## Relations`, when the thread has an obvious graph target

Use observations to distill durable facts for structured recall:

- `[result]` for concrete outcomes
- `[decision]` for each decision made or preserved
- `[blocker]` for each unresolved blocker
- `[next_step]` for the one primary next action; include exactly one
- `[verification]` or `[changed_file]` only when the item is itself important
  project memory, not merely supporting detail

Put graph edges under `## Relations` using `- relation_type [[Target Note]]`.
Never represent a relation as an observation such as `[relates_to]`.

## Confirm

Reply with:

1. one sentence summarizing what the checkpoint preserves
2. the exact resume identifier selected from the successful JSON result
3. the one primary next action
4. exactly one fenced resume command as the final block:

```text
$am-orient "<exact returned resume identifier>"
```

Choose the first non-empty returned value in this order: `permalink`,
`file_path`, then `title`. Use the returned value verbatim; never construct or
guess a permalink or file path.
