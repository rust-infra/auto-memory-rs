//! SQLite schema and migrations.
//!
//! Table and column names mirror Basic Memory 0.23.2 so the derived index can be
//! compared with the reference projections (`entity`, `observation`, `relation`,
//! `search_index`). The FTS5 table is created here but populated by the search
//! phase, where stemming and CJK channels must match the reference.

use std::sync::Once;

use rusqlite::{Connection, OptionalExtension};

use crate::error::{Error, Result};

/// Current schema version written to `index_metadata`.
pub const SCHEMA_VERSION: i64 = 4;

/// The pinned embedding dimension of the bundled model.
pub const VECTOR_DIMENSIONS: usize = 384;

static REGISTER_VEC: Once = Once::new();

/// Register sqlite-vec as an auto-extension for every connection opened after this
/// call. Safe to call repeatedly.
pub fn register_sqlite_vec() {
    REGISTER_VEC.call_once(|| {
        // SAFETY: sqlite-vec's entry point has SQLite's extension-init ABI, and the
        // crate intentionally exposes it as an untyped symbol for this registration.
        unsafe {
            type ExtensionInit = unsafe extern "C" fn(
                *mut rusqlite::ffi::sqlite3,
                *mut *mut std::os::raw::c_char,
                *const rusqlite::ffi::sqlite3_api_routines,
            ) -> std::os::raw::c_int;
            rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute::<
                *const (),
                ExtensionInit,
            >(
                sqlite_vec::sqlite3_vec_init as *const (),
            )));
        }
    });
}

const DDL: &str = r#"
PRAGMA foreign_keys = ON;

-- Key/value bookkeeping for the derived index. Known keys: `schema_version`
-- (DDL version), `parser_version` (scanner that built the index), and
-- `last_indexed_at`.
CREATE TABLE IF NOT EXISTS index_metadata (
    -- Metadata key.
    key   TEXT PRIMARY KEY,
    -- Value stored as text; numeric values are parsed back by the caller.
    value TEXT NOT NULL
);

-- One registered vault.
CREATE TABLE IF NOT EXISTS project (
    -- Internal row id.
    id          INTEGER PRIMARY KEY,
    -- Stable external identifier (a deterministic UUID derived from the permalink).
    external_id TEXT NOT NULL UNIQUE,
    -- Human-readable project name.
    name        TEXT NOT NULL UNIQUE,
    -- Project permalink; also the prefix of generated note permalinks.
    permalink   TEXT NOT NULL UNIQUE,
    -- Filesystem path of the vault directory.
    path        TEXT NOT NULL
);

