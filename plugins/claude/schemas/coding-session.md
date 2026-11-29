---
title: Coding Session
type: schema
entity: CodingSession
version: 1
schema:
  summary?: string, one-paragraph description of what happened in this coding session
  changed_file?(array): string, files created, edited, deleted, or inspected
  verification?(array): string, checks run and their result
  decision?(array): string, decisions surfaced or created during the session
  blocker?(array): string, unresolved blockers or failed approaches
  next_step?(array): string, explicit cursor for the next coding session
  produced?(array): Entity, notes or artifacts created or updated
settings:
  validation: warn
  frontmatter:
    repository: string, stable repository identifier (for example owner/name)
    repo_root: string, absolute checkout path
    cwd: string, working directory at checkpoint time
    branch: string, current Git branch
    git_sha: string, current commit SHA
    pull_request_number?: string, pull request number when one exists
    pull_request_title?: string, pull request title
    pull_request_url?: string, canonical pull request URL
    pull_request_state?(enum, pull request state at checkpoint time): [open, closed, merged]
    pull_request_base?: string, pull request base branch
    pull_request_head?: string, pull request head branch
    username?: string, operating-system user that created the checkpoint
    hostname?: string, host that created the checkpoint
    session_id?: string, exact host-provided session identifier (pair with agent)
    agent?: string, agent harness identifier such as claude-code, codex, pi, tact, or deepseek
    claude_session_id?: string, legacy Claude Code session identifier (read compatibility only)
    codex_session_id?: string, legacy Codex session identifier (read compatibility only)
    codex_turn_id?: string, Codex turn identifier
    turn_id?: string, Tact, Pi, or DeepSeek turn identifier
    trigger?: string, compaction trigger or deliberate checkpoint source
    model?: string, active model slug when known
    capture?(enum, how this checkpoint was produced): [extractive, deliberate, summarized]
---

# Coding Session

A coding-session note is a resumable checkpoint with required Git identity. Search
it by structured metadata, especially the stable `repository` identifier; do not
use text similarity as a substitute for that identity.

Before continuing, compare the recorded repository, branch, SHA, pull request,
and changed files with live repository evidence. Report drift rather than
assuming the checkpoint still describes the checkout.
