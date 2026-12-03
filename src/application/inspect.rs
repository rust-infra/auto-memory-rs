//! Retrieval projection inspection (`inspect chunks`).
//!
//! The reference exposes a note-level view of the FTS rows and their stored vector
//! chunks. This port keeps the same response field names for the parts it can
//! derive locally: identity, readiness, row decomposition, chunk previews and
//! detached rows whose owning search row disappeared.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::error::Result;
use crate::storage::{EntityRow, InspectChunkRow, InspectSearchMeta, Store};

/// Mutually exclusive stored-chunk readiness counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ChunkReadiness {
    /// Stored chunks.
    pub total: usize,
    /// Ready chunks.
    pub ready: usize,
    /// Pending chunks.
    pub pending: usize,
    /// Stale chunks.
    pub stale: usize,
    /// Chunks whose owning search row is gone.
    pub orphaned: usize,
    /// Current chunks with no manifest row.
    pub missing: usize,
}

/// One chunk in the inspection response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectChunk {
    /// Content-addressed key.
    pub chunk_key: String,
    /// Position within the search row.
    pub ordinal: usize,
    /// Chunk text.
    pub text: String,
    /// Hash of the chunk text.
    pub source_hash: String,
    /// Embedding model.
    pub embedding_model: String,
    /// Vector backend marker.
    pub vector_index: String,
    /// `ready`, `pending`, or `orphaned`.
    pub status: String,
    /// Storage timestamp.
    pub updated_at: String,
}

/// One search row and its chunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectRow {
    /// `entity`, `observation`, or `relation`.
    #[serde(rename = "type")]
    pub item_type: String,
    /// Row id.
    pub id: i64,
    /// Display title.
    pub title: Option<String>,
    /// Observation category.
    pub category: Option<String>,
    /// Relation label.
    pub relation_type: Option<String>,
    /// Indexed preview.
    pub content_preview: Option<String>,
    /// Chunks whose row key names this row.
    pub chunks: Vec<InspectChunk>,
}

/// Chunks whose owning search row no longer exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetachedRow {
    /// Row type parsed from the key.
    #[serde(rename = "type")]
    pub item_type: String,
    /// Row id parsed from the key.
    pub id: i64,
    /// Always true.
    pub source_row_gone: bool,
    /// Chunks under that key.
    pub chunks: Vec<InspectChunk>,
}

/// The note-level inspection response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChunkInspection {
    /// Internal entity id.
    pub entity_id: i64,
    /// Stable external id.
    pub external_id: String,
    /// Permalink, when indexed.
    pub permalink: Option<String>,
    /// Project-relative path.
    pub file_path: String,
    /// Display title.
    pub title: String,
    /// Indexed checksum.
    pub entity_checksum: Option<String>,
    /// Embedding model on the stored chunks.
    pub configured_embedding_model: String,
    /// Vector backend on the stored chunks.
    pub configured_vector_index: String,
    /// Readiness counts.
    pub readiness: ChunkReadiness,
    /// Fingerprint recorded on the chunks.
    pub entity_fingerprint_indexed: Option<String>,
    /// Current fingerprint (the stored one; this port does not re-chunk to compare).
    pub entity_fingerprint_current: String,
    /// Whether chunks are pending or detached.
    pub stale: bool,
    /// `fresh`, `not_indexed`, or `unknown`.
    pub freshness: String,
    /// Evidence for a non-fresh state; null in this local view.
    pub freshness_detail: Option<serde_json::Value>,
    /// Search rows with their chunks.
    pub rows: Vec<InspectRow>,
    /// Stored chunks whose source row is gone.
    pub detached: Vec<DetachedRow>,
}

/// Build the inspection for one entity.
pub async fn inspect_chunks(
    store: &Store,
    project_id: i64,
    entity: &EntityRow,
) -> Result<ChunkInspection> {
    let metas = store.inspect_search_rows(project_id, entity.id).await?;
    let chunks = store.inspect_vector_chunks(project_id, entity.id).await?;
    Ok(build(entity, metas, chunks))
}

fn build(
    entity: &EntityRow,
    metas: Vec<InspectSearchMeta>,
    chunks: Vec<InspectChunkRow>,
) -> ChunkInspection {
    let mut rows: Vec<InspectRow> = metas
        .iter()
        .map(|meta| InspectRow {
            item_type: meta.item_type.clone(),
            id: meta.id,
            title: meta.title.clone(),
            category: meta.category.clone(),
            relation_type: meta.relation_type.clone(),
            content_preview: meta.content_preview.clone(),
            chunks: Vec::new(),
        })
        .collect();
    let index: BTreeMap<String, usize> = metas
        .iter()
        .enumerate()
        .map(|(position, meta)| (format!("{}:{}", meta.item_type, meta.id), position))
        .collect();

    let mut detached: BTreeMap<(String, i64), Vec<InspectChunk>> = BTreeMap::new();
    let mut readiness = ChunkReadiness::default();
    let mut fingerprint = None;
    let mut model = String::new();
    let mut vector_index = String::new();
    for (position, chunk) in chunks.into_iter().enumerate() {
        readiness.total += 1;
        if fingerprint.is_none() {
            fingerprint = Some(chunk.entity_fingerprint.clone());
        }
        if model.is_empty() {
            model = chunk.embedding_model.clone();
        }
        if vector_index.is_empty() {
            vector_index = chunk.vector_index.clone();
        }
        let Some(row_position) = index.get(&chunk.row_key).copied() else {
            readiness.orphaned += 1;
            let (item_type, id) = split_row_key(&chunk.row_key);
            detached
                .entry((item_type, id))
                .or_default()
                .push(inspect_chunk(chunk, position, "orphaned"));
            continue;
        };
        let status = if chunk.status == "ready" {
            readiness.ready += 1;
            "ready"
        } else {
            readiness.pending += 1;
            "pending"
        };
        let ordinal = rows[row_position].chunks.len();
        rows[row_position]
            .chunks
            .push(inspect_chunk(chunk, ordinal, status));
    }

    let stale = readiness.pending > 0 || readiness.orphaned > 0;
    let freshness = if readiness.total == 0 {
        "not_indexed"
    } else if stale {
        "unknown"
    } else {
        "fresh"
    };
    let current = fingerprint.clone().unwrap_or_default();
    ChunkInspection {
        entity_id: entity.id,
        external_id: entity.external_id.clone(),
        permalink: entity.permalink.clone(),
        file_path: entity.file_path.clone(),
        title: entity.title.clone(),
        entity_checksum: entity.checksum.clone(),
        configured_embedding_model: model,
        configured_vector_index: vector_index,
        readiness,
        entity_fingerprint_indexed: fingerprint,
        entity_fingerprint_current: current,
        stale,
        freshness: freshness.to_owned(),
        freshness_detail: None,
        rows,
        detached: detached
            .into_iter()
            .map(|((item_type, id), chunks)| DetachedRow {
                item_type,
                id,
                source_row_gone: true,
                chunks,
            })
            .collect(),
    }
}

