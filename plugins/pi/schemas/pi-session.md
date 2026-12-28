---
title: Pi Session
type: schema
entity: PiSession
version: 1
schema:
  summary?: string, one-paragraph what happened in this Pi thread
  changed_file?(array): string, files created, edited, deleted, or inspected
  verification?(array): string, checks run and their result
  decision?(array): string, decisions surfaced or created during the thread
  blocker?(array): string, unresolved blockers or failed approaches
  next_step?(array): string, explicit cursor for the next Pi thread
  produced?(array): Entity, notes or artifacts created or updated
settings:
  validation: warn
  frontmatter:
    project: string, the Auto Memory project this session belongs to
    started: string, when the session began or checkpoint was created
    ended?: string, when the session was checkpointed
    status?(enum, lifecycle of the checkpoint): [open, resumed, closed]
    cwd?: string, working directory for the Pi thread
    username?: string, operating-system user that created the checkpoint
    hostname?: string, host that created the checkpoint
    session_id?: string, exact host-provided session identifier (pair with agent)
    agent?: string, agent harness identifier (pi for this host)
    pi_session_id?: string, legacy Pi session identifier (read compatibility only)
    pi_branch_id?: string, Pi branch identifier carrying the thread cursor
    pi_session_file?: string, machine-local Pi session transcript path when known
    trigger?: string, compaction trigger or deliberate checkpoint source
    model?: string, active Pi model slug when known
    capture?(enum, how this checkpoint was produced): [extractive, deliberate, summarized]
---

# Pi Session

A **PiSession** note is a resumable general checkpoint. It captures the thread
cursor: what changed, what was verified, what decisions matter, and what the
next Pi thread should do first.

Pi sessions are found by structured recall:
`search_notes(note_types=["pi_session"], metadata_filters={"type": "pi_session"}, after_date="7d")`.

New checkpoints from one Pi chat share `agent: pi` and `session_id`.
The extension overwrites its extractive checkpoint under a stable title keyed by
`session_id` and `pi_branch_id`, so one Pi branch keeps one resumable checkpoint
instead of accumulating near-duplicates. Authored `am-checkpoint` notes are
immutable and can link to a previous checkpoint with
`continues [[Previous checkpoint title]]`.

## What Goes In A PiSession

- **summary** - what happened.
- **changed_file** - changed or inspected paths that matter to resume.
- **verification** - commands actually run and their outcome.
- **decision** - choices made or surfaced.
- **blocker** - open failures, constraints, or rejected approaches.
- **next_step** - the next concrete action.

Validation is `warn` so checkpointing never blocks the user's flow.
