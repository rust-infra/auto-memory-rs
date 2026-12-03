---
title: Claude Code Session
type: schema
entity: ClaudeCodeSession
version: 1
schema:
  summary?: string, one-paragraph description of what happened in this Claude Code session
  changed_file?(array): string, files created, edited, deleted, or inspected
  verification?(array): string, checks run and their result
  decision?(array): string, decisions surfaced or created during the session
  blocker?(array): string, unresolved blockers or failed approaches
  next_step?(array): string, explicit cursor for the next Claude Code session
  produced?(array): Entity, notes or artifacts created or updated
settings:
  validation: warn
  frontmatter:
    project: string, the Auto Memory project this session belongs to
    started: string, when the session began or checkpoint was created
    ended?: string, when the session was checkpointed
    status?(enum, lifecycle of the checkpoint): [open, resumed, closed]
    cwd?: string, working directory for the session
    username?: string, operating-system user that created the checkpoint
    hostname?: string, host that created the checkpoint
    claude_session_id?: string, legacy Claude Code session identifier (read compatibility only)
    session_id?: string, exact host-provided session identifier (pair with agent)
    agent?: string, Claude Code harness identifier (claude-code)
    trigger?: string, compaction trigger or deliberate checkpoint source
    model?: string, active Claude model slug when known
    capture?(enum, how this checkpoint was produced): [extractive, deliberate, summarized]
---

# Claude Code Session

A Claude Code session note is a resumable checkpoint. It captures the thread
cursor: what changed, what was verified, what decisions matter, and what the next
Claude Code session should do first.

Both extractive and authored checkpoints record the host-provided `session_id`
and pair it with `agent: claude-code`. Legacy `claude_session_id` remains
accepted for existing notes; do not rewrite old checkpoints or infer missing
session ids.
