# Auto Memory Skills

Generic skills for [Auto Memory](../README.md) — they teach an MCP-capable agent how to use
the local-first knowledge graph well. They are independent of any one harness: the same
`SKILL.md` files work in Claude Code, Codex, Tact, DeepSeek Harness, or any host that reads
skills and can reach the `auto-memory` MCP server.

This library is a port of the reference implementation's `skills/` directory at **v0.24.1**
(AGPL-3.0-or-later), adapted to this port's local-first surface: `basic-memory`/`bm` commands
become `auto-memory`, and cloud-, workspace-, and CI-only skills are not shipped. The plugin
packages (`plugins/claude`, `plugins/agents`, `plugins/tact`, `plugins/deepseek`) are the
lifecycle integration; these skills are the tool-surface guide.

## Skills

| Skill | What it does | When to use |
|---|---|---|
| **memory-tasks** | Structured task tracking that survives context compaction: typed `Task` notes with steps, status, and context. | Multi-step work (3+ steps), work that may outlast a context window, or resuming after compaction. |
| **memory-schema** | Schema lifecycle: find unschemaed notes, infer and edit definitions, validate, detect drift. | When structured note types (Task, Person, Meeting) need consistency. |
| **memory-reflect** | Review recent activity and fold lasting decisions, lessons, and facts into the notes they belong in. | 1–2× daily, on a heartbeat, or on request. |
| **memory-capture** | Capture a working thread's current state into one coherent note; re-capture rewrites it in place via `thread_id`. | Mid- or end-of-thread when decisions, insights, or context are worth keeping. |
| **memory-notes** | How to write well-structured notes: frontmatter, categorized observations, wiki-link relations, graph best practices. | When creating or improving notes, or as a format reference. |
| **memory-okf** | Make a project ready for OKF v0.2 export: find and fix blockers, then export and check the bundle. | Preparing a project for publishing or handoff. |
| **memory-metadata-search** | Search by custom frontmatter fields with equality, range, array, and nested filters. | Finding notes by status, priority, confidence, or any YAML field. |
| **memory-defrag** | Split bloated notes, consolidate scattered facts, resolve contradictions, retire stale content. Plans first; deletes only when told. | Weekly, or when the project feels messy. |
| **memory-curate** | Link orphan notes, propose typed relations, merge duplicates, audit tags and folders, build hub notes. | As notes accumulate and the graph needs connecting. |
| **memory-lifecycle** | Status transitions through folder organization; archive completed work. Archive, never delete. | Marking items complete or archiving entities. |
| **memory-ingest** | Turn transcripts, logs, or pasted documents into structured entities with approval. | Pasting a meeting transcript, conversation log, or external document. |
| **memory-research** | Web research synthesized into a structured entity, after checking for duplicates. | Asked to research a company, person, technology, or topic. |
| **memory-literary-analysis** | Analyze a complete literary work into a knowledge graph: schemas, entity seeding, chapter processing, cross-referencing, validation. | Full-text literary analysis, teaching resources, research projects. |
| **memory-continue** | Resume prior work by rebuilding context from `memory://` URLs, recent activity, and search. | Starting a session, or "continue with…", "back to…", "where were we?" |
| **memory-onboarding** | Guided setup for a new user: interview, blueprint, approval gate, schemas, templates, instruction notes, seed notes, assistant setup. | A new user, an empty or messy project, or context that should load every session. |

## Not ported

These upstream skills depend on surfaces this port deliberately does not ship:

| Upstream skill | Why it is absent |
|---|---|
| `memory-agents` | Basic Memory Cloud agents; no cloud runtime or `run_agent` tools locally. |
| `memory-quest` | Memory Quest verifies a Basic Memory Cloud account. |
| `memory-comark` | `::bm-*` components are rendered by Basic Memory Cloud; this port has no Comark renderer. |
| `memory-ci-capture` | CI delivery context (`bm ci collect`/`publish`) is cloud/CI-only. |

## Install

Connect the MCP server first; every skill assumes `write_note`, `read_note`, `search_notes`,
`build_context`, and the schema/posix tools are available:

```sh
auto-memory mcp --vault /absolute/vault --index /absolute/memory.db --project my-project
```

Then copy the skill directories into a root your host scans, or use the Skills CLI:

```sh
# Skills CLI, user-level (if your CLI supports this repository layout)
npx skills add rust-infra/auto-memory-rs/skills -g

# Manual, Claude Code
cp -R memory-* ~/.claude/skills/

# Manual, Codex/Tact shared agent root
cp -R memory-* ~/.agents/skills/

# Manual, DeepSeek Harness
mkdir -p ~/.dsh/skills && cp -R memory-* ~/.dsh/skills/
```

Start a new session, then invoke a skill by name (`/memory-tasks` in Claude Code,
`$memory-tasks` in Codex) or describe the task and let the agent pick it up.

The plugin packages under `plugins/` also ship `am-*` lifecycle skills. Installing both is
fine: use `am-checkpoint`/`am-orient` for handoffs and `memory-tasks`/`memory-schema`/etc. for
graph work. When two skills give the same note-writing guidance, prefer the host's plugin
skill for checkpoints and decisions and the generic skill for the structured workflow.

## Source and maintenance

- Upstream baseline: `basicmachines-co/basic-memory` **v0.24.1**, `skills/`.
- Adaptations: product/CLI names, local-only scope, this port's CLI syntax
  (`--start-line`/`--end-line`, `--path`, `type=` predicates), and the fact that only `.md`
  files are indexed (so literary source text is read with the shell, not `auto-memory cat`).
  `find` exits 1 when a page has no hits; its `--json` output is still `[]`.
- Keep changes aligned with the installed `auto-memory` version; the server's `man` tool and
  `memory://man/<tool>(3)` resources are authoritative for tool parameters.
