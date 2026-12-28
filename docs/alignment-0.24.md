# Alignment with basic-memory 0.24.1

This document records what changed when `auto-memory-rs` moved its behavior baseline from
the reference implementation **0.23.2** to **0.24.1**, why each change was made, and which
parts of the 0.23.2 golden corpus were deliberately left untouched.

The short version: every local-first feature 0.24.x introduced is implemented, each with
tests, but a source-level 0.24.1 audit (2026-11-29) found further behavioral gaps. The
ranked list, evidence and **remediation status** are in
[parity-audit-2026-11-29.md](parity-audit-2026-11-29.md); the write-time vector refresh
gap recorded there was closed by H5 in the remediation pass. The cloud/workspace/Web
surface stays out of scope, as it has
been since the project's first spec.

## 1. How the baseline works now

`tests/golden/` still holds the **0.23.2** capture. It is not re-recorded, for two
reasons: it is the only independent evidence that the parser, indexer and search still
match the reference, and re-capturing it would invalidate every regression signal at once.

What changed instead is the *comparison*. Where 0.24.0 intentionally changes an observable
value, the replay test names the change, strips exactly the field or assertion it affects,
and pins the new behavior in a separate test:

| Corpus | What the replay ignores | Where the new behavior is pinned |
|---|---|---|
| `search/*` | absolute bm25 scores | `tests/mcp_cjk_search.rs`, order still exact |
| `search/text-boolean.json` | the score value | `tests/mcp_boolean_queries.rs` |
| `mcp/note-tools.json` | `checksum`, `updated_at` | `tests/mcp_revision_guard.rs` |
| `mcp/responses.json` | the same two fields | `tests/mcp_resources.rs` |
| suggestion lists in a miss | rank order (membership kept) | the search tests above |
| `parse/reference-parse.json` | metadata scalar *types* | `tests/mcp_metadata_filters.rs` |

A golden value that a change did **not** explain still fails. That is the property worth
protecting: the corpus stays authoritative about everything 0.24.0 did not touch.

## 2. What was added, by upstream change

### Security and protocol

| Upstream | Change |
|---|---|
| GHSA-4gfv-c2mm-mvj2 | A loopback HTTP bind rejects a foreign `Host`/`Origin`. `--allow-host`/`--allow-origin` widen it for a reverse proxy; a non-loopback bind logs a warning instead. |
| #1804 | `build_context` `depth` is bounded to 1–5. |
| #1805 | `read_content` answers only PNG/JPEG/WebP images. |
| #1683, #1688, #1641 | A refused `write_note`/`edit_note`/`move_note` is an MCP tool error (`isError: true`). `delete_note` on a missing note still answers `false`. |

### Revisions and token economy

| Upstream | Change |
|---|---|
| #1552, #1642, #1719 | `write_note`/`edit_note` take `expected_checksum`; a lost race writes nothing and answers `NOTE_REVISION_CONFLICT`. `read_note` gains `include_content`. |
| #1586 | Both tools report the note's real checksum instead of `null`. |
| #686, #1702 | `search_notes(compact=True)` and `build_context(compact=True)` drop bodies; compact context carries no `observations` key. |
| #1501 | `read_note(start_line, end_line)` returns numbered lines and the next range. |
| #1455 | Search results carry `content_length` and `content_truncated`. |

### Retrieval

| Upstream | Change |
|---|---|
| #1676 | `metadata_filters` accepts `$eq`/`$ne`/`$gt`/`$gte`/`$lt`/`$lte`/`$in`/`$contains`/`$exists`, bare operator names, and several operators per field. |
| #1455 | Frontmatter metadata keeps its JSON types (numbers are numbers). |
| #1683 | A boolean query runs as full text and is evaluated with one table-level `MATCH`, so `NOT` applies to the whole note. |
| #1294 | Chinese, Japanese, Korean, Thai, Lao, Tibetan, Myanmar and Khmer are indexed by character unigrams and bigrams in a `cjk_grams` column. |
| #1426 | Observations carry a valid-time qualifier (`@effective`, `@valid`, `@occurred`, `@due`, `@mentioned`), filterable with `valid_at`, `valid_overlaps`, `time_kind`. |
| #1558 | `search_notes(projects=[...])` scopes to chosen projects; merged rows carry `project`/`project_id`; a filtered vector search over-fetches. |

### Tools and protocol

