# auto-memory-rs — Docs Index

Project: Local-only Rust knowledge base, behavior-compatible with the
reference implementation, idiomatic Rust internally, Obsidian as the manual management UI.

Project specs and plans are stored outside the user-documentation tree in `../specs/` and
`../plans/`; this index links to them from here.

## Documents

| Doc | Purpose |
|---|---|
| [auto-memory-rs-spec.md](../specs/auto-memory-rs-spec.md) | High-level spec: scope, architecture, Rust organization, DoD |
| [auto-memory-rs-execution-plan.md](../plans/auto-memory-rs-execution-plan.md) | Phased execution plan (Phase 0–15, milestones, risks) |
| [saas-control-plane-plan.md](../plans/saas-control-plane-plan.md) | Proposed plan for the hosted multi-tenant control plane (separate repo; the core stays AGPL) |
| [reference.md](reference.md) | **Pinned reference baseline** — 0.23.2, source paths, verified constants, corrections. Behavior now tracks 0.24.1; see [alignment-0.24.md](alignment-0.24.md) for the delta and for which golden values are still 0.23.2. |
| [data-format.md](data-format.md) | Markdown/knowledge format contract (frontmatter, observations, relations, permalinks, FTS row model) |
| [search-spec.md](../specs/search-spec.md) | Search behavior contract (FTS5, vector, hybrid fusion, filters, pagination) |
| [context-spec.md](../specs/context-spec.md) | `build_context` / memory:// / recent_activity contract |
| [mcp-spec.md](../specs/mcp-spec.md) | MCP tool inventory, parameters, response models, behavior contracts |
| [config-discovery-spec.md](../specs/config-discovery-spec.md) | Design spec: how the CLI and `auto-memory hook` resolve index / project / vault — the user config file, precedence chains, and why environment variables are the wrong channel for a per-host setting |
| [usage.md](usage.md) | Install, Obsidian setup, indexing, MCP setup, querying, recovery |
| [integration-guide.md](integration-guide.md) | 中文接入指南：构建 → vault/index/project 约定 → 索引/检索/watch → MCP 客户端接入（Codex/Claude Code/通用）→ 工具速查 → 排障 |
| [hooks.md](hooks.md) | 中文 hook 接入：四层触发点（watch / git hook / Codex·Claude Code·Tact 插件 hook / Tact 进程内）、命令 hook 契约、`tools/auto-memory-hook.py` 用法与实测 |
| [tact-ui-integration.md](tact-ui-integration.md) | 中文集成分析：auto-memory 作为**独立产品**接进 tact-ui——两条进程边界（MCP 子进程 / 插件 command hook）、Tact 侧现状对照、产品侧要补的适配（`tact` harness、插件包、配置发现、分发），以及为什么不链接库 |
| [architecture-guide.md](architecture-guide.md) | 中文架构与数据流：分层图、磁盘布局、SQLite 表关系（ER）、索引/写入流程、检索各路径流程（文本/向量/混合/重排/图遍历）、常量出处 |
| [pdf-ingestion.md](pdf-ingestion.md) | PDF 导入归档：读取/校验、`pdf-inspector` 提取、页标记与 page map、sidecar/run note、幂等与编辑保护、检索、复杂 fixture 与已知布局退化 |
| [database-schema.md](database-schema.md) | SQLite 索引库 schema 归档：10 张表的逐字段说明、索引/外键与级联清单、schema 版本迁移，以及 Mermaid ER 关联图 |
| [knowledge-graph.md](knowledge-graph.md) | 中文入门：实体/观察/关系三个概念、关系从 Markdown 怎么产生、数据库字段、目标解析、图遍历，以及新手常见误解 |
| [glossary.md](glossary.md) | 术语表：entity / observation / relation / permalink / note_type / `memory://` 等正式名与中文对照，含易混对照表和"不是本项目术语"清单 |
| [vector-pipeline-tutorial.md](vector-pipeline-tutorial.md) | 教学：向量化全流程逐步拆解（拆行 → 拼文本 → 切块 → 384 维 → `vec0` KNN），全部用 golden 里的真实数据，附 fixture vault 的场景全集 |
| [chunking-walkthrough.md](chunking-walkthrough.md) | 教学：用一份示例文档走完 `split_text_into_chunks`，附条件说明和 C01-C11 测试索引 |
| [chunking-analysis-2026-11-29.md](chunking-analysis-2026-11-29.md) | 分析归档：两阶段切块（标题 / 行 / 字符窗口）、entity·observation·relation 详细例子、900/120 重叠的完整流程，以及与 0.24.0 参考实现和行业做法的差异、修复优先级 |
| [search-pipeline-tutorial.md](search-pipeline-tutorial.md) | 教学：检索三条通道（关键词 / 语义 / 混合 / 重排）逐步拆解，含同一查询的三路真实分数与融合算术、32 个 golden 用例场景 |
| [search-retrieval-analysis.md](search-retrieval-analysis.md) | 深入分析：请求分派、FTS5 文本召回、BM25、向量筛选、Hybrid 归一化与融合、Rerank、分页和边界风险 |
| [incremental-indexing-tutorial.md](incremental-indexing-tutorial.md) | 教学：增量索引——watch 与 reindex 两条路径、checksum 门控、重命名配对、时间戳语义、向量复用范围（全部附真跑报告） |
| [graph-traversal-tutorial.md](graph-traversal-tutorial.md) | 教学：图遍历——memory:// 解析、一跳两层的递归 CTE、环检测、max_related 截断，含参考实现的三组真实遍历行 |
| [schema-tutorial.md](schema-tutorial.md) | 教学：Picoschema——语法、validate / infer / diff 三个工具（真实 CLI 输出）、38 个捕获用例覆盖的场景全集 |
| [visuals/data-flow.html](visuals/data-flow.html) | 动态数据流图：写入 / 检索 / 图遍历三条路径的动画版，浏览器打开 |
| [visuals/vector-pipeline.html](visuals/vector-pipeline.html) | 动画版向量化全流程：把一篇笔记拆成 4 个向量、7 步自动播放（可单步/暂停），用的就是 simple.md 的真实数据 |
| [visuals/vector-pipeline.gif](visuals/vector-pipeline.gif) | 上面那页动画的 GIF 版（1120×1200，8.7 s，850 KB）：7 个步骤 + 交叉淡入，可直接贴进文档、PPT 或聊天 |
| [visuals/vector-pipeline.mp4](visuals/vector-pipeline.mp4) | 同上的 MP4 版（H.264，1120×1200，30 fps，8.5 s，528 KB）——体积是 GIF 的六成，适合投屏 / 视频平台 |
| [visuals/search-pipeline.html](visuals/search-pipeline.html) | 动画版检索全流程：查询 note 如何经关键词通道 / 语义通道召回、融合、排序，最终落到 simple——7 步自动播放，用真模型（ORT 1.29.0）数据 |
| [visuals/search-retrieval-flow.html](visuals/search-retrieval-flow.html) | 交互式检索请求生命周期：策略分派、FTS5 / 向量召回、Hybrid 融合、Rerank 和分页输出 |
| [visuals/search-pipeline.gif](visuals/search-pipeline.gif) | 上面那页动画的 GIF 版（1180×1420，8.7 s，705 KB） |
| [visuals/search-pipeline.mp4](visuals/search-pipeline.mp4) | 同上的 MP4 版（H.264，1180×1420，30 fps，8.5 s，462 KB） |
| [visuals/pipeline-tutorial.mp4](visuals/pipeline-tutorial.mp4) | **合并版**：封面 + 向量化 7 步 + 章节卡 + 检索 7 步，共 14 步连续播放（H.264，1180×1420，30 fps，21.3 s，1.07 MB，内嵌 16 个章节标记） |
| [visuals/pipeline-tutorial-music.mp4](visuals/pipeline-tutorial-music.mp4) | 同上，但带一段极简和弦背景音（ffmpeg 合成，无版权素材；视频流与上面完全一致，AAC 128k，1.31 MB） |
| [visuals/pipeline-tutorial-narrated.mp4](visuals/pipeline-tutorial-narrated.mp4) | **中文旁白版**：同样 14 步，但每步停留按讲解长度重排（2 分 35 秒），旁白用 edge-tts 神经语音 `zh-CN-XiaoxiaoNeural` 生成（2 分 29 秒），仍带 16 个章节标记；旁白稿与换音色方法见 [visuals/pipeline-tutorial-narration.md](visuals/pipeline-tutorial-narration.md) |
| [release-checklist.md](release-checklist.md) | Quality gates, compatibility evidence, offline/perf smoke, parked work, and the CLI surface inventory (§6a) |
| [compatibility-spec.md](../specs/compatibility-spec.md) | Golden-test strategy, canonicalization, oracle harness, open decisions |
| [licensing.md](licensing.md) | AGPL-3.0-or-later status, the derivative relationship to the upstream project, and which commercial models it permits |
| [patterns.md](patterns.md) | Design patterns in use, ones deliberately avoided, and the trigger to revisit each |
| [../tools/README.md](../tools/README.md) | Oracle harness usage (`tools/export_reference.py`) |
| [../tests/golden/README.md](../tests/golden/README.md) | Golden corpus layout, canonicalization, verified behaviors |
| [alignment-0.24.md](alignment-0.24.md) | **0.24.1 alignment record** — what moved from the 0.23.2 baseline, which golden assertions were deliberately relaxed and where the new behavior is pinned |
| [parity-audit-2026-11-29.md](parity-audit-2026-11-29.md) | 0.24.1 对照审计：确认仍存在的严重/中等功能缺失（索引忽略规则、非 Markdown 文件、frontmatter 合并、permalink 冲突、语义检索过滤等），含参考实现证据与修复优先级 |
| [review-and-gaps-2026-09-09.md](review-and-gaps-2026-09-09.md) | Doc review + gap log (2026-09-09) |

