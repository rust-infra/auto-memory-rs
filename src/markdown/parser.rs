//! Compose the markdown layers into a `ParsedDocument`.

use std::path::Path;

use serde_json::Value;

use crate::domain::document::ParsedDocument;
use crate::domain::permalink::RelationType;
use crate::domain::relation::Relation;
use crate::error::Result;
use crate::markdown::comrak_scan::MarkdownScan;
use crate::markdown::frontmatter;
use crate::markdown::observations::parse_observations_with_scan;
use crate::markdown::relations::parse_relations_with_scan;

/// Parse one markdown document.
///
/// `file_path` is the project-relative path (used for titles and diagnostics);
/// `content` is the raw file contents.
pub fn parse_document(file_path: impl AsRef<Path>, content: &str) -> Result<ParsedDocument> {
    let path = file_path.as_ref();
    let file_path = path.to_string_lossy().replace('\\', "/");
    let file_stem = path.file_stem().map_or_else(
        || file_path.clone(),
        |stem| stem.to_string_lossy().into_owned(),
    );

    let parsed = frontmatter::parse(content, &file_stem)?;
    let parse_semantics = parse_semantics_enabled(&parsed.frontmatter.metadata);
    let (observations, mut relations) = if parse_semantics {
        let scan = MarkdownScan::scan(&parsed.body);
        (
            parse_observations_with_scan(&parsed.body, &scan),
            parse_relations_with_scan(&parsed.body, &scan),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    // Upstream 0.24.0: raw extraction text is retrieval material, not authored
    // knowledge, so `bm_parse_semantics: false` suppresses observation and relation
    // parsing. Provenance survives through the sidecar's `derived_from` frontmatter,
    // which the ingestion contract writes deliberately; reference does the equivalent
    // from its extraction schema (`entity_parser.py`).
    if let Some(Value::String(target)) = parsed.frontmatter.metadata.get("derived_from")
        && !target.trim().is_empty()
        && !relations.iter().any(|relation| {
            relation.relation_type.as_str() == "derived_from" && relation.target == *target
        })
    {
        relations.push(Relation {
            relation_type: RelationType::new("derived_from")?,
            target: target.clone(),
            context: None,
        });
    }

    Ok(ParsedDocument {
        file_path,
        had_frontmatter: parsed.had_frontmatter,
        frontmatter_error: parsed.frontmatter_error,
        frontmatter: parsed.frontmatter,
        created: parsed.created,
        modified: parsed.modified,
        content: parsed.body,
        observations,
        relations,
    })
}

/// Whether a note's body may mint observations and relations.
///
/// Reference `entity_parser.py`: only a `false` boolean or a case-insensitive
/// `"false"` string opts out; any other value (including absence) parses normally.
fn parse_semantics_enabled(metadata: &serde_json::Map<String, Value>) -> bool {
    match metadata.get("bm_parse_semantics") {
        Some(Value::Bool(false)) => false,
        Some(Value::String(value)) if value.eq_ignore_ascii_case("false") => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_full_document() {
        let content = "\
---
title: Demo
type: reference
tags: [rust, architecture]
---

# Demo

- [decision] Keep Markdown as the source of truth
- depends_on [[projects/alpha]]
See also [[notes/simple|Simple]].
";
        let document = parse_document("notes/demo.md", content).expect("parse");
        assert!(document.had_frontmatter);
        assert_eq!(document.frontmatter.title, "Demo");
        assert_eq!(document.frontmatter.note_type, "reference");
        assert_eq!(document.frontmatter.tags, vec!["rust", "architecture"]);
        assert_eq!(document.observations.len(), 1);
        assert_eq!(document.relations.len(), 2);
        assert_eq!(document.relations[0].relation_type.as_str(), "depends_on");
        assert_eq!(document.relations[1].relation_type.as_str(), "links_to");
    }

    #[test]
    fn malformed_yaml_falls_back_to_plain_markdown() {
        let content = "---\ntitle: \"Unterminated\ntags: [a, b\n---\n\nBody\n";
        let document = parse_document("notes/broken.md", content).expect("parse");
        assert!(!document.had_frontmatter);
        assert_eq!(document.frontmatter.title, "broken");
        assert_eq!(document.frontmatter.note_type, "note");
        assert!(document.content.starts_with("---"));
    }

    #[test]
    fn bm_parse_semantics_false_suppresses_observations_and_relations() {
        let content = "\
---
title: Extracted
type: extraction
bm_parse_semantics: false
derived_from: data.csv
---

- [fact] this is extracted text
- relates_to [[somewhere]]
See [[notes/simple]].
";
        let document = parse_document("data.csv.md", content).expect("parse");
        assert!(
            document.observations.is_empty(),
            "{:?}",
            document.observations
        );
        assert_eq!(document.relations.len(), 1, "{:?}", document.relations);
        assert_eq!(document.relations[0].relation_type.as_str(), "derived_from");
        assert_eq!(document.relations[0].target, "data.csv");
    }

    #[test]
    fn bm_parse_semantics_accepts_a_case_insensitive_string() {
        let content = "\
---
title: Extracted
bm_parse_semantics: \"FALSE\"
---

- [fact] text
See [[notes/simple]].
";
        let document = parse_document("notes/extracted.md", content).expect("parse");
        assert!(document.observations.is_empty());
        assert!(document.relations.is_empty());
    }

    #[test]
    fn bm_parse_semantics_true_still_parses() {
        let content = "\
---
title: Authored
bm_parse_semantics: true
---

- [fact] authored knowledge
See [[notes/simple]].
";
        let document = parse_document("notes/authored.md", content).expect("parse");
        assert_eq!(document.observations.len(), 1);
        assert_eq!(document.relations.len(), 1);
    }

    #[test]
    fn trusted_derived_from_survives_enriched_semantics() {
        let content = "\
---
title: Enriched
bm_parse_semantics: true
derived_from: data.pdf
---

- [fact] authored from the PDF
";
        let document = parse_document("data.pdf.md", content).expect("parse");
        assert!(
            document.relations.iter().any(|relation| {
                relation.relation_type.as_str() == "derived_from" && relation.target == "data.pdf"
            }),
            "{:?}",
            document.relations
        );
    }

    #[test]
    fn a_body_derived_from_is_not_duplicated() {
        let content = "\
---
title: Enriched
bm_parse_semantics: true
derived_from: data.pdf
---

- derived_from [[data.pdf]]
";
        let document = parse_document("data.pdf.md", content).expect("parse");
        assert_eq!(
            document
                .relations
                .iter()
                .filter(|relation| relation.relation_type.as_str() == "derived_from")
                .count(),
            1,
            "{:?}",
            document.relations
        );
    }
}
