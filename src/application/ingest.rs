//! Document ingestion: turn a non-Markdown file into a searchable sidecar note.
//!
//! Upstream 0.24.0 (#1006, #1512) adds `bm import document <path>`: it indexes the
//! project, extracts the file's text, and writes `<file>.<ext>.md` beside it plus a run
//! note under `document-ingestion-runs/`, so the extracted text is searchable and its
//! provenance is recorded.
//!
//! The port keeps the same contract:
//!
//! - **CSV** renders a bounded preview of its rows, with strict UTF-8.
//! - **Text-like** formats (`.txt`, `.log`, `.org`) are copied through.
//! - **PDF** is extracted in-process by Firecrawl's `pdf-inspector`, the same native
//!   engine the reference runs in a bounded subprocess. The body keeps the reference's
//!   page markers: `<!-- Page N -->` before each page with a text layer and
//!   `<!-- Page N: OCR required -->` for a page that needs OCR. The complete per-page
//!   map is recorded on the run note; the sidecar carries only a summary, so a
//!   400-page PDF does not repeat its offsets on every read.
//! - **Word, PowerPoint and Excel** still need an external converter (`markitdown`,
//!   `pandoc` or `textutil`). When none is installed the sidecar records that rather
//!   than pretending the file was empty. An empty sidecar reads as "this document has
//!   no text", which is a lie, while an explicit "not extracted" note tells the caller
//!   to install the converter.
//!
//! PDF extraction runs in a bounded `__pdf-worker` child: source, page and output
//! bounds, a 30 s parent deadline, capped stdout/stderr, a 25 s CPU rlimit on Unix
//! and a 512 MiB address-space rlimit on Linux. The parent revalidates the child's
//! JSON, page map and diagnostics before accepting it. A malformed file returns an
//! error instead of aborting the process. Library unit tests fall back in-process
//! when no worker binary is available.
//!
//! Provenance is part of the identity: the extraction summary records the engine,
//! version, profile, options hash, timestamp and duration. A run id covers those
//! inputs, so an engine upgrade or limit change starts a new run, and a re-import is
//! a no-op only while the full identity matches. The run note fingerprints the
//! sidecar bytes so an edited or enriched note is never silently replaced.
//!
//! Three properties the reference promises and this module keeps:
//!
//! - re-running is a **no-op** while the source is unchanged;
//! - a hand-written or enriched note at the sidecar path is **never overwritten**;
//! - extracted text is searchable but **cannot mint observations or relations** — the
//!   sidecar's body is marked `bm_parse_semantics: false`, so the parser treats it as
//!   text rather than knowledge.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::{Error, Result};

/// How much of a CSV file the sidecar renders.
///
/// A preview, not a dump: a 200 MB CSV inlined into a note would make the note
/// unsearchable and the index enormous. The row cap is what "bounded" means here.
pub const CSV_PREVIEW_ROWS: usize = 200;

/// How many characters of a text file the sidecar copies.
pub const TEXT_PREVIEW_CHARS: usize = 40_000;

/// The reference's bound on one PDF source.
pub const PDF_MAX_SOURCE_BYTES: usize = 10 * 1024 * 1024;

/// The reference's bound on one PDF extraction.
pub const PDF_MAX_PAGES: u32 = 100;

/// The reference's bound on the Markdown one PDF extraction may produce.
pub const PDF_MAX_OUTPUT_BYTES: usize = 5 * 1024 * 1024;

/// The reference's memory ceiling, which this port cannot enforce in-process.
///
/// The reference runs the engine in a killable child with these memory, wall-clock
/// and CPU ceilings. This port links the engine in, so the source, page and output
/// bounds are enforced here while process isolation is a documented difference.
pub const PDF_MAX_MEMORY_BYTES: usize = 512 * 1024 * 1024;

/// The reference's wall-clock deadline for one extraction, not enforced in-process.
pub const PDF_TIMEOUT_SECONDS: u64 = 30;

/// The reference's CPU-time ceiling for one extraction, not enforced in-process.
pub const PDF_CPU_SECONDS: u64 = 25;

/// The reference allows one extraction at a time; the CLI is already one-shot, but
/// library callers can overlap. This lock keeps the worker path within that bound.
static PDF_EXTRACTION_LOCK: Mutex<()> = Mutex::new(());

/// The extraction engine recorded on every PDF sidecar and run note.
pub const PDF_ENGINE: &str = "firecrawl/pdf-inspector";

/// The pinned engine version, kept in step with `Cargo.toml` by a test.
///
/// It is part of the note's provenance, so an engine upgrade must be a
/// deliberate edit rather than a silent `cargo update`.
pub const PDF_ENGINE_VERSION: &str = "1.27.2";

/// The extraction profile: page map included, matching the reference's v2.
pub const PDF_EXTRACTION_PROFILE: &str = "pdf-inspector-v2";

/// The raw pipeline version recorded on the ingestion-run note.
pub const PDF_PIPELINE_VERSION: &str = "pdf-inspector-raw-v1";

/// The reference URL that scopes every document-ingestion UUID.
const DOCUMENT_INGESTION_NAMESPACE_URL: &str =
    "https://basicmemory.com/schemas/document-ingestion/v1";

/// One source snapshot recorded in the document envelope.
///
/// The checksum is the `sha256:`-prefixed digest of the exact bytes read for
/// extraction. `started_at` is the run start, not the extraction finish.
#[derive(Debug, Clone, Copy)]
pub struct SourceIdentity<'a> {
    /// Project permalink; part of the deterministic source entity id.
    pub project_permalink: &'a str,
    /// Project-relative source path.
    pub file_path: &'a str,
    /// `sha256:`-prefixed source checksum.
    pub checksum: &'a str,
    /// Source size in bytes.
    pub size_bytes: usize,
    /// RFC 3339 UTC timestamp captured before extraction.
    pub started_at: &'a str,
}

impl SourceIdentity<'_> {
    /// The source file's deterministic entity external id.
    ///
    /// The PDF itself is not indexed as an entity yet (H1), but this is the id
    /// the indexer would assign for the same project/path pair.
    #[must_use]
    pub fn entity_external_id(&self) -> String {
        crate::storage::deterministic_uuid(&format!(
            "{}\u{0}{}",
            self.project_permalink, self.file_path
        ))
    }

    /// The generated document note's deterministic external id.
    #[must_use]
    pub fn document_external_id(&self) -> String {
        document_note_external_id(&self.entity_external_id())
    }
}

/// The UUIDv5 namespace the reference uses for document identities.
fn document_ingestion_namespace() -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        DOCUMENT_INGESTION_NAMESPACE_URL.as_bytes(),
    )
}

fn document_note_external_id(source_entity_external_id: &str) -> String {
    Uuid::new_v5(
        &document_ingestion_namespace(),
        format!("document-note:{source_entity_external_id}").as_bytes(),
    )
    .to_string()
}

/// A fresh RFC 3339 UTC timestamp with microsecond precision.
#[must_use]
pub fn timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

/// The format a document was recognised as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentFormat {
    /// Comma- or tab-separated values.
    Csv,
    /// Plain text or a text-like format.
    Text,
    /// PDF, read by the bundled `pdf-inspector` engine.
    Pdf,
    /// A Word document.
    Word,
    /// A PowerPoint deck.
    PowerPoint,
    /// An Excel workbook.
    Excel,
}

impl DocumentFormat {
    /// Recognise a path's format from its extension.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "csv" | "tsv" => Some(Self::Csv),
            "txt" | "log" | "org" | "rst" | "adoc" => Some(Self::Text),
            "pdf" => Some(Self::Pdf),
            "docx" | "doc" => Some(Self::Word),
            "pptx" | "ppt" => Some(Self::PowerPoint),
            "xlsx" | "xls" => Some(Self::Excel),
            _ => None,
        }
    }

    /// The `type:` the sidecar note carries.
    #[must_use]
    pub fn sidecar_type(self) -> &'static str {
        match self {
            // Upstream 0.24.0: new sidecars use `extracted_text`; older ones kept
            // `document`, and both are accepted on read.
            Self::Csv | Self::Text | Self::Pdf | Self::Word | Self::PowerPoint | Self::Excel => {
                "extracted_text"
            }
        }
    }

    /// The reference's short kind for tags and `document.kind`.
    #[must_use]
    pub fn kind(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Text => "text",
            Self::Pdf => "pdf",
            Self::Word => "docx",
            Self::PowerPoint => "pptx",
            Self::Excel => "xlsx",
        }
    }

    /// The raw pipeline version recorded in the sidecar's `ingestion` block.
    #[must_use]
    pub fn pipeline_version(self) -> &'static str {
        match self {
            Self::Csv => "csv-raw-v1",
            Self::Text => "text-raw-v1",
            Self::Pdf => PDF_PIPELINE_VERSION,
            Self::Word | Self::PowerPoint | Self::Excel => "office-raw-v1",
        }
    }

    /// The media type recorded in the source envelope.
    #[must_use]
    pub fn media_type(self) -> &'static str {
        match self {
            Self::Csv => "text/csv",
            Self::Text => "text/plain",
            Self::Pdf => "application/pdf",
            Self::Word => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::PowerPoint => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            Self::Excel => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        }
    }

    /// The extractor name used in the run identity.
    #[must_use]
    pub fn extractor_engine(self) -> &'static str {
        match self {
            Self::Pdf => PDF_ENGINE,
            Self::Csv => "auto-memory/csv",
            Self::Text => "auto-memory/text",
            Self::Word | Self::PowerPoint | Self::Excel => "auto-memory/office",
        }
    }

    /// The extractor version used in the run identity.
    #[must_use]
    pub fn extractor_version(self) -> &'static str {
        match self {
            Self::Pdf => PDF_ENGINE_VERSION,
            Self::Csv | Self::Text | Self::Word | Self::PowerPoint | Self::Excel => {
                env!("CARGO_PKG_VERSION")
            }
        }
    }

    /// The extraction profile used in the run identity.
    #[must_use]
    pub fn extraction_profile(self) -> &'static str {
        match self {
            Self::Pdf => PDF_EXTRACTION_PROFILE,
            Self::Csv => "csv-preview-v1",
            Self::Text => "text-preview-v1",
            Self::Word | Self::PowerPoint | Self::Excel => "office-external-v1",
        }
    }

    /// The canonical hash of the options that shape this format's extraction.
    #[must_use]
    pub fn options_hash(self) -> String {
        let canonical = match self {
            Self::Pdf => return pdf_options_hash(),
            Self::Csv => format!("{{\"max_rows\":{CSV_PREVIEW_ROWS}}}"),
            Self::Text => format!("{{\"max_chars\":{TEXT_PREVIEW_CHARS}}}"),
            Self::Word | Self::PowerPoint | Self::Excel => "{}".to_owned(),
        };
        format!(
            "sha256:{}",
            crate::storage::checksum_bytes(canonical.as_bytes())
        )
    }

    /// Whether the port can extract this format's text.
    #[must_use]
    pub fn is_extractable(self) -> bool {
        // PDF is extracted in-process; the Office formats still need a converter
        // and report why in their sidecar.
        matches!(self, Self::Csv | Self::Text | Self::Pdf)
    }

    /// Why the format cannot be extracted, for the sidecar's note.
    #[must_use]
    pub fn extractor_hint(self) -> Option<&'static str> {
        match self {
            Self::Csv | Self::Text | Self::Pdf => None,
            Self::Word | Self::PowerPoint | Self::Excel => Some(
                "Office text extraction needs Microsoft's `markitdown`, which this build \
                 does not bundle. Install it and re-run the import to fill this sidecar.",
            ),
        }
    }
}

