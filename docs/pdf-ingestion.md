# PDF ingestion: from PDF bytes to searchable Markdown

This document archives the PDF path of `auto-memory import document` as implemented for the
Basic Memory 0.24.1 baseline. It covers extraction, the Markdown body contract, page
provenance, idempotency, indexing, retrieval, known layout degradations, and the fixed
fixtures that pin the behavior.

The engine is Firecrawl's `pdf-inspector` **1.27.2**, pinned exactly in `Cargo.toml`.
The reference runs the engine in a bounded child process; this port does the same through
a hidden `auto-memory __pdf-worker` child of the CLI. The parent enforces the source,
page and output bounds and the 30 s deadline, while the worker applies the POSIX CPU
limit (25 s) and, on Linux, the 512 MiB address-space limit. Library unit tests fall back
to the in-process path when no worker binary is available.

## 1. Command and pipeline

```text
auto-memory import document <path> [--project NAME] [--index DB] [--dry-run] [--replace]
```

The path is resolved against the project root, not the caller's current directory. A
relative path and an absolute path must both point inside the project vault. The file is
indexed only after it has been extracted into a sidecar.

```text
import document report.pdf
  │
  ├─ resolve project + validate path/extension
  │
  ├─ index the source as a note_type:file entity (H1)
  │
  ├─ read the source once
  │    └─ SHA-256 of the exact bytes used for extraction
  │
  ├─ extract_pdf
  │    ├─ source ≤ 10 MiB
  │    ├─ spawn __pdf-worker with PDF bytes on stdin
  │    │    ├─ apply RLIMIT_CPU (Unix) / RLIMIT_AS (Linux)
  │    │    ├─ classify_pdf_mem  → page count ≤ 100
  │    │    ├─ process_pdf_mem   → classification, confidence, duration, diagnostics
  │    │    ├─ extract_pages_markdown_mem → per-page Markdown
  │    │    ├─ validate page entries are exactly 0..N-1
  │    │    ├─ validate per-page OCR flags == document-level OCR pages
  │    │    └─ compose_pdf_body → page markers + page map
  │    ├─ 30 s deadline; kill child on timeout
  │    ├─ cap stdout and stderr at 5 MiB; kill on overflow
  │    └─ validate the child's JSON, page map, checksum and OCR diagnostics
  │
  ├─ output ≤ 5 MiB
  │
  ├─ re-read the source; reject if it changed during extraction
  │
  ├─ build sidecar (summary) + run note (full page map)
  │
  ├─ idempotency / pristine-sidecar checks
  │
  └─ write both notes, then index both notes
```

Entry point and write order: `src/main.rs::import_document_command`.
Extraction: `src/application/ingest.rs::extract_pdf`.

## 2. Limits

| Limit | Value | Enforced here? |
|---|---:|---|
| PDF source bytes | 10 MiB | yes, before parsing |
| Pages | 100 | yes, after the cheap classification pass |
| Extracted Markdown | 5 MiB | yes, before notes are built |
| Worker memory | 512 MiB | yes on Linux (`RLIMIT_AS`); macOS keeps the reference's no-op |
| Worker wall clock | 30 s | yes; the parent kills a stalled child |
| Worker CPU | 25 s | yes on Unix (`RLIMIT_CPU`) |
| Worker concurrency | 1 | yes; a process-wide extraction lock |

The three enforced limits form the PDF `options_hash`. Changing any of them changes the
run identity. The worker returns JSON; the parent revalidates page coverage, checksums,
OCR diagnostics, confidence and options identity before accepting it.

## 3. What pdf-inspector produces

The engine performs layout analysis; it is not a fixed text template. Its per-page
Markdown can contain:

- headings inferred from font size and position (for example `#` and `##`);
- paragraphs, bold/italic runs, and some HTML such as `<u>`;
- Markdown tables when cells are aligned;
- lists when bullet/number markers are recognized;
- fenced code blocks when a monospace block is detected.

The port does not re-run a Markdown parser on the page text. It only:

1. trims each page's Markdown;
2. prepends the physical page marker;
3. joins pages with the reference separators;
4. normalizes line endings and appends one final newline;
5. records the page ranges and checksums.

