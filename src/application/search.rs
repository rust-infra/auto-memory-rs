//! Single-project retrieval shared by the CLI and MCP adapters.
//!
//! The adapters own their argument surfaces, defaults, guidance, and result rendering.
//! This module owns the common execution path: choose text or semantic retrieval, carry
//! the same filter set across the semantic legs, and construct the reranker request.

use crate::error::{Error, Result};
use crate::runtime::rerank::{RerankProvider, RerankRequest};
use crate::search::embedding::EmbeddingProvider;
use crate::search::text::{SearchPage, TextSearchOptions};
use crate::search::vector::{VectorSearchOptions, search_hybrid, search_vector};
use crate::storage::Store;

/// Retrieval mode for one project search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    /// FTS5 text retrieval.
    Text,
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
    /// Retrieval mode selected by the adapter.
    pub mode: SearchMode,
    /// Per-request similarity threshold, or the search-layer default.
    pub min_similarity: Option<f32>,
    /// Embedding runtime for vector and hybrid modes.
    pub embedding: Option<&'a dyn EmbeddingProvider>,
    /// Optional reranker dependency for semantic modes.
    pub rerank: Option<RerankOptions<'a>>,
}

/// Result of one shared retrieval request.
#[derive(Debug, Clone)]
pub enum SearchOutcome {
    /// A page of results from the selected mode.
    Page(SearchPage),
    /// A semantic mode was requested without an embedding runtime.
    SemanticUnavailable,
}

/// Run one text, vector, or hybrid search against a project.
///
/// A semantic mode without an embedding runtime returns
/// [`SearchOutcome::SemanticUnavailable`] so each adapter can preserve its own guidance
/// text and exit behavior. Any other failure is returned as an error.
pub async fn search_project(store: &Store, request: SearchRequest<'_>) -> Result<SearchOutcome> {
    let SearchRequest {
        project_id,
        options,
        mode,
        min_similarity,
        embedding,
        rerank,
    } = request;

    if mode == SearchMode::Text {
        return Ok(SearchOutcome::Page(
            store.search_text(project_id, &options).await?,
        ));
    }

    let Some(provider) = embedding else {
        return Ok(SearchOutcome::SemanticUnavailable);
    };
    let query = options
        .query
        .as_deref()
        .ok_or_else(|| Error::InvalidArgument {
            message: "semantic search requires a query".to_owned(),
        })?;
    let query_vector = provider.embed_query(query)?;
    let mut vector_options = vector_options(&options);
    if let Some(min_similarity) = min_similarity {
        vector_options.min_similarity = min_similarity;
    }
    let rerank_request = rerank.map(|rerank| RerankRequest {
        query,
        provider: rerank.provider,
        candidates: rerank.candidates,
        max_document_chars: rerank.max_document_chars,
    });
    let page = match mode {
        SearchMode::Vector => {
            search_vector(
                store,
                project_id,
                &query_vector,
                provider.model_name(),
                &vector_options,
                rerank_request.as_ref(),
            )
            .await?
        }
        SearchMode::Hybrid => {
            search_hybrid(
                store,
                project_id,
                query,
                &query_vector,
                provider.model_name(),
                &vector_options,
                rerank_request.as_ref(),
            )
            .await?
        }
        SearchMode::Text => unreachable!("text mode returned above"),
    };
    Ok(SearchOutcome::Page(page))
}

/// Carry the structured text filters onto the vector legs.
fn vector_options(options: &TextSearchOptions) -> VectorSearchOptions {
    VectorSearchOptions {
        page: options.page,
        page_size: options.page_size,
        entity_types: options.entity_types.clone(),
        permalink: options.permalink.clone(),
        permalink_match: options.permalink_match.clone(),
        title: options.title.clone(),
        note_types: options.note_types.clone(),
        categories: options.categories.clone(),
        tags: options.tags.clone(),
        status: options.status.clone(),
        metadata_filters: options.metadata_filters.clone(),
        after_date: options.after_date.clone(),
        valid_at: options.valid_at.clone(),
        valid_overlaps: options.valid_overlaps.clone(),
        time_kind: options.time_kind,
        ..VectorSearchOptions::default()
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

        let vector = vector_options(&options);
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

    #[tokio::test(flavor = "multi_thread")]
    async fn semantic_search_without_an_embedding_runtime_is_reported() {
        let store = Store::open_in_memory().await.expect("store");
        let outcome = search_project(
            &store,
            SearchRequest {
                project_id: 1,
                options: TextSearchOptions {
                    query: Some("rust".to_owned()),
                    ..TextSearchOptions::default()
                },
                mode: SearchMode::Vector,
                min_similarity: None,
                embedding: None,
                rerank: None,
            },
        )
        .await
        .expect("search");
        assert!(matches!(outcome, SearchOutcome::SemanticUnavailable));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn semantic_search_requires_a_query() {
        let provider = crate::search::embedding::FixtureEmbeddingProvider::from_json(
            r#"{"vectors":{},"queries":{}}"#,
        )
        .expect("embedding fixture");
        let store = Store::open_in_memory().await.expect("store");
        let error = search_project(
            &store,
            SearchRequest {
                project_id: 1,
                options: TextSearchOptions::default(),
                mode: SearchMode::Hybrid,
                min_similarity: None,
                embedding: Some(&provider),
                rerank: None,
            },
        )
        .await
        .expect_err("semantic search without a query");
        assert!(
            error
                .to_string()
                .contains("semantic search requires a query")
        );
    }
}
