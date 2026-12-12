//! The shared single-project retrieval path used by CLI and MCP.

mod common;

use auto_memory::application::{
    RerankOptions, SearchMode, SearchOutcome, SearchRequest, search_project,
};
use auto_memory::indexing::{IndexOptions, IndexService};
use auto_memory::runtime::rerank::DEFAULT_RERANKER_MAX_DOCUMENT_CHARS;
use auto_memory::search::embedding::{EmbeddingProvider, FixtureEmbeddingProvider};
use auto_memory::search::rerank::{FixtureRerankProvider, build_rerank_document};
use auto_memory::search::text::{SearchPage, TextSearchOptions};
use auto_memory::storage::Store;
use common::indexed_store;

fn page(outcome: SearchOutcome) -> SearchPage {
    match outcome {
        SearchOutcome::Page(page) => page,
        SearchOutcome::SemanticUnavailable => {
            panic!("semantic search was unexpectedly unavailable")
        }
    }
}

async fn search(
    store: &Store,
    project_id: i64,
    options: TextSearchOptions,
    mode: SearchMode,
    embedding: &dyn EmbeddingProvider,
    rerank: Option<RerankOptions<'_>>,
) -> SearchPage {
    page(
        search_project(
            store,
            SearchRequest {
                project_id,
                options,
                mode,
                min_similarity: None,
                embedding: Some(embedding),
                rerank,
            },
        )
        .await
        .expect("shared search"),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_search_runs_every_mode_with_shared_filter_and_paging_rules() {
    let (dir, mut store, project_id) = indexed_store("shared-search");
    let provider =
        FixtureEmbeddingProvider::from_json(&common::embeddings_0_24()).expect("embedding fixture");
    let mut indexing = IndexService::new(
        &mut store,
        project_id,
        dir.join("vault"),
        IndexOptions::new("oracle"),
    );
    indexing
        .reindex_embeddings(&provider)
        .await
        .expect("vector index");
    drop(indexing);

    let options = TextSearchOptions {
        query: Some("rust".to_owned()),
        ..TextSearchOptions::default()
    };
    let text = search(
        &store,
        project_id,
        options.clone(),
        SearchMode::Text,
        &provider,
        None,
    )
    .await;
    assert!(!text.results.is_empty(), "text mode returns matches");

    let vector = search(
        &store,
        project_id,
        options.clone(),
        SearchMode::Vector,
        &provider,
        None,
    )
    .await;
    assert!(!vector.results.is_empty(), "vector mode returns matches");
    assert!(!vector.total_is_exact);
    assert!(
        vector
            .results
            .windows(2)
            .all(|pair| pair[0].score >= pair[1].score)
    );

    let hybrid = search(
        &store,
        project_id,
        options.clone(),
        SearchMode::Hybrid,
        &provider,
        None,
    )
    .await;
    assert!(!hybrid.results.is_empty(), "hybrid mode returns matches");

    let filtered = search(
        &store,
        project_id,
        TextSearchOptions {
            note_types: vec!["note".to_owned()],
            ..options.clone()
        },
        SearchMode::Vector,
        &provider,
        None,
    )
    .await;
    assert!(!filtered.results.is_empty());
    assert!(filtered.results.iter().all(|row| {
        row.metadata
            .as_ref()
            .and_then(|metadata| metadata.get("note_type"))
            .and_then(serde_json::Value::as_str)
            == Some("note")
    }));

    let first_page = search(
        &store,
        project_id,
        TextSearchOptions {
            query: Some("rust".to_owned()),
            page_size: 1,
            ..TextSearchOptions::default()
        },
        SearchMode::Text,
        &provider,
        None,
    )
    .await;
    assert_eq!(first_page.results.len(), 1);
    assert_eq!(first_page.current_page, 1);
    assert_eq!(first_page.page_size, 1);

    let second_page = search(
        &store,
        project_id,
        TextSearchOptions {
            query: Some("rust".to_owned()),
            page: 2,
            page_size: 1,
            ..TextSearchOptions::default()
        },
        SearchMode::Text,
        &provider,
        None,
    )
    .await;
    assert_eq!(second_page.current_page, 2);
    assert!(second_page.results.len() <= 1);

    let first = vector.results.first().expect("vector result");
    let body = first
        .matched_chunk
        .as_deref()
        .or(first.content.as_deref())
        .unwrap_or_default();
    let document = build_rerank_document(
        Some(&first.title),
        Some(body),
        DEFAULT_RERANKER_MAX_DOCUMENT_CHARS,
    );
    let reranker = FixtureRerankProvider::from_json(
        &serde_json::json!({
            "model": "fixture",
            "scores": { "rust": { document: 0.91 } },
        })
        .to_string(),
    )
    .expect("rerank fixture");
    let reranked = search(
        &store,
        project_id,
        options,
        SearchMode::Vector,
        &provider,
        Some(RerankOptions {
            provider: &reranker,
            candidates: 5,
            max_document_chars: DEFAULT_RERANKER_MAX_DOCUMENT_CHARS,
        }),
    )
    .await;
    assert_eq!(
        reranked
            .results
            .first()
            .and_then(|row| row.permalink.as_deref()),
        first.permalink.as_deref()
    );
    assert_eq!(reranked.results.first().expect("reranked").score, 0.91);
}
