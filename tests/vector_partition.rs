//! KNN is scoped to one project and embedding model before the neighbor window.

use auto_memory::search::REFERENCE_MODEL;
use auto_memory::storage::{Store, VectorRow};

fn vector(first: f32, second: f32) -> Vec<f32> {
    let mut vector = vec![0.0; 384];
    vector[0] = first;
    vector[1] = second;
    vector
}

fn row(entity_id: i64, index: i64, embedding: Vec<f32>) -> VectorRow {
    VectorRow {
        entity_id,
        chunk_key: format!("entity:hash-{entity_id}-{index}:0"),
        row_key: format!("entity:{entity_id}"),
        chunk_text: format!("chunk {entity_id} {index}"),
        source_hash: format!("hash-{entity_id}-{index}"),
        entity_fingerprint: format!("fingerprint-{entity_id}"),
        embedding,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_distant_project_does_not_starve_another_projects_knn_window() {
    let mut store = Store::open_in_memory().await.expect("store");
    let alpha = store
        .upsert_project("alpha", "alpha", "/tmp/alpha")
        .await
        .expect("alpha");
    let beta = store
        .upsert_project("beta", "beta", "/tmp/beta")
        .await
        .expect("beta");

    // Beta has many exact matches; alpha's one vector is farther but present.
    let beta_rows: Vec<VectorRow> = (0..50)
        .map(|index| row(9000 + index, index, vector(1.0, 0.0)))
        .collect();
    store
        .replace_vector_index(beta, REFERENCE_MODEL, &beta_rows)
        .await
        .expect("beta vectors");
    store
        .replace_vector_index(alpha, REFERENCE_MODEL, &[row(1, 0, vector(0.8, 0.6))])
        .await
        .expect("alpha vector");

    let matches = store
        .vector_knn(alpha, REFERENCE_MODEL, &vector(1.0, 0.0), 10)
        .await
        .expect("alpha knn");
    assert_eq!(matches.len(), 1, "{matches:?}");
    assert_eq!(matches[0].entity_id, 1);

    let matches = store
        .vector_knn(beta, REFERENCE_MODEL, &vector(1.0, 0.0), 10)
        .await
        .expect("beta knn");
    assert_eq!(matches.len(), 10, "beta still fills its own window");
}