| Upstream | Change |
|---|---|
| #1398 | `note_section` table; `cat`, `grep`, `ls`, `find`, `tail`, `man` MCP tools and CLI verbs. |
| #610 | Notes answer `resources/read`; the manual ships as resources; a `man` tool. |
| #1145 | A `getting_started` prompt. |
| #1031, #1036, #1037 | Every tool carries `readOnlyHint`/`destructiveHint`/`idempotentHint`/`openWorldHint`. |

### Data model

| Upstream | Change |
|---|---|
| #993 | `locked: true` makes a note read-only to the API. |
| #1246, #1514 | An ordinary Markdown link to a project file becomes a `links_to` relation. |
| #1344 | `relation.to_id` is `ON DELETE SET NULL`, so a deleted target leaves its inbound links unresolved rather than erasing them. |
| #1608 | A runtime that supplies an author stamps `created_by`/`updated_by`. |
| #1455 | `entity.format` records a file's media type. |

### Maintenance

| Upstream | Change |
|---|---|
| #1006, #1512 | `import document` extracts CSV, text and PDF into a sidecar note plus a run note. |
| #1422 | `wiki status|validate|rebuild` projects `index.md`/`log.md` navigation pages. |
| #1550 | `okf export|check` writes and validates an OKF v0.2 bundle. |
| #1254 | `prune` removes index entries the ignore rules now exclude. |
| #1414 | `project index NAME`; `status` reports readiness per stage. |

### Second pass: gaps the first pass claimed but did not close

The first pass over the changelog marked several items covered that were not. They were
found by re-reading all 161 numbered entries against the code, and are now implemented:

| Upstream | Change |
|---|---|
| #1259, #1718 | `write_note` probes the vector index on a create and reports similar existing notes, as a question. The floor is 0.70 rather than search's 0.55: on the default model almost any note's nearest neighbour clears 0.55. Linked notes are skipped, at most three are shown, and no scores are reported. |
| #1495 | A JSON read of a missing note carries `error: "NOTE_NOT_FOUND"`. |
| #1744 | An extracted sidecar carries `derived_from`, in frontmatter and as an authored relation line. |
| #1422, #1636 | Accepted changes land in a per-project journal, which the Wiki log reads. A delete's row is written before the entity goes away, and the reference is `SET NULL` so the row survives. |
| #1451 | A leading `---` block that is not a YAML mapping is indexed as plain markdown instead of dropping the file. The guard stands: the file is never rewritten, so it gets no permalink. |
| #1629 | A non-Markdown extension resolves to its exact file before the permalink candidates. |
| #1534 | An unindexed project answers "Project Index Required", not "no results". |
| #1533 | An unspaced CJK compound that finds nothing suggests a shorter term or spaces. |
| #1537 | An editor's scratch copy (`#note.md#`, `.#note.md`, `.swp`) is not a note. |
| #1539 | An escaped hash in `.bmignore` is a pattern, not a comment. |
| #1657 | `IT-644 cacheability` quotes only the punctuated word and requires every word, instead of becoming one exact phrase. |
| #1691 | A chunk key is content-addressed (`type:source_hash:index`), so an edit re-embeds only the text it changed. The owning search row travels in a new `row_key` column: `type:id` beside a hash can no longer encode a row id. A v1 database is upgraded in place, backfilling `row_key` from the old `type:id:index` key, so nothing is re-embedded by the migration. |
| #1555 | The ONNX reranker scores candidates eight at a time, which bounds the arena without changing a score. |

### Gaps that remain open

| Upstream | What is missing |
|---|---|
| #1335 | Done. Entity-body chunks split on headings and the size budget instead of one per bullet; an oversized section breaks at line boundaries. The 0.23.2 capture holds vectors for the per-bullet texts, so `tests/golden/vector/embeddings-0.24.json` was captured from the local ONNX runtime (`examples/capture_vectors.rs`). That capture is not self-certified: for the 33 chunk texts both captures cover, the two agree to 4.24e-04 per component and 0.99999963 cosine, inside the 5e-4 / 1e-5 the runtime test pins against the reference. Observation and relation chunk texts are unchanged, so `vector_golden` still compares them against the 0.23.2 corpus exactly — the reference remains an independent oracle there. Entity-body rankings could not be replayed (the recordings name documents that no longer exist); they are now derived in-test from the capture, which checks scoring, threshold, aggregation and ordering without re-recording anything. |
| #1788 | Done. Incoming chunks are staged in a temp table, then written to `search_vector_chunks` and `search_vector_embeddings` with set-based `INSERT ... SELECT` statements. |

### Upstream items that do not arise in this design

Each was checked against the code rather than assumed, and each is a property this port gets
by construction rather than by implementing the fix:

