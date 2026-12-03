//! Upgrading an existing 0.23 index to the 0.24 schema.
//!
//! The index is derived, but a user should not have to delete it by hand after a
//! binary upgrade. This test builds the old schema, puts rows in every table whose
//! shape changed, and opens it through the same `Store::open` path the CLI uses.

use std::fs;

use auto_memory::storage::Store;
mod common;
use common::Scratch;

const V1_DDL: &str = r#"
CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO index_metadata (key, value) VALUES ('schema_version', '1');
CREATE TABLE project (
    id INTEGER PRIMARY KEY,
    external_id TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL UNIQUE,
    permalink TEXT NOT NULL UNIQUE,
    path TEXT NOT NULL
);
CREATE TABLE entity (
    id INTEGER PRIMARY KEY,
    external_id TEXT NOT NULL UNIQUE,
    project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    note_type TEXT NOT NULL,
    entity_metadata TEXT,
    content_type TEXT NOT NULL,
    permalink TEXT,
    file_path TEXT NOT NULL,
    checksum TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX uix_entity_permalink_project
    ON entity (permalink, project_id) WHERE permalink IS NOT NULL;
CREATE UNIQUE INDEX uix_entity_file_path_project ON entity (file_path, project_id);
CREATE INDEX ix_entity_project_id ON entity (project_id);
CREATE INDEX ix_entity_note_type ON entity (note_type);
CREATE TABLE observation (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    entity_id INTEGER NOT NULL REFERENCES entity(id) ON DELETE CASCADE,
    category TEXT NOT NULL DEFAULT 'note',
    content TEXT NOT NULL,
    context TEXT,
    tags TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX ix_observation_entity_id ON observation (entity_id);
CREATE INDEX ix_observation_category ON observation (category);
CREATE TABLE relation (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    from_id INTEGER NOT NULL REFERENCES entity(id) ON DELETE CASCADE,
    to_id INTEGER REFERENCES entity(id) ON DELETE CASCADE,
    to_name TEXT NOT NULL,
    relation_type TEXT NOT NULL,
    context TEXT,
    UNIQUE (from_id, to_name, relation_type)
);
CREATE INDEX ix_relation_from_id ON relation (from_id);
CREATE INDEX ix_relation_to_id ON relation (to_id);
CREATE INDEX ix_relation_type ON relation (relation_type);
CREATE VIRTUAL TABLE search_index USING fts5(
    id UNINDEXED,
    title,
    content_stems,
    content_snippet,
    permalink,
    file_path UNINDEXED,
    type UNINDEXED,
    project_id UNINDEXED,
    from_id,
    to_id,
    relation_type,
    entity_id,
    category,
    metadata,
    created_at,
    updated_at,
    tokenize='unicode61 tokenchars 0x2F',
    prefix='1,2,3,4'
);
CREATE TABLE search_vector_chunks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entity_id INTEGER NOT NULL,
    project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    chunk_key TEXT NOT NULL,
    chunk_text TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    entity_fingerprint TEXT NOT NULL,
    embedding_model TEXT NOT NULL,
    vector_index TEXT NOT NULL,
    embedding_status TEXT NOT NULL CHECK (embedding_status IN ('pending', 'ready')),
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_search_vector_chunks_project_entity
    ON search_vector_chunks (project_id, entity_id);
CREATE UNIQUE INDEX uix_search_vector_chunks_entity_key
    ON search_vector_chunks (project_id, entity_id, chunk_key);
CREATE TABLE search_vector_embeddings (
    rowid INTEGER PRIMARY KEY REFERENCES search_vector_chunks(id) ON DELETE CASCADE,
    embedding BLOB NOT NULL,
    source_hash TEXT NOT NULL
);
"#;

async fn column_names(store: &Store, table: &str) -> Vec<String> {
    let table = table.to_owned();
    store
        .with_connection(move |connection| {
            let mut statement = connection
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap();
            statement
                .query_map([], |row| row.get(1))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_v1_index_opens_after_the_full_schema_upgrade() {
    let dir = Scratch::new("schema-upgrade-v1");
    let path = dir.join("memory.db");
    let connection = rusqlite::Connection::open(&path).expect("create old index");
    connection.execute_batch(V1_DDL).expect("old DDL");
    connection
        .execute_batch(
            "INSERT INTO project (id, external_id, name, permalink, path)
                 VALUES (1, 'oracle', 'oracle', 'oracle', '/tmp/vault');
             INSERT INTO entity
                 (id, external_id, project_id, title, note_type, content_type,
                  permalink, file_path, checksum, created_at, updated_at)
                 VALUES
                 (1, 'oracle/target', 1, 'Target', 'note', 'text/markdown',
                  'oracle/target', 'target.md', 'checksum',
                  '2026-01-01 00:00:00', '2026-01-01 00:00:00'),
                 (2, 'oracle/source', 1, 'Source', 'note', 'text/markdown',
                  'oracle/source', 'source.md', 'checksum',
                  '2026-01-01 00:00:00', '2026-01-01 00:00:00');
             INSERT INTO observation (id, project_id, entity_id, content, tags)
                 VALUES (1, 1, 1, 'a fact', '[]');
             INSERT INTO relation
                 (id, project_id, from_id, to_id, to_name, relation_type)
                 VALUES (1, 1, 2, 1, 'Target', 'links_to');
             INSERT INTO search_index
                 (id, title, content_stems, content_snippet, permalink, type,
                  project_id, entity_id)
                 VALUES (1, 'Target', 'Target', 'a fact', 'oracle/target',
                         'entity', 1, 1);
             INSERT INTO search_vector_chunks
                 (entity_id, project_id, chunk_key, chunk_text, source_hash,
                  entity_fingerprint, embedding_model, vector_index, embedding_status)
                 VALUES (1, 1, 'entity:7:0', 'Target', 'hash', 'fp', 'model',
                         'blob', 'ready');",
        )
        .expect("old rows");
    connection
        .execute(
            "INSERT INTO search_vector_embeddings (rowid, embedding, source_hash)
             VALUES (1, ?1, 'hash')",
            [vec![0_u8; 384 * 4]],
        )
        .expect("old vector");
    drop(connection);

    let store = Store::open(&path).await.expect("upgrade the old index");
    assert_eq!(
        store.schema_version().await.expect("version"),
        auto_memory::storage::SCHEMA_VERSION
    );
    assert!(
        column_names(&store, "entity")
            .await
            .contains(&"format".to_owned())
    );
    assert!(
        column_names(&store, "observation")
            .await
            .contains(&"valid_start".to_owned())
    );
    let fts_columns: Vec<String> = store
        .with_connection(|connection| {
            connection
                .prepare("PRAGMA table_info(search_index)")
                .unwrap()
                .query_map([], |row| row.get(1))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
        .await
        .expect("FTS columns");
    assert!(fts_columns.contains(&"cjk_grams".to_owned()));
    let vector_columns = column_names(&store, "search_vector_chunks").await;
    assert!(vector_columns.contains(&"row_key".to_owned()));
    let row_key: String = store
        .with_connection(|connection| {
            connection
                .query_row("SELECT row_key FROM search_vector_chunks", [], |row| {
                    row.get(0)
                })
                .expect("row key query")
        })
        .await
        .expect("row key");
    assert_eq!(row_key, "entity:7");
    let (table_sql, vector_index, embedding): (String, String, Vec<u8>) = store
        .with_connection(|connection| {
            let table_sql: String = connection
                .query_row(
                    "SELECT sql FROM sqlite_master
                      WHERE type = 'table' AND name = 'search_vector_embeddings'",
                    [],
                    |row| row.get(0),
                )
                .expect("vec table");
            let (vector_index, embedding): (String, Vec<u8>) = connection
                .query_row(
                    "SELECT c.vector_index, e.embedding
                       FROM search_vector_chunks c
                       JOIN search_vector_embeddings e ON e.rowid = c.id
                      WHERE c.id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("vector row");
            Ok::<_, rusqlite::Error>((table_sql, vector_index, embedding))
        })
        .await
        .expect("vector inspection")
        .expect("vector rows");
    assert!(table_sql.contains("USING vec0"), "{table_sql}");
    assert_eq!(vector_index, "sqlite-vec");
    assert_eq!(embedding.len(), 384 * 4);

    let _ = store
        .with_connection(|connection| {
            connection
                .execute("DELETE FROM entity WHERE id = 1", [])
                .expect("delete target");
            Ok::<(), rusqlite::Error>(())
        })
        .await
        .expect("delete target");
    let relation: (i64, Option<i64>) = store
        .with_connection(|connection| {
            connection
                .query_row("SELECT id, to_id FROM relation WHERE id = 1", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .expect("relation query")
        })
        .await
        .expect("inbound relation survives");
    assert_eq!(relation, (1, None));

    drop(store);
    assert!(fs::metadata(&path).expect("index still exists").len() > 0);
}
