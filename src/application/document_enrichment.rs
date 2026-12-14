//! Structured document enrichment and PDF page citations.
//!
//! The raw extraction sidecar is untrusted text. Enrichment accepts a bounded
//! agent payload, validates every page locator against the extraction's page
//! count, rebuilds the trusted provenance envelope, and emits OKF-compatible
//! `sources` entries plus Markdown footnotes.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_yaml_ng::{Mapping, Value};

use crate::error::{Error, Result};
use crate::markdown::parse_document;
use crate::markdown::serialize::{dump_yaml, split_frontmatter};
use crate::storage::checksum_bytes;

/// The largest agent payload one enrichment pass accepts.
///
/// Enrichment output is structured knowledge, not extracted text: the extraction
/// itself is already bounded at 5 MiB, so a payload that large would be a caller
/// mistake rather than a real document summary.
pub const MAX_AGENT_OUTPUT_BYTES: usize = 5 * 1024 * 1024;

/// The lifecycle stage an enrichment pass may produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnrichmentStage {
    /// The note is accepted without review.
    Ready,
    /// The note is accepted but flagged for review.
    NeedsReview,
}

impl EnrichmentStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NeedsReview => "needs_review",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentOutput {
    #[serde(default = "schema_version")]
    schema_version: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    document: AgentDocument,
    #[serde(default)]
    observations: Vec<AgentObservation>,
    #[serde(default)]
    relations: Vec<AgentRelation>,
}

fn schema_version() -> String {
    "1".to_owned()
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AgentDocument {
    kind: Option<String>,
    language: Option<String>,
    authors: Vec<String>,
    published_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentObservation {
    category: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    locator: Option<PageLocator>,
    #[serde(default)]
    context: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageLocator {
    page: u32,
    #[serde(default)]
    page_label: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentRelation {
    relation_type: String,
    target: String,
    #[serde(default)]
    context: Option<String>,
}

#[derive(Debug, Clone)]
struct Citation {
    id: String,
    resource: String,
    title: String,
    page: u32,
    page_label: Option<String>,
}

#[derive(Debug, Clone)]
struct Observation {
    category: String,
    content: String,
    tags: Vec<String>,
    locator: Option<PageLocator>,
    context: Option<String>,
}

#[derive(Debug, Clone)]
struct Relation {
    relation_type: String,
    target: String,
    context: Option<String>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidArgument {
        message: message.into(),
    }
}

fn get<'a>(mapping: &'a Mapping, key: &str) -> Option<&'a Value> {
    mapping.get(Value::String(key.to_owned()))
}

fn string(mapping: &Mapping, key: &str) -> Option<String> {
    get(mapping, key).and_then(Value::as_str).map(str::to_owned)
}

fn mapping<'a>(mapping: &'a Mapping, key: &str) -> Option<&'a Mapping> {
    get(mapping, key).and_then(Value::as_mapping)
}

fn insert(mapping: &mut Mapping, key: &str, value: Value) {
    mapping.insert(Value::String(key.to_owned()), value);
}

fn remove(mapping: &mut Mapping, key: &str) {
    mapping.remove(Value::String(key.to_owned()));
}