This boundary matters: table headers becoming headings, lists flattening, or code
indentation disappearing are engine/layout outcomes, not post-processing bugs.

## 4. Canonical Markdown body

For a page with a text layer:

```markdown
<!-- Page N -->

<page Markdown>
```

For a page that needs OCR:

```markdown
<!-- Page N: OCR required -->
```

An OCR page keeps its page range even though it has no body text. The import does not
run OCR.

Separators belong to the preceding page. Every page except the last is followed by
`\n\n`; the last page ends with one `\n`. CRLF and CR are normalized to LF before
offsets are measured.

### Page map

The page map is stored on the run note, not the sidecar:

```yaml
page_map:
  unit: unicode_code_point
  body_checksum: sha256:<hex>
  body_length: 76
  pages:
  - page: 1
    start: 0
    end: 38
  - page: 2
    start: 38
    end: 76
```

- `unit` is `unicode_code_point`.
- `start` / `end` are half-open ranges: `[start, end)`.
- The ranges cover the **extractor body** from `<!-- Page 1 -->` to the final newline.
  Frontmatter and the authored `derived_from` line are outside the map.
- `body_length` is the number of Unicode code points.
- `body_checksum` is SHA-256 over the body's UTF-8 bytes.

Do not slice the body with UTF-8 byte indices. In Python use `body[start:end]`; in Rust
use `body.chars().skip(start).take(end - start)`. A newline, `##`, or a CJK character each
counts as one code point; an emoji sequence counts as its separate code points, not as
one grapheme cluster.

## 5. Written notes

For `report.pdf`:

| Artifact | Path | Contents |
|---|---|---|
| sidecar | `report.pdf.md` | searchable extracted text + extraction summary |
| run note | `document-ingestion-runs/<run_id>.md` | full extraction + page map + sidecar checksum |

### Sidecar

```yaml
---
schema_version: '1'
title: report.pdf
type: extracted_text
schema: schema/document-extraction
tags:
- document
- pdf
- generated
bm_parse_semantics: false
source:
  kind: file
  media_type: application/pdf
  entity_external_id: <uuid>
  file_path: report.pdf
  checksum: sha256:<hex>
  size_bytes: 867
  storage_etag: sha256:<hex>
derived_from: report.pdf
extraction:
  engine: firecrawl/pdf-inspector
  engine_version: 1.27.2
  profile: pdf-inspector-v2
  options_hash: sha256:<hex>
  classification: text_based
  status: complete
  extracted_at: '2026-12-13T16:41:04.862027Z'
  duration_ms: 34
  page_count: 2
  extracted_page_count: 2
  requires_ocr: false
  ocr_page_count: 0
  pages_needing_ocr: []
  confidence: 0.5
  has_encoding_issues: false
  has_tables: false
  has_columns: false
ingestion:
  stage: raw
  pipeline_version: pdf-inspector-raw-v1
  run_id: <uuid>
  input_checksum: sha256:<hex>
document:
  kind: pdf
---

- derived_from [[report.pdf]]

<!-- Page 1 -->

...
```

`bm_parse_semantics: false` suppresses observations and relations from the extracted
body. The frontmatter `derived_from` is deliberately exempt and produces the provenance
relation.

### Run note

The run note repeats the source and extraction records and adds:

```yaml
ingestion:
  run_id: <uuid>
  stage: raw
  pipeline_version: pdf-inspector-raw-v1
  input_checksum: sha256:<hex>
  started_at: '2026-12-13T16:41:04.852000Z'
output:
  document_entity_external_id: <uuid>
  document_file_path: report.pdf.md
  raw:
    kind: raw_extraction
    checksum: sha256:<sha256 of the sidecar bytes>
    storage_version_id: sha256:<sha256 of the sidecar bytes>
    created_at: '2026-12-13T16:41:04.862027Z'
```

`output.raw.checksum` is the integrity guard for the sidecar. If the sidecar bytes no
longer match it, the sidecar was edited or enriched after the raw import.

## 6. Identity, no-op, refresh, and edit protection

