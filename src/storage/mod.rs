//! Rebuildable SQLite index.
//!
//! Markdown stays the source of truth; everything in this module can be dropped
//! and recreated from the vault. Table/column names mirror Basic Memory 0.23.2.

pub mod records;
pub mod schema;
pub mod store;

pub use records::{
    Counts, DirectoryEntityRow, EntityRow, InspectChunkRow, InspectSearchMeta, MetadataRow,
    ObservationRow, ProjectRow, ProjectStats, RelatedRow, RelationRow, SearchRowView,
    VectorChunkRow, VectorMatchRow, VectorRow,
};
pub use schema::SCHEMA_VERSION;
pub use store::{Store, VECTOR_INDEX_NAME, checksum_bytes, deterministic_uuid};
