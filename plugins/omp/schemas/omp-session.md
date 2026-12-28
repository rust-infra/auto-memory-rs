---
title: omp Session
type: schema
entity: OmpSession
version: 1
schema:
  summary?: string, one-paragraph what happened in this omp thread
  changed_file?(array): string, files created, edited, deleted, or inspected
  verification?(array): string, checks run and their result
  decision?(array): string, decisions surfaced or created during the thread
  blocker?(array): string, unresolved blockers or failed approaches
  next_step?(array): string, explicit cursor for the next omp thread
  produced?(array): Entity, notes or artifacts created or updated
settings:
  validation: warn
  frontmatter:
    project: string, the Auto Memory project this session belongs to
    started: string, when the session began or checkpoint was created
    ended?: string, when the session was checkpointed
    status?(enum, lifecycle of the checkpoint): [open, resumed, closed]
    cwd?: string, working directory for the omp thread
    username?: string, operating-system user that created the checkpoint
    hostname?: string, host that created the checkpoint
    session_id?: string, exact host-provided session identifier (pair with agent)
    agent?: string, agent harness identifier (omp for this host)
    omp_session_id?: string, legacy omp session identifier (read compatibility only)
    omp_branch_id?: string, omp branch identifier carrying the thread cursor
    omp_session_file?: string, machine-local omp session transcript path when known
    trigger?: string, compaction trigger or deliberate checkpoint source
    model?: string, active omp model slug when known
    capture?(enum, how this checkpoint was produced): [extractive, deliberate, summarized]
---

# omp Session

An **OmpSession** note is a resumable general checkpoint. It captures the thread
cursor: what changed, what was verified, what decisions matter, and what the
next omp thread should do first.

omp sessions are found by structured recall:
`search_notes(note_types=["omp_session"], metadata_filters={"type": "omp_session"}, after_date="7d")`.

New checkpoints from one omp chat share `agent: omp` and `session_id`.
The extension overwrites its extractive checkpoint under a stable title keyed by
`session_id` and `omp_branch_id`, so one omp branch keeps one resumable
checkpoint instead of accumulating near-duplicates. Authored `am-checkpoint`
notes are immutable and can link to a previous checkpoint with
`continues [[Previous checkpoint title]]`.

## What Goes In An OmpSession

- **summary** - what happened.
- **changed_file** - changed or inspected paths that matter to resume.
- **verification** - commands actually run and their outcome.
- **decision** - choices made or surfaced.
- **blocker** - open failures, constraints, or rejected approaches.
- **next_step** - the next concrete action.

Validation is `warn` so checkpointing never blocks the user's flow.
