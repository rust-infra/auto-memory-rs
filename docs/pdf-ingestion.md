# PDF ingestion: from PDF bytes to searchable Markdown

This document archives the PDF path of `auto-memory import document` as implemented for the
Basic Memory 0.24.1 baseline. It covers extraction, the Markdown body contract, page
provenance, idempotency, indexing, retrieval, known layout degradations, and the fixed
fixtures that pin the behavior.

The engine is Firecrawl's `pdf-inspector` **1.27.2**, pinned exactly in `Cargo.toml`.
The reference runs the same engine in a bounded child process; this port links it in and
keeps the source, page and output bounds. See [alignment-0.24.md](alignment-0.24.md) for
the reference comparison and the remaining process-isolation difference.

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
  ├─ read the source once
  │    └─ SHA-256 of the exact bytes used for extraction
  │
  ├─ extract_pdf
  │    ├─ source ≤ 10 MiB
  │    ├─ classify_pdf_mem  → page count ≤ 100
  │    ├─ process_pdf_mem   → classification, confidence, duration, diagnostics
  │    ├─ extract_pages_markdown_mem → per-page Markdown
  │    ├─ validate page entries are exactly 0..N-1
  │    ├─ validate per-page OCR flags == document-level OCR pages
  │    └─ compose_pdf_body → page markers + page map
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
| Worker memory | 512 MiB | no; reference child-process limit |
| Worker wall clock | 30 s | no; reference child-process limit |
| Worker CPU | 25 s | no; reference child-process limit |
| Worker concurrency | 1 | no; the CLI import is already one-shot |

The three enforced limits form the PDF `options_hash`. Changing any of them changes the
run identity. The process limits have no in-process analogue; malformed input is still
contained with `catch_unwind`.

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
title: report.pdf
type: extracted_text
schema: schema/document-extraction
tags:
- document
- pdf
- generated
bm_parse_semantics: false
source: report.pdf
source_checksum: <sha256>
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
  run_id: run-<16 hex>
  input_checksum: <sha256>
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
output:
  document_file_path: report.pdf.md
  raw:
    checksum: sha256:<sha256 of the sidecar bytes>
    created_at: '2026-12-13T16:41:04.862027Z'
```

`output.raw.checksum` is the integrity guard for the sidecar. If the sidecar bytes no
longer match it, the sidecar was edited or enriched after the raw import.

## 6. Identity, no-op, refresh, and edit protection

The run id is a deterministic SHA-256-derived readable id over:

- project-relative source path;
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

The original PDF is **not** indexed as a non-Markdown entity in this port (the H1 scope
decision). The `derived_from` relation points at `report.pdf`, but the target side is not
an entity. The page map is provenance/citation material; it does not affect ranking.

## 8. Complex-layout fixture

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

## 9. Verification

- Unit extraction: `src/application/ingest.rs::tests::a_complex_pdf_records_layout_diagnostics_and_degrades_predictably`
- CLI import/search: `tests/cli_ingest.rs::a_complex_pdf_is_searchable_and_keeps_layout_diagnostics`
- Simple page map: `tests/cli_ingest.rs::a_pdf_extracts_into_a_page_marked_sidecar_with_a_run_map`
- Malformed input: `tests/cli_ingest.rs::a_malformed_pdf_is_refused_and_writes_nothing`
- Edit protection: `tests/cli_ingest.rs::an_edited_pdf_sidecar_is_not_replaced_without_explicit_consent`

Regenerate the simple fixtures with `python3 scripts/make-pdf-fixtures.py`. Regenerate
the complex fixture with `./scripts/make-complex-pdf-fixture.sh`.

## 10. Known differences from the reference

| Area | Difference |
|---|---|
| Process isolation | In-process panic containment instead of a killable child; memory/wall/CPU/concurrency limits are not enforced |
| Run id encoding | Readable `run-<16 hex>` instead of a reference UUID |
| Options hash | Covers the three enforced limits; the reference hashes its full worker-limit object |
| Source envelope | `source` / `source_checksum` strings instead of the reference source object (`kind`, `media_type`, `entity_external_id`, `size_bytes`, `storage_version_id`, `storage_etag`) |
| Source PDF entity | Not indexed as an entity (H1 deferred) |
| Sidecar envelope | No `schema_version`; no `sources` citations; `derived_from` is an authored field/line rather than a relation projected from a source entity |
| Run-note envelope | Missing `schema_version`, `ingestion.started_at`, `output.document_entity_external_id`, `output.raw.kind`, and `output.raw.storage_version_id`; `raw.checksum` covers the sidecar bytes while the reference records a sidecar-Markdown checksum plus a physical storage version, and `raw.created_at` is the acceptance time rather than the extraction time |
| Run-note body | Status-oriented text instead of the reference's permanent descriptive body with source/document wikilinks |
| Page citations | The local import does not run the enrichment pass that emits `locator` / `sources` / footnotes |

The extraction body, page markers, OCR markers, page map semantics, timestamps, duration,
confidence, layout diagnostics, and sidecar checksum behavior follow the reference.