/// One half-open range of Unicode code points in the extracted body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRange {
    /// One-based physical page number.
    pub page: u32,
    /// Start offset, in Unicode code points.
    pub start: usize,
    /// End offset (exclusive), in Unicode code points.
    pub end: usize,
}

/// The physical pages the extracted body covers, bound to its exact text.
///
/// The offsets describe [`Extraction::text`] — the extractor's body — not the
/// serialized note: the sidecar's provenance line and frontmatter are outside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageMap {
    /// `sha256:<hex>` of the body's UTF-8 bytes.
    pub body_checksum: String,
    /// Length of the body in Unicode code points.
    pub body_length: usize,
    /// One range per physical page, in page order.
    pub pages: Vec<PageRange>,
}

/// What the bundled PDF engine reported about one extraction.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfExtraction {
    /// The engine's classification: `text_based`, `scanned`, `image_based` or `mixed`.
    pub classification: &'static str,
    /// Physical page count.
    pub page_count: u32,
    /// Pages with a usable text layer.
    pub extracted_page_count: u32,
    /// One-based pages that need OCR, sorted and unique.
    pub pages_needing_ocr: Vec<u32>,
    /// Detection confidence reported by the engine.
    pub confidence: f32,
    /// Whether the engine saw broken font encodings in the text.
    pub has_encoding_issues: bool,
    /// Whether the engine detected tables.
    pub has_tables: bool,
    /// Whether the engine detected multi-column layouts.
    pub has_columns: bool,
    /// The per-page map, stored on the run note.
    pub page_map: PageMap,
    /// Canonical SHA-256 of the extraction-shaping limits.
    pub options_hash: String,
    /// When extraction finished, as an RFC 3339 UTC timestamp.
    pub extracted_at: String,
    /// The engine's processing time, in milliseconds.
    pub duration_ms: u64,
}

impl PdfExtraction {
    /// The extraction status: `needs_ocr` when any page lacks a text layer.
    #[must_use]
    pub fn status(&self) -> &'static str {
        if self.pages_needing_ocr.is_empty() {
            "complete"
        } else {
            "needs_ocr"
        }
    }
}

/// The page and output bounds one PDF extraction pass must enforce.
#[derive(Debug, Clone, Copy)]
struct PdfLimits {
    max_pages: u32,
    max_output_bytes: usize,
}

impl Default for PdfLimits {
    fn default() -> Self {
        Self {
            max_pages: PDF_MAX_PAGES,
            max_output_bytes: PDF_MAX_OUTPUT_BYTES,
        }
    }
}

/// The untrusted child process's JSON result.
#[derive(Debug, Serialize, Deserialize)]
struct PdfWorkerOutput {
    text: String,
    classification: String,
    page_count: u32,
    extracted_page_count: u32,
    pages_needing_ocr: Vec<u32>,
    confidence: f32,
    has_encoding_issues: bool,
    has_tables: bool,
    has_columns: bool,
    page_map: PageMap,
    options_hash: String,
    extracted_at: String,
    duration_ms: u64,
}

/// One extracted document, ready to be written as a sidecar note.
#[derive(Debug, Clone, PartialEq)]
pub struct Extraction {
    /// The recognised format.
    pub format: DocumentFormat,
    /// The extracted text.
    pub text: String,
    /// Whether the text was cut short by a preview bound.
    pub truncated: bool,
    /// Number of lines the source had, when it is line-oriented.
    pub line_count: Option<usize>,
    /// Whether text was actually produced (an Office file may need an external tool).
    pub extracted: bool,
    /// PDF provenance, when the bundled engine read the file.
    pub pdf: Option<PdfExtraction>,
}

/// Extract `source`'s text.
///
/// The file is read as bytes and decoded as UTF-8 with replacement, so one bad byte in a
/// log file does not fail the whole import — but a CSV is decoded strictly, because a
/// mis-decoded CSV silently misaligns every column.
pub fn extract(source: &Path, format: DocumentFormat) -> Result<Extraction> {
    let bytes = std::fs::read(source)?;
    extract_bytes(source, format, &bytes)
}

/// Extract `source`'s text from bytes the caller already read.
///
/// The import command reads once and extracts from that snapshot, so the checksum it
/// records describes the same bytes the extractor saw. Office converters still need a
/// path and re-read the file themselves.
pub fn extract_bytes(source: &Path, format: DocumentFormat, bytes: &[u8]) -> Result<Extraction> {
    match format {
        DocumentFormat::Csv => {
            let text = std::str::from_utf8(bytes).map_err(|error| Error::InvalidArgument {
                message: format!(
                    "{} is not valid UTF-8 (byte {}): {}",
                    source.display(),
                    error.valid_up_to(),
                    error
                ),
            })?;
            Ok(extract_csv(text))
        }
        DocumentFormat::Text => {
            let text = String::from_utf8_lossy(bytes).into_owned();
            Ok(extract_text(&text))
        }
        DocumentFormat::Pdf => extract_pdf(source, bytes),
        // Recognised but not extractable here: the sidecar records why, rather than
        // claiming the document was empty.
        other @ (DocumentFormat::Word | DocumentFormat::PowerPoint | DocumentFormat::Excel) => {
            let extracted = extract_external(source, other);
            Ok(match extracted {
                Some(text) => {
                    let line_count = text.lines().count();
                    let truncated = text.chars().count() > TEXT_PREVIEW_CHARS;
                    Extraction {
                        format: other,
                        text: if truncated {
                            text.chars().take(TEXT_PREVIEW_CHARS).collect()
                        } else {
                            text
                        },
                        truncated,
                        line_count: Some(line_count),
                        extracted: true,
                        pdf: None,
                    }
                }
                None => Extraction {
                    format: other,
                    text: String::new(),
                    truncated: false,
                    line_count: None,
                    extracted: false,
                    pdf: None,
                },
            })
        }
    }
}

/// Try the external converters the reference shells out to, plus common local
/// equivalents. A missing tool is not an error: the sidecar records that the text
/// was not extracted.
fn extract_external(source: &Path, format: DocumentFormat) -> Option<String> {
    let path = source.to_string_lossy();
    let attempts: Vec<(&str, Vec<&str>)> = match format {
        DocumentFormat::Word => vec![
            ("markitdown", vec![path.as_ref()]),
            ("pandoc", vec![path.as_ref(), "-t", "plain"]),
            (
                "textutil",
                vec!["-stdout", "-convert", "txt", path.as_ref()],
            ),
        ],
        DocumentFormat::PowerPoint | DocumentFormat::Excel => {
            vec![("markitdown", vec![path.as_ref()])]
        }
        DocumentFormat::Csv | DocumentFormat::Text | DocumentFormat::Pdf => Vec::new(),
    };
    attempts.into_iter().find_map(|(program, args)| {
        let output = Command::new(program).args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        (!text.trim().is_empty()).then(|| text.into_owned())
    })
}

/// Read a PDF through the bounded child process, or in-process when no worker binary
/// is available (library tests).
fn extract_pdf(source: &Path, bytes: &[u8]) -> Result<Extraction> {
    if bytes.len() > PDF_MAX_SOURCE_BYTES {
        return Err(Error::InvalidArgument {
            message: format!(
                "{} is {} bytes; the PDF source limit is {} bytes",
                source.display(),
                bytes.len(),
                PDF_MAX_SOURCE_BYTES
            ),
        });
    }
    let _guard = PDF_EXTRACTION_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(worker) = pdf_worker_path() {
        let output = run_pdf_worker(source, &worker, bytes)?;
        return decode_worker_output(source, &output, PdfLimits::default());
    }
    extract_pdf_in_process(source, bytes, PdfLimits::default())
}

/// Run the bundled engine directly. The worker calls this after applying its own
/// resource limits; the parent fallback calls it only when no worker binary exists.
fn extract_pdf_in_process(source: &Path, bytes: &[u8], limits: PdfLimits) -> Result<Extraction> {
    let extracted_at = timestamp();
    let (processed, pages) =
        contained_pdf_extraction(bytes, limits).map_err(|message| Error::InvalidArgument {
            message: format!("{}: {message}", source.display()),
        })?;

    // The same invariants the reference's worker checks: every physical page has
    // exactly one entry, and the document-level and per-page OCR views agree.
    if pages.pages.len() != processed.page_count as usize {
        return Err(Error::InvalidArgument {
            message: format!(
                "{}: the PDF engine returned {} page entries for {} pages",
                source.display(),
                pages.pages.len(),
                processed.page_count
            ),
        });
    }
    for (index, page) in pages.pages.iter().enumerate() {
        if page.page != index as u32 {
            return Err(Error::InvalidArgument {
                message: format!(
                    "{}: the PDF engine returned pages out of order at index {index}",
                    source.display()
                ),
            });
        }
    }
    let mut flagged: Vec<u32> = pages
        .pages
        .iter()
        .filter(|page| page.needs_ocr)
        .map(|page| page.page + 1)
        .collect();
    flagged.sort_unstable();
    // The reference trusts the per-page pass's document-level view here; the full
    // pass's `pages_needing_ocr` uses a different heuristic and is not the one the
    // worker validates.
    let mut document_level = pages.pages_needing_ocr.clone();
    document_level.sort_unstable();
    document_level.dedup();
    if flagged != document_level {
        return Err(Error::InvalidArgument {
            message: format!(
                "{}: the PDF engine's per-page and document-level OCR views disagree",
                source.display()
            ),
        });
    }

    let (body, ranges) = compose_pdf_body(&pages.pages);
    if body.len() > limits.max_output_bytes {
        return Err(Error::InvalidArgument {
            message: format!(
                "{}: extracted text is {} bytes; the PDF output limit is {} bytes",
                source.display(),
                body.len(),
                limits.max_output_bytes
            ),
        });
    }
    let body_length = body.chars().count();
    let page_map = PageMap {
        body_checksum: format!("sha256:{}", crate::storage::checksum_bytes(body.as_bytes())),
        body_length,
        pages: ranges,
    };
    let confidence = processed.confidence;
    let page_count = processed.page_count;
    let extracted_page_count = page_count - document_level.len() as u32;
    Ok(Extraction {
        format: DocumentFormat::Pdf,
        text: body,
        truncated: false,
        line_count: None,
        extracted: true,
        pdf: Some(PdfExtraction {
            classification: pdf_type_name(processed.pdf_type),
            page_count,
            extracted_page_count,
            pages_needing_ocr: document_level,
            confidence,
            has_encoding_issues: processed.has_encoding_issues,
            has_tables: !pages.pages_with_tables.is_empty(),
            has_columns: !pages.pages_with_columns.is_empty(),
            page_map,
            options_hash: pdf_options_hash(),
            extracted_at,
            duration_ms: processed.processing_time_ms,
        }),
    })
}