The run id is a deterministic UUIDv5 over the reference identity inputs:

- source entity external id (deterministic from project permalink + source path);
- source checksum;
- pipeline version (`pdf-inspector-raw-v1`);
- engine (`firecrawl/pdf-inspector`);
- engine version (`1.27.2`);
- extraction profile (`pdf-inspector-v2`);
- PDF options hash.

An engine upgrade or limit change therefore starts a new run instead of reusing an old
provenance record.

On re-import:

| Existing sidecar | Behavior |
|---|---|
| Same source + same extractor identity + run-note checksum matches | `unchanged`; no rewrite |
| Source or extractor identity changed, sidecar still pristine | rewrite sidecar + run note |
| Sidecar edited or enriched after its run note | refuse; `--replace` is the explicit override |
| Source changed during extraction | fail; write nothing |

The source is read once for the checksum and extraction, then read again before writing.
The second read must be byte-identical or the import is rejected.

## 7. Indexing and retrieval

The import indexes the sidecar and the run note. The sidecar body becomes searchable
FTS/vector rows; the run note carries provenance only.

```text
search "quarterly"
  → FTS5 / vector / hybrid retrieval
  → hit: report.pdf.md
  → snippet: extracted Markdown
```

The original PDF is indexed as its own `note_type: file` entity
(`content_type: application/pdf`, `format: pdf`, no permalink, no body). It appears in
`list_directory`, `find` and filename search, and the sidecar's `derived_from` relation
resolves to it. Reconcile, full rebuild, prune and the watcher all preserve source file
entities. The page map remains provenance/citation material and does not affect ranking.

## 8. Structured enrichment and page citations

`import document` stops at extraction. A separate explicit pass turns the raw sidecar
into authored knowledge and page-cited observations:

```text
auto-memory import document-enrich <sidecar> --input <agent.json> [--needs-review] [--dry-run]
```

The sidecar must still be the raw projection (`bm_parse_semantics: false`,
`ingestion.stage: raw`) and the run note's `output.raw.checksum` must still match the
bytes on disk. That check is what stops an enrichment pass from overwriting edits made
after the import. The payload is capped at 5 MiB and has this shape:

```json
{
  "schema_version": "1",
  "title": "Quarterly report",
  "body": "A short authored summary.",
  "tags": ["finance"],
  "document": {
    "kind": "report",
    "language": "en",
    "authors": ["Ada"],
    "published_at": "2026-12-14"
  },
  "observations": [
    {
      "category": "fact",
      "content": "Revenue increased.",
      "tags": ["finance"],
      "locator": {"page": 2, "page_label": "iv"},
      "context": "quarterly summary"
    }
  ],
  "relations": [
    {"relation_type": "relates_to", "target": "projects/alpha", "context": "forecast"}
  ]
}
```

Validation is deliberate:

- unknown JSON fields are rejected;
- the body cannot contain observations or relations, so semantics come only from the
  structured fields;
- every page locator must be within `extraction.page_count`; the same page may not
  carry two different labels;
- tags use ASCII letters, digits, `_` and `-`; contexts are one line without
  parentheses;
- an agent cannot author `derived_from`, because that edge is trusted provenance.

The rewritten sidecar keeps `source`, `extraction`, the ingestion run id and
`derived_from`. It adds or merges the title, tags and `document` fields, sets
`bm_parse_semantics: true`, records `ingestion.stage` as `ready` or `needs_review`,
and stores the raw sidecar checksum as `ingestion.base_checksum`. Page citations
become OKF-compatible `sources` entries and Markdown footnotes:

```yaml
sources:
- id: document-page-2
  resource: /docs/Report%20%231.pdf#page=2
  title: 'Report #1.pdf, p. iv'
  locator:
    page: 2
    page_label: iv
```

```markdown
- [fact] Revenue increased. [^document-page-2] #finance

[^document-page-2]: [PDF page 2](/docs/Report%20%231.pdf#page=2)
```

