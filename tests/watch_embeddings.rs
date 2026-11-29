//! A watcher with an embedding runtime keeps vectors current as files change.

mod common;

use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use auto_memory::indexing::service::{IndexOptions, IndexService};
use auto_memory::indexing::{ChangeKind, VaultWatcher};
use auto_memory::search::REFERENCE_MODEL;
use auto_memory::search::embedding::{EmbeddingProvider, FixtureEmbeddingProvider};
use auto_memory::storage::Store;
use common::{Scratch, copy_dir, repo_root};

fn provider() -> Arc<dyn EmbeddingProvider> {
    let path = repo_root().join("tests/golden/vector/embeddings-reference.json");
    let json = fs::read_to_string(path).expect("reference embeddings");
    Arc::new(FixtureEmbeddingProvider::from_json(&json).expect("provider"))
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_creates_and_removes_refresh_vectors_without_a_reindex() {
    let dir = Scratch::new("watch-embed");
    let vault = dir.join("vault");
    copy_dir(&repo_root().join("tests/fixtures/vault"), &vault);
    let mut store = Store::open_in_memory().await.expect("store");
    let project_id = store
        .upsert_project("oracle", "oracle", &vault.to_string_lossy())
        .await
        .expect("project");

    let service = IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"))
        .with_provider(provider());
    let mut watcher = VaultWatcher::new(service, &vault).with_window(Duration::from_millis(50));
    let start = Instant::now();

    fs::write(vault.join("notes/live.md"), "# Live\n\nA watched note.\n").expect("write");
    watcher.record_at("notes/live.md", ChangeKind::Created, start);
    let report = watcher
        .poll(start + Duration::from_millis(60))
        .await
        .expect("poll");
    assert_eq!(report.indexed, 1, "{report:?}");
    drop(watcher);

    let entity = store
        .entity_by_file_path(project_id, "notes/live.md")
        .await
        .expect("entity")
        .expect("indexed");
    let vectors = store
        .entity_vector_embeddings(project_id, entity.id, REFERENCE_MODEL)
        .await
        .expect("vectors");
    assert!(
        !vectors.is_empty(),
        "an indexed change must be embedded without a separate reindex"
    );

    // The same service removes the chunk rows when the file disappears.
    let mut service =
        IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"));
    assert!(service.remove_file("notes/live.md").await.expect("remove"));
    let vectors = store
        .entity_vector_embeddings(project_id, entity.id, REFERENCE_MODEL)
        .await
        .expect("vectors after delete");
    assert!(vectors.is_empty(), "a deleted note must not keep chunks");
}