fn sequence_strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Sequence(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(text)) => text
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// Enrich one raw extracted-text sidecar from a bounded agent JSON payload.
pub fn enrich_sidecar(
    raw_sidecar: &str,
    agent_json: &str,
    stage: EnrichmentStage,
) -> Result<String> {
    if agent_json.len() > MAX_AGENT_OUTPUT_BYTES {
        return Err(invalid(format!(
            "agent output is larger than {MAX_AGENT_OUTPUT_BYTES} bytes"
        )));
    }
    let Some((mut frontmatter, _)) = split_frontmatter(raw_sidecar)? else {
        return Err(invalid("raw document sidecar has no YAML frontmatter"));
    };
    if get(&frontmatter, "bm_parse_semantics").and_then(Value::as_bool) != Some(false) {
        return Err(invalid(
            "raw document sidecar must have bm_parse_semantics: false",
        ));
    }
    let ingestion = mapping(&frontmatter, "ingestion")
        .cloned()
        .ok_or_else(|| invalid("raw document sidecar has no ingestion block"))?;
    if string(&ingestion, "stage").as_deref() != Some("raw") {
        return Err(invalid("only a raw document sidecar can be enriched"));
    }
    let source = mapping(&frontmatter, "source")
        .ok_or_else(|| invalid("raw document sidecar has no source block"))?;
    if string(source, "media_type").as_deref() != Some("application/pdf") {
        return Err(invalid("page citations require a PDF source"));
    }
    let source_path = string(source, "file_path")
        .ok_or_else(|| invalid("raw document source has no file_path"))?;
    let page_count = mapping(&frontmatter, "extraction")
        .and_then(|extraction| get(extraction, "page_count"))
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("raw document sidecar has no extraction.page_count"))?;

    let agent: AgentOutput = serde_json::from_str(agent_json)
        .map_err(|error| invalid(format!("invalid agent output JSON: {error}")))?;
    if agent.schema_version != "1" {
        return Err(invalid("unsupported agent output schema_version"));
    }
    let title = single_line("title", &agent.title)?;
    let body = normalize_body(&agent.body);
    if body.contains('\0') {
        return Err(invalid("agent body must not contain NUL bytes"));
    }
    let parsed = parse_document("agent-body.md", &body)?;
    if !parsed.observations.is_empty() || !parsed.relations.is_empty() {
        return Err(invalid(
            "agent body cannot contain observations or relations; use structured fields",
        ));
    }

    let mut agent_tags = Vec::new();
    for tag in &agent.tags {
        let tag = validate_tag(tag)?;
        if !agent_tags.contains(&tag) {
            agent_tags.push(tag);
        }
    }

    let mut observations = Vec::with_capacity(agent.observations.len());
    for observation in agent.observations {
        let category = single_line("observation category", &observation.category)?;
        if category
            .chars()
            .any(|character| matches!(character, '[' | ']' | '(' | ')'))
        {
            return Err(invalid(
                "observation category cannot contain brackets or parentheses",
            ));
        }
        let content = single_line("observation content", &observation.content)?;
        let mut tags = Vec::new();
        for tag in &observation.tags {
            let tag = validate_tag(tag)?;
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        let context = observation
            .context
            .as_deref()
            .map(validate_context)
            .transpose()?;
        let locator = observation
            .locator
            .map(|locator| validate_locator(locator, page_count))
            .transpose()?;
        observations.push(Observation {
            category,
            content,
            tags,
            locator,
            context,
        });
    }

    let mut relations = Vec::with_capacity(agent.relations.len());
    for relation in agent.relations {
        let relation_type = validate_relation_type(&relation.relation_type)?;
        if relation_type == "derived_from" {
            return Err(invalid(
                "derived_from is trusted provenance; an agent cannot author it",
            ));
        }
        let target = single_line("relation target", &relation.target)?;
        if target.contains("[[") || target.contains("]]") {
            return Err(invalid(
                "relation target cannot contain wikilink delimiters",
            ));
        }
        let context = relation
            .context
            .as_deref()
            .map(validate_context)
            .transpose()?;
        relations.push(Relation {
            relation_type,
            target,
            context,
        });
    }

    let mut citations: Vec<Citation> = Vec::new();
    let mut positions: BTreeMap<String, usize> = BTreeMap::new();
    for observation in &observations {
        let Some(locator) = &observation.locator else {
            continue;
        };
        let id = format!("document-page-{}", locator.page);
        if let Some(index) = positions.get(&id).copied() {
            let existing = &mut citations[index];
            match (&existing.page_label, &locator.page_label) {
                (Some(left), Some(right)) if left != right => {
                    return Err(invalid(
                        "observations citing the same page disagree on its page label",
                    ));
                }
                (None, Some(label)) => existing.page_label = Some(label.clone()),
                _ => {}
            }
            continue;
        }
        let citation = citation(&id, &source_path, locator);
        positions.insert(id, citations.len());
        citations.push(citation);
    }

    let mut sections = Vec::new();
    if !body.is_empty() {
        sections.push(body);
    }
    if !observations.is_empty() {
        let lines = observations
            .iter()
            .map(observation_markdown)
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("## Observations\n\n{lines}"));
    }
    if !relations.is_empty() {
        let lines = relations
            .iter()
            .map(relation_markdown)
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("## Relations\n\n{lines}"));
    }
    if !citations.is_empty() {
        let lines = citations
            .iter()
            .map(|citation| {
                format!(
                    "[^{}]: [PDF page {}]({})",
                    citation.id, citation.page, citation.resource
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(lines);
    }
    let body = if sections.is_empty() {
        String::new()
    } else {
        format!("{}\n", sections.join("\n\n"))
    };

    let mut tags = sequence_strings(get(&frontmatter, "tags"));
    for tag in agent_tags {
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    if !tags.is_empty() {
        insert(
            &mut frontmatter,
            "tags",
            Value::Sequence(tags.into_iter().map(Value::String).collect()),
        );
    }
    insert(&mut frontmatter, "title", Value::String(title));
    insert(&mut frontmatter, "bm_parse_semantics", Value::Bool(true));

    let mut document = mapping(&frontmatter, "document")
        .cloned()
        .unwrap_or_default();
    if let Some(kind) = agent.document.kind.as_deref() {
        insert(
            &mut document,
            "kind",
            Value::String(single_line("document kind", kind)?),
        );
    }
    if let Some(language) = agent.document.language.as_deref() {
        insert(
            &mut document,
            "language",
            Value::String(single_line("document language", language)?),
        );
    }
    if !agent.document.authors.is_empty() {
        let mut authors = Vec::new();
        for author in &agent.document.authors {
            authors.push(Value::String(single_line("document author", author)?));
        }
        insert(&mut document, "authors", Value::Sequence(authors));
    }
    if let Some(published_at) = agent.document.published_at.as_deref() {
        insert(
            &mut document,
            "published_at",
            Value::String(single_line("document published_at", published_at)?),
        );
    }
    insert(&mut frontmatter, "document", Value::Mapping(document));

    if citations.is_empty() {
        remove(&mut frontmatter, "sources");
    } else {
        insert(
            &mut frontmatter,
            "sources",
            Value::Sequence(
                citations
                    .iter()
                    .map(citation_mapping)
                    .map(Value::Mapping)
                    .collect(),
            ),
        );
    }

    let mut ingestion = ingestion;
    insert(
        &mut ingestion,
        "stage",
        Value::String(stage.as_str().to_owned()),
    );
    insert(
        &mut ingestion,
        "base_checksum",
        Value::String(format!("sha256:{}", checksum_bytes(raw_sidecar.as_bytes()))),
    );
    insert(&mut frontmatter, "ingestion", Value::Mapping(ingestion));

    Ok(format!("---\n{}---\n\n{body}", dump_yaml(&frontmatter)))
}

/// Update the run note to record the enriched current revision.
pub fn enrich_run_note(
    raw_run_note: &str,
    enriched_sidecar: &str,
    stage: EnrichmentStage,
    completed_at: &str,
) -> Result<String> {
    let Some((mut frontmatter, body)) = split_frontmatter(raw_run_note)? else {
        return Err(invalid("ingestion run note has no YAML frontmatter"));
    };
    let mut ingestion = mapping(&frontmatter, "ingestion")
        .cloned()
        .ok_or_else(|| invalid("ingestion run note has no ingestion block"))?;
    if string(&ingestion, "stage").as_deref() != Some("raw") {
        return Err(invalid("ingestion run note is no longer at the raw stage"));
    }
    insert(
        &mut ingestion,
        "stage",
        Value::String(stage.as_str().to_owned()),
    );
    insert(
        &mut ingestion,
        "completed_at",
        Value::String(completed_at.to_owned()),
    );
    insert(&mut frontmatter, "ingestion", Value::Mapping(ingestion));

    let checksum = format!("sha256:{}", checksum_bytes(enriched_sidecar.as_bytes()));
    let mut current = Mapping::new();
    insert(
        &mut current,
        "kind",
        Value::String("agent_enriched".to_owned()),
    );
    insert(&mut current, "checksum", Value::String(checksum.clone()));
    insert(&mut current, "storage_version_id", Value::String(checksum));
    insert(
        &mut current,
        "created_at",
        Value::String(completed_at.to_owned()),
    );
    let mut output = mapping(&frontmatter, "output")
        .cloned()
        .ok_or_else(|| invalid("ingestion run note has no output block"))?;
    insert(&mut output, "current", Value::Mapping(current));
    insert(&mut frontmatter, "output", Value::Mapping(output));

    let body = body.trim_start_matches('\n');
    Ok(format!("---\n{}---\n\n{body}", dump_yaml(&frontmatter)))
}

fn validate_tag(tag: &str) -> Result<String> {
    let tag = tag.trim();
    let mut characters = tag.chars();
    let Some(first) = characters.next() else {
        return Err(invalid("tags cannot be empty"));
    };
    if !first.is_ascii_alphanumeric()
        || !characters
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
    {
        return Err(invalid(format!("invalid tag: {tag}")));
    }
    Ok(tag.to_owned())
}

fn single_line(field: &str, value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || value.contains('\r') || value.contains('\n') {
        return Err(invalid(format!("{field} must be a non-empty single line")));
    }
    Ok(value.to_owned())
}

fn validate_context(value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty()
        || value.contains('\r')
        || value.contains('\n')
        || value.contains('(')
        || value.contains(')')
    {
        return Err(invalid(
            "context must be a non-empty single line without parentheses",
        ));
    }
    Ok(value.to_owned())
}

fn validate_locator(locator: PageLocator, page_count: u64) -> Result<PageLocator> {
    if locator.page == 0 || u64::from(locator.page) > page_count {
        return Err(invalid("citation page is outside the source PDF"));
    }
    let page_label = locator
        .page_label
        .as_deref()
        .map(|label| single_line("page_label", label))
        .transpose()?;
    Ok(PageLocator {
        page: locator.page,
        page_label,
    })
}

fn validate_relation_type(value: &str) -> Result<String> {
    let value = value.trim();
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return Err(invalid("relation type cannot be empty"));
    };
    if !first.is_ascii_lowercase()
        || !characters.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '-')
        })
    {
        return Err(invalid(format!("invalid relation type: {value}")));
    }
    Ok(value.to_owned())
}