fn pdf_error(source: &Path, message: impl Into<String>) -> Error {
    Error::InvalidArgument {
        message: format!("{}: {}", source.display(), message.into()),
    }
}

fn pdf_worker_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AUTO_MEMORY_PDF_WORKER") {
        return Some(PathBuf::from(path));
    }
    // Library unit tests call the engine directly unless a test explicitly points
    // `AUTO_MEMORY_PDF_WORKER` at the CLI binary.
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        let executable = std::env::current_exe().ok()?;
        let name = format!("auto-memory{}", std::env::consts::EXE_SUFFIX);
        if executable
            .file_name()
            .is_some_and(|file| file.to_string_lossy() == name)
        {
            return Some(executable);
        }
        let sibling = executable.with_file_name(&name);
        if sibling.is_file() {
            return Some(sibling);
        }
        let parent = executable.parent()?.parent()?.join(&name);
        parent.is_file().then_some(parent)
    }
}

fn pdf_timeout_seconds() -> u64 {
    std::env::var("AUTO_MEMORY_PDF_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(PDF_TIMEOUT_SECONDS)
}

fn pdf_output_limit() -> usize {
    std::env::var("AUTO_MEMORY_PDF_MAX_OUTPUT_BYTES")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(PDF_MAX_OUTPUT_BYTES)
}

fn run_pdf_worker(source: &Path, worker: &Path, bytes: &[u8]) -> Result<Vec<u8>> {
    let output_limit = pdf_output_limit();
    let timeout = Duration::from_secs(pdf_timeout_seconds());
    let max_pages = PDF_MAX_PAGES.to_string();
    let max_output = output_limit.to_string();
    let max_memory = PDF_MAX_MEMORY_BYTES.to_string();
    let cpu_seconds = PDF_CPU_SECONDS.to_string();
    let mut command = Command::new(worker);
    command
        .arg("__pdf-worker")
        .args(["--max-pages", &max_pages])
        .args(["--max-output-bytes", &max_output])
        .args(["--max-memory-bytes", &max_memory])
        .args(["--cpu-seconds", &cpu_seconds])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        pdf_error(
            source,
            format!("could not start the PDF extraction process: {error}"),
        )
    })?;

    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let input = bytes.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
        let _ = stdin.flush();
    });
    let overflow = Arc::new(AtomicBool::new(false));
    let stdout_reader = std::thread::spawn({
        let overflow = Arc::clone(&overflow);
        move || read_capped(stdout, output_limit, overflow)
    });
    let stderr_reader = std::thread::spawn({
        let overflow = Arc::clone(&overflow);
        move || read_capped(stderr, output_limit, overflow)
    });

    let deadline = Instant::now() + timeout;
    let mut failure = None;
    let mut status = None;
    loop {
        if overflow.load(Ordering::Relaxed) {
            failure = Some("PDF extraction exceeded the configured output byte limit");
            break;
        }
        match child.try_wait() {
            Ok(Some(exited)) => {
                status = Some(exited);
                break;
            }
            Ok(None) => {}
            Err(error) => {
                failure = Some("could not wait for the PDF extraction process");
                let _ = error;
                break;
            }
        }
        if Instant::now() >= deadline {
            failure = Some("PDF extraction exceeded the configured deadline");
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if failure.is_some() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = writer.join();
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    if let Some(message) = failure {
        return Err(pdf_error(source, message));
    }
    let status = status.expect("a status is set when no failure occurred");
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let detail = detail.trim();
        let detail = detail
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        let detail = if detail.is_empty() {
            "no error detail".to_owned()
        } else {
            detail
        };
        return Err(pdf_error(
            source,
            format!(
                "PDF extraction process failed with exit code {}: {detail}",
                status.code().unwrap_or(-1)
            ),
        ));
    }
    if overflow.load(Ordering::Relaxed) {
        return Err(pdf_error(
            source,
            "PDF extraction exceeded the configured output byte limit",
        ));
    }
    Ok(stdout)
}

fn read_capped(
    mut stream: impl Read + Send + 'static,
    cap: usize,
    overflow: Arc<AtomicBool>,
) -> Vec<u8> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > cap {
                    overflow.store(true, Ordering::Relaxed);
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    buffer
}

fn decode_worker_output(source: &Path, output: &[u8], limits: PdfLimits) -> Result<Extraction> {
    let worker: PdfWorkerOutput = serde_json::from_slice(output).map_err(|error| {
        pdf_error(
            source,
            format!("PDF extraction process returned an invalid result: {error}"),
        )
    })?;
    if worker.page_count == 0 || worker.page_count > limits.max_pages {
        return Err(pdf_error(
            source,
            "PDF extraction process returned an invalid page count",
        ));
    }
    if worker.text.len() > limits.max_output_bytes {
        return Err(pdf_error(
            source,
            "PDF extraction exceeded the configured output byte limit",
        ));
    }
    if worker.page_map.body_length != worker.text.chars().count()
        || worker.page_map.body_checksum
            != format!(
                "sha256:{}",
                crate::storage::checksum_bytes(worker.text.as_bytes())
            )
    {
        return Err(pdf_error(
            source,
            "PDF extraction process returned a page map that does not match its text",
        ));
    }
    if worker.page_map.pages.len() != worker.page_count as usize {
        return Err(pdf_error(
            source,
            "PDF extraction process returned an incomplete page map",
        ));
    }
    let mut end = 0;
    for (index, page) in worker.page_map.pages.iter().enumerate() {
        if page.page != index as u32 + 1 || page.start != end || page.end < page.start {
            return Err(pdf_error(
                source,
                "PDF extraction process returned an invalid page map",
            ));
        }
        end = page.end;
    }
    if end != worker.page_map.body_length {
        return Err(pdf_error(
            source,
            "PDF extraction page map does not cover the whole body",
        ));
    }
    if worker.pages_needing_ocr != {
        let mut pages = worker.pages_needing_ocr.clone();
        pages.sort_unstable();
        pages.dedup();
        pages
    } || worker
        .pages_needing_ocr
        .iter()
        .any(|page| *page == 0 || *page > worker.page_count)
        || worker.extracted_page_count != worker.page_count - worker.pages_needing_ocr.len() as u32
    {
        return Err(pdf_error(
            source,
            "PDF extraction process returned inconsistent OCR diagnostics",
        ));
    }
    if !worker.confidence.is_finite() || !(0.0..=1.0).contains(&worker.confidence) {
        return Err(pdf_error(
            source,
            "PDF extraction process returned an invalid confidence",
        ));
    }
    if worker.options_hash != pdf_options_hash() {
        return Err(pdf_error(
            source,
            "PDF extraction process returned a different options identity",
        ));
    }
    if worker.extracted_at.trim().is_empty() {
        return Err(pdf_error(
            source,
            "PDF extraction process returned no extraction timestamp",
        ));
    }
    let classification = pdf_classification(&worker.classification).ok_or_else(|| {
        pdf_error(
            source,
            "PDF extraction process returned an unknown classification",
        )
    })?;
    Ok(Extraction {
        format: DocumentFormat::Pdf,
        text: worker.text,
        truncated: false,
        line_count: None,
        extracted: true,
        pdf: Some(PdfExtraction {
            classification,
            page_count: worker.page_count,
            extracted_page_count: worker.extracted_page_count,
            pages_needing_ocr: worker.pages_needing_ocr,
            confidence: worker.confidence,
            has_encoding_issues: worker.has_encoding_issues,
            has_tables: worker.has_tables,
            has_columns: worker.has_columns,
            page_map: worker.page_map,
            options_hash: worker.options_hash,
            extracted_at: worker.extracted_at,
            duration_ms: worker.duration_ms,
        }),
    })
}

fn pdf_classification(value: &str) -> Option<&'static str> {
    match value {
        "text_based" => Some("text_based"),
        "scanned" => Some("scanned"),
        "image_based" => Some("image_based"),
        "mixed" => Some("mixed"),
        _ => None,
    }
}

fn next_worker_limit(
    arguments: &mut impl Iterator<Item = String>,
    flag: &str,
) -> std::result::Result<u64, String> {
    arguments
        .next()
        .ok_or_else(|| format!("missing value for {flag}"))?
        .parse()
        .map_err(|_| format!("invalid value for {flag}"))
}