| Upstream | Why it does not arise |
|---|---|
| #1437 | An observation's address is namespaced under `observations/`, and a relation row carries its entity's permalink, so the two address spaces are disjoint and cannot collide as upstream's did. |
| #1446 | `status` walks the vault for a file count and reads counts from the index; it never opens a file to hash it, so a never-indexed project costs a directory walk. |
| #1557 | `rerank_and_paginate` is a pure function over rows the caller already fetched; paging past the pool reorders what it has and does not re-retrieve. |
| #1700, #1726 | There is no per-pass token budget, so no note is deferred and there is no deferred set for `reindex --embeddings` to loop over. The upstream cap exists to bound one ONNX batch; #1555 bounds that instead. |

## 3. What this port does differently, and why

Each of these is a deliberate difference, not a gap:

- **PDF extraction is bundled; Office extraction is opportunistic.** The reference drives
  Firecrawl's native `pdf-inspector` in a bounded subprocess. This port spawns its own
  hidden `__pdf-worker` child with the same source, page and output limits, a 30 s
  parent deadline, a 25 s CPU rlimit on Unix, a 512 MiB address-space rlimit on Linux,
  and one extraction at a time; malformed output and child failures are errors, and
  library unit tests fall back in-process when no worker binary is available. The body keeps the
  reference's page markers (`<!-- Page N -->` and `<!-- Page N: OCR required -->`); the
  sidecar carries the extraction summary, and the run note is the only home of the full
  page map (`unit: unicode_code_point`). The summary records the engine, engine version,
  extraction profile, canonical `options_hash`, classification, status, `extracted_at`,
  `duration_ms`, page/OCR counts and layout diagnostics. The run id is a UUIDv5 over the
  source entity id, source checksum and pipeline version plus, for PDFs, the engine,
  version, profile and options hash, so an engine upgrade or a limit change starts a new
  run instead of reusing an older provenance record. The map measures the extractor body;
  the port's authored
  `derived_from` line sits above it and is not part of a range. Office files still try
  `markitdown`/`pandoc`/`textutil`; when none is installed the sidecar records that
  explicitly, naming the missing tool. An empty sidecar would read as "this document has
  no text", which is a lie a model would act on.
- **Re-import checks the whole identity, and refuses to clobber edits.** A run is a no-op
  only when the source checksum, pipeline version and PDF extractor identity all still
  match. A pristine raw projection is refreshed automatically when they change. The run
  note fingerprints the sidecar bytes (`output.raw.checksum`); a sidecar edited or
  enriched after its run note was written is refused, matching the reference. This port
  keeps `--replace` as an explicit escape hatch. The source is read once, extracted from
  that snapshot, and re-read before anything is written, so a source replaced during
  extraction is rejected rather than recorded under stale provenance.
- **Enrichment is an explicit bounded pass.** `import document` never invokes a model.
  `import document-enrich` accepts at most 5 MiB of agent JSON, rejects unknown fields,
  validates page locators against the extraction's page count, and refuses to author
  trusted provenance. It rewrites only a raw sidecar whose run-note checksum still
  matches, then records `ready`/`needs_review` and an `agent_enriched` revision. Page
  citations become `sources` plus footnotes, and the frontmatter `derived_from` edge
  survives semantic parsing.
- **PDF process isolation matches the reference's shape.** The hidden `__pdf-worker`
  child applies a 25 s CPU rlimit on Unix and a 512 MiB address-space rlimit on Linux;
  macOS keeps the reference's no-op. The parent enforces the 30 s deadline, caps stdout
  and stderr, and holds one extraction at a time. The source (10 MiB), page (100) and
  output (5 MiB) limits are enforced in both paths, and changing any of them changes the
  options hash and therefore the run identity. One deliberate difference remains: the
  options hash covers those three enforced bounds rather than the reference's full
  worker-limit object.

The full implementation record, including the complex-layout fixture and its pinned
degradations, is in [pdf-ingestion.md](pdf-ingestion.md).

### PDF feature checklist