The run note's `output.current` becomes an `agent_enriched` revision with the enriched
sidecar checksum, and its `ingestion.stage` becomes `ready` or `needs_review`. Because
the parser trusts the frontmatter `derived_from` even when semantic parsing is on, the
source edge survives enrichment; it is deduplicated against the authored body line.

`--dry-run` validates the payload and prints what would change without writing.
Only a raw sidecar can be enriched, so a second pass is refused rather than layered on
top. The sidecar is now "edited" from the import's perspective: re-importing a changed
source refuses to replace it unless `--replace` is passed explicitly.

## 9. Complex-layout fixture

`tests/fixtures/documents/complex-report.pdf` is a three-page Chrome-generated report
with:

- a title, section headings, bold and italic runs;
- a table with four metrics;
- a bulleted list;
- a two-column architecture section;
- a fenced code block and a second-page appendix table.

Source and regeneration:

- HTML source: `scripts/fixtures/complex-report.html`
- generator: `scripts/make-complex-pdf-fixture.sh` (requires Chrome; the PDF is committed)

The imported extraction records:

```yaml
classification: text_based
page_count: 3
body_length: 2334
has_tables: true
has_columns: true
confidence: 1.0
```

Page map: `[0,1741)`, `[1741,1967)`, `[1967,2334)`.

Known degradations pinned by the regression tests:

| Input | Actual Markdown |
|---|---|
| Table header `Metric / Q1 / Q2 / Q3 / Change` | header cells become `###` headings; body rows remain a table |
| Bulleted list | items are flattened into one paragraph |
| Indented YAML code block | fenced block survives; indentation is lost |
| Two-column section | text is linearized in reading order; no column markers |

These are regression anchors, not desired output. If a future engine upgrade fixes a
degradation, the tests should fail and the fixture assertions should be updated
deliberately.

## 10. Verification

- Unit extraction: `src/application/ingest.rs::tests::a_complex_pdf_records_layout_diagnostics_and_degrades_predictably`
- CLI import/search: `tests/cli_ingest.rs::a_complex_pdf_is_searchable_and_keeps_layout_diagnostics`
- Simple page map: `tests/cli_ingest.rs::a_pdf_extracts_into_a_page_marked_sidecar_with_a_run_map`
- Isolated worker: `tests/cli_ingest.rs::a_pdf_imports_through_the_isolated_worker`
- Deadline kill: `tests/cli_ingest.rs::a_stalled_pdf_worker_is_killed_at_the_deadline`
- Output cap: `tests/cli_ingest.rs::a_pdf_worker_that_overruns_stdout_is_killed`
- Worker failure/JSON: `tests/cli_ingest.rs::a_failed_pdf_worker_reports_its_exit_status`, `tests/cli_ingest.rs::an_invalid_pdf_worker_result_is_refused`
- Malformed input: `tests/cli_ingest.rs::a_malformed_pdf_is_refused_and_writes_nothing`
- Edit protection: `tests/cli_ingest.rs::an_edited_pdf_sidecar_is_not_replaced_without_explicit_consent`
- Enrichment: `tests/cli_ingest.rs::an_enriched_pdf_cites_pages_and_keeps_the_source_edge`, `tests/cli_ingest.rs::needs_review_enrichment_marks_both_notes`
- Enrichment bounds: `src/application/document_enrichment.rs::tests::an_oversized_agent_payload_is_rejected`, `tests/cli_ingest.rs::an_oversized_enrichment_payload_is_refused_without_writing`

Regenerate the simple fixtures with `python3 scripts/make-pdf-fixtures.py`. Regenerate
the complex fixture with `./scripts/make-complex-pdf-fixture.sh`.

## 11. Known differences from the reference

| Area | Difference |
|---|---|
| Options hash | Covers the three enforced limits; the reference hashes its full worker-limit object |
| Provenance relation origin | `derived_from` is an authored field/line; the reference projects the relation from `source.entity_external_id` |
| Page citations | Supported through the explicit `import document-enrich` pass; the import itself remains extraction-only |

The extraction body, page markers, OCR markers, page map semantics, timestamps, duration,
confidence, layout diagnostics, process isolation, source/run-note envelope fields, and
sidecar checksum/source-entity behavior follow the reference.