fn pdf_worker_run() -> std::result::Result<(), String> {
    let mut max_pages = PDF_MAX_PAGES as u64;
    let mut max_output_bytes = PDF_MAX_OUTPUT_BYTES as u64;
    let mut max_memory_bytes = PDF_MAX_MEMORY_BYTES as u64;
    let mut cpu_seconds = PDF_CPU_SECONDS;
    let mut arguments = std::env::args().skip(2);
    while let Some(flag) = arguments.next() {
        match flag.as_str() {
            "--max-pages" => max_pages = next_worker_limit(&mut arguments, &flag)?,
            "--max-output-bytes" => {
                max_output_bytes = next_worker_limit(&mut arguments, &flag)?;
            }
            "--max-memory-bytes" => {
                max_memory_bytes = next_worker_limit(&mut arguments, &flag)?;
            }
            "--cpu-seconds" => cpu_seconds = next_worker_limit(&mut arguments, &flag)?,
            other => return Err(format!("unknown PDF worker argument: {other}")),
        }
    }
    apply_worker_limits(max_memory_bytes, cpu_seconds)?;
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(PDF_MAX_SOURCE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not read PDF bytes: {error}"))?;
    if bytes.len() > PDF_MAX_SOURCE_BYTES {
        return Err("PDF source exceeds the configured extraction byte limit".to_owned());
    }
    let extraction = extract_pdf_in_process(
        Path::new("<pdf-worker>"),
        &bytes,
        PdfLimits {
            max_pages: max_pages
                .try_into()
                .map_err(|_| "page limit is too large")?,
            max_output_bytes: max_output_bytes
                .try_into()
                .map_err(|_| "output limit is too large")?,
        },
    )
    .map_err(|error| error.to_string())?;
    let pdf = extraction
        .pdf
        .ok_or_else(|| "PDF worker produced no PDF provenance".to_owned())?;
    let payload = PdfWorkerOutput {
        text: extraction.text,
        classification: pdf.classification.to_owned(),
        page_count: pdf.page_count,
        extracted_page_count: pdf.extracted_page_count,
        pages_needing_ocr: pdf.pages_needing_ocr,
        confidence: pdf.confidence,
        has_encoding_issues: pdf.has_encoding_issues,
        has_tables: pdf.has_tables,
        has_columns: pdf.has_columns,
        page_map: pdf.page_map,
        options_hash: pdf.options_hash,
        extracted_at: pdf.extracted_at,
        duration_ms: pdf.duration_ms,
    };
    let json = serde_json::to_vec(&payload)
        .map_err(|error| format!("could not encode result: {error}"))?;
    if json.len() > max_output_bytes as usize {
        return Err("PDF extraction result exceeds the configured output byte limit".to_owned());
    }
    std::io::stdout()
        .write_all(&json)
        .map_err(|error| format!("could not write result: {error}"))?;
    Ok(())
}

#[cfg(unix)]
fn apply_worker_limits(max_memory_bytes: u64, cpu_seconds: u64) -> std::result::Result<(), String> {
    #[cfg(target_os = "linux")]
    unsafe {
        let memory = libc::rlimit {
            rlim_cur: max_memory_bytes as libc::rlim_t,
            rlim_max: max_memory_bytes as libc::rlim_t,
        };
        if libc::setrlimit(libc::RLIMIT_AS, &memory) != 0 {
            return Err("could not apply the PDF memory limit".to_owned());
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = max_memory_bytes;
    unsafe {
        let cpu = libc::rlimit {
            rlim_cur: cpu_seconds as libc::rlim_t,
            rlim_max: cpu_seconds.saturating_add(1) as libc::rlim_t,
        };
        if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0 {
            return Err("could not apply the PDF CPU limit".to_owned());
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn apply_worker_limits(
    _max_memory_bytes: u64,
    _cpu_seconds: u64,
) -> std::result::Result<(), String> {
    Ok(())
}

/// The hidden `__pdf-worker` entry point used by [`extract_pdf`].
pub fn pdf_worker_entry() -> ExitCode {
    match pdf_worker_run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// Run the engine's classify, extract and per-page passes with panics contained. A
/// malformed file must return an error, never abort the process.
fn contained_pdf_extraction(
    bytes: &[u8],
    limits: PdfLimits,
) -> std::result::Result<
    (
        pdf_inspector::PdfProcessResult,
        pdf_inspector::PagesExtractionResult,
    ),
    String,
> {
    quiet_panics(|| {
        // Classify first, exactly as the reference worker does: it is the cheap
        // metadata pass, so a 400-page PDF is refused before the expensive
        // extraction rather than after it.
        let classification =
            pdf_inspector::classify_pdf_mem(bytes).map_err(|error| error.to_string())?;
        if classification.page_count == 0 {
            return Err("the PDF has no pages".to_owned());
        }
        if classification.page_count > limits.max_pages {
            return Err(format!(
                "the PDF has {} pages; the extraction limit is {}",
                classification.page_count, limits.max_pages
            ));
        }
        let processed = pdf_inspector::process_pdf_mem(bytes).map_err(|error| error.to_string())?;
        if processed.page_count != classification.page_count {
            return Err("the PDF engine's two passes disagree about the page count".to_owned());
        }
        let pages = pdf_inspector::extract_pages_markdown_mem(bytes, None)
            .map_err(|error| error.to_string())?;
        Ok((processed, pages))
    })
    .map_err(|_| "the PDF parser failed on this file".to_owned())?
}

/// Compose the canonical per-page body and its page map.
///
/// A page with a text layer becomes `<!-- Page N -->` followed by its Markdown; a
/// page that needs OCR becomes `<!-- Page N: OCR required -->` and keeps its range.
/// Separators belong to the preceding page and the last page ends with one newline,
/// so the map partitions the body exactly.
fn compose_pdf_body(pages: &[pdf_inspector::PageMarkdown]) -> (String, Vec<PageRange>) {
    let mut body = String::new();
    let mut ranges = Vec::with_capacity(pages.len());
    let mut offset = 0usize;
    let last = pages.len().saturating_sub(1);
    for (index, page) in pages.iter().enumerate() {
        let number = page.page + 1;
        let part = if page.needs_ocr {
            format!("<!-- Page {number}: OCR required -->")
        } else {
            format!("<!-- Page {number} -->\n\n{}", page.markdown.trim())
        };
        // Measure the text the note stores: CRLF and CR are normalized first.
        let normalized = part.replace("\r\n", "\n").replace('\r', "\n");
        let normalized = if index < last {
            format!("{normalized}\n\n")
        } else {
            format!("{}\n", normalized.trim_end())
        };
        let start = offset;
        offset += normalized.chars().count();
        body.push_str(&normalized);
        ranges.push(PageRange {
            page: number,
            start,
            end: offset,
        });
    }
    (body, ranges)
}

/// The engine's snake_case classification, matching the reference's values.
fn pdf_type_name(pdf_type: pdf_inspector::PdfType) -> &'static str {
    use pdf_inspector::PdfType;
    match pdf_type {
        PdfType::TextBased => "text_based",
        PdfType::Scanned => "scanned",
        PdfType::ImageBased => "image_based",
        PdfType::Mixed => "mixed",
    }
}

/// The canonical identity of the PDF extraction options this build enforces.
///
/// The reference hashes its whole `PdfInspectorLimits` object. This port enforces
/// the source, page and output bounds but runs in-process, so its options object
/// contains only those three. Changing any of them changes every run identity.
#[must_use]
pub fn pdf_options_hash() -> String {
    let canonical = format!(
        "{{\"max_output_bytes\":{PDF_MAX_OUTPUT_BYTES},\"max_pages\":{PDF_MAX_PAGES},\
         \"max_source_bytes\":{PDF_MAX_SOURCE_BYTES}}}"
    );
    format!(
        "sha256:{}",
        crate::storage::checksum_bytes(canonical.as_bytes())
    )
}

thread_local! {
    /// Set only on the thread running the bundled PDF parser.
    static QUIET_PANIC: Cell<bool> = const { Cell::new(false) };
}

static QUIET_PANIC_HOOK: Once = Once::new();

/// Catch a panic from the PDF parser without printing its panic message.
///
/// The hook is installed once and consults a thread-local flag, so a panic on any
/// other thread still reaches the default reporting path.
fn quiet_panics<T>(run: impl FnOnce() -> T) -> std::thread::Result<T> {
    QUIET_PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // `try_with` keeps a panic during thread-local teardown on the
            // normal reporting path instead of aborting inside the hook.
            let quiet = QUIET_PANIC.try_with(Cell::get).unwrap_or(false);
            if !quiet {
                previous(info);
            }
        }));
    });
    QUIET_PANIC.with(|quiet| quiet.set(true));
    let outcome = catch_unwind(AssertUnwindSafe(run));
    QUIET_PANIC.with(|quiet| quiet.set(false));
    outcome
}

/// Render a bounded CSV preview as a Markdown table.
fn extract_csv(text: &str) -> Extraction {
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let preview: Vec<&str> = lines.iter().take(CSV_PREVIEW_ROWS + 1).copied().collect();
    let truncated = total > preview.len();

    let mut out = String::new();
    for (index, line) in preview.iter().enumerate() {
        let cells = split_csv_row(line);
        out.push_str("| ");
        out.push_str(&cells.join(" | "));
        out.push_str(" |\n");
        // A Markdown table needs its separator after the header row.
        if index == 0 {
            out.push('|');
            for _ in 0..cells.len() {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    if truncated {
        out.push_str(&format!(
            "\n*Preview: first {} of {total} rows.*\n",
            preview.len()
        ));
    }
    Extraction {
        format: DocumentFormat::Csv,
        text: out,
        truncated,
        line_count: Some(total),
        extracted: true,
        pdf: None,
    }
}

/// Split one CSV row, honouring double-quoted fields.
fn split_csv_row(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' if in_quotes && characters.peek() == Some(&'"') => {
                current.push('"');
                characters.next();
            }
            '"' => in_quotes = !in_quotes,
            ',' | '\t' if !in_quotes => {
                cells.push(current.trim().to_owned());
                current.clear();
            }
            other => current.push(other),
        }
    }
    cells.push(current.trim().to_owned());
    cells
}

/// Copy a text file through, bounded.
fn extract_text(text: &str) -> Extraction {
    let line_count = text.lines().count();
    let truncated = text.chars().count() > TEXT_PREVIEW_CHARS;
    let body = if truncated {
        text.chars().take(TEXT_PREVIEW_CHARS).collect()
    } else {
        text.to_owned()
    };
    Extraction {
        format: DocumentFormat::Text,
        text: body,
        truncated,
        line_count: Some(line_count),
        extracted: true,
        pdf: None,
    }
}

/// The sidecar path for a source file: `<file>.<ext>.md`, beside it.
#[must_use]
pub fn sidecar_path(source: &Path) -> PathBuf {
    let mut name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.push_str(".md");
    source.with_file_name(name)
}

/// A deterministic UUIDv5 run id over every extraction-shaping input.
///
/// The identity mirrors the reference's `derive_document_ingestion_run_id`:
/// source entity id, source checksum, pipeline, engine, engine version, profile,
/// options hash and prompt version. An engine upgrade or a limit change starts a
/// new run instead of reusing an older provenance record.
#[must_use]
pub fn run_id(source: &SourceIdentity<'_>, extraction: &Extraction) -> String {
    let mut identity = BTreeMap::new();
    let options_hash = extraction.pdf.as_ref().map_or_else(
        || extraction.format.options_hash(),
        |pdf| pdf.options_hash.clone(),
    );
    identity.insert("extraction_options_hash", Value::String(options_hash));
    identity.insert(
        "extractor_engine",
        Value::String(extraction.format.extractor_engine().to_owned()),
    );
    identity.insert(
        "extractor_version",
        Value::String(extraction.format.extractor_version().to_owned()),
    );
    identity.insert(
        "extraction_profile",
        Value::String(extraction.format.extraction_profile().to_owned()),
    );
    identity.insert(
        "pipeline_version",
        Value::String(extraction.format.pipeline_version().to_owned()),
    );
    identity.insert("prompt_version", Value::Null);
    identity.insert("source_checksum", Value::String(source.checksum.to_owned()));
    identity.insert(
        "source_entity_external_id",
        Value::String(source.entity_external_id()),
    );
    let identity = serde_json::to_string(&identity).expect("run identity is JSON-safe");
    Uuid::new_v5(&document_ingestion_namespace(), identity.as_bytes()).to_string()
}

/// The extraction summary the reference records on an extracted-text sidecar.
///
/// `include_page_map` is `false` for the sidecar and `true` for the run note. The
/// field names follow the reference's `DocumentExtractionV1` contract so a reader
/// that understands one understands the other.
fn pdf_extraction_mapping(pdf: &PdfExtraction, include_page_map: bool) -> serde_yaml_ng::Value {
    let mut mapping = serde_yaml_ng::Mapping::new();
    let mut insert = |key: &str, value: serde_yaml_ng::Value| {
        mapping.insert(serde_yaml_ng::Value::String(key.to_owned()), value);
    };
    insert(
        "engine",
        serde_yaml_ng::Value::String(PDF_ENGINE.to_owned()),
    );
    insert(
        "engine_version",
        serde_yaml_ng::Value::String(PDF_ENGINE_VERSION.to_owned()),
    );
    insert(
        "profile",
        serde_yaml_ng::Value::String(PDF_EXTRACTION_PROFILE.to_owned()),
    );
    insert(
        "options_hash",
        serde_yaml_ng::Value::String(pdf.options_hash.clone()),
    );
    insert(
        "classification",
        serde_yaml_ng::Value::String(pdf.classification.to_owned()),
    );
    insert(
        "status",
        serde_yaml_ng::Value::String(pdf.status().to_owned()),
    );
    insert(
        "extracted_at",
        serde_yaml_ng::Value::String(pdf.extracted_at.clone()),
    );
    insert("duration_ms", serde_yaml_ng::Value::from(pdf.duration_ms));
    insert(
        "page_count",
        serde_yaml_ng::Value::from(pdf.page_count as usize),
    );
    insert(
        "extracted_page_count",
        serde_yaml_ng::Value::from(pdf.extracted_page_count as usize),
    );
    insert(
        "requires_ocr",
        serde_yaml_ng::Value::Bool(!pdf.pages_needing_ocr.is_empty()),
    );
    insert(
        "ocr_page_count",
        serde_yaml_ng::Value::from(pdf.pages_needing_ocr.len()),
    );
    insert(
        "pages_needing_ocr",
        serde_yaml_ng::Value::Sequence(
            pdf.pages_needing_ocr
                .iter()
                .map(|page| serde_yaml_ng::Value::from(*page as usize))
                .collect(),
        ),
    );
    if include_page_map {
        let mut page_map = serde_yaml_ng::Mapping::new();
        let mut insert_map = |key: &str, value: serde_yaml_ng::Value| {
            page_map.insert(serde_yaml_ng::Value::String(key.to_owned()), value);
        };
        insert_map(
            "unit",
            serde_yaml_ng::Value::String("unicode_code_point".to_owned()),
        );
        insert_map(
            "body_checksum",
            serde_yaml_ng::Value::String(pdf.page_map.body_checksum.clone()),
        );
        insert_map(
            "body_length",
            serde_yaml_ng::Value::from(pdf.page_map.body_length),
        );
        let pages = pdf
            .page_map
            .pages
            .iter()
            .map(|range| {
                let mut entry = serde_yaml_ng::Mapping::new();
                entry.insert(
                    serde_yaml_ng::Value::String("page".to_owned()),
                    serde_yaml_ng::Value::from(range.page as usize),
                );
                entry.insert(
                    serde_yaml_ng::Value::String("start".to_owned()),
                    serde_yaml_ng::Value::from(range.start),
                );
                entry.insert(
                    serde_yaml_ng::Value::String("end".to_owned()),
                    serde_yaml_ng::Value::from(range.end),
                );
                serde_yaml_ng::Value::Mapping(entry)
            })
            .collect();
        insert_map("pages", serde_yaml_ng::Value::Sequence(pages));
        insert("page_map", serde_yaml_ng::Value::Mapping(page_map));
    }
    insert(
        "confidence",
        serde_yaml_ng::Value::from(f64::from(pdf.confidence)),
    );
    insert(
        "has_encoding_issues",
        serde_yaml_ng::Value::Bool(pdf.has_encoding_issues),
    );
    insert("has_tables", serde_yaml_ng::Value::Bool(pdf.has_tables));
    insert("has_columns", serde_yaml_ng::Value::Bool(pdf.has_columns));
    serde_yaml_ng::Value::Mapping(mapping)
}

/// The source object the reference records on document and run notes.
fn source_mapping(source: &SourceIdentity<'_>, format: DocumentFormat) -> serde_yaml_ng::Value {
    let mut mapping = serde_yaml_ng::Mapping::new();
    let mut insert = |key: &str, value: serde_yaml_ng::Value| {
        mapping.insert(serde_yaml_ng::Value::String(key.to_owned()), value);
    };
    insert("kind", serde_yaml_ng::Value::String("file".to_owned()));
    insert(
        "media_type",
        serde_yaml_ng::Value::String(format.media_type().to_owned()),
    );
    insert(
        "entity_external_id",
        serde_yaml_ng::Value::String(source.entity_external_id()),
    );
    insert(
        "file_path",
        serde_yaml_ng::Value::String(source.file_path.to_owned()),
    );
    insert(
        "checksum",
        serde_yaml_ng::Value::String(source.checksum.to_owned()),
    );
    insert("size_bytes", serde_yaml_ng::Value::from(source.size_bytes));
    // The local reference reader uses the checksum as the storage ETag and has
    // no separate storage version id.
    insert(
        "storage_etag",
        serde_yaml_ng::Value::String(source.checksum.to_owned()),
    );
    serde_yaml_ng::Value::Mapping(mapping)
}

/// The raw-ingestion state the reference records beside an extraction.
///
/// Sidecars carry the `DocumentIngestionV1` shape; run notes add `started_at`
/// because they use `DocumentIngestionRunStateV1`.
fn ingestion_mapping(
    run_id: &str,
    source_checksum: &str,
    pipeline_version: &str,
    started_at: Option<&str>,
) -> serde_yaml_ng::Value {
    let mut mapping = serde_yaml_ng::Mapping::new();
    let mut insert = |key: &str, value: serde_yaml_ng::Value| {
        mapping.insert(serde_yaml_ng::Value::String(key.to_owned()), value);
    };
    if started_at.is_some() {
        insert("run_id", serde_yaml_ng::Value::String(run_id.to_owned()));
    }
    insert("stage", serde_yaml_ng::Value::String("raw".to_owned()));
    insert(
        "pipeline_version",
        serde_yaml_ng::Value::String(pipeline_version.to_owned()),
    );
    if started_at.is_none() {
        insert("run_id", serde_yaml_ng::Value::String(run_id.to_owned()));
    }
    insert(
        "input_checksum",
        serde_yaml_ng::Value::String(source_checksum.to_owned()),
    );
    if let Some(started_at) = started_at {
        insert(
            "started_at",
            serde_yaml_ng::Value::String(started_at.to_owned()),
        );
    }
    serde_yaml_ng::Value::Mapping(mapping)
}

/// The sidecar note's frontmatter and body, ready to write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Sidecar {
    /// Project-relative path of the sidecar note.
    pub file_path: String,
    /// Full note text, frontmatter included.
    pub content: String,
}

