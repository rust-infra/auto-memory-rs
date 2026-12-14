# 0.24.1 Parity Audit — 2026-11-29

- **Reference:** basic-memory **0.24.1**, PyPI wheel, source read from
  `/tmp/bm241/extract/basic_memory` (0.24.0 in the local uv cache matches where checked).
- **Port:** `feat/close-0.24-gaps` working tree.
- **Method:** source-level comparison on three independent tracks (CLI/config, MCP surface,
  write/index and retrieval). Each finding was read on both sides; confidence is marked
  "verified" (code read on both sides) or "inferred" (a consequence of verified code).
- **Scope excluded:** cloud, workspace, Web and `ci` surfaces (out of scope by project
  decision); the write-time embedding gap is recorded separately in
  [alignment-0.24.md](alignment-0.24.md) §3.

This audit does **not** claim 0.24.1 parity. The items below are ordered by user impact.

## Remediation status (working tree, 2026-11-29)

Scope decision from the operator: **Markdown-only indexing** was the original 2026-11-29
scope; H1 was implemented on 2026-12-14. The other gaps are being fixed in batches.

Fixed in this pass, each with a regression test:

- **H2** ignore rules: the global `<config dir>/.bmignore` and the project `.gitignore`
  are loaded, indexing scans (`reconcile`, full rebuild) now apply them, and `status`
  counts the same set.
- **H3** frontmatter merge on `write_note`: existing-file frontmatter and content
  frontmatter survive an overwrite/create; only `title`/`type`/`permalink` are derived.
- **H4** permalink collisions: desired permalinks are suffixed (`-1`, `-2`, …), an
  existing note keeps its stored permalink on overwrite, and a write whose path differs
  only by case targets the existing note (reference `detect_potential_file_conflicts`).
- **H5** write-path, watch and CLI embeddings: an accepted MCP write/edit/move embeds
  the note immediately when an embedding runtime is attached; `watch` (with runtime
  flags or `--embeddings`) embeds its startup reconcile and every accepted batch;
  `full_rebuild` refreshes vectors when a runtime is attached. Deletes clear the
  entity's vectors. A Watch/CLI pass with no runtime stays text-only until a later
  `reindex --embeddings`.
- **H6** default search type: an un-typed `search_notes` call uses
  `default_search_type` (new config key), else `hybrid` when an embedding runtime is
  attached, else `text`; Boolean queries stay text.
- **H7** valid-time filters now travel into the semantic legs and count as search
  criteria.
- **H8** vector/hybrid admission widens on aggregated rows, measures
  exhaustion in chunks, treats row-type restriction as a filter, and widens the hybrid
  leg too. Filtered candidates are admitted by querying the text filters directly for
  each candidate key, so the old 50,000-row filter-only page can no longer drop a match.
- **H9** `bm_parse_semantics: false` suppresses observation/relation parsing; an
  ingestion sidecar's authored `derived_from` still yields its provenance edge.
- **H12** prompt/resource/HTTP surface: four reference prompts (with their arguments),
  `memory://ai_assistant_guide`, `resources/templates/list`, the `local/<project>` URI
  spelling, HTTP resources/prompts/instructions capabilities, and the
  `basic_memory_diagnostics` alias.
- **POSIX read tools** `tail` now lists recently changed notes with `timeframe`/`lines`;
  `find` takes `meta`, `name`, `depth`, page/page_size; `cat` takes `identifier`,
  `max_tokens` and `include_frontmatter`; `man` takes `page`/`query`; `ls` and `grep`
  paginate, and `grep(semantic=true)` uses the attached runtime.
- **H10 (Markdown scope)** directory move/delete use the index snapshot rather than a
  disk walk, and a directory delete refuses the whole directory when any note is locked.
- **Metadata/tag filters** follow the reference semantics: a bare `null` means
  `is_null`, a bare array means `contains` all entries, `$between` and implicit
  `$is_null` parse, and dot/hyphen metadata paths quote each segment. `tags` ANDs every
  requested tag against the owning note, and `note_types` resolves an observation row
  through its owning entity.