-- One indexed file plus the metadata search and directory listings read back.
CREATE TABLE IF NOT EXISTS entity (
    -- Internal row id.
    id              INTEGER PRIMARY KEY,
    -- Stable external identifier: a deterministic UUID derived from the project
    -- permalink and the file path, so a reindex keeps the id a client already knows.
    external_id     TEXT NOT NULL UNIQUE,
    -- Owning project.
    project_id      INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    -- Note title (frontmatter `title`, or a derived default when absent).
    title           TEXT NOT NULL,
    -- Normalized frontmatter `type` (`note` when absent).
    note_type       TEXT NOT NULL,
    -- Normalized frontmatter as a JSON object.
    entity_metadata TEXT,
    -- Media type of the file (`text/markdown` for notes; see `media_type_for`).
    content_type    TEXT NOT NULL,
    -- Permalink, project-prefixed unless set explicitly in frontmatter; NULL when
    -- permalink generation is disabled.
    permalink       TEXT,
    -- Project-relative path of the file.
    file_path       TEXT NOT NULL,
    -- SHA-256 of the raw file bytes; the revision an `expected_checksum` compares.
    checksum        TEXT,
    -- Upstream 0.24.0 (#1455): a non-Markdown file records the media type it was indexed
    -- with, so a listing can say what a file is instead of calling everything text.
    -- Stores the lowercased file extension (`md`, `json`, `png`, ...).
    format          TEXT,
    -- Frontmatter `created`, falling back to the row insert time (storage format).
    created_at      TEXT NOT NULL,
    -- Frontmatter `modified`, falling back to the file mtime.
    updated_at      TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS uix_entity_permalink_project
    ON entity (permalink, project_id) WHERE permalink IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uix_entity_file_path_project
    ON entity (file_path, project_id);
CREATE INDEX IF NOT EXISTS ix_entity_project_id ON entity (project_id);
CREATE INDEX IF NOT EXISTS ix_entity_note_type ON entity (note_type);

-- One observation line (`- [category] content #tag (context)`) of a note.
CREATE TABLE IF NOT EXISTS observation (
    -- Internal row id.
    id          INTEGER PRIMARY KEY,
    -- Owning project.
    project_id  INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    -- Note the observation was parsed from.
    entity_id   INTEGER NOT NULL REFERENCES entity(id) ON DELETE CASCADE,
    -- Category from `[category]` (free text); `note` when the line had none.
    category    TEXT NOT NULL DEFAULT 'note',
    -- Observation text.
    content     TEXT NOT NULL,
    -- Optional `(context)` suffix.
    context     TEXT,
    -- Inline tags as a JSON array of strings.
    tags        TEXT NOT NULL DEFAULT '[]',
    -- Upstream 0.24.0 (#1426, SPEC-82): an authored `@effective`/`@valid`/... qualifier
    -- states when the claim holds. NULL for an observation without one.
    time_kind   TEXT,
    -- Start of the valid-time interval (inclusive); NULL when the qualifier gives none.
    valid_start TEXT,
    -- Half-open: `valid_end` is exclusive. An instant stores the same value in both, so a
    -- range test needs no special case.
    valid_end   TEXT
);

CREATE INDEX IF NOT EXISTS ix_observation_entity_id ON observation (entity_id);
CREATE INDEX IF NOT EXISTS ix_observation_category ON observation (category);
-- The valid-time filters scan by range, so the start is indexed for the ordered case.
CREATE INDEX IF NOT EXISTS ix_observation_valid_start ON observation (valid_start);

-- One directed relation declared by a note (`[[target]]` or `[[relation: target]]`).
CREATE TABLE IF NOT EXISTS relation (
    -- Internal row id.
    id            INTEGER PRIMARY KEY,
    -- Owning project.
    project_id    INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    -- Source (declaring) note.
    from_id       INTEGER NOT NULL REFERENCES entity(id) ON DELETE CASCADE,
    -- Upstream 0.24.0 (#1344): deleting a target leaves its inbound relations in the
    -- unresolved state the indexer already produces for a forward reference, instead of
    -- erasing them. `from_id` keeps CASCADE because an entity does own the relations it
    -- declares.
    -- Resolved target note; NULL while the target does not exist.
    to_id         INTEGER REFERENCES entity(id) ON DELETE SET NULL,
    -- Raw target text as written (`notes/simple`, `projects/beta|Beta`).
    to_name       TEXT NOT NULL,
    -- Relation label; `links_to` for a prose wikilink.
    relation_type TEXT NOT NULL,
    -- Optional `(context)` suffix.
    context       TEXT,
    UNIQUE (from_id, to_name, relation_type)
);

-- Upstream 0.24.0 (#1422, #1381-#1484): the per-project accepted-change journal the
-- Wiki projector reads. A row is written when a note write is accepted, so the projected
-- `log.md` lists changes in the order they happened rather than in file order.
CREATE TABLE IF NOT EXISTS accepted_change (
    -- Internal row id; also the journal order (`ORDER BY id DESC` is newest first).
    id          INTEGER PRIMARY KEY,
    -- Owning project.
    project_id  INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    -- The journal outlives the note it records: a delete's own row must survive the
    -- delete, so the reference is SET NULL rather than CASCADE (upstream 0.24.0 #1636).
    -- Note the change touched.
    entity_id   INTEGER REFERENCES entity(id) ON DELETE SET NULL,
    -- `create`, `update`, `edit`, `move`, or `delete`.
    kind        TEXT NOT NULL,
    -- Path of the file after the change (for a move, the new path).
    file_path   TEXT NOT NULL,
    -- The path before a move, for the log's "moved from" line.
    previous_path TEXT,
    -- Who made the change, when the runtime identifies its callers. A local runtime
    -- supplies no actor, so the column stays NULL and the vault gains no provenance it
    -- did not ask for (upstream 0.24.0 #1636).
    actor       TEXT,
    -- When the write was accepted (storage timestamp).
    created_at  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS ix_accepted_change_project
    ON accepted_change (project_id, id DESC);

-- Upstream 0.24.0 (#1398): a note's body indexed by heading, so the POSIX-style read
-- tools can address one section instead of the whole file.
CREATE TABLE IF NOT EXISTS note_section (
    -- Internal row id.
    id         INTEGER PRIMARY KEY,
    -- Owning project.
    project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    -- Note the section belongs to.
    entity_id  INTEGER NOT NULL REFERENCES entity(id) ON DELETE CASCADE,
    -- Heading level 1-6; 0 marks the preamble before the first heading.
    level      INTEGER NOT NULL DEFAULT 0,
    -- Heading text without the `#` markers; empty for the preamble.
    heading    TEXT NOT NULL DEFAULT '',
    -- First line of the section (1-based).
    start_line INTEGER NOT NULL,
    -- Last line of the section (1-based, inclusive).
    end_line   INTEGER NOT NULL,
    -- Section text: the heading line plus everything through its subsections.
    content    TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS ix_note_section_entity_id ON note_section (entity_id);
CREATE INDEX IF NOT EXISTS ix_note_section_heading ON note_section (heading);

CREATE INDEX IF NOT EXISTS ix_relation_from_id ON relation (from_id);
CREATE INDEX IF NOT EXISTS ix_relation_to_id ON relation (to_id);
CREATE INDEX IF NOT EXISTS ix_relation_type ON relation (relation_type);

-- Reference DDL (models/search.py); populated in the search phase.
-- One row per searchable item; `type` plus `id` identifies the source row.
CREATE VIRTUAL TABLE IF NOT EXISTS search_index USING fts5(
    -- Row id within its `type` (entity, observation, or relation id).
    id UNINDEXED,
    -- Display title.
    title,
    -- Legacy name: concatenated text variants (title, body, tags, path). The reference
    -- does not stem; the tokenizer below does the rest.
    content_stems,
    -- Upstream 0.24.0 (#1294): character unigrams and bigrams for scripts written
    -- without spaces, kept in their own column so they add recall without changing the
    -- bm25 length normalization of the word index that every other query ranks with.
    cjk_grams,
    -- Body excerpt used for display and hydration.
    content_snippet,
    -- Permalink of the row.
    permalink,
    -- Project-relative path of the owning file.
    file_path UNINDEXED,
    -- `entity`, `observation`, or `relation`.
    type UNINDEXED,
    -- Owning project.
    project_id UNINDEXED,
    -- Relation source entity id (relation rows).
    from_id UNINDEXED,
    -- Relation target entity id; NULL when the target did not resolve.
    to_id UNINDEXED,
    -- Relation label (relation rows).
    relation_type UNINDEXED,
    -- Owning entity id.
    entity_id UNINDEXED,
    -- Observation category (observation rows).
    category UNINDEXED,
    -- JSON metadata copied from the owning entity.
    metadata UNINDEXED,
    -- Timestamps of the owning entity.
    created_at UNINDEXED,
    updated_at UNINDEXED,
    tokenize='unicode61 tokenchars 0x2F',
    prefix='1,2,3,4'
);

-- Chunk manifest, mirroring the reference's regular SQLite table. The vectors
-- themselves live in the `vec0` virtual table below, keyed by this rowid.
CREATE TABLE IF NOT EXISTS search_vector_chunks (
    -- Manifest row id; also the `rowid` of the matching vector in `vec0`.
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Owning entity id.
    entity_id          INTEGER NOT NULL,
    -- Owning project.
    project_id         INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    -- Content-addressed key (`type:source_hash:index`), so an edit keeps the vectors of
    -- chunks it did not touch (0.24.0 #1691).
    chunk_key          TEXT NOT NULL,
    -- The search row the chunk was cut from, as `type:id`. Kept beside the vector because
    -- the chunk key is content-addressed and cannot name a row id (0.24.0 #1691).
    row_key            TEXT NOT NULL DEFAULT '',
    -- Text that was embedded.
    chunk_text         TEXT NOT NULL,
    -- SHA-256 of `chunk_text`; an unchanged hash reuses the stored vector.
    source_hash        TEXT NOT NULL,
    -- Fingerprint of the owning entity's complete chunk set, used to detect stale vectors.
    entity_fingerprint TEXT NOT NULL,
    -- Embedding model that produced the vector.
    embedding_model    TEXT NOT NULL,
    -- Vector backend marker (`sqlite-vec`; legacy rows may say `blob`).
    vector_index       TEXT NOT NULL,
    -- `pending` until the vector is written, `ready` once it is.
    embedding_status   TEXT NOT NULL CHECK (embedding_status IN ('pending', 'ready')),
    -- When this manifest row (and its vector) was last written.
    updated_at         TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS idx_search_vector_chunks_project_entity
    ON search_vector_chunks (project_id, entity_id);
CREATE UNIQUE INDEX IF NOT EXISTS uix_search_vector_chunks_entity_key
    ON search_vector_chunks (project_id, row_key, chunk_key);

-- Vectors keyed by the `search_vector_chunks` row id.
CREATE VIRTUAL TABLE IF NOT EXISTS search_vector_embeddings USING vec0(
    -- `project_id:embedding_model`, so KNN is partitioned per project and model. A
    -- global KNN window would let another project's (or an older model's) vectors fill
    -- the k nearest chunks and starve this project's results.
    scope text partition key,
    -- L2-normalized 384-dimension vector of the chunk text.
    embedding float[384],
    -- Hash of the embedded text (matches `search_vector_chunks.source_hash`).
    +source_hash text
);
"#;

/// Create tables if needed and record the schema version.
pub fn migrate(conn: &Connection) -> Result<()> {
    register_sqlite_vec();
    let has_metadata = table_exists(conn, "index_metadata")?;
    if !has_metadata {
        conn.execute_batch(DDL)?;
    }
    let version = if has_metadata {
        conn.query_row(
            "SELECT value FROM index_metadata WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0)
    } else {
        0
    };
    if version > 0 && version < 2 {
        upgrade_from_v1(conn)?;
    }
    if has_metadata {
        conn.execute_batch(DDL)?;
    }
    upgrade_vector_storage(conn)?;
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [SCHEMA_VERSION.to_string()],
    )?;
    Ok(())
}

/// Upgrade the vector table to the scoped `vec0` shape.
///
/// Pre-v3 indexes stored vectors as BLOBs; v3/v4 share the `vec0` table but v4 adds the
/// `scope` partition key. Existing vectors are copied byte-for-byte: sqlite-vec accepts
/// the same little-endian `f32` encoding, so upgrading does not force a re-embedding.
fn upgrade_vector_storage(conn: &Connection) -> Result<()> {
    let sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master
              WHERE type = 'table' AND name = 'search_vector_embeddings'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(sql) = sql else {
        return Ok(());
    };
    if sql.contains("USING vec0") && sql.contains("partition key") {
        return Ok(());
    }
    let was_blob = !sql.contains("USING vec0");
    let mut rows: Vec<(i64, Vec<u8>, String, i64, String)> = Vec::new();
    {
        let mut statement = conn.prepare(
            "SELECT e.rowid, e.embedding, e.source_hash, c.project_id, c.embedding_model
               FROM search_vector_embeddings e
               JOIN search_vector_chunks c ON c.id = e.rowid",
        )?;
        let mapped = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        for row in mapped {
            rows.push(row?);
        }
    }
    conn.execute_batch(
        "DROP TABLE search_vector_embeddings;
         CREATE VIRTUAL TABLE search_vector_embeddings USING vec0(
             scope text partition key,
             embedding float[384],
             +source_hash text
         );",
    )?;
    let mut insert = conn.prepare(
        "INSERT INTO search_vector_embeddings (rowid, scope, embedding, source_hash)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (rowid, embedding, source_hash, project_id, model) in rows {
        insert.execute(rusqlite::params![
            rowid,
            vector_scope(project_id, &model),
            embedding,
            source_hash
        ])?;
    }
    if was_blob
        && let Err(error) = conn.execute(
            "UPDATE search_vector_chunks
                SET vector_index = 'sqlite-vec'
              WHERE vector_index = 'blob'",
            [],
        )
    {
        return Err(Error::Sqlite(error));
    }
    Ok(())
}

/// Partition key for one project's vectors under one embedding model.
#[must_use]
pub fn vector_scope(project_id: i64, model: &str) -> String {
    format!("{project_id}\u{1f}{model}")
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = statement.query_map([], |row| row.get::<_, String>(1))?;
    for name in columns {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let mut statement =
        conn.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?;
    Ok(statement.exists([table])?)
}

/// Bring a 0.23 index up to the 0.24 shape before the current DDL runs.
///
/// The FTS rows and the relation constraints cannot be changed in place. The FTS
/// table is derived, so the upgrade drops its rows and the next reindex rebuilds
/// them with the new `cjk_grams` column. Relation rows are copied so `#1344`'s
/// `ON DELETE SET NULL` applies to an existing index too.
fn upgrade_from_v1(conn: &Connection) -> Result<()> {
    if !has_column(conn, "entity", "format")? {
        conn.execute("ALTER TABLE entity ADD COLUMN format TEXT", [])?;
    }
    if !has_column(conn, "observation", "time_kind")? {
        conn.execute("ALTER TABLE observation ADD COLUMN time_kind TEXT", [])?;
    }
    if !has_column(conn, "observation", "valid_start")? {
        conn.execute("ALTER TABLE observation ADD COLUMN valid_start TEXT", [])?;
    }
    if !has_column(conn, "observation", "valid_end")? {
        conn.execute("ALTER TABLE observation ADD COLUMN valid_end TEXT", [])?;
    }
    if !has_column(conn, "search_vector_chunks", "row_key")? {
        conn.execute(
            "ALTER TABLE search_vector_chunks ADD COLUMN row_key TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    conn.execute_batch(
        "
         -- Legacy keys are `type:id:index`, so `type:id` is recovered exactly: the first
         -- colon ends the type, and the second ends the id.
         UPDATE search_vector_chunks
            SET row_key = substr(
                    chunk_key,
                    1,
                    instr(chunk_key, ':')
                      + instr(substr(chunk_key, instr(chunk_key, ':') + 1), ':')
                      - 1)
          WHERE row_key = '' AND instr(chunk_key, ':') > 0;
         DROP TABLE IF EXISTS search_index;
         ALTER TABLE relation RENAME TO relation_v1;
         CREATE TABLE relation (
             id            INTEGER PRIMARY KEY,
             project_id    INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
             from_id       INTEGER NOT NULL REFERENCES entity(id) ON DELETE CASCADE,
             to_id         INTEGER REFERENCES entity(id) ON DELETE SET NULL,
             to_name       TEXT NOT NULL,
             relation_type TEXT NOT NULL,
             context       TEXT,
             UNIQUE (from_id, to_name, relation_type)
         );
         INSERT INTO relation
             (id, project_id, from_id, to_id, to_name, relation_type, context)
         SELECT id, project_id, from_id, to_id, to_name, relation_type, context
           FROM relation_v1;
         DROP TABLE relation_v1;
         DROP INDEX IF EXISTS uix_search_vector_chunks_entity_key;
         CREATE UNIQUE INDEX uix_search_vector_chunks_entity_key
             ON search_vector_chunks (project_id, row_key, chunk_key);
        ",
    )?;
    Ok(())
}

/// Read a metadata value, if present.
pub fn metadata(conn: &Connection, key: &str) -> Result<Option<String>> {
    let mut statement = conn.prepare("SELECT value FROM index_metadata WHERE key = ?1")?;
    let mut rows = statement.query([key])?;
    Ok(rows.next()?.map(|row| row.get(0)).transpose()?)
}

/// Whether this SQLite build exposes FTS5.
pub fn has_fts5(conn: &Connection) -> bool {
    conn.prepare("SELECT count(*) FROM search_index").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vector table as it looked before #1691: no `row_key`, and a chunk key that names
    /// the row as `type:id:index`.
    const LEGACY_DDL: &str = "
        CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO index_metadata (key, value) VALUES ('schema_version', '1');
        CREATE TABLE project (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            external_id TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL UNIQUE,
            permalink TEXT NOT NULL UNIQUE,
            path TEXT NOT NULL
        );
        CREATE TABLE entity (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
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
        CREATE TABLE observation (
            id INTEGER PRIMARY KEY,
            project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
            entity_id INTEGER NOT NULL REFERENCES entity(id) ON DELETE CASCADE,
            category TEXT NOT NULL DEFAULT 'note',
            content TEXT NOT NULL,
            context TEXT,
            tags TEXT NOT NULL DEFAULT '[]'
        );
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
        CREATE VIRTUAL TABLE search_index USING fts5(
            id UNINDEXED, title, content_stems, content_snippet, permalink,
            file_path UNINDEXED, type UNINDEXED, project_id UNINDEXED,
            from_id, to_id, relation_type, entity_id, category, metadata,
            created_at, updated_at,
            tokenize='unicode61 tokenchars 0x2F',
            prefix='1,2,3,4'
        );
        CREATE TABLE search_vector_chunks (
            id                 INTEGER PRIMARY KEY AUTOINCREMENT,
            entity_id          INTEGER NOT NULL,
            project_id         INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
            chunk_key          TEXT NOT NULL,
            chunk_text         TEXT NOT NULL,
            source_hash        TEXT NOT NULL,
            entity_fingerprint TEXT NOT NULL,
            embedding_model    TEXT NOT NULL,
            vector_index       TEXT NOT NULL,
            embedding_status   TEXT NOT NULL CHECK (embedding_status IN ('pending', 'ready')),
            updated_at         TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE UNIQUE INDEX uix_search_vector_chunks_entity_key
            ON search_vector_chunks (project_id, entity_id, chunk_key);
        CREATE TABLE search_vector_embeddings (
            rowid       INTEGER PRIMARY KEY REFERENCES search_vector_chunks(id) ON DELETE CASCADE,
            embedding   BLOB NOT NULL,
            source_hash TEXT NOT NULL
        );
    ";

    fn legacy_connection() -> rusqlite::Connection {
        register_sqlite_vec();
        let conn = rusqlite::Connection::open_in_memory().expect("open");
        conn.execute_batch(LEGACY_DDL).expect("legacy ddl");
        conn.execute_batch(
            "INSERT INTO project (id, external_id, name, permalink, path)
                 VALUES (1, 'oracle:1', 'oracle', 'oracle', '/tmp/vault');
             INSERT INTO entity
                 (id, external_id, project_id, title, note_type, content_type,
                  file_path, created_at, updated_at)
                 VALUES (1, 'oracle:2', 1, 'Note', 'note', 'text/markdown',
                         'note.md', '2026-01-01', '2026-01-01');
             INSERT INTO observation (id, project_id, entity_id, content, tags)
                 VALUES (1, 1, 1, 'fact', '[]');
             INSERT INTO relation
                 (id, project_id, from_id, to_id, to_name, relation_type)
                 VALUES (1, 1, 1, 1, 'Note', 'links_to');
             INSERT INTO search_vector_chunks
                 (entity_id, project_id, chunk_key, chunk_text, source_hash,
                  entity_fingerprint, embedding_model, vector_index, embedding_status)
             VALUES (1, 1, 'entity:7:0', 'text', 'hash', 'fp', 'model', 'idx', 'ready'),
                    (2, 1, 'observation:42:1', 'text', 'hash', 'fp', 'model', 'idx', 'ready'),
                    (3, 1, 'relation:12:0', 'text', 'hash', 'fp', 'model', 'idx', 'ready');",
        )
        .expect("legacy rows");
        conn
    }

    #[test]
    fn an_upgrade_backfills_the_row_key_from_a_legacy_chunk_key() {
        // Upstream 0.24.0 (#1691) moved the row out of the chunk key. A database written
        // before that still carries the row in the key, so the upgrade recovers it exactly
        // and nothing has to be re-embedded.
        let conn = legacy_connection();
        migrate(&conn).expect("migrate");
        let mut statement = conn
            .prepare("SELECT chunk_key, row_key FROM search_vector_chunks ORDER BY entity_id")
            .expect("prepare");
        let rows: Vec<(String, String)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        assert_eq!(
            rows,
            vec![
                ("entity:7:0".to_owned(), "entity:7".to_owned()),
                ("observation:42:1".to_owned(), "observation:42".to_owned()),
                ("relation:12:0".to_owned(), "relation:12".to_owned()),
            ]
        );
    }

    #[test]
    fn a_second_migration_is_a_no_op() {
        // Every store open runs `migrate`, so the upgrade has to be idempotent: adding the
        // column twice would be an error, and re-backfilling would rewrite nothing.
        let conn = legacy_connection();
        migrate(&conn).expect("first");
        let after_first: Vec<(String, String)> = conn
            .prepare("SELECT chunk_key, row_key FROM search_vector_chunks ORDER BY entity_id")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        migrate(&conn).expect("second");
        let after_second: Vec<(String, String)> = conn
            .prepare("SELECT chunk_key, row_key FROM search_vector_chunks ORDER BY entity_id")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        assert_eq!(after_first, after_second);
    }

    #[test]
    fn a_fresh_database_gets_the_column_without_a_backfill() {
        register_sqlite_vec();
        let conn = rusqlite::Connection::open_in_memory().expect("open");
        migrate(&conn).expect("migrate");
        let vector_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master
                  WHERE type = 'table' AND name = 'search_vector_embeddings'",
                [],
                |row| row.get(0),
            )
            .expect("vec table");
        assert!(vector_sql.contains("USING vec0"), "{vector_sql}");
        assert!(vector_sql.contains("float[384]"), "{vector_sql}");
        let mut statement = conn
            .prepare("PRAGMA table_info(search_vector_chunks)")
            .expect("prepare");
        let columns: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        assert!(
            columns.iter().any(|column| column == "row_key"),
            "{columns:?}"
        );
        let version = metadata(&conn, "schema_version")
            .expect("metadata")
            .expect("present");
        assert_eq!(version, SCHEMA_VERSION.to_string());
    }
}