fn citation(id: &str, source_path: &str, locator: &PageLocator) -> Citation {
    let label = locator
        .page_label
        .clone()
        .unwrap_or_else(|| locator.page.to_string());
    let filename = source_path.rsplit('/').next().unwrap_or(source_path);
    Citation {
        id: id.to_owned(),
        resource: format!("/{}#page={}", encode_path(source_path), locator.page),
        title: format!("{filename}, p. {label}"),
        page: locator.page,
        page_label: locator.page_label.clone(),
    }
}

fn citation_mapping(citation: &Citation) -> Mapping {
    let mut locator = Mapping::new();
    insert(&mut locator, "page", Value::from(citation.page as usize));
    if let Some(label) = &citation.page_label {
        insert(&mut locator, "page_label", Value::String(label.clone()));
    }
    let mut mapping = Mapping::new();
    insert(&mut mapping, "id", Value::String(citation.id.clone()));
    insert(
        &mut mapping,
        "resource",
        Value::String(citation.resource.clone()),
    );
    insert(&mut mapping, "title", Value::String(citation.title.clone()));
    insert(&mut mapping, "locator", Value::Mapping(locator));
    mapping
}

fn observation_markdown(observation: &Observation) -> String {
    let mut line = format!("- [{}] {}", observation.category, observation.content);
    if let Some(locator) = &observation.locator {
        line.push_str(&format!(" [^document-page-{}]", locator.page));
    }
    if !observation.tags.is_empty() {
        line.push(' ');
        line.push_str(
            &observation
                .tags
                .iter()
                .map(|tag| format!("#{tag}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    if let Some(context) = &observation.context {
        line.push_str(&format!(" ({context})"));
    }
    line
}

fn relation_markdown(relation: &Relation) -> String {
    let mut line = format!("- {} [[{}]]", relation.relation_type, relation.target);
    if let Some(context) = &relation.context {
        line.push_str(&format!(" ({context})"));
    }
    line
}

fn normalize_body(body: &str) -> String {
    body.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_matches('\n')
        .to_owned()
}

fn encode_path(path: &str) -> String {
    let mut encoded = String::new();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_sidecar() -> String {
        r#"---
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
  entity_external_id: 11111111-1111-4111-8111-111111111111
  file_path: 'docs/Report #1.pdf'
  checksum: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
  size_bytes: 867
  storage_etag: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
derived_from: 'docs/Report #1.pdf'
extraction:
  engine: firecrawl/pdf-inspector
  engine_version: 1.27.2
  profile: pdf-inspector-v2
  options_hash: sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
  classification: text_based
  status: complete
  extracted_at: '2026-12-14T00:00:00.000000Z'
  duration_ms: 1
  page_count: 2
  extracted_page_count: 2
  requires_ocr: false
  ocr_page_count: 0
  pages_needing_ocr: []
  confidence: 1.0
  has_encoding_issues: false
  has_tables: false
  has_columns: false
ingestion:
  stage: raw
  pipeline_version: pdf-inspector-raw-v1
  run_id: 22222222-2222-5222-8222-222222222222
  input_checksum: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
document:
  kind: pdf
---

- derived_from [[docs/Report #1.pdf]]
"#
        .to_owned()
    }

    fn agent_json() -> String {
        r#"{
  "title": "Report summary",
  "body": "A short summary.",
  "tags": ["reviewed"],
  "observations": [
    {
      "category": "fact",
      "content": "Revenue increased.",
      "tags": ["finance"],
      "locator": {"page": 2, "page_label": "iv"}
    }
  ]
}"#
        .to_owned()
    }

    #[test]
    fn enrichment_emits_sources_and_footnotes() {
        let enriched =
            enrich_sidecar(&raw_sidecar(), &agent_json(), EnrichmentStage::Ready).expect("enrich");
        assert!(enriched.contains("bm_parse_semantics: true"), "{enriched}");
        assert!(enriched.contains("stage: ready"), "{enriched}");
        assert!(enriched.contains("base_checksum: sha256:"), "{enriched}");
        assert!(enriched.contains("id: document-page-2"), "{enriched}");
        assert!(
            enriched.contains("resource: /docs/Report%20%231.pdf#page=2"),
            "{enriched}"
        );
        assert!(
            enriched.contains("title: 'Report #1.pdf, p. iv'"),
            "{enriched}"
        );
        assert!(
            enriched.contains("- [fact] Revenue increased. [^document-page-2] #finance"),
            "{enriched}"
        );
        assert!(
            enriched.contains("[^document-page-2]: [PDF page 2](/docs/Report%20%231.pdf#page=2)"),
            "{enriched}"
        );
        let parsed = parse_document("docs/Report #1.pdf.md", &enriched).expect("parse");
        assert_eq!(parsed.observations.len(), 1);
        assert!(
            parsed
                .relations
                .iter()
                .any(|relation| relation.relation_type.as_str() == "derived_from")
        );
    }

    #[test]
    fn a_page_outside_the_extraction_is_rejected() {
        let agent = agent_json().replace("\"page\": 2", "\"page\": 3");
        let error =
            enrich_sidecar(&raw_sidecar(), &agent, EnrichmentStage::Ready).expect_err("page limit");
        assert!(
            error.to_string().contains("outside the source PDF"),
            "{error}"
        );
    }

    #[test]
    fn conflicting_page_labels_are_rejected() {
        let agent = r#"{
  "title": "Report summary",
  "body": "",
  "observations": [
    {"category": "fact", "content": "One", "locator": {"page": 1, "page_label": "i"}},
    {"category": "fact", "content": "Two", "locator": {"page": 1, "page_label": "ii"}}
  ]
}"#;
        let error = enrich_sidecar(&raw_sidecar(), agent, EnrichmentStage::Ready)
            .expect_err("label conflict");
        assert!(error.to_string().contains("disagree"), "{error}");
    }

    #[test]
    fn agent_body_cannot_smuggle_semantics() {
        let agent = r#"{"title":"Summary","body":"- [fact] hidden"}"#;
        let error = enrich_sidecar(&raw_sidecar(), agent, EnrichmentStage::Ready)
            .expect_err("semantic body");
        assert!(
            error.to_string().contains("observations or relations"),
            "{error}"
        );
    }

    #[test]
    fn citations_require_a_pdf_source() {
        let raw = raw_sidecar().replace("media_type: application/pdf", "media_type: text/csv");
        let error =
            enrich_sidecar(&raw, &agent_json(), EnrichmentStage::Ready).expect_err("non-pdf");
        assert!(
            error.to_string().contains("require a PDF source"),
            "{error}"
        );
    }

    #[test]
    fn an_oversized_agent_payload_is_rejected() {
        let agent = " ".repeat(MAX_AGENT_OUTPUT_BYTES + 1);
        let error = enrich_sidecar(&raw_sidecar(), &agent, EnrichmentStage::Ready)
            .expect_err("oversized payload");
        assert!(error.to_string().contains("larger than"), "{error}");
    }

    #[test]
    fn needs_review_is_recorded_as_the_stage() {
        let enriched = enrich_sidecar(&raw_sidecar(), &agent_json(), EnrichmentStage::NeedsReview)
            .expect("enrich");
        assert!(enriched.contains("stage: needs_review"), "{enriched}");
    }

    #[test]
    fn run_note_records_the_enriched_current_revision() {
        let run = r#"---
schema_version: '1'
title: run
type: document_ingestion_run
bm_parse_semantics: false
source:
  kind: file
  media_type: application/pdf
  entity_external_id: 11111111-1111-4111-8111-111111111111
  file_path: 'docs/Report #1.pdf'
  checksum: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
  size_bytes: 867
  storage_etag: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
ingestion:
  run_id: 22222222-2222-5222-8222-222222222222
  stage: raw
  pipeline_version: pdf-inspector-raw-v1
  input_checksum: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
  started_at: '2026-12-14T00:00:00.000000Z'
output:
  document_file_path: 'docs/Report #1.pdf.md'
  raw:
    kind: raw_extraction
    checksum: sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc
    created_at: '2026-12-14T00:00:00.000000Z'
---

run body
"#;
        let enriched =
            enrich_sidecar(&raw_sidecar(), &agent_json(), EnrichmentStage::Ready).expect("enrich");
        let run = enrich_run_note(
            run,
            &enriched,
            EnrichmentStage::Ready,
            "2026-12-14T00:01:00.000000Z",
        )
        .expect("run note");
        assert!(run.contains("stage: ready"), "{run}");
        assert!(
            run.contains("completed_at: '2026-12-14T00:01:00.000000Z'"),
            "{run}"
        );
        assert!(run.contains("kind: agent_enriched"), "{run}");
        assert!(run.contains("current:"), "{run}");
        assert!(run.contains("run body"), "{run}");
    }
}