- **Compact/ordering** `compact=true` also drops `content_length`/`content_truncated`,
  and observation rows report `category`/`file_path` instead of prose-derived
  title/permalink. Cross-project results order by `abs(score)` like the reference.
- **Relation-search repair** single/directory deletes, reconcile/rebuild prune passes,
  and moved notes refresh the surviving relation search rows.
- **Attribution** relation results fill `from_entity`/`to_entity` with endpoint
  permalinks, and search pages stamp integer `project_id` plus `project_external_id`
  (and the project name on a cross-project page).
- **`tag:` shorthand** is parsed at the tool boundary, merges with `tags`, strips the
  connectors, and leaves a tag-only request as a filter-only search.
- **Similar-note probe** uses the reference's 900-character body-after-frontmatter
  probe, excludes `generated` notes, and collapses chunk duplicates.
- **Watcher stale-object guard** a remove event whose path still exists on disk is
  ignored instead of deleting the entity.
- **Moves** preserve the destination body and other frontmatter; only the permalink key
  is materialized, and the entity's title/type survive the reindex.
- **Journal** records edit, move and edit-created notes; a locked delete no longer
  writes a journal row before failing.
- **Status** reports real embeddings readiness (`embeddable` / `embedded` counts)
  instead of a hard-coded `false`.
- **`embed: false`** per-entity opt-out is honored by `reindex --embeddings` and by the
  readiness counts.
- **`reindex` scope** without `--project`/`--vault` refreshes every registered
  project, `--search` limits the run to text, `--embeddings` to vectors, and a bare
  run with a configured runtime performs both passes.
- **`wiki`** accepts `--all`, `--dry-run`, and the `init`/`update` aliases;
  **`project remove`** accepts `--delete-notes` (removes the local directory) and
  refuses the cloud-only `--delete-local-files`.

- **Guarded writes** `write_note`/`edit_note` with `expected_checksum` hold an
  advisory vault lock across resolve, read, check, write and reindex, so concurrent
  callers cannot both pass the revision check.
- **CJK retrieval** a query with unsegmented-script text is one table-level MATCH that
  ANDs the word columns with each run's ordered bigram phrase; the index keeps n-grams
  per run with a boundary marker, so a later run's phrase is not broken by a character
  repeated earlier in the note.

- **CLI POSIX spellings** `cat` takes `--identifier`, `--max-tokens`,
  `--include-frontmatter` and `--json`; `find` takes repeatable `--meta`, `--name`,
  `--depth`, paging and `--json`; `ls` and `grep` paginate, and `grep --semantic` uses
  the embedding runtime; `man` takes `--page` and `--query`.

- **H11** a server started with `--project` stays constrained and ignores per-call
  project arguments, as the reference does; without it, `project`/`project_id` route
  each call (including a routed `search_notes` overriding `search_all_projects`), and
  `list_memory_projects`/`create_memory_project`/`delete_project` work. The initial
  default scope still comes from the registered vault or `default_project`, so an
  entirely empty index still needs `project add` before startup.

- **Config keys** the behavior booleans are accepted by `config set`/`unset`, persisted
  only when non-default, and applied: `permalinks_include_project` and
  `update_permalinks_on_move` shape generated permalinks, `index_changes=false`
  disables the watch loop, `write_note_overwrite_default`, `kebab_filenames`,
  `enable_posix_tools` and `format_on_save` change the MCP surface, and the stale
  `disable_permalinks` key is refused. `ensure_frontmatter_on_sync` remains accepted
  but not applied: the indexer does not rewrite user files.

Still open (next batches): `ensure_frontmatter_on_sync`.

The sections below are the original audit findings, kept as the evidence record.

## 1. High severity

### H1. Non-Markdown files are not indexed