/// Build the sidecar note for one extraction.
///
/// `bm_parse_semantics: false` is the load-bearing key: it tells the parser that this body
/// is extracted text, not authored knowledge, so the import cannot mint observations or
/// relations from a document's contents.
#[must_use]
pub fn build_sidecar(source: &SourceIdentity<'_>, extraction: &Extraction) -> Sidecar {
    let title = source
        .file_path
        .rsplit('/')
        .next()
        .unwrap_or(source.file_path)
        .to_owned();
    let sidecar = format!("{}.md", source.file_path);
    let mut frontmatter = serde_yaml_ng::Mapping::new();
    let mut insert = |key: &str, value: serde_yaml_ng::Value| {
        frontmatter.insert(serde_yaml_ng::Value::String(key.to_owned()), value);
    };
    insert(
        "schema_version",
        serde_yaml_ng::Value::String("1".to_owned()),
    );
    insert("title", serde_yaml_ng::Value::String(title));
    insert(
        "type",
        serde_yaml_ng::Value::String(extraction.format.sidecar_type().to_owned()),
    );
    insert(
        "schema",
        serde_yaml_ng::Value::String("schema/document-extraction".to_owned()),
    );
    insert(
        "tags",
        serde_yaml_ng::Value::Sequence(vec![
            serde_yaml_ng::Value::String("document".to_owned()),
            serde_yaml_ng::Value::String(extraction.format.kind().to_owned()),
            serde_yaml_ng::Value::String("generated".to_owned()),
        ]),
    );
    insert("bm_parse_semantics", serde_yaml_ng::Value::Bool(false));
    insert("source", source_mapping(source, extraction.format));
    // Upstream 0.24.0 (#1744): the sidecar is linked to the file it came from by a
    // `derived_from` relation, so the graph answers "what was extracted from this?".
    // The relation is authored in the body, which is where the parser reads relations
    // from; it survives even though the extracted text itself is graph-silent.
    insert(
        "derived_from",
        serde_yaml_ng::Value::String(source.file_path.to_owned()),
    );
    if let Some(pdf) = &extraction.pdf {
        // The sidecar carries the extraction summary; the per-page map stays on the
        // run note, so a long PDF does not repeat thousands of offsets on every read.
        insert("extraction", pdf_extraction_mapping(pdf, false));
    }
    insert(
        "ingestion",
        ingestion_mapping(
            &run_id(source, extraction),
            source.checksum,
            extraction.format.pipeline_version(),
            None,
        ),
    );
    let mut document = serde_yaml_ng::Mapping::new();
    document.insert(
        serde_yaml_ng::Value::String("kind".to_owned()),
        serde_yaml_ng::Value::String(extraction.format.kind().to_owned()),
    );
    insert("document", serde_yaml_ng::Value::Mapping(document));
    if let Some(count) = extraction.line_count {
        insert("source_lines", serde_yaml_ng::Value::from(count));
    }
    if extraction.truncated {
        insert("extraction_truncated", serde_yaml_ng::Value::Bool(true));
    }
    let frontmatter = format!(
        "---\n{}---\n\n",
        crate::markdown::serialize::dump_yaml(&frontmatter)
    );

    let mut body = String::new();
    // The relation line is authored text, not extracted text, so it belongs above the
    // `bm_parse_semantics: false` boundary: a `derived_from` edge is knowledge about the
    // sidecar, while the document's own words are not.
    body.push_str(&format!("- derived_from [[{}]]\n\n", source.file_path));
    if !extraction.extracted
        && let Some(hint) = extraction.format.extractor_hint()
    {
        // Not an empty body: an empty sidecar reads as "this document has no text".
        body.push_str(&format!("> [!warning] Not extracted\n>\n> {hint}\n\n"));
        body.push_str(&format!(
            "The source file `{}` was indexed, but its text is not in this \
             note.\n",
            source.file_path
        ));
    } else {
        body.push_str(&extraction.text);
        if !body.ends_with('\n') {
            body.push('\n');
        }
    }
    Sidecar {
        file_path: sidecar,
        content: format!("{frontmatter}{body}"),
    }
}

