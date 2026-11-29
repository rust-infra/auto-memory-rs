//! Search: FTS5 text retrieval, filters, and (later) vector/hybrid fusion.

pub mod chunking;
pub mod embedding;
pub mod filters;
pub mod index_rows;
pub mod ngram;
pub mod query;
pub mod relaxation;
pub mod rerank;
pub mod text;
pub use text::implicit_entity_types;
pub mod vector;

pub use chunking::{
    ChunkRecord, MAX_VECTOR_CHUNK_CHARS, SemanticRow, VECTOR_CHUNK_OVERLAP_CHARS,
    build_chunk_records, compose_row_source_text, entity_fingerprint, split_text_into_chunks,
};
pub use embedding::{
    EmbeddingProvider, FixtureEmbeddingProvider, REFERENCE_DIMENSIONS, REFERENCE_MODEL,
    cosine_similarity, normalize,
};
pub use index_rows::{
    MAX_CONTENT_STEMS_SIZE, SearchIndexWriteRow, entity_row, observation_row, relation_row,
    text_variants,
};
pub use relaxation::{relaxed_query, relaxed_query_words};
pub use rerank::{
    build_rerank_document, demote_tail_scores, rerank_and_paginate, rerank_candidate_limit,
};
pub use text::{SearchPage, TextSearchOptions, default_entity_types, search_text};
pub use vector::{
    DEFAULT_MIN_SIMILARITY, DEFAULT_VECTOR_K, FUSION_BONUS, FUSION_FORMULA_VERSION,
    SMALL_NOTE_CONTENT_LIMIT, ScoredChunk, SearchKey, TOP_CHUNKS_PER_RESULT, fuse_hybrid,
    matched_chunk_text, normalize_fts_scores, rank_chunks, row_key_from_chunk_key,
};

/// Whether a note's frontmatter opts in to semantic embeddings.
///
/// Reference `entity_embeddings_enabled`: a missing or unknown value enables the note;
/// `false`, `0`, `"false"`, `"0"`, `"no"` and `"off"` disable it. Malformed metadata
/// stays enabled rather than silently dropping the note from semantic search.
#[must_use]
pub fn entity_embeddings_enabled(
    metadata: Option<&serde_json::Map<String, serde_json::Value>>,
) -> bool {
    use serde_json::Value;
    let Some(value) = metadata.and_then(|metadata| metadata.get("embed")) else {
        return true;
    };
    match value {
        Value::Null => true,
        Value::Bool(enabled) => *enabled,
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "false" | "0" | "no" | "off" => false,
            "true" | "1" | "yes" | "on" => true,
            _ => true,
        },
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        serde_json::json!({ "embed": value })
            .as_object()
            .cloned()
            .expect("object")
    }

    #[test]
    fn embedding_opt_out_accepts_the_reference_spellings() {
        assert!(entity_embeddings_enabled(None));
        assert!(entity_embeddings_enabled(Some(&metadata(
            serde_json::Value::Null
        ))));
        assert!(entity_embeddings_enabled(Some(&metadata(true.into()))));
        let offs: [serde_json::Value; 5] = [
            false.into(),
            0.into(),
            "false".into(),
            "NO".into(),
            "off".into(),
        ];
        for off in offs {
            assert!(
                !entity_embeddings_enabled(Some(&metadata(off.clone()))),
                "{off:?} must opt out"
            );
        }
        let ons: [serde_json::Value; 4] = [true.into(), 1.into(), "yes".into(), "ON".into()];
        for on in ons {
            assert!(
                entity_embeddings_enabled(Some(&metadata(on.clone()))),
                "{on:?} must stay enabled"
            );
        }
    }
}