**Remediation (2026-12-14): fixed.** The scan, watcher and reconcile paths now use
`indexable_files`; non-Markdown files load as `note_type: file` entities with
`{content_type, format}` metadata and no permalink/body. The watcher accepts them,
move preserves the entity and raw bytes, and prune/rebuild keep them. `derived_from`
resolves to the source entity. Regression tests:
`indexing::document::non_markdown_files_load_as_file_entities`,
`watch_golden::a_non_markdown_move_preserves_the_entity_and_raw_bytes`, and
`cli_ingest::a_pdf_source_is_an_entity_and_derived_from_resolves`. Structured
enrichment keeps the same edge: `cli_ingest::an_enriched_pdf_cites_pages_and_keeps_the_source_edge`.

The reference scans every eligible file in a project — Markdown, `.markdown`, PDF, Office,
images, canvas, CSV and so on — and creates an entity with `content_type` / `format` for each
(`index/local_project.py:236-298`, `file_types.py:33-60`). The port's scans, watcher and
directory operations all require the `.md` extension (`src/indexing/document.rs:182-215`,
`src/indexing/watcher.rs:321`, `src/adapters/mcp/server.rs:1400,1549`).

Impact: attachments and non-Markdown notes are absent from `list_directory`, `find`, search and
the graph; directory move/delete leaves them behind. Verified.

### H2. Indexing scans ignore `.bmignore` and `.gitignore`; the wrong ignore file is read

Reference: the global `<data dir>/.bmignore` plus the project `.gitignore` are loaded
(`ignore_utils.py:88-96,205-258`) and applied to project scans, watcher and prune
(`index/local_project.py:238,283`).

Port: `reconcile` and `full_rebuild` walk with `markdown_files()` and apply **no** ignore rules
(`src/indexing/service.rs:309`, `src/indexing/rebuild.rs:74`); only the watcher filters events,
and it reads `<vault>/.bmignore` rather than the global file (`src/indexing/watcher.rs:114-118,
163`). `prune` uses `IgnoreRules`, so prune and reindex disagree about what is indexable.

Impact: explicit reindex indexes files the user excluded; a user-global ignore file has no
effect. Verified.

### H3. `write_note(overwrite=True)` discards existing frontmatter

Reference partial writes merge the current file's frontmatter with the write's keys; only a
full-document PUT replaces it (`services/note_preparation.py:433-476`,
`mcp/tools/write_note.py:416-420`). The port rebuilds a fresh mapping from
title/type/permalink plus the caller's `metadata` (`src/application/note.rs:253-292`); the old
file is read only for the lock check.

Impact: overwriting a note silently drops tags, `created`, schema/custom fields and any
frontmatter keys carried by the content. Verified.

### H4. Permalink collisions end in a raw SQLite error after the file is written

Reference resolves collisions by suffixing `-1`, `-2`, … until the permalink is free
(`services/note_preparation.py:276-295`) and has a dedicated path-conflict result for moves
(`services/note_content_writes.py`). The port generates the path-derived permalink
(`src/indexing/document.rs:35-45`) and inserts it under the unique
`(permalink, project_id)` index (`src/storage/store.rs:494-556`, `src/storage/schema.rs:105-106`).

Impact: creating a note at a moved note's old path (default `update_permalinks_on_move=false`),
or any duplicate generated permalink, writes the file and then fails reindexing with
`UNIQUE constraint failed: entity.permalink, entity.project_id`. Reproduced with a temporary
test during this audit. Verified.

### H5. Vector refresh is not write-triggered

Recorded fully in [alignment-0.24.md](alignment-0.24.md) §3. The reference embeds after accepted
writes, watched edits, `index_file`, and a plain `bm reindex`; the port writes vectors only from
`reindex --embeddings`. A newly written note is absent from vector/hybrid search until that
command runs. Verified.

### H6. MCP `search_notes` defaults to text even when embeddings are available

Reference: `config.default_search_type` → `hybrid` when the semantic runtime is available →
`text` (`mcp/tools/search.py:218-240`). Port: hardcoded `"text"`
(`src/adapters/mcp/server.rs:1833`); no `default_search_type` config exists.

Impact: clients that attach an embedding runtime still get keyword-only default searches.
Verified.