/// Build the ingestion-run note that records provenance.
///
/// Upstream 0.24.0 keeps the per-page map only here, so a 400-page PDF's sidecar stays
/// small while the run note carries the detail.
#[must_use]
pub fn build_run_note(
    source: &SourceIdentity<'_>,
    extraction: &Extraction,
    run_id: &str,
) -> Sidecar {
    let file_path = format!("document-ingestion-runs/{run_id}.md");
    let sidecar = build_sidecar(source, extraction);
    let sidecar_checksum = format!(
        "sha256:{}",
        crate::storage::checksum_bytes(sidecar.content.as_bytes())
    );
    let mut mapping = serde_yaml_ng::Mapping::new();
    let mut insert = |key: &str, value: serde_yaml_ng::Value| {
        mapping.insert(serde_yaml_ng::Value::String(key.to_owned()), value);
    };
    insert(
        "schema_version",
        serde_yaml_ng::Value::String("1".to_owned()),
    );
    insert("title", serde_yaml_ng::Value::String(run_id.to_owned()));
    insert(
        "type",
        serde_yaml_ng::Value::String("document_ingestion_run".to_owned()),
    );
    insert(
        "schema",
        serde_yaml_ng::Value::String("schema/document-ingestion-run".to_owned()),
    );
    insert(
        "tags",
        serde_yaml_ng::Value::Sequence(vec![
            serde_yaml_ng::Value::String("document".to_owned()),
            serde_yaml_ng::Value::String("ingestion-run".to_owned()),
        ]),
    );
    insert("bm_parse_semantics", serde_yaml_ng::Value::Bool(false));
    insert("source", source_mapping(source, extraction.format));
    if let Some(pdf) = &extraction.pdf {
        // The full record, page map included, lives here and only here.
        insert("extraction", pdf_extraction_mapping(pdf, true));
    }
    insert(
        "ingestion",
        ingestion_mapping(
            run_id,
            source.checksum,
            extraction.format.pipeline_version(),
            Some(source.started_at),
        ),
    );
    let mut raw = serde_yaml_ng::Mapping::new();
    raw.insert(
        serde_yaml_ng::Value::String("kind".to_owned()),
        serde_yaml_ng::Value::String("raw_extraction".to_owned()),
    );
    raw.insert(
        serde_yaml_ng::Value::String("checksum".to_owned()),
        serde_yaml_ng::Value::String(sidecar_checksum.clone()),
    );
    raw.insert(
        serde_yaml_ng::Value::String("storage_version_id".to_owned()),
        serde_yaml_ng::Value::String(sidecar_checksum),
    );
    raw.insert(
        serde_yaml_ng::Value::String("created_at".to_owned()),
        serde_yaml_ng::Value::String(timestamp()),
    );
    let mut output = serde_yaml_ng::Mapping::new();
    output.insert(
        serde_yaml_ng::Value::String("document_entity_external_id".to_owned()),
        serde_yaml_ng::Value::String(source.document_external_id()),
    );
    output.insert(
        serde_yaml_ng::Value::String("document_file_path".to_owned()),
        serde_yaml_ng::Value::String(sidecar.file_path.clone()),
    );
    output.insert(
        serde_yaml_ng::Value::String("raw".to_owned()),
        serde_yaml_ng::Value::Mapping(raw),
    );
    insert("output", serde_yaml_ng::Value::Mapping(output));
    let mut content = format!(
        "---\n{}---\n\n",
        crate::markdown::serialize::dump_yaml(&mapping)
    );

    content.push_str(&format!(
        "This note records the text extraction of {}. The extracted text is in {}.\n",
        run_note_link(source.file_path, "the source file"),
        run_note_link(&sidecar.file_path, "the document note"),
    ));
    Sidecar { file_path, content }
}

/// Link a path from the permanent run-note body, or name it when a wikilink
/// would break on the path's delimiters.
fn run_note_link(file_path: &str, description: &str) -> String {
    if ["[[", "]]", "|", "\n", "\r"]
        .iter()
        .any(|token| file_path.contains(token))
    {
        format!("{description} (path in frontmatter)")
    } else {
        format!("[[{file_path}]]")
    }
}

fn yaml_string(mapping: &serde_yaml_ng::Mapping, key: &str) -> Option<String> {
    mapping
        .get(serde_yaml_ng::Value::String(key.to_owned()))
        .and_then(|value| value.as_str())
        .map(str::to_owned)
}

fn yaml_mapping<'a>(
    mapping: &'a serde_yaml_ng::Mapping,
    key: &str,
) -> Option<&'a serde_yaml_ng::Mapping> {
    mapping
        .get(serde_yaml_ng::Value::String(key.to_owned()))
        .and_then(|value| value.as_mapping())
}

/// Whether an existing sidecar was produced by the same source and extraction identity.
///
/// This deliberately ignores `extracted_at` and `duration_ms`: an unchanged re-run must
/// stay a no-op, while a different engine version, extraction profile or options hash
/// must be treated as a new run.
#[must_use]
pub fn sidecar_is_unchanged(
    existing: &str,
    extraction: &Extraction,
    source_checksum: &str,
) -> bool {
    let Ok(Some((frontmatter, _))) = crate::markdown::serialize::split_frontmatter(existing) else {
        return false;
    };
    let recorded_source_checksum = yaml_mapping(&frontmatter, "source")
        .and_then(|source| yaml_string(source, "checksum"))
        .or_else(|| yaml_string(&frontmatter, "source_checksum"));
    if recorded_source_checksum.as_deref() != Some(source_checksum) {
        return false;
    }
    let Some(ingestion) = yaml_mapping(&frontmatter, "ingestion") else {
        return false;
    };
    if yaml_string(ingestion, "pipeline_version").as_deref()
        != Some(extraction.format.pipeline_version())
    {
        return false;
    }
    let Some(pdf) = &extraction.pdf else {
        return true;
    };
    let Some(recorded) = yaml_mapping(&frontmatter, "extraction") else {
        return false;
    };
    for (key, expected) in [
        ("engine", PDF_ENGINE),
        ("engine_version", PDF_ENGINE_VERSION),
        ("profile", PDF_EXTRACTION_PROFILE),
    ] {
        if yaml_string(recorded, key).as_deref() != Some(expected) {
            return false;
        }
    }
    yaml_string(recorded, "options_hash").as_deref() == Some(pdf.options_hash.as_str())
}

/// The run id a generated sidecar names, when it names a plausible import run.
#[must_use]
pub fn recorded_run_id(existing: &str) -> Option<String> {
    let (frontmatter, _) = crate::markdown::serialize::split_frontmatter(existing)
        .ok()
        .flatten()?;
    let run_id = yaml_string(yaml_mapping(&frontmatter, "ingestion")?, "run_id")?;
    // Keep a hand-written `run_id` from steering the check at an arbitrary path.
    // Accept the reference-shaped UUID and the port's older `run-<hex>` ids.
    let legacy = run_id
        .strip_prefix("run-")
        .is_some_and(|hex| hex.len() == 16 && hex.chars().all(|c| c.is_ascii_hexdigit()));
    (Uuid::parse_str(&run_id).is_ok() || legacy).then_some(run_id)
}

/// Whether a run note records the exact sidecar bytes now on disk.
///
/// This is what separates an untouched raw projection from one a person edited or
/// enriched after the import. The reference refuses to replace the latter.
#[must_use]
pub fn run_note_records_sidecar(run_note: &str, sidecar: &str) -> bool {
    let Ok(Some((frontmatter, _))) = crate::markdown::serialize::split_frontmatter(run_note) else {
        return false;
    };
    let Some(output) = yaml_mapping(&frontmatter, "output") else {
        return false;
    };
    let Some(raw) = yaml_mapping(output, "raw") else {
        return false;
    };
    let expected = format!(
        "sha256:{}",
        crate::storage::checksum_bytes(sidecar.as_bytes())
    );
    yaml_string(raw, "checksum").as_deref() == Some(expected.as_str())
}

