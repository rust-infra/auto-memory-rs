//! Single-project retrieval shared by the CLI and MCP adapters.
//!
//! The adapters own their argument surfaces, defaults, guidance, and result rendering.
//! This module owns the common execution path: choose text or semantic retrieval, carry
//! the same filter set across the semantic legs, and construct the reranker request.

use crate::error::Result;
use crate::runtime::rerank::{RerankProvider, RerankRequest};
use crate::search::embedding::EmbeddingProvider;
use crate::search::text::{SearchPage, TextSearchOptions};
use crate::search::vector::{VectorSearchOptions, search_hybrid, search_vector};
use crate::storage::Store;

/// Retrieval mode for one project search.
///
/// [`Retrieval::Semantic`] carries the embedding runtime and query, so a vector
/// or hybrid request cannot be built without them.
#[derive(Clone, Copy)]
pub enum Retrieval<'a> {
    /// FTS5 text retrieval; the query and filters live on
    /// [`SearchRequest::options`].
    Text,
    /// Vector-only or fused retrieval.
    Semantic(SemanticRequest<'a>),
}

/// The dependencies of one semantic retrieval request.
#[derive(Clone, Copy)]
pub struct SemanticRequest<'a> {
    /// Query text to embed; also used for the FTS leg of a hybrid search.
    pub query: &'a str,
    /// Vector-only or fused retrieval.
    pub mode: SemanticMode,
    /// Per-request similarity threshold, or the search-layer default.
    pub min_similarity: Option<f32>,
    /// Embedding runtime.
    pub embedding: &'a dyn EmbeddingProvider,
    /// Optional reranker dependency.
    pub rerank: Option<RerankOptions<'a>>,
}

/// The semantic retrieval leg.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticMode {
    /// Vector-only retrieval.
    Vector,
    /// Fused text and vector retrieval.
    Hybrid,
}

/// Reranker dependencies for one semantic search.
#[derive(Clone, Copy)]
pub struct RerankOptions<'a> {
    /// The cross-encoder that scores retrieved candidates.
    pub provider: &'a dyn RerankProvider,
    /// Number of top candidates to rescore.
    pub candidates: usize,
    /// Per-candidate character cap.
    pub max_document_chars: usize,
}

/// One single-project retrieval request.
pub struct SearchRequest<'a> {
    /// Numeric project id the search is scoped to.
    pub project_id: i64,
    /// Query text and structured filters.
    pub options: TextSearchOptions,
    /// How the request retrieves its page.
    pub retrieval: Retrieval<'a>,
}

/// Run one text, vector, or hybrid search against a project.
pub async fn search_project(store: &Store, request: SearchRequest<'_>) -> Result<SearchPage> {
    let SearchRequest {
        project_id,
        options,
        retrieval,
    } = request;
    let Retrieval::Semantic(semantic) = retrieval else {
        return store.search_text(project_id, &options).await;
    };

    let query_vector = semantic.embedding.embed_query(semantic.query)?;
    let mut vector_options = VectorSearchOptions::from(&options);
    if let Some(min_similarity) = semantic.min_similarity {
        vector_options.min_similarity = min_similarity;
    }
    let rerank_request = semantic.rerank.map(|rerank| RerankRequest {
        query: semantic.query,
        provider: rerank.provider,
        candidates: rerank.candidates,
        max_document_chars: rerank.max_document_chars,
    });
    match semantic.mode {
        SemanticMode::Vector => {
            search_vector(
                store,
                project_id,
                &query_vector,
                semantic.embedding.model_name(),
                &vector_options,
                rerank_request.as_ref(),
            )
            .await
        }
        SemanticMode::Hybrid => {
            search_hybrid(
                store,
                project_id,
                semantic.query,
                &query_vector,
                semantic.embedding.model_name(),
                &vector_options,
                rerank_request.as_ref(),
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::valid_time::TimeKind;

    #[test]
    fn vector_options_carry_every_structured_filter() {
        let options = TextSearchOptions {
            query: Some("rust".to_owned()),
            permalink: Some("oracle/alpha".to_owned()),
            permalink_match: Some("oracle/*".to_owned()),
            title: Some("Alpha".to_owned()),
            note_types: vec!["note".to_owned()],
            categories: vec!["decision".to_owned()],
            tags: vec!["rust".to_owned()],
            status: Some("active".to_owned()),
            after_date: Some("2026-01-01".to_owned()),
            valid_at: Some("2026-06-10".to_owned()),
            valid_overlaps: Some(("2026-06-01".to_owned(), "2026-07-01".to_owned())),
            time_kind: Some(TimeKind::Effective),
            page: 2,
            page_size: 5,
            ..TextSearchOptions::default()
        };

        let vector = VectorSearchOptions::from(&options);
        assert_eq!(vector.page, 2);
        assert_eq!(vector.page_size, 5);
        assert_eq!(vector.permalink, options.permalink);
        assert_eq!(vector.permalink_match, options.permalink_match);
        assert_eq!(vector.title, options.title);
        assert_eq!(vector.note_types, options.note_types);
        assert_eq!(vector.categories, options.categories);
        assert_eq!(vector.tags, options.tags);
        assert_eq!(vector.status, options.status);
        assert_eq!(vector.metadata_filters, options.metadata_filters);
        assert_eq!(vector.after_date, options.after_date);
        assert_eq!(vector.valid_at, options.valid_at);
        assert_eq!(vector.valid_overlaps, options.valid_overlaps);
        assert_eq!(vector.time_kind, options.time_kind);
    }
}