| Feature | Status |
|---|---|
| Text/scanned/image/mixed classification | Aligned (`classify_pdf_mem`, then the full pass). |
| Per-page markers and OCR-required markers | Aligned, including separator ownership and the final newline. |
| Source/page/output bounds | Aligned: 10 MiB, 100 pages, 5 MiB. |
| Extraction summary (`options_hash`, timestamps, duration, confidence, layout flags) | Aligned. |
| Page map on the run note only | Aligned: Unicode code-point ranges, body length and SHA-256, OCR markers keep a range. |
| Deterministic run identity over extraction inputs | Aligned: UUIDv5 over the reference identity inputs; the source entity id is deterministic from project + path and matches the indexed source. |
| Unchanged re-import no-op; changed engine/options/source starts a new run | Aligned. |
| Protect an edited or enriched sidecar | Aligned through the run note checksum; `--replace` is a port-only override. |
| Process isolation (memory, wall clock, CPU, concurrency) | Aligned through the hidden `__pdf-worker` child; Linux applies the memory rlimit, Unix the CPU rlimit, the parent the deadline/output caps, and a process lock the concurrency. |
| Options hash scope | Difference: hashes the three enforced limits; the reference hashes its full worker-limit object. |
| Source PDF as an indexed file entity and `derived_from` graph edge | Aligned: non-Markdown files are indexed as `note_type: file` entities; `derived_from` resolves to the source. |
| Source identity object (`source.file_path`, media type, entity id, size) | Aligned: the object carries kind, media type, deterministic entity id, path, checksum, size and storage ETag, and the source entity row exists. |
| Sidecar/run-note envelope (`schema_version`, `started_at`, entity id, raw revision kind, storage version) | Aligned shape: schema version, source object, run state, document id, raw revision kind and storage version are present; citation sources are emitted by `document-enrich`. |
| Provenance relation origin | Partial: the port writes an authored `derived_from` field/line; the reference projects the relation from `source.entity_external_id`. |
| Page citations (`locator`, `sources`, footnotes) | Aligned surface: `import document-enrich` validates bounded agent output and emits `locator` / `sources` / footnotes; the import itself does not invoke a model. |
| PDF metadata (title/author/subject/keywords) | Not persisted by the reference summary either; the note title is the source file name. |
| OCR execution | Both mark pages that need OCR; neither performs OCR in the import path. |
- **bm25 absolute scores differ from the 0.23.2 capture.** Adding the `cjk_grams` column
  changes FTS5's length normalization. Ranking, membership and `matched_chunk` are still
  pinned exactly; the score assertions now check the invariant that survives a rescale
  (negative scores, best-first order).
- **`--read-only` remains this port's own addition.** It hides the six mutating tools and
  refuses them; the annotations derive from the same predicate, so the hint and the
  enforcement cannot disagree.
- **SSE is the legacy compatibility transport.** `--transport sse` serves `GET /sse` plus
  `POST /messages/?session_id=…`; stdio and Streamable HTTP remain the default and the
  recommended transport.
- **Cloud and workspace CLI surfaces are ported (2026-12-28).** `cloud *` (login, logout,
  status, setup, promo, api-key, workspace, snapshot, restore, share, upload, pull, push,
  prune, check, sync, bisync, bisync-reset, sync-setup), `workspace` (redirect stub),
  `project set-cloud` / `project set-local`, and `tool list-workspaces` are implemented
  against the same HTTP endpoints and config keys as the reference. The MCP tool
  `list_workspaces` is still not advertised (the pinned 26-tool inventory stays unchanged);
  Web UI, `ci`, and cloud routing of MCP tool calls remain out of scope.

### Resolved gap: vector refresh is write-triggered when a runtime is attached

> **Status, 2026-11-29 remediation:** H5 closed this gap. An accepted MCP
> write/edit/move embeds immediately when a runtime is attached; `watch` and a
> full rebuild embed when a runtime is attached; a CLI pass with no runtime stays
> text-only until `reindex --embeddings`. The pre-remediation analysis below is
> kept as the audit record.

In 0.24.1 a new or edited note is embedded without an operator command:

- accepted note writes embed from the materialization job after the file is indexed
  (`basic_memory/index/note_content_materialization.py:848,852`, wired to the search service
  in `basic_memory/deps/services.py:566`);
- watched file edits embed inline (`basic_memory/index/local_runtime.py:224-244`);
- the `index_file` endpoint embeds synchronously
  (`basic_memory/api/v2/routers/knowledge_router.py:778`);
- `bm reindex` with neither `--search` nor `--embeddings` refreshes both
  (`basic_memory/cli/commands/db.py:293-294`).

This port writes `search_vector_chunks` / `search_vector_embeddings` only from
`Indexer::reindex_embeddings` (`src/indexing/service.rs:366`), reached through
`reindex --embeddings` (`src/main.rs:3338-3357`). The write, watch and plain `reindex` paths
update text rows only (`src/storage/store.rs:479`). Consequences:

- a note written through the CLI or MCP is absent from `--vector` / `--hybrid` results until
  `reindex --embeddings` runs;
- a plain `reindex` does not refresh vectors, unlike the reference's default;
- relations/moves that change chunk text leave stale chunks inert until that pass, because
  hydration drops `row_key`s that no longer exist in `search_index`.