/// Whether a sidecar path already holds a note the import must not overwrite.
///
/// A file the import did not write — a hand-authored note, or one someone enriched with
/// observations — is left alone. Only a note this importer produced (recognisable by its
/// `bm_parse_semantics: false` and a source checksum) may be replaced.
#[must_use]
pub fn is_replaceable(existing: &str) -> bool {
    existing.contains("bm_parse_semantics: false")
        && (existing.contains("source_checksum:") || existing.contains("source:"))
        && existing.contains("type: extracted_text")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_recognised_from_the_extension() {
        assert_eq!(
            DocumentFormat::of(Path::new("a.csv")),
            Some(DocumentFormat::Csv)
        );
        assert_eq!(
            DocumentFormat::of(Path::new("a.PDF")),
            Some(DocumentFormat::Pdf)
        );
        assert_eq!(
            DocumentFormat::of(Path::new("a.docx")),
            Some(DocumentFormat::Word)
        );
        assert_eq!(DocumentFormat::of(Path::new("a.png")), None);
    }

    #[test]
    fn csv_text_and_pdf_are_extractable_here() {
        assert!(
            DocumentFormat::Csv.is_extractable(),
            "CSV text is extractable without an external tool"
        );
        assert!(
            DocumentFormat::Text.is_extractable(),
            "plain text is extractable without an external tool"
        );
        assert!(
            DocumentFormat::Pdf.is_extractable(),
            "PDF text is extracted by the bundled pdf-inspector engine"
        );
        assert!(
            !DocumentFormat::Word.is_extractable(),
            "Word needs markitdown, which this build does not bundle"
        );
        assert!(
            DocumentFormat::Pdf.extractor_hint().is_none(),
            "a bundled extractor has no missing tool to name"
        );
        // Every non-extractable format explains itself rather than shipping an empty body.
        for format in [
            DocumentFormat::Word,
            DocumentFormat::PowerPoint,
            DocumentFormat::Excel,
        ] {
            assert!(format.extractor_hint().is_some(), "{format:?}");
        }
    }

    #[test]
    fn a_csv_becomes_a_markdown_table() {
        let extraction = extract_csv("name,age\nada,36\n");
        assert!(
            extraction.text.contains("| name | age |"),
            "{}",
            extraction.text
        );
        assert!(
            extraction.text.contains("| --- | --- |"),
            "{}",
            extraction.text
        );
        assert!(
            extraction.text.contains("| ada | 36 |"),
            "{}",
            extraction.text
        );
        assert_eq!(extraction.line_count, Some(2));
        assert!(!extraction.truncated, "a short text file is not truncated");
    }

    #[test]
    fn a_quoted_csv_field_keeps_its_comma() {
        let cells = split_csv_row("a,\"b,c\",d");
        assert_eq!(cells, vec!["a", "b,c", "d"]);
    }

    #[test]
    fn an_escaped_quote_survives() {
        let cells = split_csv_row("\"say \"\"hi\"\"\",x");
        assert_eq!(cells, vec![r#"say "hi""#, "x"]);
    }

    #[test]
    fn a_long_csv_is_bounded_and_says_so() {
        let rows: String = (0..CSV_PREVIEW_ROWS + 50)
            .map(|index| format!("{index},v{index}\n"))
            .collect();
        let extraction = extract_csv(&rows);
        assert!(
            extraction.truncated,
            "a text file past the preview cap is truncated"
        );
        assert!(
            extraction.text.contains("Preview: first"),
            "{}",
            extraction.text
        );
    }

    #[test]
    fn a_text_file_is_copied_through() {
        let extraction = extract_text("hello\nworld\n");
        assert_eq!(extraction.text, "hello\nworld\n");
        assert_eq!(extraction.line_count, Some(2));
        assert!(!extraction.truncated, "a short text file is not truncated");
    }

    #[test]
    fn a_long_text_file_is_bounded() {
        let long = "x".repeat(TEXT_PREVIEW_CHARS + 100);
        let extraction = extract_text(&long);
        assert!(
            extraction.truncated,
            "a text file past the preview cap is truncated"
        );
        assert_eq!(extraction.text.chars().count(), TEXT_PREVIEW_CHARS);
    }

    #[test]
    fn the_sidecar_path_appends_md_beside_the_source() {
        assert_eq!(
            sidecar_path(Path::new("docs/report.pdf")),
            PathBuf::from("docs/report.pdf.md")
        );
    }

    fn source<'a>(file_path: &'a str, checksum: &'a str) -> SourceIdentity<'a> {
        SourceIdentity {
            project_permalink: "oracle",
            file_path,
            checksum,
            size_bytes: 123,
            started_at: "2026-12-13T00:00:00.000000Z",
        }
    }

    #[test]
    fn a_sidecar_marks_itself_as_not_parseable() {
        let extraction = extract_csv("a,b\n1,2\n");
        let sidecar = build_sidecar(&source("data/table.csv", "sha256:abc"), &extraction);
        assert_eq!(sidecar.file_path, "data/table.csv.md");
        assert!(
            sidecar.content.contains("bm_parse_semantics: false"),
            "the sidecar must not mint knowledge from extracted text"
        );
        assert!(
            sidecar.content.contains("type: extracted_text"),
            "the note is still an extracted_text sidecar"
        );
        assert!(
            sidecar.content.contains("file_path: data/table.csv"),
            "the sidecar records its source"
        );
        assert!(sidecar.content.contains("checksum: sha256:abc"));
        assert!(sidecar.content.contains("schema_version: '1'"));
        assert!(
            sidecar.content.contains("| a | b |"),
            "the CSV rows must render as a Markdown table"
        );
    }

    /// One synthetic PDF extraction, for note-format assertions that do not need
    /// the engine. The real engine is exercised by the fixture tests below.
    fn sample_pdf_extraction(text: &str) -> Extraction {
        let body = format!("<!-- Page 1 -->\n\n{text}\n");
        let body_length = body.chars().count();
        Extraction {
            format: DocumentFormat::Pdf,
            text: body.clone(),
            truncated: false,
            line_count: None,
            extracted: true,
            pdf: Some(PdfExtraction {
                classification: "text_based",
                page_count: 1,
                extracted_page_count: 1,
                pages_needing_ocr: Vec::new(),
                confidence: 0.97,
                has_encoding_issues: false,
                has_tables: false,
                has_columns: false,
                page_map: PageMap {
                    body_checksum: format!(
                        "sha256:{}",
                        crate::storage::checksum_bytes(body.as_bytes())
                    ),
                    body_length,
                    pages: vec![PageRange {
                        page: 1,
                        start: 0,
                        end: body_length,
                    }],
                },
                options_hash: pdf_options_hash(),
                extracted_at: "2026-12-13T00:00:00.000000Z".to_owned(),
                duration_ms: 1,
            }),
        }
    }

    #[test]
    fn an_unextractable_sidecar_explains_itself() {
        // The distinction that matters: an empty sidecar reads as "no text here", which
        // would be a lie for a document whose text stayed in the source file.
        let extraction = Extraction {
            format: DocumentFormat::Word,
            text: String::new(),
            truncated: false,
            line_count: None,
            extracted: false,
            pdf: None,
        };
        let sidecar = build_sidecar(&source("docs/report.docx", "sha256:abc"), &extraction);
        assert!(
            sidecar.content.contains("Not extracted"),
            "{}",
            sidecar.content
        );
        assert!(
            sidecar.content.contains("markitdown"),
            "the sidecar must name the missing extractor"
        );
        // The note is still an `extracted_text` sidecar — it records that extraction was
        // attempted — but its body says plainly that the text is not there.
        assert!(
            sidecar.content.contains("type: extracted_text"),
            "the note is still an extracted_text sidecar"
        );
        assert!(
            sidecar.content.contains("its text is not in this"),
            "{}",
            sidecar.content
        );
        assert!(
            !sidecar.content.contains("extraction:"),
            "an unextractable format has no engine summary to record"
        );
    }

    #[test]
    fn an_extracted_pdf_sidecar_carries_the_text_instead_of_the_warning() {
        let extraction = sample_pdf_extraction("page text");
        let sidecar = build_sidecar(&source("docs/report.pdf", "sha256:abc"), &extraction);
        assert!(sidecar.content.contains("page text"), "{}", sidecar.content);
        assert!(
            !sidecar.content.contains("Not extracted"),
            "{}",
            sidecar.content
        );
        assert!(
            sidecar.content.contains("engine: firecrawl/pdf-inspector"),
            "{}",
            sidecar.content
        );
        assert!(
            sidecar.content.contains("status: complete"),
            "{}",
            sidecar.content
        );
        assert!(
            !sidecar.content.contains("page_map"),
            "the per-page map belongs to the run note, not the sidecar"
        );
        assert!(
            sidecar.content.contains("options_hash: sha256:"),
            "{}",
            sidecar.content
        );
        assert!(
            sidecar.content.contains("extracted_at: "),
            "{}",
            sidecar.content
        );
        assert!(
            sidecar.content.contains("duration_ms: 1"),
            "{}",
            sidecar.content
        );
        assert!(sidecar.content.contains("tags:"), "{}", sidecar.content);
        assert!(
            sidecar
                .content
                .contains("schema: schema/document-extraction"),
            "{}",
            sidecar.content
        );
        assert!(sidecar.content.contains("kind: pdf"), "{}", sidecar.content);
        assert!(sidecar.content.contains("media_type: application/pdf"));
        assert!(sidecar.content.contains("entity_external_id: "));
    }

    #[test]
    fn the_run_note_carries_the_full_pdf_record_and_page_map() {
        let extraction = sample_pdf_extraction("page text");
        let source = source("docs/report.pdf", "sha256:abc");
        let sidecar = build_sidecar(&source, &extraction);
        let run = build_run_note(&source, &extraction, "run-123");
        assert!(
            run.content.contains("page_map:"),
            "the run note is the map's home: {}",
            run.content
        );
        assert!(
            run.content.contains("body_checksum: sha256:"),
            "{}",
            run.content
        );
        assert!(
            run.content.contains("unit: unicode_code_point"),
            "{}",
            run.content
        );
        assert!(
            run.content.contains("run_id: run-123"),
            "the run note names its own id: {}",
            run.content
        );
        assert!(
            run.content.contains("input_checksum: sha256:abc"),
            "the run note records the source checksum: {}",
            run.content
        );
        assert!(
            run.content
                .contains("started_at: '2026-12-13T00:00:00.000000Z'"),
            "the run state records when extraction started: {}",
            run.content
        );
        assert!(
            run.content.contains("document_entity_external_id: "),
            "the run note records the generated document identity: {}",
            run.content
        );
        assert!(
            run.content.contains("kind: raw_extraction"),
            "the raw revision declares its kind: {}",
            run.content
        );
        assert!(
            run.content.contains("storage_version_id: sha256:"),
            "the raw revision records the physical sidecar checksum: {}",
            run.content
        );
        assert!(
            run.content
                .contains("This note records the text extraction of [[docs/report.pdf]]"),
            "the run-note body links the source: {}",
            run.content
        );
        assert!(
            run.content.contains("options_hash: sha256:"),
            "the run note keeps the extraction options identity: {}",
            run.content
        );
        assert!(
            run.content.contains("duration_ms: 1"),
            "the run note keeps the engine duration: {}",
            run.content
        );
        assert!(
            run_note_records_sidecar(&run.content, &sidecar.content),
            "the run note must fingerprint the sidecar it was built with: {}",
            run.content
        );
        assert!(
            !run_note_records_sidecar(&run.content, &format!("{}edited\n", sidecar.content)),
            "an edited sidecar must no longer match its run note"
        );
    }

    #[test]
    fn a_text_pdf_extracts_with_page_markers_and_provenance() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/documents/hello.pdf");
        let extraction = extract(&path, DocumentFormat::Pdf).expect("the fixture must extract");
        assert!(
            extraction.text.contains("<!-- Page 1 -->"),
            "{}",
            extraction.text
        );
        assert!(
            extraction.text.contains("Hello, PDF"),
            "{}",
            extraction.text
        );
        let pdf = extraction.pdf.expect("PDF provenance");
        assert_eq!(pdf.page_count, 1);
        assert_eq!(pdf.extracted_page_count, 1);
        assert!(pdf.pages_needing_ocr.is_empty());
        assert_eq!(pdf.status(), "complete");
        assert_eq!(pdf.classification, "text_based");
        assert_eq!(pdf.page_map.pages.len(), 1);
        assert_eq!(pdf.page_map.body_length, extraction.text.chars().count());
        assert_eq!(
            pdf.page_map.body_checksum,
            format!(
                "sha256:{}",
                crate::storage::checksum_bytes(extraction.text.as_bytes())
            )
        );
    }

    #[test]
    fn a_multi_page_pdf_partitions_its_body() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/documents/two-pages.pdf");
        let extraction = extract(&path, DocumentFormat::Pdf).expect("the fixture must extract");
        assert!(
            extraction.text.contains("First page text."),
            "{}",
            extraction.text
        );
        assert!(
            extraction.text.contains("Second page text."),
            "{}",
            extraction.text
        );
        let pdf = extraction.pdf.expect("PDF provenance");
        assert_eq!(pdf.page_count, 2);
        assert_eq!(pdf.page_map.pages.len(), 2);
        let mut expected_start = 0;
        for (index, range) in pdf.page_map.pages.iter().enumerate() {
            assert_eq!(range.page, index as u32 + 1);
            assert_eq!(range.start, expected_start, "pages must be contiguous");
            assert!(range.end > range.start, "every page has a marker");
            expected_start = range.end;
        }
        assert_eq!(
            expected_start, pdf.page_map.body_length,
            "the map must cover the whole body"
        );
    }

    #[test]
    fn a_complex_pdf_records_layout_diagnostics_and_degrades_predictably() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/documents/complex-report.pdf");
        let extraction = extract(&path, DocumentFormat::Pdf).expect("the fixture must extract");
        let pdf = extraction.pdf.expect("PDF provenance");

        assert_eq!(pdf.classification, "text_based");
        assert_eq!(pdf.page_count, 3);
        assert_eq!(pdf.extracted_page_count, 3);
        assert_eq!(pdf.status(), "complete");
        assert!(pdf.has_tables, "the table must be detected");
        assert!(pdf.has_columns, "the two-column section must be detected");
        assert!((pdf.confidence - 1.0).abs() < f32::EPSILON);

        // Headings, inline emphasis and ordinary paragraphs survive.
        assert!(extraction.text.contains("# Quarterly Platform Report"));
        assert!(extraction.text.contains("## Metrics"));
        assert!(extraction.text.contains("**streaming archive**"));
        assert!(extraction.text.contains("*Scope:*"));

        // Table body rows survive. The header cells are currently emitted as
        // headings, so this fixture pins a known pdf-inspector degradation.
        assert!(extraction.text.contains("### Metric Q1"));
        assert!(extraction.text.contains("### Q2 Q3 Change"));
        assert!(
            extraction
                .text
                .contains("|Documents ingested|12,400|18,900|27,300|+44.4%|")
        );
        assert!(
            extraction
                .text
                .contains("|Search error rate|0.42%|0.31%|0.18%|-41.9%|")
        );

        // Lists are flattened and code indentation is lost in this layout.
        assert!(
            extraction
                .text
                .contains("Introduced page-aware PDF extraction")
        );
        assert!(!extraction.text.contains("- Introduced"));
        assert!(extraction.text.contains("```"));
        assert!(
            extraction
                .text
                .contains("ingest:\npdf:\nengine: firecrawl/pdf-inspector")
        );

        // Two-column content is linearized rather than tagged with column markers.
        assert!(
            extraction
                .text
                .contains("Source files are read once and hashed.")
        );
        assert!(
            extraction
                .text
                .contains("Extractors run behind a bounded interface")
        );

        // The page map still covers every page exactly, despite the layout.
        assert_eq!(pdf.page_map.body_length, 2334);
        assert_eq!(
            pdf.page_map
                .pages
                .iter()
                .map(|page| (page.start, page.end))
                .collect::<Vec<_>>(),
            vec![(0, 1741), (1741, 1967), (1967, 2334)]
        );
        assert_eq!(
            pdf.page_map.body_checksum,
            format!(
                "sha256:{}",
                crate::storage::checksum_bytes(extraction.text.as_bytes())
            )
        );
    }

    #[test]
    fn a_scanned_page_becomes_an_ocr_marker_not_a_failure() {
        let pages = vec![
            pdf_inspector::PageMarkdown {
                page: 0,
                markdown: "First".to_owned(),
                needs_ocr: false,
                ocr_reason: None,
            },
            pdf_inspector::PageMarkdown {
                page: 1,
                markdown: String::new(),
                needs_ocr: true,
                ocr_reason: Some("scanned".to_owned()),
            },
        ];
        let (body, ranges) = compose_pdf_body(&pages);
        assert_eq!(
            body,
            "<!-- Page 1 -->\n\nFirst\n\n<!-- Page 2: OCR required -->\n"
        );
        assert_eq!(ranges.len(), 2);
        assert_eq!(
            ranges[1].end,
            body.chars().count(),
            "the OCR marker keeps its page range"
        );
    }

    #[test]
    fn an_invalid_pdf_is_an_error_not_a_silent_empty_sidecar() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/documents/hello.pdf");
        let bytes = std::fs::read(&path).expect("fixture");
        let result = extract_pdf(Path::new("broken.pdf"), &bytes[..10]);
        assert!(
            result.is_err(),
            "a truncated PDF cannot be reported as an empty document"
        );
    }

    #[test]
    fn an_oversized_pdf_source_is_refused_before_parsing() {
        let bytes = vec![0u8; PDF_MAX_SOURCE_BYTES + 1];
        let error = extract_pdf(Path::new("huge.pdf"), &bytes).expect_err("limit");
        assert!(
            error.to_string().contains("PDF source limit"),
            "the error names the bound: {error}"
        );
    }

    #[test]
    fn a_panicking_parser_is_contained() {
        let outcome = quiet_panics(|| panic!("the parser panicked"));
        assert!(
            outcome.is_err(),
            "the panic must be caught instead of aborting the import"
        );
    }

    #[test]
    fn the_recorded_engine_version_matches_the_pinned_dependency() {
        let manifest = include_str!("../../Cargo.toml");
        assert!(
            manifest.contains(&format!("pdf-inspector = \"={PDF_ENGINE_VERSION}\"")),
            "bump PDF_ENGINE_VERSION when the pinned engine changes"
        );
    }

    #[test]
    fn the_pdf_options_hash_is_pinned() {
        // Any change to an enforced PDF limit must change this identity explicitly.
        assert_eq!(
            pdf_options_hash(),
            "sha256:f3653ab426e71bb68a816d09451e63f3044b2955a37a3d83860db20b6977c007"
        );
    }

    #[test]
    fn the_run_note_records_provenance() {
        let extraction = extract_csv("a,b\n1,2\n");
        let source = source("data/table.csv", "sha256:abc");
        let run = build_run_note(&source, &extraction, "run-123");
        assert_eq!(run.file_path, "document-ingestion-runs/run-123.md");
        assert!(
            run.content.contains("schema_version: '1'"),
            "a run note declares the envelope version"
        );
        assert!(
            run.content.contains("type: document_ingestion_run"),
            "a run note declares its own type"
        );
        assert!(
            run.content.contains("stage: raw"),
            "the run note records the raw stage"
        );
        assert!(
            run.content.contains("input_checksum: sha256:abc"),
            "the run note records the source checksum"
        );
    }

    #[test]
    fn a_run_id_is_stable_for_one_source_revision() {
        let extraction = extract_csv("a\n1\n");
        let identity_source = source("data/table.csv", "sha256:abc");
        let first = run_id(&identity_source, &extraction);
        let second = run_id(&identity_source, &extraction);
        assert_eq!(first, second);
        // A changed source gets a new run, so the old one is not silently overwritten.
        assert_ne!(
            first,
            run_id(&source("data/table.csv", "sha256:def"), &extraction)
        );
        assert!(Uuid::parse_str(&first).is_ok(), "{first}");
    }

    #[test]
    fn a_pdf_run_id_covers_the_extraction_identity() {
        let extraction = sample_pdf_extraction("page text");
        let source = source("docs/report.pdf", "sha256:abc");
        let first = run_id(&source, &extraction);
        assert!(Uuid::parse_str(&first).is_ok(), "{first}");
        let mut upgraded = extraction.clone();
        upgraded.pdf.as_mut().expect("pdf").options_hash = format!("sha256:{}", "0".repeat(64));
        assert_ne!(
            first,
            run_id(&source, &upgraded),
            "an options change must start a new run"
        );
        // A different clock reading is not a different extraction identity.
        let mut reextracted = extraction.clone();
        reextracted.pdf.as_mut().expect("pdf").extracted_at =
            "2026-12-14T00:00:00.000000Z".to_owned();
        reextracted.pdf.as_mut().expect("pdf").duration_ms = 99;
        assert_eq!(first, run_id(&source, &reextracted));
    }

    #[test]
    fn a_sidecar_is_unchanged_only_for_the_same_extraction_identity() {
        let extraction = sample_pdf_extraction("page text");
        let sidecar = build_sidecar(&source("docs/report.pdf", "sha256:abc"), &extraction);
        assert!(sidecar_is_unchanged(
            &sidecar.content,
            &extraction,
            "sha256:abc"
        ));
        assert!(!sidecar_is_unchanged(
            &sidecar.content,
            &extraction,
            "sha256:def"
        ));

        let mut upgraded = extraction.clone();
        upgraded.pdf.as_mut().expect("pdf").options_hash = format!("sha256:{}", "0".repeat(64));
        assert!(
            !sidecar_is_unchanged(&sidecar.content, &upgraded, "sha256:abc"),
            "an engine/options change is not an unchanged re-run"
        );
    }

    #[test]
    fn a_sidecar_names_a_plausible_run_id() {
        let extraction = sample_pdf_extraction("page text");
        let sidecar = build_sidecar(&source("docs/report.pdf", "sha256:abc"), &extraction);
        let run_id = recorded_run_id(&sidecar.content).expect("the sidecar names its run");
        assert!(Uuid::parse_str(&run_id).is_ok(), "{run_id}");
        assert!(
            recorded_run_id("---\ningestion:\n  run_id: ../../etc/passwd\n---\n").is_none(),
            "a hand-written run id must not steer the run-note lookup"
        );
    }

    #[test]
    fn only_an_imported_sidecar_is_replaceable() {
        let imported = build_sidecar(&source("a.csv", "sha256:abc"), &extract_csv("a\n1\n"));
        assert!(
            is_replaceable(&imported.content),
            "a note this importer wrote may be replaced"
        );
        // A hand-written note at the same path is not.
        assert!(!is_replaceable(
            "---\ntitle: My notes\ntype: note\n---\n\nHand written.\n"
        ));
        // Nor is an enriched sidecar someone added observations to.
        let mut enriched = imported.content.clone();
        enriched.push_str("\n- [fact] I added this myself\n");
        // Still replaceable by the marker test; the *caller* refuses when the file
        // changed since the import, which is what the checksum comparison covers.
        assert!(
            is_replaceable(&enriched),
            "the marker still identifies an importer-written note"
        );
    }
}