fn inspect_chunk(row: InspectChunkRow, ordinal: usize, status: &str) -> InspectChunk {
    InspectChunk {
        chunk_key: row.chunk_key,
        ordinal,
        text: row.text,
        source_hash: row.source_hash,
        embedding_model: row.embedding_model,
        vector_index: row.vector_index,
        status: status.to_owned(),
        updated_at: row.updated_at,
    }
}

fn split_row_key(key: &str) -> (String, i64) {
    key.split_once(':').map_or_else(
        || ("unknown".to_owned(), 0),
        |(item_type, id)| (item_type.to_owned(), id.parse().unwrap_or(0)),
    )
}

/// Render the inspection as an undecorated terminal report.
pub fn render_chunks_text(inspection: &ChunkInspection) -> String {
    let mut lines = vec![
        format!("Retrieval chunks: {}", inspection.title),
        format!("Path: {}", inspection.file_path),
        format!(
            "Permalink: {}",
            inspection.permalink.as_deref().unwrap_or("-")
        ),
        format!(
            "Entity: {} ({})",
            inspection.entity_id, inspection.external_id
        ),
        format!(
            "Engine: {} · {}",
            inspection.configured_vector_index, inspection.configured_embedding_model
        ),
        format!(
            "Readiness: {} ready, {} pending, {} stale, {} orphaned, {} missing ({} total)",
            inspection.readiness.ready,
            inspection.readiness.pending,
            inspection.readiness.stale,
            inspection.readiness.orphaned,
            inspection.readiness.missing,
            inspection.readiness.total
        ),
        format!("Freshness: {}", inspection.freshness),
    ];
    for row in &inspection.rows {
        lines.push(String::new());
        lines.push(format!(
            "{}:{} — {}",
            row.item_type,
            row.id,
            row.title.as_deref().unwrap_or("")
        ));
        for chunk in &row.chunks {
            lines.push(format!(
                "  {:<3} {:<8} {:>5} chars  {}",
                chunk.ordinal,
                chunk.status,
                chunk.text.chars().count(),
                preview(&chunk.text)
            ));
        }
    }
    for row in &inspection.detached {
        lines.push(String::new());
        lines.push(format!("{}:{} — source row gone", row.item_type, row.id));
        for chunk in &row.chunks {
            lines.push(format!(
                "  {:<3} {:<8} {:>5} chars  {}",
                chunk.ordinal,
                chunk.status,
                chunk.text.chars().count(),
                preview(&chunk.text)
            ));
        }
    }
    lines.join("\n")
}

fn preview(text: &str) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= 120 {
        compact
    } else {
        format!("{}...", compact.chars().take(117).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::records::{EntityRow, InspectChunkRow, InspectSearchMeta};

    fn entity() -> EntityRow {
        EntityRow {
            id: 1,
            external_id: "ext-1".to_owned(),
            title: "A".to_owned(),
            note_type: "note".to_owned(),
            permalink: Some("oracle/a".to_owned()),
            file_path: "a.md".to_owned(),
            checksum: Some("sum".to_owned()),
            metadata: serde_json::Map::new(),
        }
    }

    #[test]
    fn chunks_attach_to_rows_and_detached_keys_are_reported() {
        let metas = vec![InspectSearchMeta {
            item_type: "entity".to_owned(),
            id: 1,
            title: Some("A".to_owned()),
            category: None,
            relation_type: None,
            content_preview: None,
        }];
        let chunk = |key: &str, row_key: &str, status: &str| InspectChunkRow {
            chunk_key: key.to_owned(),
            row_key: row_key.to_owned(),
            text: "hello".to_owned(),
            source_hash: "hash".to_owned(),
            embedding_model: "model".to_owned(),
            vector_index: "sqlite-vec".to_owned(),
            entity_fingerprint: "fp".to_owned(),
            status: status.to_owned(),
            updated_at: "now".to_owned(),
        };
        let inspection = build(
            &entity(),
            metas,
            vec![
                chunk("a", "entity:1", "ready"),
                chunk("b", "observation:9", "ready"),
            ],
        );
        assert_eq!(inspection.rows[0].chunks.len(), 1);
        assert_eq!(inspection.detached.len(), 1);
        assert_eq!(inspection.readiness.total, 2);
        assert_eq!(inspection.readiness.orphaned, 1);
        assert!(inspection.stale);
        assert!(render_chunks_text(&inspection).contains("source row gone"));
    }
}