The write path stayed text-only because the embedder is an optional ONNX dependency. H5
attached the provider to the write and watch paths and now embeds the accepted entity after
its text rows commit. A pass with no attached runtime remains text-only by design.

Further confirmed gaps — ignore-rule application, frontmatter merge on overwrite, permalink
collisions, filtered vector recall, valid-time in semantic search, prompt / resource coverage,
POSIX verbs, directory operations and others — are catalogued with evidence and a suggested
repair order in [parity-audit-2026-11-29.md](parity-audit-2026-11-29.md). Non-Markdown
indexing (H1) is now implemented.

## 4. Test coverage

The alignment added 12 test files. Each is named for the surface it covers, and each drives
the real binary rather than a mock:

| File | Covers |
|---|---|
| `tests/mcp_tool_errors.rs` | `isError` on refused mutations |
| `tests/mcp_revision_guard.rs` | `expected_checksum`, `include_content`, checksums |
| `tests/mcp_token_economy.rs` | `compact`, bounded reads, content lengths |
| `tests/mcp_metadata_filters.rs` | filter operators and typed metadata |
| `tests/mcp_boolean_queries.rs` | boolean routing and whole-note `NOT` |
| `tests/mcp_cjk_search.rs` | unsegmented-script search |
| `tests/mcp_valid_time.rs` | valid-time qualifiers and filters |
| `tests/mcp_project_scope.rs` | `projects`, attribution, unknown names |
| `tests/mcp_posix_tools.rs` | `cat`/`grep`/`ls`/`find`/`tail`/`man` |
| `tests/mcp_resources.rs` | resources, prompts, annotations |
| `tests/data_model_0_24.rs` | `locked`, Markdown links, unresolved inbound links |
| `tests/cli_posix.rs`, `tests/cli_ingest.rs`, `tests/cli_wiki_okf.rs`, `tests/cli_maintenance.rs` | the CLI verbs |

Unit tests live beside the code they pin: `src/application/{lines,posix,ingest,wiki,okf}.rs`,
`src/search/{filters,ngram}.rs`, `src/markdown/sections.rs`, `src/domain/valid_time.rs`,
`src/application/manual.rs`.

The third pass added `examples/capture_vectors.rs` (the #1335 capture tool) and
`tests/golden/vector/embeddings-0.24.json` (its output), plus `tests/embedding_reuse.rs`,
which pins #1691's observable: after a one-note edit, 62 of 63 chunks are reused and exactly
one is embedded. The second pass added
`tests/gaps_group_a.rs` (the #1259/#1495/#1744/#1422 journal
behaviors) and `tests/gaps_group_b.rs` (#1537/#1539 walks and ignore patterns), plus unit
tests beside `src/application/search_text.rs` (the two guidance branches) and
`src/search/query.rs` (#1657's preparation).

The suite is now **55 test binaries / 670 tests** (318 lib unit tests, 53 integration
binaries, and doc tests), and `./scripts/check-rust.sh` (format, clippy `-D warnings`, the full
suite, the doc build and the DSH plugin check) is green.

## 5. Skills and plugin assets

The behavior baseline was already 0.24.1; the plugin **skill** surface caught up in the same
window:

- Every shipped package (`plugins/claude`, `plugins/agents`, `plugins/tact`,
  `plugins/deepseek`, `dsh-plugin`) now carries the same eight `am-*` skills. Claude already
  had `am-setup`; the Codex-family packages gained `am-setup` and all packages gained
  `am-status`, which reports the resolved mapping, hook inbox/flush health, `doctor` checks,
  recent checkpoints, active tasks, and open decisions.
- The reference's harness-agnostic `skills/` library is ported as a local-first subset:
  fifteen `memory-*` skills under `skills/`, covering tasks, schemas, capture, continue,
  research, ingest, lifecycle, curate, defrag, reflect, notes, metadata search, OKF,
  literary analysis, and onboarding. The cloud/CI-only skills (`memory-agents`,
  `memory-quest`, `memory-comark`, `memory-ci-capture`) are intentionally absent.
- The Claude plugin also gained the optional `auto-memory` output style and the opt-in
  `manpage` schema seed from the reference plugin. The step-by-step installation of the
  reference's Pi integration is not ported; the engine still supports `--harness pi`.

`scripts/check-skills.sh` (wired into `scripts/check-rust.sh`) pins the generic library's
structural contract: every directory has a `SKILL.md`, its frontmatter `name` matches the
directory, and `skills/README.md` lists it.