### H7. Valid-time filters are not wired into semantic retrieval or criteria detection

Reference treats `valid_at` / `valid_overlaps` / `time_kind` as filters in the vector admission
path and as legal search criteria (`schemas/search.py:178-217`,
`repository/search_reader.py:1183-1211`). The port's `vector_options` omits all three
(`src/adapters/mcp/helpers.rs:223-241`) and `has_search_criteria` ignores them
(`helpers.rs:244-262`).

Impact: hybrid/vector silently ignore valid time; a temporal-only request answers
"No Search Criteria". Verified.

### H8. Filtered semantic/hybrid retrieval under-fetches

Three compounding differences:

1. The default `entity_types=["entity"]` filter is not counted as a structured filter
   (`src/search/vector.rs:248-258`), so the window is read once even though observation and
   relation chunks can crowd it. The reference treats row types as vector admission inside the
   index (`repository/search_reader.py:1183-1211`).
2. The widening loop decides "exhausted" by comparing **aggregated rows** to the **chunk**
   window (`src/search/vector.rs:608`); many chunks collapsing into few rows look exhausted.
   The reference compares chunk counts and widens on accumulated rows
   (`search_reader.py:1213-1304`).
3. Filtered searches still intersect against a filter-only FTS page capped at 50,000 rows
   (`src/search/vector.rs:300-329,792-815`); the reference asks whether each candidate is
   admitted, with no page cap (#1431/#1746).

Impact: semantic/hybrid pages can come back empty or short although matches exist, especially
on large or heavily filtered vaults. Verified.

### H9. `bm_parse_semantics: false` is ignored

The port writes the marker into ingest sidecars and the Wiki log
(`src/application/ingest.rs:328-346`, `src/application/wiki.rs:307`), but the parser never reads
it (`src/markdown/parser.rs:16-40`; grep finds no handling anywhere in `src/markdown` or
`src/indexing`). The reference suppresses observation/relation parsing for such notes
(`markdown/entity_parser.py:374-382`).

Impact: raw extracted text can mint observations and relation edges, polluting the graph and
search rows. Verified.

### H10. Directory move/delete walk the disk and delete per file; no lock preflight

**Remediation (2026-12-14): partial.** Directory operations now read the indexed
`directory_rows` snapshot and handle `note_type: file` entities with rename/remove plus
`IndexService`, so non-Markdown sources and sidecars move/delete with their directory.

Directory operations use `markdown_files()` on the filesystem (`src/adapters/mcp/server.rs:1400,
1549`), so they miss non-Markdown entities and never-indexed-but-ignored files. Deletes run one
file at a time and a locked note fails only that file, leaving siblings deleted.

Reference snapshots indexed entities (all content types), rejects the whole directory with 423
when any accepted note is locked (`indexing/directory_delete_runner.py:193-219,288-312`), and
moves markdown plus regular files (`indexing/directory_moves.py:74-115`).

Impact: partial destructive operations and left-behind attachments. Verified.

### H11. MCP is permanently single-project; per-call `project` / `project_id` are ignored

Reference tools accept `project` / `project_id` per call and only constrain the server when
`--project` is supplied (`mcp/tools/write_note.py:333-335`, `edit_note.py:476-478`,
`cli/commands/mcp.py:41-99`). The port's argument layer explicitly discards those keys
(`src/adapters/mcp/params.rs:28-30`), and `auto-memory mcp` is always constrained.

This is documented as a deliberate single-project mode (`docs/usage.md:348`), but it is a
capability difference: one MCP session cannot read, write or search another local project, and
project administration tools always answer `PROJECT_CONSTRAINED`. Verified.

### H12. HTTP transport exposes tools only; prompt/resource surface is incomplete

The recommended Streamable-HTTP transport advertises `enable_tools()` only, with
`instructions: None` (`src/adapters/mcp/http.rs:286,292,322-330`). The stdio surface has some
resources and one prompt, but:

- only `getting_started` exists, without the reference `project` argument; the reference has
  `search_knowledge_base`, `recent_activity`, `continue_conversation` and `getting_started`
  (`mcp/prompts/`);
- `memory://ai_assistant_guide` is missing, and reading that one-segment URI falls into the
  project-info branch and returns the wrong JSON (`src/adapters/mcp/server.rs:2188-2205`);
- `resources/templates/list` is unsupported (`server.rs:548-555`);
- `initialize` carries no instructions.

Impact: HTTP clients and reference prompt/resource consumers lose a documented part of the
surface. Verified.

## 2. Medium severity

### Write and index

- **Moves rewrite user files.** `Indexer::move_file` always merges title/type/permalink into the
  destination (`src/indexing/service.rs:255-293`). The reference keeps the current bytes and
  only adjusts `permalink` when `update_permalinks_on_move` is enabled
  (`services/note_preparation.py:946-985`, `index/local_moves.py:117-141`). Verified.
- **Accepted-change journal misses edit and move.** Only create/update, index passes and delete
  are recorded (`src/adapters/mcp/server.rs:1024,1511`,
  `src/indexing/service.rs:174-190`); `edit_note` and `move_note` write nothing, so Wiki
  `log.md` lacks them. A delete row is written before the lock check, so a refused delete still
  appears as a delete. Reference records all five operations
  (`indexing/accepted_note_mutation_runner.py:782,864,1128,1222,1368`). Verified.
- **Deleting a note does not repair surviving relation rows.** `remove_document` deletes the
  entity's own rows and leaves inbound sources untouched (`src/storage/store.rs:716-741`);
  `refresh_relation_search_rows` runs only when `resolve_relations` resolves something
  (`store.rs:835-838`). Resolved relation rows can keep the deleted note's title/permalink.
  Reference reindexes surviving sources. Verified.
- **`expected_checksum` is check-then-write, not atomic.** The guard is read before
  `write_atomic` with no transaction or lock (`src/application/note.rs:200-223,294`); the
  reference checks inside the locked accepted-note transaction. Concurrent guarded writes can
  both pass. Concurrency impact inferred; code verified.
- **Deleted notes keep vector chunks.** `remove_document` has no vector cleanup
  (`src/storage/store.rs:716-741`); rows are only removed by the next
  `replace_vector_index` or `delete_project`. Hydration hides them, but storage grows.
- **Watcher delete has no stale-object guard.** A `Removed` event removes the entity without
  re-checking whether the file still exists (`src/indexing/watcher.rs:349-398`); the reference
  keeps the entity when the file survives the event.
- **Similar-note probe shape differs.** 600 raw characters vs the reference's 900 stripped
  characters, and no `generated` metadata exclusion (`src/adapters/mcp/server.rs:2321-2375` vs
  `mcp/tools/write_note.py:90-190`).

### Retrieval and filters

- **`metadata_filters` semantics.** `{"field": null}` compiles to `json_extract(...) = NULL`
  (never true) instead of `is_null`; a bare array is exact JSON equality instead of
  contains-all; dot/hyphen keys are rejected; `$between` is unsupported
  (`src/search/filters.rs:125-128,185-235,285-310` vs `repository/metadata_filters.py:203-294`).
- **tags filter** uses only `tags[0]` and ORs the owning entity's tags with observation inline
  tags (`src/search/text.rs:585-597`); the reference ANDs every requested tag against the
  owning note's frontmatter (`repository/sqlite_search_query.py:390-414`).
- **note_types filter** reads `search_index.metadata.note_type`, which only entity rows carry,
  so combining it with observation/relation types returns nothing
  (`src/search/text.rs:564-575`); the reference resolves the owning note
  (`repository/note_type_filters.py:49-80`).
- **Per-entity `embed: false` opt-out** is absent; `reindex --embeddings` embeds everything
  (`src/indexing/service.rs:360-470` vs `services/search_service.py:49-75,699-767`).
- **`tag:` query shorthand** is advertised in guidance but not implemented
  (`src/application/search_text.rs:216`); it becomes a literal FTS phrase.
- **`compact=True`** removes only `content`/`matched_chunk`; observation titles still embed the
  first 100 chars, and `content_length` / `content_truncated` / observation permalinks stay
  (`src/adapters/mcp/helpers.rs:181-190` vs `mcp/tools/search.py:172-196`).
- **`search_all_projects` text ordering** sorts raw bm25 descending, so the weakest matches come
  first (`src/adapters/mcp/server.rs:1779-1784, helpers.rs:158-161`); the reference sorts by
  `abs(score)` (`mcp/tools/search.py:753-764`).
- **Attribution fields** leave `from_entity`/`to_entity` empty on every relation result and put
  the project's external UUID in `project_id` (`src/domain/search.rs:68-127`,
  `src/search/text.rs:336-337`); the reference fills relation endpoints and uses an integer
  `project_id` plus `project_external_id`.
