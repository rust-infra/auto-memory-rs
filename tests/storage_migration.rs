//! Index migrations: reopening a database must never lose rows or a version stamp.
//!
//! The port mirrors the reference's "create if missing" migration, so the cases that matter
//! are the ones a user actually hits: an existing index is re-stamped rather than rebuilt, a
//! blank file gets the full schema, and a database whose `schema_version` row is missing or
//! stale (an older build, a hand-edited file) is repaired in place.

use std::fs;

use auto_memory::storage::{SCHEMA_VERSION, Store};
mod common;
use common::Scratch;

#[tokio::test(flavor = "multi_thread")]
async fn a_blank_file_gets_the_full_schema_and_the_current_version() {
    let dir = Scratch::new("blank");
    let path = dir.join("memory.db");
    let store = Store::open(&path).await.expect("open");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    assert!(store.has_fts5().await, "the FTS5 table must exist");
    // Every table the store writes to is present.
    async fn count(store: &Store, table: &str) -> i64 {
        let table = table.to_owned();
        let table_for_query = table.clone();
        store
            .with_connection(move |connection| {
                connection
                    .query_row(
                        &format!("SELECT count(*) FROM {table_for_query}"),
                        [],
                        |row| row.get(0),
                    )
                    .unwrap_or_else(|error| panic!("{table_for_query}: {error}"))
            })
            .await
            .unwrap_or_else(|error| panic!("{table}: {error}"))
    }
    for table in [
        "project",
        "entity",
        "observation",
        "relation",
        "search_index",
        "search_vector_chunks",
        "search_vector_embeddings",
    ] {
        assert_eq!(count(&store, table).await, 0, "{table} exists");
    }
    // `index_metadata` holds the version stamp written by the migration itself.
    assert_eq!(count(&store, "index_metadata").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn reopening_keeps_rows_and_restamps_the_version() {
    let dir = Scratch::new("reopen");
    let path = dir.join("memory.db");
    let vault = dir.join("vault");
    fs::create_dir_all(&vault).expect("vault");
    fs::write(
        vault.join("note.md"),
        "# Note\n\n- [fact] survives the reopen\n",
    )
    .expect("write");

    {
        let mut store = Store::open(&path).await.expect("open");
        let project_id = store
            .upsert_project("oracle", "oracle", &vault.to_string_lossy())
            .await
            .expect("project");
        let document = auto_memory::markdown::parse_document(
            "note.md",
            &fs::read_to_string(vault.join("note.md")).expect("read"),
        )
        .expect("parse");
        store
            .replace_document(
                project_id,
                "oracle",
                Some("oracle/note"),
                "checksum",
                &document,
                &auto_memory::domain::DocumentTimestamps {
                    created_at: "2026-01-01 00:00:00".to_owned(),
                    updated_at: "2026-01-01 00:00:00".to_owned(),
                },
            )
            .await
            .expect("index");
        store.close().await.expect("close");
    }

    // An older build (or a hand-edited file) may carry no version row at all.
    {
        let connection = rusqlite::Connection::open(&path).expect("raw open");
        connection
            .execute(
                "DELETE FROM index_metadata WHERE key = 'schema_version'",
                [],
            )
            .expect("clear");
        connection
            .execute(
                "INSERT INTO index_metadata (key, value) VALUES ('schema_version', '0')",
                [],
            )
            .expect("stale");
    }

    let store = Store::open(&path).await.expect("reopen");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    let project = store
        .project_by_permalink("oracle")
        .await
        .expect("lookup")
        .expect("project");
    assert_eq!(project.path, vault.to_string_lossy());
    assert!(
        store
            .entity_by_file_path(project.id, "note.md")
            .await
            .expect("lookup")
            .is_some(),
        "the indexed note survives a migration"
    );
    assert_eq!(store.counts(project.id).await.expect("counts").entities, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn migrating_twice_is_a_no_op() {
    let dir = Scratch::new("idempotent");
    let path = dir.join("memory.db");
    Store::open(&path)
        .await
        .expect("open")
        .close()
        .await
        .expect("close");
    let before = fs::metadata(&path).expect("metadata").len();
    let store = Store::open(&path).await.expect("reopen");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    store.close().await.expect("close");
    // `CREATE TABLE IF NOT EXISTS` plus an upsert must not rewrite the schema or drop rows.
    let after = fs::metadata(&path).expect("metadata").len();
    assert_eq!(before, after, "a second migration must not grow the file");
}

/// The v4 vector table partitions KNN by project and embedding model; a v3 table is
/// rebuilt with the partition key while keeping its vectors.
#[tokio::test(flavor = "multi_thread")]
async fn a_v3_vector_table_is_repartitioned() {
    let dir = Scratch::new("vec-scope-migration");
    let path = dir.join("memory.db");
    let mut project_id = 0;
    {
        let store = Store::open(&path).await.expect("open");
        project_id = store
            .upsert_project("oracle", "oracle", "/tmp/oracle")
            .await
            .expect("project");
        store.close().await.expect("close");
    }
    let mut vector = vec![0.0_f32; 384];
    vector[0] = 1.0;
    let bytes = auto_memory::storage::store::encode_vector(&vector);
    {
        let connection = rusqlite::Connection::open(&path).expect("raw open");
        connection
            .execute_batch(
                "DROP TABLE search_vector_embeddings;
                 CREATE VIRTUAL TABLE search_vector_embeddings USING vec0(
                     embedding float[384],
                     +source_hash text
                 );",
            )
            .expect("old vec table");
        connection
            .execute(
                "INSERT INTO search_vector_chunks
                    (id, entity_id, project_id, chunk_key, row_key, chunk_text,
                     source_hash, entity_fingerprint, embedding_model, vector_index,
                     embedding_status)
                 VALUES (1, 1, ?1, 'entity:hash:0', 'entity:1', 'text', 'hash',
                         'fp', 'model', 'sqlite-vec', 'ready')",
                [project_id],
            )
            .expect("chunk");
        connection
            .execute(
                "INSERT INTO search_vector_embeddings (rowid, embedding, source_hash)
                 VALUES (1, ?1, 'hash')",
                [bytes],
            )
            .expect("vector");
        connection
            .execute(
                "UPDATE index_metadata SET value = '3' WHERE key = 'schema_version'",
                [],
            )
            .expect("version");
    }

    let store = Store::open(&path).await.expect("migrate");
    let sql: String = store
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT sql FROM sqlite_master
                      WHERE type = 'table' AND name = 'search_vector_embeddings'",
                    [],
                    |row| row.get(0),
                )
                .expect("vec sql")
        })
        .await
        .expect("inspect");
    assert!(sql.contains("partition key"), "{sql}");
    let matches = store
        .vector_knn(project_id, "model", &vector, 10)
        .await
        .expect("knn");
    assert_eq!(matches.len(), 1, "{matches:?}");
    assert_eq!(matches[0].entity_id, 1);
}
