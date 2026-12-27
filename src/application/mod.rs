//! Application services shared by the CLI and MCP adapters.

pub mod activity;
pub mod context;
pub mod directory;
pub mod document_enrichment;
pub mod format;
pub mod imports;
pub mod ingest;
pub mod inspect;
pub mod lines;
pub mod manual;
pub mod note;
pub mod okf;
pub mod posix;
pub mod posix_ref;
pub mod schema;
pub mod schema_text;
pub mod schema_tools;
pub mod search;
pub mod search_text;
pub mod wiki;

pub use activity::{
    ActivityContext, ActivityOptions, ActivityResult, recent_context, recent_rows,
    render_activity_text,
};
pub use context::{
    ContextOptions, ContextResult, EntitySummary, GraphContext, MemoryMetadata, ObservationSummary,
    RelationSummary, build_context,
};
pub use directory::{
    DEFAULT_DIRECTORY_PAGE_SIZE, DirectoryListResponse, DirectoryNode, DirectoryOptions,
    DirectorySortOrder, MAX_DIRECTORY_PAGE_SIZE, list_directory, render_directory_text,
};
pub use lines::{DEFAULT_LINE_WINDOW, LineRange, read_lines, render_line_range};
pub use posix::{
    CatOptions, CatResult, FindHit, GrepMatch, ListEntry, MetadataPredicate, MountPoint,
    PredicateOp, ResolvedPath, cat, find, grep, ls, mounts, render_cat, render_find, render_grep,
    resolve_path, tail,
};
pub use posix_ref::{
    LiteralLineScan, MatchWindow, parse_metadata_fields, parse_metadata_predicates,
    project_metadata_fields, qualify_listing_paths, qualify_search_paths, requalified_path,
    scan_literal_lines,
};
pub use schema::{SchemaService, entity_frontmatter};
pub use schema_text::{
    format_drift_report, format_inference_report, format_validation_report, no_notes_guidance,
    no_schema_guidance, no_schemas_defined_guidance,
};
pub use search::{
    RerankOptions, Retrieval, SearchRequest, SemanticMode, SemanticRequest, search_project,
};