- **CJK channel** runs the grammar leg only when the word leg returns zero, and the retry uses
  only grams of the whole query (`src/search/text.rs:160-188`, `query.rs:156-177`); the
  reference ANDs word terms with script bigrams in one `MATCH`
  (`repository/sqlite_search_query.py:269-294`).

### CLI, status and config

- **POSIX read verbs:** `tail` lists body tails instead of recently changed notes and has no
  timeframe; `find` uses `predicate` instead of `meta` and lacks name/depth/pagination; `cat`
  lacks `max_tokens`/`include_frontmatter` and JSON output; `man` lacks `page`/`query`; `grep`
  lacks `--semantic` and paging; `ls` lacks paging. See §6a of the release checklist for what
  is claimed.
- **`status` readiness:** the project argument is required, and embeddings readiness is
  hardcoded to `false` / `unknown` even when vectors exist (`src/main.rs:3796,3820-3850`);
  reference computes pending embeddings (`services/project_readiness.py:128,144-145`).
- **`reindex` scope/flags:** no `--search`; always one project; reference loops all active
  projects when `--project` is absent and its no-flag form refreshes text and vectors
  (`cli/commands/db.py:329-380`).
- **Config behavior keys are inert and unsettable.** `permalinks_include_project`,
  `ensure_frontmatter_on_sync`, `disable_permalinks`, `index_changes`,
  `update_permalinks_on_move` are declared but never read; `config set` rejects them and
  `to_json_string` drops them on rewrite (`src/config.rs:23-52,89-121`,
  `src/main.rs:2050-2082`). Other reference keys (`default_search_type`, `format_on_save`,
  `kebab_filenames`, `write_note_overwrite_default`, `enable_posix_tools`, embedding/reranker
  settings) are absent entirely.
