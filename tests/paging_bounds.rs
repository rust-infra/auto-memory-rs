//! Paging values are caller-controlled and must never overflow an index calculation.
//!
//! A page far past the end is an empty page, which is what the reference's unbounded
//! integer paging answers. These tests pin the absence of a panic and the empty result.

use auto_memory::application::context::{ContextOptions, build_context};
use auto_memory::search::TextSearchOptions;
use auto_memory::search::vector::{VectorSearchOptions, search_vector};
use auto_memory::storage::Store;

async fn store_with_project() -> (Store, i64) {
    let store = Store::open_in_memory().await.expect("store");
    let project_id = store
        .upsert_project("oracle", "oracle", "/tmp/paging-bounds-vault")
        .await
        .expect("project");
    (store, project_id)
}

#[tokio::test]
async fn maximal_text_paging_is_an_empty_page() {
    let (store, project_id) = store_with_project().await;
    let page = store
        .search_text(
            project_id,
            &TextSearchOptions {
                page: u32::MAX,
                page_size: u32::MAX,
                ..TextSearchOptions::default()
            },
        )
        .await
        .expect("search");
    assert!(page.results.is_empty());
}

#[tokio::test]
async fn maximal_vector_page_size_does_not_panic() {
    let (store, project_id) = store_with_project().await;
    let page = search_vector(
        &store,
        project_id,
        &vec![0.0; 384],
        "model",
        &VectorSearchOptions {
            page_size: u32::MAX,
            ..VectorSearchOptions::default()
        },
        None,
    )
    .await
    .expect("search");
    assert!(page.results.is_empty());
}

#[tokio::test]
async fn maximal_context_page_is_an_empty_result() {
    let (store, project_id) = store_with_project().await;
    let context = build_context(
        &store,
        project_id,
        "memory://notes/missing",
        &ContextOptions {
            page: u32::MAX,
            ..ContextOptions::default()
        },
    )
    .await
    .expect("context");
    assert!(context.results.is_empty());
}