## Status (through 2026-09-19)

> The phase log below records how each surface was built against the 0.23.2 baseline. Where
> 0.24.x changed a behavior, `alignment-0.24.md` is the current record and wins: chunking on
> headings (#1335), content-addressed chunk keys (#1691), a non-mapping frontmatter block being
> indexed (#1451), unresolved inbound relations surviving a delete (#1344), batched reranking
> (#1555), and per-word query quoting (#1657). A count in the log ("78-chunk corpus") describes
> the state at that phase; the fixture vault produces 63 chunks today, and the tool list is 26.

- Phase 0 (reference baseline + contract docs): **done** — reference.md + data/search/context/mcp/compatibility specs created from the installed 0.23.2 source.
- Phase 1 (golden corpus + oracle harness): **done** — `tools/export_reference.py` + `tests/fixtures/vault` + golden artifacts (parse/index/search/context in JSON, plain text and markdown/cli/errors + 17 normalized vault files) + `tests/common/` (shared canonicalization + fixture/Session helpers). The harness now also dumps the reference graph rows and its `find_related` traversal (`tools/dump_reference_graph.py`) and replays the MCP markdown formatter (`tools/dump_reference_context_text.py`).
- Phase 2 (Rust bootstrap): **done** — `src/lib.rs`, `src/main.rs`, `config.rs`, `error.rs`, domain/markdown modules, future-layer scaffolding; fmt/clippy/test gates pass.
- Phase 3 (domain model): **done (first slice)** — ids/permalinks/relation types, frontmatter, observations, relations, parsed document, search types.
- Phase 4 (markdown parsing): **done for the golden corpus** — `tests/parser_golden.rs` matches the reference parser for all 16 fixtures.
- Phase 5 (SQLite storage): **done (first slice)** — reference-mirrored schema, transactional `replace_document`, cascade delete, deterministic `external_id`, SHA-256 checksums, full vault rebuild; `tests/storage_golden.rs` matches the golden entity/observation/relation projection.
- Phase 6 (full & incremental indexing): **done (first slice)** — incremental `index_file`/`remove_file`/`move_file`, reconciliation with pruning, debounce queue, CLI `reindex`/`status`, and convergence tests vs full rebuild.
- Phase 6b (OS filesystem watcher): **done** — `src/indexing/watcher.rs` binds `notify` events to the existing debouncer and indexer: reference ignore rules (`DEFAULT_IGNORE_PATTERNS` + `.bmignore`), the 1000 ms `index_delay` window, delete/create pairing into a move (permalink preserved), and CLI `watch --vault … --index … [--window-ms N] [--once]`. `tests/watch_golden.rs` covers debouncing, ignores, moves, removals and a real `notify` loop; `tests/cli_golden.rs` covers `watch --once`.
- Phase 7 (text search / FTS5): **done (first slice)** — search rows populated for entity/observation/relation, reference query shape and bm25 scores, filters/pagination, CLI `search`, `tests/search_golden.rs` green. The zero-result relaxation retry is a full port in `src/search/relaxation.rs` (quoted/boolean rejection, the three-token minimum, the numeric-token guard, the two-word CJK branch, stopword pruning, format/mark-aware tokenization, apostrophe-safe FTS rendering); the ChatGPT capture in Phase 11b is what exposed the missing guards.
- Phase 8 (vector & hybrid search): **done for the local core** — reference chunking (0.24.0 #1335: headings plus a 900-character budget, not one chunk per bullet), cosine/ranking (threshold 0.55, top-k 100), hybrid fusion `max + 0.3 * min`, the reference `matched_chunk` rule, the ONNX runtime (`src/runtime/embedding.rs`: `fastembed` + `ort` running the reference `model_optimized.onnx` offline), content-addressed chunk storage with source-hash reuse (0.24.0 #1691), and CLI `reindex --embeddings` + `search --vector|--hybrid|--min-similarity`. End-to-end parity: `tests/vector_golden.rs` reproduces `search/vector-local-index.json` and `search/hybrid-rust.json` through the stored index over the parts of the corpus #1335 did not move, and derives the entity ranking from `tests/golden/vector/embeddings-0.24.json`; `tests/cli_golden.rs` does the same through the CLI; `tests/embedding_runtime.rs` checks the live runtime against the captured reference vectors. The default-off reranker and the vector-leg filter set are covered by Phase 8c and Phase 15b below. The chunk-shape change and what it retired are recorded in [alignment-0.24.md](alignment-0.24.md).
- Phase 9 (context / graph traversal): **done** — `Store::find_related` is a verbatim port of the reference recursive CTE (`ORDER BY depth, type, id LIMIT max_related`), `build_context` mirrors the API hydration layer (primary + observations + related summaries, metadata counts, `timeframe` filter, page semantics), `render_plain` matches the CLI `--plain` outline and `render_markdown` the MCP `output_format="text"` output, and CLI `context` exposes both. `tests/context_golden.rs` (12 tests incl. a row-for-row replay of the reference traversal) and `tests/cli_golden.rs` are green. Timestamp/indexing parity (frontmatter `created`/`modified`, relation insertion order) landed with it — see `docs/reference.md` §6e.
- Phase 10 (note mutation): **done for the local core** — `src/markdown/serialize.rs` (reference frontmatter writer: order-preserving merge, PyYAML block style/quoting, `---\n<yaml>---\n\n<body.strip()>`, malformed frontmatter refused, atomic write) verified byte-for-byte against the reference-normalized vault; `src/markdown/edit.rs` ports every edit operation (`append`, `prepend`, `find_replace`, `replace_section`, `insert_before/after_section`, plus `_merge_metadata_into_markdown`), verified against a captured 22-case reference table including exact error messages; `src/application/note.rs` (`NoteService`) does read/write/edit/move/delete with overwrite protection and automatic reindexing. The CLI/MCP surfaces and the write-path goldens landed in Phase 11d below.
- Phase 11 (stdio MCP server): **done for the local core** — `src/adapters/mcp/server.rs` speaks newline-delimited JSON-RPC 2.0 on stdout (`initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`) with diagnostics on stderr, and exposes 26 tools: the note family (`write_note`, `read_note`, `view_note`, `read_content`, `edit_note`, `move_note`, `delete_note`), search (`search_notes` plus the `search`/`fetch` ChatGPT adapters, gated on the `initialize` `clientInfo`), graph (`build_context`), navigation (`list_directory`), activity (`recent_activity`), the POSIX read set (`cat`, `grep`, `ls`, `find`, `tail`, `man`), the schema tools, projects (`list_memory_projects`, `create_memory_project`, `delete_project`), and `auto_memory_diagnostics`; CLI `mcp --vault … --index …`. `src/application/directory.rs` ports `DirectoryService.list_directory` (prefix query, tree build, depth/glob collection, the four sort orders, bounded pages with `children: []`), `src/application/activity.rs` ports `build_context` without a `memory_url` (recency search by `updated_at DESC`, shared traversal/hydration, guide-laden text output), and `read_note` follows the reference's text default plus its resolution → title → related-results → not-found chain. `tools/dump_reference_mcp.py` captures real reference responses into `tests/golden/mcp/responses.json` (25 frames); `tests/mcp_golden.rs` replays every text surface character-for-character and every JSON payload field-for-field. Every reference tool except `list_workspaces` is now exposed (Web/Cloud surfaces stay out of scope).
- Phase 11e (Streamable HTTP MCP transport): **done** — `auto-memory mcp --http [--host HOST] [--port PORT] [--path PATH]` serves the same session over the spec's Streamable HTTP transport, built on the official `rmcp` SDK (`transport-streamable-http-server`) with `axum` as the listener — sessions, `Mcp-Session-Id`, SSE framing and content negotiation are the SDK's, not hand-rolled. The tool surface is the *same* `McpServer::call_tool` / `advertised_tools` the stdio transport uses (so the two cannot drift, `--read-only` included), one embedding/reranker runtime is shared by both transports, and `initialize` reports the same protocol version and server name over either. `tests/mcp_http.rs` drives a real session over a hand-written HTTP/1.1 client (session header, `tools/list`, `tools/call`, read-only refusal) and asserts the HTTP tool list equals the stdio one.
- Phase 12–13 (schema / Picoschema core + tool surface): **done** — `src/schema/` ports `basic_memory.picoschema` in five modules: `parser` (field keys with `?`/`(array)`/`(enum)`/`(object)` modifiers and descriptions containing commas/parens/brackets, enum values from a YAML list or a quoted `[a, b], description` string, reference-exact `ValueError` texts), `resolver` (inline → explicit reference → implicit by `type` → none), `validator` (field → observation category or relation type, `present`/`missing`/`enum_mismatch`, unmatched content reported but never failing, `warn` vs `strict`, plus `settings.frontmatter` keys) and `diff` (new/dropped fields + cardinality changes); `inference` counts presence once per note, infers array-ness above half multi-occurrence, and walks each note's categories in first-appearance order before the global `most_common`. `tools/dump_reference_picoschema.py` captures 38 pure-function cases into `tests/golden/schema/picoschema.json`; `tests/schema_golden.rs` (6 tests) replays them including key-order assertions (`serde_json` now uses `preserve_order` — schema mappings are ordered data). The tool surface sits above that: `src/schema/report.rs` (pydantic-equivalent report models), `src/application/schema.rs` (router report assembly, including the file-beats-index schema read and the identifier resolution chain), `src/application/schema_text.rs` (report and guidance renderers) and `src/application/schema_tools.rs` (the guard chain shared by MCP and CLI). CLI: `auto-memory schema validate|infer|diff` prints the same payload as the reference `bm tool schema-*`, byte for byte. `tools/dump_reference_schema_mcp.py` captures three vaults (schema / no-schema / broken-schema) into `tests/golden/mcp/schema.json` — 30 MCP frames plus 14 CLI runs — and `tests/schema_mcp_golden.rs` (2 tests) + `tests/schema_cli_golden.rs` (1 test) replay them. Two parity bugs surfaced there and were fixed: non-`str` tool results must be *compact* JSON, and per-note field order is first-appearance, not count order.
- Phase 14 (Obsidian compatibility and recovery): **done** — `tests/obsidian_compatibility.rs` (6 tests) drives the Obsidian-facing paths against a temp vault: an atomic save (temp file + rename) keeps the entity id, permalink, and `created_at` while the checksum changes, both through `VaultWatcher` directly and through a real `notify` loop; `.obsidian/` and `.basic-memory/` never reach the queue or the index (reconcile included); a wikilink to a note that does not exist yet stays unresolved and resolves when the target is created (the relation search row gains its target permalink at that point); a file-explorer rename keeps the permalink and the incoming links; deleting a note drops its observations, search rows, and cascaded link rows, and a full rebuild restores the stranded link as unresolved. `docs/usage.md` documents install, Obsidian setup, indexing, MCP setup, and recovery.
- Phase 15 (hardening and release, first + second slice): **done for the local core** — `tests/hardening.rs` (4 tests) pins path containment (an identifier or path with `..` can no longer read, edit, delete, or move a file outside the vault; absolute-looking paths resolve project-relative), malformed-UTF-8 tolerance (an undecodable Markdown file is demoted to a `note_type: file` entity while its neighbours index normally), and a dependency-free round-trip property (writing a parsed note twice is byte-stable across 24 generated bodies). The containment test was verified to fail without its fix. `tests/benchmarks.rs` adds three opt-in benchmarks (full vs incremental indexing, search latency percentiles, chunking throughput) that print numbers and assert only loose sanity floors. `tools/smoke.py` is the offline end-to-end gate: it builds with `--offline`, indexes a throwaway vault, runs `status`/`search`/`context`/`schema`, drives the MCP server over stdio, deletes the index, rebuilds, and hashes the vault before and after to prove indexing never rewrites user files. `cargo doc --no-deps` builds clean, `docs/usage.md` documents install/Obsidian/MCP/recovery, and `docs/release-checklist.md` collects the gates, evidence, smoke commands, and parked work.
- Phase 15b (remaining parity items — semantic-leg filters and search-bound semantics): **done** — the vector leg now applies row filters the way the reference does: the FTS half of hybrid carries them natively, and the vector half intersects its ranked candidates with a filter-only scan (`VECTOR_FILTER_SCAN_LIMIT` = 50000, keyed on `(type, id)`), covered by captured `--type`/`--entity-type`/`--tag`/`--status`/`--category` queries in `tests/vector_golden.rs` and `tests/cli_golden.rs`. Two further divergences surfaced while capturing those cases and are fixed: a category filter without `entity_types` must default to **observation** rows (`search::default_entity_types`), and `search`'s `after_date` goes through `dateparser` semantics rather than the timeframe parser the context tools use — naive local time compared as UTC, so the bound is shifted by the UTC offset (`src/domain/dateparser.rs`, unit-tested, with absolute-date goldens). The MCP `search_notes` tool now honours `entity_types`, `status`, `metadata_filters` (with the `note_type` → `type` alias) and `after_date`, verified against the same goldens in `tests/mcp_search_filters.rs`. Regenerating the corpus also showed that re-capture is *not* byte-identical (reference id order + ~1.2e-4 semantic float drift); the semantic score envelope is now 5e-4 with ranking and `matched_chunk` still exact, and `docs/release-checklist.md` says what drift is expected.
- Phase 11c (`search_notes` surface — output format, search types, semantic floor): **done** — `search_notes` now follows the reference end to end. `output_format` defaults to `text` and renders `_format_search_markdown` (result blocks plus a pagination footer), the `No results found …` line for a miss, and `# No Search Criteria` for an empty request; `search_type` maps the query onto `text`/`title`/`permalink` (the latter two *clear* the text field, because an FTS5 OR group ANDed with another `MATCH` is a SQLite error) or onto the `vector`/`semantic`/`hybrid` retrieval modes; an unknown type returns the generic `# Search Failed` guidance naming the valid options, and a semantic request without a runtime returns the `Semantic Search Disabled` guidance instead of silently running a text search. The server can now attach a runtime (`auto-memory mcp --embedding-fixture/--model-cache/--onnx-runtime`), so `search_type="vector"` really ranks against the vector index. `tools/dump_reference_search_mcp.py` captures all nine branches into `tests/golden/mcp/search-types.json`, replayed by `tests/mcp_search_types_golden.rs` (4 tests, including a semantic run with an attached runtime).
- Phase 11d (note-tool surfaces: write/edit/delete/move): **done** — the four note-write tools now match the reference's upsert-shaped surface. `write_note` merges `note_type`/`tags` into the frontmatter (content frontmatter still wins), writes a plain body verbatim but trims one that arrived with frontmatter, blocks an overwrite with the reference's `action: conflict` / `NOTE_ALREADY_EXISTS` payload, refuses a directory outside the project with `SECURITY_VALIDATION_ERROR` (treating `/` as the project root), and answers `{title, permalink, file_path, checksum, action}` plus the `# Created note` summary. `edit_note` is now an upsert (a missing identifier creates the note and reports `fileCreated: true`) with the reference's `{…, operation, fileCreated}` payload and `# Edited note (<op>)` summary. `delete_note` and `move_note` gained their `is_directory` variants — directory summaries, `DESTINATION_FOLDER_NOT_FOR_DIRECTORIES`, `DESTINATION_SAME_AS_SOURCE`, `Entity not found` — and a move now rewrites the destination with the entity's identity, exactly as the reference does. `read_note`'s JSON miss payload also gained the reference's `{title, permalink, file_path}` suggestion shape. `tools/dump_reference_note_mcp.py` captures the whole surface (36 frames) plus the resulting vault files into `tests/golden/mcp/note-tools.json`; `tests/mcp_note_tools_golden.rs` replays every frame byte-for-byte and every file. One deliberate divergence is pinned there: the reference's MCP write path leaves duplicate `search_index` rows, which this port does not reproduce.
- Phase 8c (cross-encoder reranker): **done** — the last config-gated search feature. `src/runtime/rerank.rs` loads the reference model (`jinaai/jina-reranker-v1-tiny-en`) through fastembed's user-defined rerank model and squashes each logit with the reference's clamped sigmoid; `src/search/rerank.rs` ports the flow (fixed pool of `reranker_candidates` from the stable order, documents built as `body + "\n" + title` truncated to 2000 chars, scores replacing the retrieval score, tail demoted to `floor / (index + 2)`, page sliced after reranking, candidate budget `max(semantic_vector_k, candidates * 4) + tail * 10`). It stays **off by default**, matching the reference; the CLI/MCP gain `--reranker`, `--reranker-candidates`, `--reranker-max-chars` and `--reranker-fixture`. `tools/dump_reference_rerank.py` captures four reranked searches into `tests/golden/search/rerank-*.json`; `tests/rerank_golden.rs` replays the flow with a fixture provider whose keys are the document texts, and separately loads the real ONNX model and reproduces the reference's reranked page (verified here with `AUTO_MEMORY_MODEL_CACHE=/tmp/am-model-cache`; the test skips where the model is not installed).
- Completion audit (2026-09-11): every phase in the execution plan is done, and the whole corpus was regenerated from the reference one more time to prove the tests are not passing against stale captures. That regeneration touched 27 files, all inside the known run-dependent categories — concurrent-index id order (`context/**`, `index/graph-rows.json`, `index/search-index.json`, no-query search order), semantic float drift (the `vector-*`/`hybrid-*` scores moved by up to 1.21e-4, inside the 5e-4 envelope), and run metadata (`manifest.json`, `reference-env.json`) — and the full suite stayed green against it. The Phase 15 checklist's last two items are also in place: `tests/properties.rs` (parser / permalink / traversal invariants over generated inputs, with the traversal's uniqueness checked per `(type, id, root_id)` because that is the reference's own `GROUP BY`) and `tests/storage_migration.rs` (schema creation, version-row repair, idempotent migration). The audit also closed the last documented "known gap": `entity.created_at` is now the row's insert time (`tests/index_timestamps.rs`), matching a direct reference measurement where the file mtime was 2.5 s older than the stamped `created_at` — 208 tests, 3 ignored benchmarks. Vector storage later moved to the reference's sqlite-vec `vec0` backend; `inspect chunks/query` exposes the local projection with simplified freshness evidence. What remains intentionally out of scope: the Web/Cloud surfaces (`list_workspaces`). See `docs/usage.md` §8 and `docs/release-checklist.md` §6.
- Rust-idiom pass (2026-09-13): the wire vocabularies are enums whose names come from
  `strum` (`ToolName`, `OutputFormat`, `SearchType`, `EditOperation`, `DirectorySortOrder`,
  `SearchItemType`, `ValidationMode`), so adding a case is a compile error until
  `tools/list`, dispatch and the coverage test agree; `tools/list` schemas moved to
  `src/adapters/mcp/tools.rs`; the vault walk uses `walkdir`; the integration-test
  scaffolding lives in `tests/common/` behind a RAII `Scratch` and a `Session` builder
  (~1000 lines of duplication removed, current suite: 203 tests + 3 ignored benchmarks).
  The pattern decisions and the ones deliberately avoided are recorded in `docs/patterns.md`.
- Note: the reference does **not** stem `content_stems`; it concatenates text variants. CJK works through the `unicode61` tokenizer plus variant splitting, which our implementation reproduces.
- Productization pass (2026-09-19) — the repository went from "finished core" to "installable":
  - **The golden corpus is hermetic.** Two `list_directory`/`recent_activity` captures and the
    traversal replay derived from file mtimes and from the wall clock, so they failed on any
    fresh clone and expired a few days after each capture. `tests/common::copy_fixture_vault`
    restores the captured mtimes from `tests/golden/index/graph-rows.json`, and the two
    wall-clock windows are anchored to instants recorded in the corpus. `cargo test` is green on
    39 targets with no known failures (was 3).
  - **The constrained-server project hints became renames instead of divergences**, because
    `auto-memory project add|remove` now exist. `project add` registers *and* indexes,
    `project list` reports counts, `project remove` drops the derived rows (including the FTS
    rows, which have no foreign key to cascade them) and leaves the vault untouched.
  - **`auto-memory doctor`** reports the index, schema version, projects, vault, the two
    optional semantic-search pieces (ONNX Runtime, model cache), and the Codex / Claude Code
    MCP and hook registration, printing either the path it chose or the locations it
    searched; `--json` plus a meaningful exit code. It is read-only: a missing index is a
    warning, and the command never creates the file it is inspecting.
  - **The ONNX Runtime search was rebuilt.** It used to hardcode one interpreter
    (`.../basic-memory/lib/python3.14/...`) and one machine-specific directory, so it silently
    stopped finding the library. It now globs the installed interpreters and searches beside
    the executable, with `ORT_DYLIB_PATH` as the override. The model cache gained a neutral
    fallback (`~/.cache/auto-memory/models`) and `AUTO_MEMORY_MODEL_CACHE`.
  - **Distribution**: `LICENSE` (the full AGPL-3.0 text) and `docs/licensing.md` (the
    derivative relationship to the upstream project, what AGPL §13 permits, and what it rules out);
    `.github/workflows/{ci,release}.yml` (gates on every push, four-target release on a tag);
    `scripts/install.sh` (download, SHA-256 verify, install — the failure path is tested).
  - `tests/cli_project.rs` covers the new CLI surface, and
    `src/runtime/embedding.rs`'s `runtime_discovery_tests` pin the discovery — including the
    glob regression that turned into a silently-skipped embedding test.
- Integration pass (2026-10-02 … 2026-10-07) — the repo became *installable into an agent host*:
  - **Config discovery** (`specs/config-discovery-spec.md`, `plans/config-discovery-plan.md`):
    `src/config.rs` is live. `--index` is optional on every command that takes it and `--vault` is
    optional on `reindex`/`watch`/`mcp`; both resolve through documented chains ending in
    `~/.config/auto-memory/config.json`. `doctor` prints each value's origin; a malformed config is
    an error for the CLI and a warning for the hook.
  - **A `tact` harness** was added to the built-in hook front end (`claude`/`codex`/`pi`/`tact`).
    Its mapping file is auto-memory's own `.tact/auto-memory.json` (`autoMemory` block), separate
    from the Codex package's `.codex/auto-memory.json`.
  - **Host-specific plugin packages** share durable-memory workflows while preserving host identity:
    `plugins/agents` (Codex), `plugins/claude` (Claude Code), `plugins/tact` (Tact), and
    `plugins/deepseek` (DeepSeek Harness). Codex/Tact/DSH use `.agents/plugins/marketplace.json`;
    Claude Code uses its native `.claude-plugin/marketplace.json`. `scripts/check-claude-plugin.sh`
    validates the package with the Claude CLI and checks synchronized shared skills.
- DeepSeek Harness pass (2026-10-20) — a third, **isolated** harness:
  - **`Harness::Deepseek`** (`--harness deepseek`, source id `deepseek`) with its own profile,
    capture folder (`deepseek`), note type (`deepseek_session`), and checkpoint prompt naming
    `auto-memory-deepseek:am-checkpoint`.
  - Its mapping file is `$DSH_HOME/auto-memory.json` (default `~/.dsh/auto-memory.json`) and the
    nearest `<root>/.dsh/auto-memory.json`, an `autoMemory` block. Neither Codex's `.codex/` nor
    Tact's `.tact/` file is read, in either direction — tests pin both halves.
  - **`plugins/deepseek/`** mirrors the Tact package (skills, schemas, hook shims) with DSH's own
    identity, and is registered in `.agents/plugins/marketplace.json`.
  - DSH is not a command-hook host: `dsh-mcp-client` bridges MCP tools only, so on DSH the skills
    plus the MCP server carry the behavior and the brief is pulled on demand by `am-orient`.
    `docs/hooks.md` §4b and `docs/integration-guide.md` §7.4b document the wiring.
  - **`dsh-plugin/`** is the installable DSH **bundle** (npm package) — DSH's own plugin form,
    the same shape as `@tt-a1i/archify-dsh`: a `cordis.patch.yml` inserting a
    `dsh-skill-filesystem` provider for the packaged skills plus a `dsh-mcp-client` row.
    Install with `dsh plugin --profile desktop add …`. `scripts/sync-dsh-plugin.sh` copies the
    skills/schemas from `plugins/deepseek` (`--check` guards drift in CI).
  - **CLI surface inventoried** against the reference's 19 verbs in
    `docs/release-checklist.md` §6a.
- Antigravity CLI pass (2026-12-12) — a fourth harness with its own wire dialect:
  - **`Harness::Antigravity`** (`--harness antigravity`, source id `antigravity`) with its own profile,
    capture folder (`antigravity`), note type (`antigravity_session`), and
    `SessionStartOutput::InjectSteps`: Antigravity parses hook stdout as strict protojson, so the
    brief rides `injectSteps[].systemMessage` instead of raw text.
  - Its stdin is camelCase (`conversationId`, `transcriptPath`, `modelName`); it has **no
    compaction event**, so `checkpointOnCompact` is configuration-only and `am-checkpoint` is
    deliberate.
  - Mapping files are `~/.gemini/config/auto-memory.json` and the nearest
    `<root>/.agents/auto-memory.json` (an `autoMemory` block), isolated from the other hosts in both
    directions — tests pin both halves.
  - **`plugins/antigravity/`** is a native Antigravity package (root `plugin.json`, root
    `hooks.json`, `mcp_config.json`) installed with `agy plugin install …`;
    `docs/hooks.md` §4c and `docs/integration-guide.md` §7.4c document the wiring.
- Pi integration pass (2026-12-21) — native Pi package `plugins/pi`:
  - `package.json` loads a TypeScript extension and the eight canonical `am-*` skills;
    `/am-status`, `/am-recall`, `/am-capture`, and the `am_recall`/`am_capture` tools bridge to
    `auto-memory hook --harness pi`.
  - Mapping is the nearest project `.pi/auto-memory.json` (top-level keys, isolated from other
    hosts); checkpoints use `pi_session` notes under `pi/sessions`, and automatic recall/capture
    require explicit workspace trust via Pi project trust or `AUTO_MEMORY_PI_TRUST_WORKSPACE=1`.
  - The Pi `pre-compact` path consumes the extension's normalized `turns`, keys extractive
    checkpoints by a stable `session_id`/`branch_id` title, and overwrites the branch note;
    `tool write-note --json` now returns structured JSON for direct capture.
  - The extension registers Pi's native MCP server `auto-memory` with
    `pi.registerMcpServer()` when the project is trusted and `mcpEnabled` is on (default);
    `mcpExposure` defaults to `deferred`, and a same-named `.pi/mcp.json` entry overrides it.
- omp integration pass (2026-12-21) — native omp plugin `plugins/omp`:
  - `package.json#omp.extensions` loads the omp extension, `skills/` supplies the eight
    `am-*` skills, and `.mcp.json` declares the native `auto-memory` MCP server.
  - `before_agent_start`, `session_before_compact`, and terminal `agent_end` bridge to
    `auto-memory hook --harness omp`; `.omp/auto-memory.json` top-level mapping is isolated
    from Pi's `.pi/`, and checkpoints use `omp_session` notes under `omp/sessions`.
  - `Harness::Omp` (`source: omp`) uses the same payload-turn checkpoint contract as Pi:
    stable `OMP session <sha256(session_id, branch_id)>` title, overwrite-on-recapture, and
    `Captured checkpoint:` stdout for the extension to surface.
- **Final local-surface sweep:** `recent`, every `import` format, `project ls/info/move/reset`,
  `format` (external `formatter_command`/`formatters.<ext>`), `orphans`, `inspect chunks/query`,
  the reference's named `tool` wrappers plus a generic `tool call`, `man install`, and
  `status --verbose/--wait/--local` are in. The legacy SSE transport is served at `/sse`, and
  vectors use the bundled sqlite-vec `vec0` backend.
  PDFs are extracted by the bundled `pdf-inspector` engine through a hidden
  `__pdf-worker` child with deadline/output caps and POSIX resource limits — per-page
  markers, OCR flags, extraction-options/engine provenance, and a page map on the run
  note. A re-import reuses a run only while that full identity matches; an edited
  sidecar is protected by the checksum its run note records. Office extraction is
  opportunistic through `markitdown`/`pandoc`/`textutil`; a missing converter still
  produces the explicit "not extracted" sidecar. The full process and its fixtures are
  archived in [pdf-ingestion.md](pdf-ingestion.md).

## Errata

- The 2026-09-11 completion audit originally predated the final local-surface sweep. Earlier
  revisions claimed that `bm inspect`/`orphans` were not ported and that only stdio +
  Streamable HTTP existed; that is superseded by `inspect chunks/query`, `orphans`,
  `--transport sse`, and the sqlite-vec `vec0` backend.
- `specs/auto-memory-rs-spec.md` §4 suggested `.basic-memory/index.sqlite3` inside the vault. The
  reference 0.23.2 stores the derived SQLite index in the **app config dir**
  (`~/.config/basic-memory/memory.db`); a vault only holds markdown + `.basic-memory/config.json`.
  See `docs/reference.md` §5. Open decision #1 in `specs/compatibility-spec.md` §7 was answered
  2026-10-06 (`specs/config-discovery-spec.md`): the index stays where it is and becomes
  discoverable through the user config file instead of being re-stated on every command line.