- **`wiki`** lacks `--all`, `--dry-run` and the `init`/`update` aliases; **`project remove`**
  lacks `--delete-notes`/`--delete-local-files`/`--yes`.

## 3. Checked and not gaps

- `created_by` / `updated_by`: the local reference runtime supplies no actor either, so the
  port's lack of stamping is equivalent for local mode.
- `relation.to_id ON DELETE SET NULL`, single-note lock enforcement (by content when the file
  exists), and the journal's `entity_id SET NULL` are implemented as described in
  `alignment-0.24.md`.
- The chunk-key, Chunking #1335, rerank batching #1555, and #1788 set-based vector writes are
  implemented as the alignment record says.

## 4. Suggested order of repair

1. **Data-loss / consistency:** H3 frontmatter merge, H4 permalink suffixing, H2 ignore rules,
   H1 non-Markdown indexing (done 2026-12-14), H5 write-time embeddings.
2. **Retrieval correctness:** H6 default search type, H7 valid-time in semantic legs, H8 vector
   admission/widening, then the metadata/tags/note_types filter semantics.
3. **Surface completeness:** H10 directory operations, H12 prompts/resources/HTTP, POSIX verbs,
   status readiness, journal edit/move, config wiring.

Each should land with a regression test that fails on the current behavior. This audit records
the gaps; it does not change code.
