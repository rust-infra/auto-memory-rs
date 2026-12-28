//! `auto-memory` command-line entry point.
//!
//! Phase 6 surface:
//! - `parse <path>` — serialize the parse layer (compared with the reference parser).
//! - `reindex --vault <dir> --index <db> [--project <name>] [--full]` — rebuild or
//!   reconcile the derived index.
//! - `status --index <db> --project <permalink>` — print index counts.
//! - `context <memory://url>` — build graph context (JSON, or the reference's
//!   undecorated `--plain` outline).

use std::future::Future;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

use auto_memory::adapters::mcp::http::{
    AuthToken, DEFAULT_HTTP_HOST, DEFAULT_HTTP_PATH, DEFAULT_HTTP_PORT, HostAllowlist, HttpServer,
    TlsConfig, bind, serve_on_guarded_tls, serve_sse_on_guarded_tls,
};
use auto_memory::adapters::mcp::{McpServer, ensure_project};
use auto_memory::application::activity::{
    ActivityOptions, recent_context, recent_rows, render_activity_text,
};
use auto_memory::application::context::{ContextOptions, build_context, render_plain};
use auto_memory::application::schema::SchemaService;
use auto_memory::application::schema_tools;
use auto_memory::application::search::{
    RerankOptions, Retrieval, SearchRequest, SemanticMode, SemanticRequest, search_project,
};
use auto_memory::config::{
    UserConfig, load_user_config, resolve_index, resolve_project, set_default_project,
};
use auto_memory::domain::permalink::generate_permalink;
use auto_memory::domain::search::SearchItemType;
use auto_memory::domain::timeframe;
use auto_memory::hooks::{
    Harness, HookEvent, build_session_brief, capture, checkpoint_note, checkpoint_prompt,
    install as hook_install, load_harness_settings, mapping_dir, normalize,
};
use auto_memory::indexing::{
    DEFAULT_WATCH_WINDOW, IndexOptions, IndexService, RebuildOptions, VaultWatcher, rebuild_vault,
    watch_once, watch_vault,
};
use auto_memory::runtime::{
    DEFAULT_RERANKER_CANDIDATES, DEFAULT_RERANKER_MAX_DOCUMENT_CHARS, MODEL_CACHE_ENV,
    OnnxEmbeddingProvider, OnnxRerankProvider, REFERENCE_MODEL_REPO, RerankProvider,
    default_model_cache, model_cache_search_paths, onnx_runtime_search_paths, reference_model_dir,
    resolve_onnx_runtime,
};
use auto_memory::search::embedding::{EmbeddingProvider, FixtureEmbeddingProvider};
use auto_memory::search::rerank::FixtureRerankProvider;
use auto_memory::search::text::TextSearchOptions;
use auto_memory::search::vector::{VectorSearchOptions, search_hybrid, search_vector};
use auto_memory::storage::{Counts, Store};
use tracing_subscriber::EnvFilter;

mod cloud_cli;

// One subcommand per verb. `clap` owns parsing, required arguments, `--help`, and the
// exit-2 usage error; the dispatched functions receive typed values instead of the
// untyped `--key value` bag this binary used to carry.
#[derive(Parser)]
#[command(
    name = "auto-memory",
    version,
    about = "Local-first Rust knowledge base with markdown notes, a derived SQLite index, and an MCP server"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// Every verb this binary implements.
#[derive(Subcommand)]
enum Command {
    /// Serialize the parse layer for one markdown file.
    Parse {
        /// Markdown file to parse.
        path: PathBuf,
    },
    /// Rebuild or reconcile the derived index.
    Reindex(ReindexArgs),
    /// Keep the markdown index in sync with the vault.
    Watch(WatchArgs),
    /// Serve the MCP tools on stdio or Streamable HTTP.
    Mcp(McpArgs),
    /// Print index counts for one project.
    Status(StatusArgs),
    /// Report what is usable on this machine.
    Doctor(DoctorArgs),
    /// Register, list, or remove vaults.
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Resolve a `memory://` URL and print its graph context.
    Context(ContextArgs),
    /// Validate, infer, or diff note schemas.
    #[command(subcommand)]
    Schema(SchemaCommand),
    /// Harness lifecycle hook entry point.
    Hook(HookArgs),
    /// Search the index (text, `--vector`, or `--hybrid`).
    Search(SearchArgs),
    /// Print a note, one section of it, or a line range.
    Cat(CatArgs),
    /// Find lines matching a pattern across notes.
    Grep(GrepArgs),
    /// List a directory; `/` lists the project mount points.
    Ls(LsArgs),
    /// Find notes by metadata predicates.
    Find(FindArgs),
    /// Print the last lines of recently updated notes.
    Tail(TailArgs),
    /// Show recently updated notes and their graph context.
    Recent(RecentArgs),
    /// Show entities that have no relations.
    Orphans(OrphansArgs),
    /// Inspect retrieval projections.
    #[command(subcommand)]
    Inspect(InspectCommand),
    /// Access the MCP tool surface from the CLI.
    #[command(subcommand)]
    Tool(ToolCommand),
    /// Print a manual page, or list the available ones.
    Man(ManArgs),
    /// Import a document as a searchable sidecar note.
    #[command(subcommand)]
    Import(ImportCommand),
    /// Generate or check the Wiki navigation pages.
    #[command(subcommand)]
    Wiki(WikiCommand),
    /// Export or check an OKF v0.2 bundle.
    #[command(subcommand)]
    Okf(OkfCommand),
    /// Remove index entries for files the ignore rules now exclude.
    Prune(PruneArgs),
    /// Format markdown, JSON, and canvas files with the configured formatter.
    Format(FormatArgs),
    /// Drop all derived index rows, keeping project registrations.
    Reset(ResetArgs),
    /// Read or write the user configuration file.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Access Basic Memory Cloud (workspaces, sync, snapshot, share, upload).
    #[command(subcommand)]
    Cloud(cloud_cli::CloudCommand),
    /// Workspace verbs live under `cloud workspace`.
    Workspace(cloud_cli::WorkspaceStubArgs),
}

/// `auto-memory prune`.
#[derive(Args)]
struct PruneArgs {
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project name (defaults to `default_project`, else the single registered one).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// List what would be removed without removing it.
    #[arg(long)]
    dry_run: bool,
    /// Skip the confirmation prompt.
    #[arg(long)]
    yes: bool,
}

/// `auto-memory format [path] [--project NAME] [--command CMD]`.
#[derive(Args)]
struct FormatArgs {
    /// File or directory to format; defaults to the whole project.
    #[arg(value_name = "PATH")]
    path: Option<PathBuf>,
    /// Project to format when no path is given.
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Index database used to resolve the project.
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Formatter command; `{file}` is replaced with the path.
    #[arg(long, value_name = "CMD")]
    command: Option<String>,
    /// List the files without running the formatter.
    #[arg(long)]
    dry_run: bool,
}

/// `auto-memory reset [--reindex] [--yes]`.
#[derive(Args)]
struct ResetArgs {
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Rebuild every project from its vault after clearing.
    #[arg(long)]
    reindex: bool,
    /// Skip the confirmation prompt.
    #[arg(long)]
    yes: bool,
}

/// `auto-memory okf <export|check>`.
#[derive(Subcommand)]
enum OkfCommand {
    /// Write a static OKF bundle from a project.
    Export(OkfExportArgs),
    /// Validate an OKF bundle.
    Check(OkfCheckArgs),
}

/// `auto-memory okf export <destination>`.
#[derive(Args)]
struct OkfExportArgs {
    /// Directory to write the bundle to.
    destination: PathBuf,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project name (defaults to `default_project`, else the single registered one).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Overwrite an existing bundle.
    #[arg(long)]
    replace: bool,
    /// Report as JSON.
    #[arg(long)]
    json: bool,
}

/// `auto-memory okf check <bundle>`.
#[derive(Args)]
struct OkfCheckArgs {
    /// Bundle directory to validate.
    bundle: PathBuf,
    /// Report as JSON.
    #[arg(long)]
    json: bool,
}

/// `auto-memory wiki <status|validate|rebuild|init|update>`.
#[derive(Subcommand)]
enum WikiCommand {
    /// Report what the projection would do, without writing.
    Status(WikiArgs),
    /// Check the projected pages for conflicts.
    Validate(WikiArgs),
    /// Write the projected `index.md` and `log.md` pages.
    Rebuild(WikiArgs),
    /// Alias for `rebuild`.
    Init(WikiArgs),
    /// Alias for `rebuild`.
    Update(WikiArgs),
}

/// Flags shared by the wiki verbs.
#[derive(Args)]
struct WikiArgs {
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project name (defaults to `default_project`, else the single registered one).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Run against every registered project (mutually exclusive with `--project`).
    #[arg(long)]
    all: bool,
    /// Preview generated writes without touching the vault.
    #[arg(long)]
    dry_run: bool,
    /// Report as JSON.
    #[arg(long)]
    json: bool,
}

/// `auto-memory import <document>`.
#[derive(Subcommand)]
enum ImportCommand {
    /// Extract a document's text into a sidecar note beside it.
    Document(ImportDocumentArgs),
    /// Attach structured observations and PDF page citations to a raw sidecar.
    DocumentEnrich(ImportDocumentEnrichArgs),
    /// Import a ChatGPT conversations.json export.
    Chatgpt(ImportChatgptArgs),
    /// Import a line-delimited memory.json entity/relation log.
    MemoryJson(ImportMemoryJsonArgs),
    /// Import a Claude.ai conversations.json export.
    #[command(subcommand)]
    Claude(ClaudeImportCommand),
}

/// `auto-memory import claude <conversations|projects>`.
#[derive(Subcommand)]
enum ClaudeImportCommand {
    /// Import Claude.ai conversations.
    Conversations(ImportClaudeArgs),
    /// Import Claude.ai projects and their documents.
    Projects(ImportClaudeProjectsArgs),
}

/// `auto-memory import document <path>`.
#[derive(Args)]
struct ImportDocumentArgs {
    /// Document to import, relative to the project root.
    path: PathBuf,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project name (defaults to `default_project`, else the single registered one).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Report what would happen without writing anything.
    #[arg(long)]
    dry_run: bool,
    /// Replace a sidecar that a previous import wrote.
    #[arg(long)]
    replace: bool,
}

/// `auto-memory import document-enrich <sidecar> --input <json>`.
#[derive(Args)]
struct ImportDocumentEnrichArgs {
    /// Raw extracted-text sidecar, relative to the project root.
    path: PathBuf,
    /// JSON agent output with title/body/observations/relations.
    #[arg(long, value_name = "FILE")]
    input: PathBuf,
    #[command(flatten)]
    posix: PosixArgs,
    /// Report what would happen without writing anything.
    #[arg(long)]
    dry_run: bool,
    /// Mark the enriched document needs_review instead of ready.
    #[arg(long)]
    needs_review: bool,
}

/// `auto-memory import chatgpt [conversations.json] [--folder DIR]`.
#[derive(Args)]
struct ImportChatgptArgs {
    /// Path to the ChatGPT `conversations.json` export.
    #[arg(value_name = "FILE", default_value = "conversations.json")]
    conversations_json: PathBuf,
    /// Folder below the project root for the imported notes.
    #[arg(long, value_name = "DIR", default_value = "conversations")]
    folder: String,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory import memory-json [memory.json] [--destination-folder DIR]`.
#[derive(Args)]
struct ImportMemoryJsonArgs {
    /// Path to the line-delimited `memory.json` log.
    #[arg(value_name = "FILE", default_value = "memory.json")]
    json_path: PathBuf,
    /// Optional folder below the project root.
    #[arg(long = "destination-folder", value_name = "DIR", default_value = "")]
    destination_folder: String,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory import claude [conversations.json] [--folder DIR]`.
#[derive(Args)]
struct ImportClaudeArgs {
    /// Path to the Claude.ai `conversations.json` export.
    #[arg(value_name = "FILE", default_value = "conversations.json")]
    conversations_json: PathBuf,
    /// Folder below the project root for the imported notes.
    #[arg(long, value_name = "DIR", default_value = "conversations")]
    folder: String,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory import claude projects [projects.json] [--base-folder DIR]`.
#[derive(Args)]
struct ImportClaudeProjectsArgs {
    /// Path to the Claude.ai `projects.json` export.
    #[arg(value_name = "FILE", default_value = "projects.json")]
    projects_json: PathBuf,
    /// Base folder below the project root.
    #[arg(long, value_name = "DIR", default_value = "projects")]
    base_folder: String,
    #[command(flatten)]
    posix: PosixArgs,
}

/// Shared flags for the POSIX-style read verbs: which index and project to read.
#[derive(Args, Clone)]
struct PosixArgs {
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project name (defaults to `default_project`, else the single registered one).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
}

/// `auto-memory cat <path> [--section H] [--start-line N] [--end-line N]`.
#[derive(Args)]
struct CatArgs {
    /// Note path inside its project.
    path: Option<String>,
    /// Reference spelling of `path`.
    #[arg(long, value_name = "IDENTIFIER")]
    identifier: Option<String>,
    /// Read only this heading's section.
    #[arg(long, value_name = "HEADING")]
    section: Option<String>,
    /// First line to return, 1-based.
    #[arg(long, value_name = "N")]
    start_line: Option<usize>,
    /// Last line to return, inclusive.
    #[arg(long, value_name = "N")]
    end_line: Option<usize>,
    /// Stop after roughly this many characters.
    #[arg(long, value_name = "N")]
    max_chars: Option<usize>,
    /// Character budget expressed in tokens (4 characters per token).
    #[arg(long, value_name = "N")]
    max_tokens: Option<usize>,
    /// Prepend the note's frontmatter to a whole-note read (default true).
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    include_frontmatter: bool,
    /// Emit the `cat` result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory grep <pattern> [-C N] [--path PATH]`.
#[derive(Args)]
struct GrepArgs {
    /// Text to find, case-insensitively.
    pattern: String,
    /// Widen each match into a window of this many lines.
    #[arg(short = 'C', long = "context", value_name = "N", default_value_t = 0)]
    context_lines: usize,
    /// Bound the number of returned lines.
    #[arg(long, value_name = "N", default_value_t = 100)]
    max_matches: usize,
    /// Restrict the search to this path.
    #[arg(long, value_name = "PATH")]
    path: Option<String>,
    /// Search semantically (hybrid) instead of by literal line.
    #[arg(long)]
    semantic: bool,
    /// Page number for the match list.
    #[arg(long, value_name = "N", default_value_t = 1)]
    page: usize,
    /// Matches per page.
    #[arg(long, value_name = "N", default_value_t = 100)]
    page_size: usize,
    #[command(flatten)]
    embed: EmbeddingArgs,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory ls [path]`.
#[derive(Args)]
struct LsArgs {
    /// Directory to list; `/` lists the project mount points.
    #[arg(default_value = "/")]
    path: String,
    /// Recurse into subdirectories.
    #[arg(long)]
    tree: bool,
    /// Page number.
    #[arg(long, value_name = "N", default_value_t = 1)]
    page: usize,
    /// Entries per page.
    #[arg(long, value_name = "N", default_value_t = 100)]
    page_size: usize,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory find [predicate ...] [--fields a,b]`.
#[derive(Args)]
struct FindArgs {
    /// Predicates such as `status=active` or `confidence>0.6`.
    predicate: Vec<String>,
    /// Reference spelling of a predicate; repeatable.
    #[arg(long = "meta", value_name = "EXPR")]
    meta: Vec<String>,
    /// Comma-separated frontmatter fields to project.
    #[arg(long, value_name = "LIST")]
    fields: Option<String>,
    /// Restrict the search to this path.
    #[arg(long, value_name = "PATH")]
    path: Option<String>,
    /// File-name glob, e.g. `*.md`.
    #[arg(long, value_name = "GLOB")]
    name: Option<String>,
    /// Maximum directory depth below `path`.
    #[arg(long, value_name = "N")]
    depth: Option<u64>,
    /// Page number.
    #[arg(long, value_name = "N", default_value_t = 1)]
    page: usize,
    /// Hits per page.
    #[arg(long, value_name = "N", default_value_t = 10)]
    page_size: usize,
    /// Emit the hits as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory tail [--timeframe 7d] [-n N]`.
#[derive(Args)]
struct TailArgs {
    /// Time window, e.g. `7d`, `yesterday`, `24h`.
    #[arg(long, value_name = "WINDOW", default_value = "7d")]
    timeframe: String,
    /// Maximum rows (1-100).
    #[arg(short = 'n', long = "lines", alias = "count", default_value_t = 10)]
    lines: usize,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory recent [--timeframe 7d] [--type entity] ...`.
#[derive(Args)]
struct RecentArgs {
    /// Window to inspect, such as `7d`, `24h`, or an ISO date.
    #[arg(long, value_name = "WINDOW", default_value = "7d")]
    timeframe: String,
    /// Item type to include: `entity`, `relation`, or `observation`.
    #[arg(long = "type", value_name = "TYPE")]
    types: Vec<String>,
    /// Relation hops to traverse.
    #[arg(long, value_name = "N", default_value_t = 1)]
    depth: u32,
    /// One-indexed page.
    #[arg(long, value_name = "N", default_value_t = 1)]
    page: u32,
    /// Items per page (maximum 100).
    #[arg(long, value_name = "N", default_value_t = 10)]
    page_size: u32,
    /// Emit the reference JSON rows instead of the briefing.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory orphans [--project NAME] [--json]`.
#[derive(Args)]
struct OrphansArgs {
    /// Emit JSON (`external_id`, `title`, `note_type`, `file_path`).
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory inspect <chunks>`.
#[derive(Subcommand)]
enum InspectCommand {
    /// Show search rows and vector chunks for one note.
    Chunks(InspectChunksArgs),
    /// Show the retrieval stages behind one query.
    Query(InspectQueryArgs),
}

/// `auto-memory inspect chunks <identifier>`.
#[derive(Args)]
struct InspectChunksArgs {
    /// Note path, permalink, or title.
    identifier: String,
    /// Emit the reference-shaped JSON response.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory inspect query <query>`.
#[derive(Args)]
struct InspectQueryArgs {
    /// Text query to inspect.
    query: String,
    /// Retrieval mode: `text`, `vector`, or `hybrid`.
    #[arg(long, value_name = "MODE", default_value = "text")]
    mode: String,
    /// Result page.
    #[arg(long, default_value_t = 1)]
    page: u32,
    /// Results per page.
    #[arg(long, default_value_t = 10)]
    page_size: u32,
    /// Emit the trace JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
    #[command(flatten)]
    embed: EmbeddingArgs,
}

/// `auto-memory tool <list|call>`.
#[derive(Subcommand)]
enum ToolCommand {
    /// List the MCP tools this build exposes.
    List,
    /// Call one MCP tool with a JSON arguments object.
    Call(ToolCallArgs),
    /// Write a note.
    WriteNote(ToolWriteNoteArgs),
    /// Read a note.
    ReadNote(ToolReadNoteArgs),
    /// Delete a note or directory.
    DeleteNote(ToolDeleteNoteArgs),
    /// Edit a note.
    EditNote(ToolEditNoteArgs),
    /// Build graph context for a memory URL.
    BuildContext(ToolBuildContextArgs),
    /// Show recent activity.
    RecentActivity(ToolRecentActivityArgs),
    /// Search notes.
    SearchNotes(ToolSearchNotesArgs),
    /// List projects as JSON.
    ListProjects(ToolListArgs),
    /// List cloud workspaces (always empty locally).
    ListWorkspaces(ToolListArgs),
    /// Validate notes against schemas.
    SchemaValidate(ToolSchemaArgs),
    /// Infer a schema from notes.
    SchemaInfer(ToolSchemaInferArgs),
    /// Show schema drift.
    SchemaDiff(ToolSchemaArgs),
}

/// `auto-memory tool call <name> [--arguments JSON]`.
#[derive(Args)]
struct ToolCallArgs {
    /// MCP tool name, such as `search_notes` or `write_note`.
    name: String,
    /// JSON object of tool arguments.
    #[arg(long, value_name = "JSON", default_value = "{}")]
    arguments: String,
    /// Print the structured result instead of the text surface.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolWriteNoteArgs {
    #[arg(long)]
    title: String,
    #[arg(long)]
    folder: String,
    #[arg(long)]
    content: Option<String>,
    #[arg(long = "tag")]
    tags: Vec<String>,
    #[arg(long = "type", default_value = "note")]
    note_type: String,
    #[arg(long)]
    overwrite: bool,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolReadNoteArgs {
    identifier: String,
    #[arg(long = "frontmatter", alias = "include-frontmatter")]
    include_frontmatter: bool,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolDeleteNoteArgs {
    identifier: String,
    #[arg(long)]
    is_directory: bool,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolEditNoteArgs {
    identifier: String,
    #[arg(long)]
    operation: String,
    #[arg(long)]
    content: String,
    #[arg(long = "find-text")]
    find_text: Option<String>,
    #[arg(long)]
    section: Option<String>,
    #[arg(long, default_value_t = 1)]
    expected_replacements: u64,
    #[arg(long = "no-replace-subsections")]
    no_replace_subsections: bool,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolBuildContextArgs {
    url: String,
    #[arg(long, default_value_t = 1)]
    depth: u32,
    #[arg(long, default_value = "7d")]
    timeframe: String,
    #[arg(long, default_value_t = 1)]
    page: u32,
    #[arg(long, default_value_t = 10)]
    page_size: u32,
    #[arg(long, default_value_t = 10)]
    max_related: u32,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolRecentActivityArgs {
    #[arg(long = "type")]
    types: Vec<String>,
    #[arg(long, default_value_t = 1)]
    depth: u32,
    #[arg(long, default_value = "7d")]
    timeframe: String,
    #[arg(long, default_value_t = 1)]
    page: u32,
    #[arg(long, default_value_t = 10)]
    page_size: u32,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolSearchNotesArgs {
    #[arg(default_value = "")]
    query: String,
    #[arg(long)]
    permalink: bool,
    #[arg(long)]
    title: bool,
    #[arg(long)]
    vector: bool,
    #[arg(long)]
    hybrid: bool,
    #[arg(long = "after_date", alias = "after-date")]
    after_date: Option<String>,
    #[arg(long = "tag")]
    tags: Vec<String>,
    #[arg(long)]
    status: Option<String>,
    #[arg(long = "type")]
    note_types: Vec<String>,
    #[arg(long = "entity-type")]
    entity_types: Vec<String>,
    #[arg(long = "category")]
    categories: Vec<String>,
    #[arg(long = "meta")]
    meta: Vec<String>,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolListArgs {
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolSchemaArgs {
    target: Option<String>,
    #[command(flatten)]
    posix: PosixArgs,
}

#[derive(Args)]
struct ToolSchemaInferArgs {
    note_type: String,
    #[arg(long, default_value_t = 0.25)]
    threshold: f64,
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory man [topic] [--list]`.
#[derive(Args)]
struct ManArgs {
    /// Page name, such as `search-notes` or `3/search-notes`.
    topic: Option<String>,
    /// Reference spelling of `topic`.
    #[arg(long, value_name = "PAGE")]
    page: Option<String>,
    /// Search the manual (apropos) instead of naming one page.
    #[arg(long, value_name = "TEXT")]
    query: Option<String>,
    /// List the available pages.
    #[arg(long)]
    list: bool,
    /// Man root to install into (`man install`).
    #[arg(long, value_name = "DIR")]
    dir: Option<PathBuf>,
    /// Accepted for symmetry with the other read verbs; the manual is static, so it is
    /// not used. Taking the flag keeps one command line usable for every verb.
    #[command(flatten)]
    posix: PosixArgs,
}

/// `auto-memory config <show|set|unset>`.
///
/// The user config file is the only place `default_project` and `index` can be
/// set, and before this command existed the only way to write it was by hand —
/// which made the documented first run ("set `default_project` in
/// `~/.config/auto-memory/config.json`") a manual JSON edit with no way to check
/// the result.
#[derive(Subcommand)]
enum ConfigCommand {
    /// Print the resolved configuration and where each value came from.
    Show(ConfigShowArgs),
    /// Set one key in the user config file.
    Set(ConfigSetArgs),
    /// Remove one key from the user config file.
    Unset(ConfigUnsetArgs),
}

/// `config show`.
#[derive(Args)]
struct ConfigShowArgs {
    /// Emit JSON instead of the table.
    #[arg(long)]
    json: bool,
}

/// `config set <key> <value>`.
#[derive(Args)]
struct ConfigSetArgs {
    /// Key: `index` or `default_project`.
    key: String,
    /// Value. For `index`, a path (a leading `~` is expanded when used).
    value: String,
}

/// `config unset <key>`.
#[derive(Args)]
struct ConfigUnsetArgs {
    /// Key: `index` or `default_project`.
    key: String,
}

/// Flags selecting the embedding runtime: fixture, model cache, ONNX library.
#[derive(Args, Clone)]
struct EmbeddingArgs {
    /// Replay captured reference vectors instead of loading ONNX Runtime.
    #[arg(long, value_name = "FILE")]
    embedding_fixture: Option<PathBuf>,
    /// Directory holding the fastembed model cache.
    #[arg(long, value_name = "DIR")]
    model_cache: Option<PathBuf>,
    /// Path to the ONNX Runtime shared library or its containing directory.
    #[arg(long, value_name = "PATH")]
    onnx_runtime: Option<PathBuf>,
}

/// Cross-encoder reranking flags, opt-in like the reference's `reranker_enabled`.
#[derive(Args, Clone)]
struct RerankArgs {
    /// Rerank vector/hybrid results with the cross-encoder.
    #[arg(long)]
    reranker: bool,
    /// Deterministic reranker scores instead of the ONNX model.
    #[arg(long, value_name = "FILE")]
    reranker_fixture: Option<PathBuf>,
    /// Number of candidates fed to the reranker.
    #[arg(long, value_name = "N")]
    reranker_candidates: Option<usize>,
    /// Maximum document length handed to the reranker.
    #[arg(long, value_name = "N")]
    reranker_max_chars: Option<usize>,
}

/// `auto-memory reindex --vault <dir> --index <db>`.
#[derive(Args)]
struct ReindexArgs {
    /// Vault directory to index (defaults to the registered project's vault).
    #[arg(long, value_name = "DIR")]
    vault: Option<PathBuf>,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project name (defaults to `default_project`, else the vault directory name).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Rebuild every note instead of reconciling.
    #[arg(long)]
    full: bool,
    /// Refresh the full-text search index only.
    #[arg(long)]
    search: bool,
    /// Refresh the vector index instead of the markdown index.
    #[arg(long)]
    embeddings: bool,
    #[command(flatten)]
    embed: EmbeddingArgs,
}

/// `auto-memory watch --vault <dir> --index <db>`.
#[derive(Args)]
struct WatchArgs {
    /// Vault directory to watch (defaults to the registered project's vault).
    #[arg(long, value_name = "DIR")]
    vault: Option<PathBuf>,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project name (defaults to `default_project`, else the vault directory name).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Debounce window in milliseconds.
    #[arg(long, value_name = "N")]
    window_ms: Option<u64>,
    /// Apply a single batch and exit.
    #[arg(long)]
    once: bool,
    /// Refresh the vector index for watched changes. Requires one of the embedding
    /// runtime flags; the reference watcher embeds whenever its runtime is available.
    #[arg(long)]
    embeddings: bool,
    #[command(flatten)]
    embed: EmbeddingArgs,
}

/// `auto-memory mcp --vault <dir> --index <db>`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum McpTransport {
    Stdio,
    Http,
    Sse,
}

#[derive(Args)]
struct McpArgs {
    /// Vault directory to serve (defaults to the registered project's vault).
    #[arg(long, value_name = "DIR")]
    vault: Option<PathBuf>,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project name (defaults to `default_project`, else the vault directory name).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Directory whose nearest `.codex/auto-memory.json` supplies `primaryProject`
    /// when `--project` is omitted.
    #[arg(long, value_name = "DIR")]
    project_dir: Option<PathBuf>,
    /// Serve the Streamable HTTP transport instead of stdio.
    #[arg(long)]
    http: bool,
    /// Transport: `stdio`, `streamable-http`, or `sse`.
    #[arg(long, value_name = "TRANSPORT")]
    transport: Option<String>,
    /// HTTP bind host.
    #[arg(long, value_name = "HOST")]
    host: Option<String>,
    /// HTTP bind port.
    #[arg(long, value_name = "PORT")]
    port: Option<u16>,
    /// HTTP path of the MCP endpoint.
    #[arg(long, value_name = "PATH")]
    path: Option<String>,
    /// PEM certificate chain for HTTPS (leaf first). Requires `--tls-key`.
    #[arg(long, value_name = "PEM")]
    tls_cert: Option<PathBuf>,
    /// PEM private key for HTTPS. Requires `--tls-cert`.
    #[arg(long, value_name = "PEM")]
    tls_key: Option<PathBuf>,
    /// Bearer token required by the HTTP transports. Prefer `--auth-token-file`:
    /// a command-line token is visible in process listings.
    #[arg(long, value_name = "TOKEN", conflicts_with = "auth_token_file")]
    auth_token: Option<String>,
    /// File containing the bearer token for the HTTP transports.
    #[arg(long, value_name = "PATH", conflicts_with = "auth_token")]
    auth_token_file: Option<PathBuf>,
    /// Refuse the tools that write.
    #[arg(long)]
    read_only: bool,
    /// Extra `Host` header value the HTTP transport accepts, beyond the bound
    /// address (repeatable). Only needed behind a reverse proxy.
    #[arg(long, value_name = "HOST")]
    allow_host: Vec<String>,
    /// Extra `Origin` the HTTP transport accepts (repeatable).
    #[arg(long, value_name = "ORIGIN")]
    allow_origin: Vec<String>,
    /// Do not attach the embedding runtime, even when the default model cache and an
    /// ONNX Runtime are present. Semantic `search_type`s then report the usual
    /// guidance instead of results.
    #[arg(long)]
    no_embeddings: bool,
    #[command(flatten)]
    embed: EmbeddingArgs,
    #[command(flatten)]
    rerank: RerankArgs,
}

/// `auto-memory status --index <db> --project <permalink>`.
#[derive(Args)]
struct StatusArgs {
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project permalink.
    #[arg(long, value_name = "NAME")]
    project: String,
    /// Report readiness per stage as JSON (upstream 0.24.0 #1414).
    #[arg(long)]
    json: bool,
    /// Include the vault path and per-stage detail.
    #[arg(long)]
    verbose: bool,
    /// Accepted for reference parity; status is already synchronous.
    #[arg(long)]
    wait: bool,
    /// Force local routing (the only supported route).
    #[arg(long)]
    local: bool,
    /// Force cloud routing; not supported by this port.
    #[arg(long)]
    cloud: bool,
}

/// `auto-memory doctor`.
#[derive(Args)]
struct DoctorArgs {
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard per-user path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Vault to inspect.
    #[arg(long, value_name = "DIR")]
    vault: Option<PathBuf>,
    /// Project permalink to report counts for.
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Model cache directory to report on.
    #[arg(long, value_name = "DIR")]
    model_cache: Option<PathBuf>,
    /// ONNX Runtime shared library or containing directory to report on.
    #[arg(long, value_name = "PATH")]
    onnx_runtime: Option<PathBuf>,
    /// Emit the report as JSON.
    #[arg(long)]
    json: bool,
}

/// `auto-memory project <add|list|remove>`.
#[derive(Subcommand)]
enum ProjectCommand {
    /// Register a vault and index it.
    Add(ProjectAddArgs),
    /// List every registered project.
    List(ProjectListArgs),
    /// Unregister a project; the vault is left alone.
    Remove(ProjectRemoveArgs),
    /// Show or set the default project.
    Default(ProjectDefaultArgs),
    /// List files in a project.
    Ls(ProjectLsArgs),
    /// Show graph statistics for a project.
    Info(ProjectInfoArgs),
    /// Point a project at a new filesystem location.
    Move(ProjectMoveArgs),
    /// Reindex one project's vault.
    Index(ProjectIndexArgs),
    /// Route a project through Basic Memory Cloud.
    SetCloud(ProjectSetCloudArgs),
    /// Revert a project to local mode.
    SetLocal(ProjectSetLocalArgs),
}

/// `project set-cloud <name> [--workspace W]`.
#[derive(Args)]
struct ProjectSetCloudArgs {
    /// Name of the project to route through cloud.
    name: String,
    /// Cloud workspace name, slug, type, or tenant_id to associate with this project.
    #[arg(long, value_name = "WORKSPACE")]
    workspace: Option<String>,
}

/// `project set-local <name> [--local-path P]`.
#[derive(Args)]
struct ProjectSetLocalArgs {
    /// Name of the project to revert to local mode.
    name: String,
    /// Local filesystem path for this project.
    #[arg(long, value_name = "DIR")]
    local_path: Option<String>,
}

/// `project ls --name <name> [path]`.
#[derive(Args)]
struct ProjectLsArgs {
    /// Project name.
    #[arg(long, value_name = "NAME")]
    name: String,
    /// Optional directory below the project root.
    #[arg(value_name = "PATH", default_value = "")]
    path: String,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard per-user path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
}

/// `project info <name>`.
#[derive(Args)]
struct ProjectInfoArgs {
    /// Project name or permalink.
    name: String,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard per-user path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Emit JSON.
    #[arg(long)]
    json: bool,
}

/// `project move <name> <new-path>`.
#[derive(Args)]
struct ProjectMoveArgs {
    /// Project name or permalink.
    name: String,
    /// New absolute (or cwd-relative) path.
    new_path: String,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard per-user path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
}

/// `project index <name>`.
#[derive(Args)]
struct ProjectIndexArgs {
    /// Project name to reindex.
    name: String,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Rebuild every note instead of reconciling.
    #[arg(long)]
    full: bool,
}

/// `project default [<permalink>]`.
///
/// With no argument it prints the current default; with one it writes
/// `default_project` into the user config file. `default_project` is a property
/// of the *project set*, not a loose config key, so the verb lives here — the
/// same reason `git branch` owns its own upstream rather than `git config`.
#[derive(Args)]
struct ProjectDefaultArgs {
    /// Permalink to make the default. Omit to print the current one.
    #[arg(value_name = "PERMALINK")]
    permalink: Option<String>,
    /// Index to check the permalink against (defaults to the standard chain).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Emit JSON.
    #[arg(long)]
    json: bool,
}

/// `project add <name> <path>`.
#[derive(Args)]
struct ProjectAddArgs {
    /// Display name.
    name: String,
    /// Vault directory.
    path: PathBuf,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard per-user path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Permalink slug (defaults to one generated from the name).
    #[arg(long, value_name = "SLUG")]
    permalink: Option<String>,
    /// Register without indexing.
    #[arg(long)]
    no_index: bool,
    /// Make this project the default (writes `default_project` to the user config).
    #[arg(long)]
    default: bool,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

/// `project list`.
#[derive(Args)]
struct ProjectListArgs {
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard per-user path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

/// `project remove <name|permalink>`.
#[derive(Args)]
struct ProjectRemoveArgs {
    /// Project name or permalink.
    identifier: String,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard per-user path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Also delete the project's directory from disk.
    #[arg(long)]
    delete_notes: bool,
    /// Cloud projects only: also delete the local sync directory.
    #[arg(long)]
    delete_local_files: bool,
    /// Skip the confirmation prompt (cloud projects).
    #[arg(long, short = 'y')]
    yes: bool,
    /// Emit the result as JSON.
    #[arg(long)]
    json: bool,
}

/// `auto-memory context <url> --index <db> --project <permalink>`.
#[derive(Args)]
struct ContextArgs {
    /// `memory://` URL to resolve.
    url: String,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project permalink.
    #[arg(long, value_name = "NAME")]
    project: String,
    /// Traversal depth.
    #[arg(long, value_name = "N")]
    depth: Option<u32>,
    /// Timeframe window (default `7d`).
    #[arg(long, value_name = "WINDOW")]
    timeframe: Option<String>,
    /// Page number.
    #[arg(long, value_name = "N")]
    page: Option<u32>,
    /// Results per page.
    #[arg(long, value_name = "N")]
    page_size: Option<u32>,
    /// Related rows per entity.
    #[arg(long, value_name = "N")]
    max_related: Option<u32>,
    /// Print the reference's undecorated outline instead of JSON.
    #[arg(long)]
    plain: bool,
    /// JSON is already the default; accepted for symmetry with `--plain`.
    #[arg(long)]
    json: bool,
}

/// `auto-memory schema <validate|infer|diff>`.
#[derive(Subcommand)]
enum SchemaCommand {
    /// Validate a note type or a note file.
    Validate(SchemaArgs),
    /// Infer a schema definition from existing notes.
    Infer(SchemaInferArgs),
    /// Detect drift between a schema and actual note usage.
    Diff(SchemaArgs),
}

/// Index/project/vault selection shared by the schema verbs.
#[derive(Args)]
struct SchemaCommonArgs {
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project permalink.
    #[arg(long, value_name = "NAME")]
    project: String,
    /// Vault override (defaults to the project's indexed path).
    #[arg(long, value_name = "DIR")]
    vault: Option<PathBuf>,
}

/// `schema validate` / `schema diff`.
#[derive(Args)]
struct SchemaArgs {
    /// Note type, or a note path (contains `/` or `.`).
    target: Option<String>,
    #[command(flatten)]
    common: SchemaCommonArgs,
    /// Exit non-zero when validation reports errors.
    #[arg(long)]
    strict: bool,
    /// Print the MCP text surface instead of the reference JSON.
    #[arg(long)]
    text: bool,
}

/// `schema infer <note_type>`.
#[derive(Args)]
struct SchemaInferArgs {
    /// Note type to infer from.
    note_type: String,
    #[command(flatten)]
    common: SchemaCommonArgs,
    /// Optional-field threshold.
    #[arg(long, value_name = "F")]
    threshold: Option<f64>,
    /// Print the MCP text surface instead of the reference JSON.
    #[arg(long)]
    text: bool,
}

/// `auto-memory hook <verb>`.
#[derive(Args)]
struct HookArgs {
    /// Hook verb: `session-start`, `pre-compact`, `stop`, `flush`, `status`,
    /// `install`, or `remove`.
    verb: String,
    /// Harness emitting the hook (`claude`, `codex`, `pi`, `tact`, `deepseek`,
    /// or `antigravity`).
    #[arg(long, value_name = "NAME")]
    harness: Option<String>,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project permalink (overrides the harness mapping).
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Project directory the mapping is resolved against.
    #[arg(long, value_name = "DIR")]
    project_dir: Option<PathBuf>,
    /// Retention window in days for `flush` (archived and unresolved trace).
    #[arg(long, value_name = "DAYS", default_value_t = 30)]
    older_than_days: u64,
}

/// `auto-memory search --index <db> --project <permalink> [filters] <query>`.
#[derive(Args)]
struct SearchArgs {
    /// Query terms; omit them for a filter-only search.
    #[arg(value_name = "QUERY", num_args = 0..)]
    query: Vec<String>,
    /// Index database (defaults to `AUTO_MEMORY_INDEX`, the user config file, then
    /// the standard path).
    #[arg(long, value_name = "DB")]
    index: Option<PathBuf>,
    /// Project permalink.
    #[arg(long, value_name = "NAME")]
    project: String,
    /// Title filter.
    #[arg(long, value_name = "T")]
    title: Option<String>,
    /// Note type filter.
    #[arg(long = "type", value_name = "T")]
    note_type: Option<String>,
    /// Tag filter.
    #[arg(long, value_name = "TAG")]
    tag: Option<String>,
    /// Status filter.
    #[arg(long, value_name = "S")]
    status: Option<String>,
    /// Category filter.
    #[arg(long, value_name = "C")]
    category: Option<String>,
    /// Entity type filter (`entity`, `observation`, or `relation`).
    #[arg(long, value_name = "TYPE")]
    entity_type: Option<String>,
    /// Permalink or permalink glob.
    #[arg(long, value_name = "P")]
    permalink: Option<String>,
    /// Metadata filter, `key=value`.
    #[arg(long, value_name = "KEY=VALUE")]
    meta: Option<String>,
    /// Date or window bound (also accepted as `--after_date`).
    #[arg(long = "after-date", alias = "after_date", value_name = "WINDOW")]
    after_date: Option<String>,
    /// Page number.
    #[arg(long, value_name = "N")]
    page: Option<u32>,
    /// Results per page.
    #[arg(long, value_name = "N")]
    page_size: Option<u32>,
    /// Rank against the vector index only.
    #[arg(long)]
    vector: bool,
    /// Fuse text and vector retrieval.
    #[arg(long)]
    hybrid: bool,
    /// Minimum semantic score.
    #[arg(long, value_name = "F")]
    min_similarity: Option<f32>,
    #[command(flatten)]
    embed: EmbeddingArgs,
    #[command(flatten)]
    rerank: RerankArgs,
}

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("__pdf-worker") {
        return auto_memory::application::ingest::pdf_worker_entry();
    }
    init_tracing();
    // `clap` owns `--version` (and `-V`); keep the historical `-v` spelling working.
    if std::env::args().nth(1).is_some_and(|arg| arg == "-v") {
        println!("auto-memory {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match Cli::parse().command {
        Command::Parse { path } => parse_command(&path),
        Command::Reindex(args) => async_command(reindex_command(args)),
        Command::Status(args) => async_command(status_command(args)),
        Command::Doctor(args) => async_command(doctor_command(args)),
        Command::Project(command) => async_command(project_command(command)),
        Command::Search(args) => async_command(search_command(args)),
        Command::Cat(args) => async_command(cat_command(args)),
        Command::Grep(args) => async_command(grep_command(args)),
        Command::Ls(args) => async_command(ls_command(args)),
        Command::Find(args) => async_command(find_command(args)),
        Command::Tail(args) => async_command(tail_command(args)),
        Command::Recent(args) => async_command(recent_command(args)),
        Command::Orphans(args) => async_command(orphans_command(args)),
        Command::Inspect(command) => async_command(inspect_command(command)),
        Command::Tool(command) => async_command(tool_command(command)),
        Command::Man(args) => man_command(args),
        Command::Import(command) => async_command(import_command(command)),
        Command::Wiki(command) => async_command(wiki_command(command)),
        Command::Okf(command) => async_command(okf_command(command)),
        Command::Prune(args) => async_command(prune_command(args)),
        Command::Format(args) => async_command(format_command(args)),
        Command::Reset(args) => async_command(reset_command(args)),
        Command::Context(args) => async_command(context_command(args)),
        Command::Schema(command) => async_command(schema_command(command)),
        Command::Hook(args) => async_command(hook_command(args)),
        Command::Watch(args) => async_command(watch_command(args)),
        Command::Mcp(args) => async_command(mcp_command(args)),
        Command::Config(command) => config_command(command),
        Command::Cloud(command) => async_command(cloud_cli::cloud_command(command)),
        Command::Workspace(args) => cloud_cli::workspace_stub(&args),
    }
}

fn usage(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(2)
}

/// The environment half of the index chain.
///
/// Read here rather than inside the resolver so the chain stays pure and testable
/// (`specs/config-discovery-spec.md` §8).
fn index_from_environment() -> Option<PathBuf> {
    std::env::var_os("AUTO_MEMORY_INDEX").map(PathBuf::from)
}

/// Resolve `--index` for a CLI command: flag → environment → config file → default.
///
/// Returns the loaded config alongside it, because the commands that need an index
/// usually need `default_project` too. An unusable config file is an error here (the
/// user asked for a specific index and something is wrong with the file that might have
/// supplied one) while the hook warns and carries on — the same chain, two policies.
fn cli_index(explicit: Option<PathBuf>) -> Option<(PathBuf, UserConfig)> {
    let user = load_user_config();
    if let UserConfig::Malformed { path, error } = &user {
        eprintln!("Error: unusable config {}: {error}", path.display());
        return None;
    }
    let index = resolve_index(explicit, index_from_environment(), &user).value;
    Some((index, user))
}

/// Resolve the `(name, permalink, vault)` a vault-reading command runs against.
///
/// Shared by `reindex`, `watch`, and `mcp` so the precedence cannot drift between them
/// (`specs/config-discovery-spec.md` §8). Highest precedence first:
///
/// - project: `--project <name>` (a display name, normalized to a permalink) → the user
///   config's `default_project` (already a permalink, like the mapping files'
///   `primaryProject`) → the vault's directory name;
/// - vault: `--vault <dir>` → the registered project row's `path`.
///
/// Deriving the vault from the row is *safer* than accepting it: a typo used to point
/// `mcp`/`watch` reconcile at the wrong directory, which prunes that project's index rows
/// (`docs/integration-guide.md` §2.1). Either way the directory is checked before any
/// scan, because a missing vault otherwise looks exactly like an empty one.
/// The "which project?" diagnostic, naming the projects this index actually has.
///
/// The first-run failure was a dead end: `pass --project <name>` never said where
/// `<name>` comes from, so a new user had to discover `project list` (and that
/// read commands take a *permalink*, not the display name) before they could get
/// anywhere. Naming the candidates turns the error into the next step.
///
/// Deliberately still an error rather than a guess: a brief from the wrong
/// knowledge graph is worse than no brief, and picking "the only project" would
/// silently bind a multi-project index to whichever row sorted first.
async fn no_project_message(store: &Store) -> String {
    const MAX_LISTED: usize = 10;
    let mut message = String::from(
        "no project: pass `--project <name>`, or set `default_project` in \
         ~/.config/auto-memory/config.json, or pass `--vault <dir>`",
    );
    let projects = match store.projects().await {
        Ok(projects) => projects,
        Err(_) => return message,
    };
    if projects.is_empty() {
        message.push_str(
            "\n\nThis index has no projects yet. Create one with:\n  \
             auto-memory project add \"<name>\" <vault-dir>",
        );
        return message;
    }
    message.push_str("\n\nRegistered projects in this index:");
    for row in projects.iter().take(MAX_LISTED) {
        message.push_str(&format!(
            "\n  --project {permalink}    ({name})  {path}",
            permalink = row.permalink,
            name = row.name,
            path = row.path,
        ));
    }
    if projects.len() > MAX_LISTED {
        message.push_str(&format!(
            "\n  … and {} more (see `auto-memory project list`)",
            projects.len() - MAX_LISTED
        ));
    }
    message.push_str("\n\nUse the *permalink* (the first column), not the display name.");
    message
}

async fn resolve_project_target(
    store: &Store,
    user: &UserConfig,
    project: Option<String>,
    vault: Option<PathBuf>,
) -> std::result::Result<(String, String, PathBuf), String> {
    let (name, permalink, registered) = match project {
        Some(name) => {
            let permalink = generate_permalink(&name);
            let row = store
                .project_by_permalink(&permalink)
                .await
                .map_err(|error| format!("failed to read project {permalink}: {error}"))?;
            (name, permalink, row)
        }
        None => match resolve_project(None, None, user) {
            Some(resolved) => {
                let permalink = resolved.value;
                let row = store
                    .project_by_permalink(&permalink)
                    .await
                    .map_err(|error| format!("failed to read project {permalink}: {error}"))?
                    .ok_or_else(|| format!("project not found: {permalink}"))?;
                (row.name.clone(), permalink, Some(row))
            }
            None => match &vault {
                Some(vault) => {
                    // A vault that is already registered names its own project.
                    // Minting a name from the directory instead would create a
                    // *second* project row for the same vault and split the
                    // permalinks — `--vault ~/agent-memory` would index the notes
                    // again under `agent-memory` while `1m` already owned them.
                    let existing = store
                        .projects()
                        .await
                        .map_err(|error| format!("failed to read projects: {error}"))?
                        .into_iter()
                        .find(|row| same_path(&row.path, vault));
                    if let Some(row) = existing {
                        (row.name.clone(), row.permalink.clone(), Some(row))
                    } else {
                        let name = vault.file_name().map_or_else(
                            || "default".to_owned(),
                            |name| name.to_string_lossy().into_owned(),
                        );
                        let permalink = generate_permalink(&name);
                        (name, permalink, None)
                    }
                }
                None => {
                    return Err(no_project_message(store).await);
                }
            },
        },
    };

    let vault = match vault {
        Some(vault) => vault,
        None => match &registered {
            Some(row) => PathBuf::from(&row.path),
            None => {
                return Err(format!(
                    "no vault for project {permalink}: pass `--vault <dir>`, or register it \
                     with `auto-memory project add {name} <vault>`"
                ));
            }
        },
    };
    if !vault.is_dir() {
        return Err(format!("vault directory not found: {}", vault.display()));
    }
    let vault = vault.canonicalize().unwrap_or(vault);
    Ok((name, permalink, vault))
}

/// Whether a registered vault path and a given directory name the same place.
///
/// The stored path is whatever the user typed at `project add` time, so a trailing
/// slash or a symlinked home would miss an exact comparison; both sides fall back
/// to `canonicalize` before giving up. A path that cannot be canonicalised (it does
/// not exist yet) is simply not a match.
fn same_path(registered: &str, vault: &Path) -> bool {
    let registered = Path::new(registered);
    if registered == vault {
        return true;
    }
    match (registered.canonicalize(), vault.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Install the diagnostics subscriber.
///
/// stdout is reserved for machine-readable output — the `watch --once` report, the
/// `search` payload, MCP protocol frames — so every log line goes to stderr, where a
/// daemon manager (systemd, `nohup`, a pipe) picks it up without corrupting the
/// stream a caller parses.
///
/// `RUST_LOG` overrides the default, which keeps this crate at `info` (startup,
/// reconcile summaries, one line per applied watch batch) and everything else at
/// `warn`, so a default run stays readable and `RUST_LOG=auto_memory=debug` adds the
/// per-event detail. Filtering is by target, so the environment variable also works
/// on a per-module basis (`RUST_LOG=auto_memory::indexing=debug`).
fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG));
    // A second initialisation (tests, or a future re-entry) must not abort the
    // process: losing the subscriber is not worth failing a memory index over.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        // Colour only a real terminal: a log file, `journalctl`, and a client that
        // captures stderr should not carry escape codes.
        .with_ansi(std::io::stderr().is_terminal())
        // The CLI is one binary; the module path adds noise, the message does not.
        .with_target(false)
        .try_init();
}

/// Default `RUST_LOG` filter: this crate at `info`, dependencies at `warn`.
const DEFAULT_LOG: &str = "auto_memory=info,warn";

/// Run an event-loop subcommand (`mcp`, `watch`) on a fresh tokio runtime.
///
/// The runtime is built here rather than around `main` so the one-shot commands keep
/// their synchronous startup: a worker pool costs threads, and `auto-memory search` or
/// `status` has nothing to overlap.
fn async_command(future: impl Future<Output = ExitCode>) -> ExitCode {
    match auto_memory::runtime::executor::runtime() {
        Ok(runtime) => runtime.block_on(future),
        Err(error) => {
            eprintln!("failed to start the async runtime: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `auto-memory schema <validate|infer|diff>`.
///
/// Mirrors the reference's `bm tool schema-*` commands, which call the MCP tool with
/// `output_format="json"` and print the result through
/// `json.dumps(..., indent=2, ensure_ascii=True, default=str)`. `--text` prints the
/// MCP text surface instead (the markdown report or the guidance block).
async fn schema_command(command: SchemaCommand) -> ExitCode {
    match command {
        SchemaCommand::Validate(args) => schema_validate_command(args).await,
        SchemaCommand::Infer(args) => schema_infer_command(args).await,
        SchemaCommand::Diff(args) => schema_diff_command(args).await,
    }
}

/// Open the index and resolve the project (and vault) a schema command runs against.
async fn schema_context(
    index: Option<&Path>,
    permalink: &str,
    vault: Option<&Path>,
) -> Result<(Store, i64, PathBuf), String> {
    let user = load_user_config();
    if let UserConfig::Malformed { path, error } = &user {
        return Err(format!("unusable config {}: {error}", path.display()));
    }
    let index = resolve_index(
        index.map(Path::to_path_buf),
        index_from_environment(),
        &user,
    )
    .value;
    let store = Store::open(&index)
        .await
        .map_err(|error| format!("failed to open index {}: {error}", index.display()))?;
    let project = store
        .project_by_permalink(permalink)
        .await
        .map_err(|error| format!("failed to read project: {error}"))?
        .ok_or_else(|| format!("project not found: {permalink}"))?;
    // Schema definitions are read from their files, so the vault matters: it defaults
    // to the path the project was indexed from.
    let vault = vault.map_or_else(|| PathBuf::from(&project.path), Path::to_path_buf);
    Ok((store, project.id, vault))
}

async fn schema_validate_command(args: SchemaArgs) -> ExitCode {
    let (store, project_id, vault) = match schema_context(
        args.common.index.as_deref(),
        &args.common.project,
        args.common.vault.as_deref(),
    )
    .await
    {
        Ok(context) => context,
        Err(message) => return usage(&message),
    };

    // Reference heuristic: a target containing `/` or `.` is an identifier, anything
    // else is a note type.
    let (note_type, identifier) = match args.target.as_deref() {
        Some(target) if target.contains('/') || target.contains('.') => (None, Some(target)),
        Some(target) => (Some(target), None),
        None => (None, None),
    };

    let service = SchemaService::new(&store, project_id, &vault);
    let outcome = schema_tools::validate(&service, note_type, identifier).await;
    let payload = outcome.payload();
    let text = outcome.text();
    let status = if args.strict && payload["error_count"].as_u64().unwrap_or(0) > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    };
    print_schema_outcome(&payload, &text, args.text);
    status
}

async fn schema_infer_command(args: SchemaInferArgs) -> ExitCode {
    let threshold = args
        .threshold
        .unwrap_or(auto_memory::application::schema::OPTIONAL_THRESHOLD);
    let (store, project_id, vault) = match schema_context(
        args.common.index.as_deref(),
        &args.common.project,
        args.common.vault.as_deref(),
    )
    .await
    {
        Ok(context) => context,
        Err(message) => return usage(&message),
    };

    let service = SchemaService::new(&store, project_id, &vault);
    let outcome = schema_tools::infer(&service, &args.note_type, threshold).await;
    let payload = outcome.payload();
    let text = outcome.text();
    print_schema_outcome(&payload, &text, args.text);
    ExitCode::SUCCESS
}

async fn schema_diff_command(args: SchemaArgs) -> ExitCode {
    let Some(note_type) = args.target.clone() else {
        return usage("schema diff requires a note type");
    };
    let (store, project_id, vault) = match schema_context(
        args.common.index.as_deref(),
        &args.common.project,
        args.common.vault.as_deref(),
    )
    .await
    {
        Ok(context) => context,
        Err(message) => return usage(&message),
    };

    let service = SchemaService::new(&store, project_id, &vault);
    let outcome = schema_tools::diff(&service, &note_type).await;
    let payload = outcome.payload();
    let text = outcome.text();
    print_schema_outcome(&payload, &text, args.text);
    ExitCode::SUCCESS
}

/// Print a schema outcome as the reference CLI does, or as the MCP text surface.
fn print_schema_outcome(payload: &serde_json::Value, text: &str, text_surface: bool) {
    if text_surface {
        println!("{text}");
        return;
    }
    println!("{}", auto_memory::pycompat::python_json_dumps(payload));
}

/// `auto-memory hook <verb> [--harness <name>]`.
///
/// The harness lifecycle entry point. It reads one JSON object on stdin and
/// prints context on stdout; stdout stays clean because the verb prints exactly
/// once. Every failure is **fail-open** (exit 0): a hook is advisory and must
/// never disrupt an agent session.
async fn hook_command(args: HookArgs) -> ExitCode {
    if args.verb == "flush" {
        println!("{}", hook_install::flush(args.older_than_days));
        return ExitCode::SUCCESS;
    }
    if args.verb == "stop" {
        // Retired Stop hooks from older installs must finish without blocking.
        println!("{{\"continue\":true}}");
        return ExitCode::SUCCESS;
    }

    let harness = match args.harness.as_deref() {
        None => Harness::Claude,
        Some(value) => match Harness::parse(value) {
            Some(harness) => harness,
            None => {
                // A hook is invoked by a host agent, so a bad `--harness` is a
                // configuration mistake in *that* host — not a usage error the
                // caller can act on. Failing open keeps the documented contract
                // ("every failure path exits 0") true for the whole command;
                // `usage()` here used to be the one path that broke it.
                //
                // One line, not two: the subscriber already writes to stderr
                // (see `init_tracing`), so an extra `eprintln!` would print the
                // same sentence twice.
                tracing::warn!(
                    "hook {}: unknown harness: {value} (expected claude, codex, pi, tact, \
                     deepseek, or antigravity)",
                    args.verb
                );
                return ExitCode::SUCCESS;
            }
        },
    };
    let operator = matches!(args.verb.as_str(), "install" | "remove");
    // A hook verb never fails the caller; diagnostics go to stderr and the
    // process still exits 0.
    if let Err(message) = run_hook(&args.verb, harness, &args).await {
        tracing::warn!("hook {} failed: {message}", args.verb);
        eprintln!("auto-memory hook {}: {message}", args.verb);
        if operator {
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// Run one hook verb. `Err` is a diagnostic, not a failure.
async fn run_hook(verb: &str, harness: Harness, args: &HookArgs) -> Result<(), String> {
    let hook_event = match verb {
        "session-start" => HookEvent::SessionStarted,
        "pre-compact" => HookEvent::CompactionImminent,
        "status" => {
            let directory = args
                .project_dir
                .clone()
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            println!("{}", hook_install::status(harness, &directory));
            return Ok(());
        }
        "install" => {
            println!("{}", hook_install::install(harness)?);
            return Ok(());
        }
        "remove" => {
            println!("{}", hook_install::remove(harness)?);
            return Ok(());
        }
        other => return Err(format!("unknown hook verb: {other}")),
    };
    let payload = read_hook_payload();
    let event = normalize(harness, hook_event, &payload);

    let mapping = mapping_dir(args.project_dir.as_deref(), &event.cwd);
    let (mut settings, configured) = load_harness_settings(harness, &mapping);
    // An explicit `--project` is a deliberate route for this invocation, so the
    // trace records it even before the project row is resolved.
    if args.project.is_some() {
        settings.primary_project = args.project.clone();
    }
    let capture_folder = if settings.capture_folder.is_empty() {
        harness.profile().default_capture_folder
    } else {
        settings.capture_folder.as_str()
    };
    capture::capture(&event, &settings, &mapping, capture_folder);

    // Codex, Tact, and the DeepSeek Harness ignore PreCompact stdout and ask for
    // the checkpoint from the post-compaction SessionStart instead, so there is
    // nothing to print here. Claude and Pi take the extractive checkpoint path.
    // Antigravity never emits this event at all.
    if matches!(hook_event, HookEvent::CompactionImminent) {
        if !harness.profile().checkpoint_after_compaction
            && let Err(message) = auto_checkpoint(harness, args, &event, &settings, &mapping).await
        {
            tracing::warn!("hook pre-compact checkpoint failed: {message}");
            eprintln!("auto-memory hook pre-compact: checkpoint write failed: {message}");
        }
        return Ok(());
    }

    // The user config file supplies both values below when nothing more specific
    // does. A broken file must not break a session: warn and continue down the
    // chain (the CLI errors instead — same chain, two policies).
    let user = load_user_config();
    if let UserConfig::Malformed { path, error } = &user {
        tracing::warn!("ignoring unusable config {}: {error}", path.display());
    }
    let Some(permalink) = resolve_project(
        args.project.clone(),
        settings.primary_project.clone(),
        &user,
    ) else {
        // No project resolved, so there is no brief to give. Say why, and name the
        // projects this index actually has — a nudge that does not name them makes the
        // user run another command to find out what to write in the mapping file.
        //
        // Still no guessing: an unnamed project is never used, because a brief from the
        // wrong knowledge graph is worse than no brief.
        let index = resolve_index(args.index.clone(), index_from_environment(), &user).value;
        let candidates = registered_permalinks(&index).await;
        let hint = if configured {
            harness.profile().pin_tip
        } else {
            harness.profile().setup_nudge
        };
        println!(
            "{}",
            harness.profile().session_start_output.render(&format!(
                "# Auto Memory\n\n{}",
                nudge_with_projects(hint, &candidates)
            ))
        );
        return Ok(());
    };
    let permalink = permalink.value;
    // A project resolved by any tier *is* configuration: an explicit `--project`
    // (the Claude plugin forwards its `project` option this way) and the user
    // config's `default_project` are as valid as a harness mapping. Reusing the
    // mapping-only flag here appended the first-run nudge to a brief that had
    // just resolved and queried that project.
    let configured = true;
    // An explicit `--project` overrides the mapping; reflect it in the brief so
    // the header and placement guidance name the project actually queried.
    settings.primary_project = Some(permalink.clone());

    let index = resolve_index(args.index.clone(), index_from_environment(), &user).value;
    let store = Store::open(&index)
        .await
        .map_err(|error| format!("failed to open index {}: {error}", index.display()))?;
    let Some(project) = store
        .project_by_permalink(&permalink)
        .await
        .map_err(|error| format!("failed to read project {permalink}: {error}"))?
    else {
        return Err(format!("project not found: {permalink}"));
    };

    // Codex, Tact, and DeepSeek deliver the checkpoint request from the
    // post-compaction SessionStart; Claude and Pi have no checkpoint path, and
    // Antigravity has no compaction event, so it never sets this.
    let checkpoint = if harness.profile().checkpoint_after_compaction
        && event.trigger.as_deref() == Some("compact")
        && settings.checkpoint_on_compact
    {
        Some(checkpoint_prompt(&event))
    } else {
        None
    };
    let brief = build_session_brief(
        &store,
        project.id,
        harness.profile(),
        &settings,
        configured,
        checkpoint.as_deref(),
    )
    .await;
    let brief: String = brief
        .chars()
        .take(auto_memory::hooks::profiles::MAX_BRIEF_CHARS)
        .collect();
    println!("{}", harness.profile().session_start_output.render(&brief));
    Ok(())
}

/// Write the extractive checkpoint for a harness whose `PreCompact` output is
/// delivered to the model (Claude Code and Pi).
async fn auto_checkpoint(
    harness: Harness,
    args: &HookArgs,
    event: &auto_memory::hooks::event::NormalizedHookEvent,
    settings: &auto_memory::hooks::settings::Settings,
    mapping: &Path,
) -> Result<(), String> {
    let Some(permalink) = args
        .project
        .clone()
        .or_else(|| settings.primary_project.clone())
    else {
        // A checkpoint must land somewhere intentional; never the default graph.
        return Ok(());
    };

    let conversation = checkpoint_note::transcript_turns(&event.transcript_path, harness);
    if conversation.is_empty() || !conversation.iter().any(|(role, _)| role == "user") {
        return Ok(());
    }

    let working_directory = if event.cwd.is_empty() {
        mapping.to_string_lossy().into_owned()
    } else {
        event.cwd.clone()
    };
    let draft = checkpoint_note::build_checkpoint(
        harness.profile(),
        event,
        &conversation,
        &permalink,
        &working_directory,
        settings,
    )?;

    let user = load_user_config();
    let index = resolve_index(args.index.clone(), index_from_environment(), &user).value;
    let mut store = Store::open(&index)
        .await
        .map_err(|error| format!("failed to open index {}: {error}", index.display()))?;
    let Some(project) = store
        .project_by_permalink(&permalink)
        .await
        .map_err(|error| format!("failed to read project {permalink}: {error}"))?
    else {
        return Err(format!("project not found: {permalink}"));
    };
    checkpoint_note::write_checkpoint(&mut store, &project, &draft).await
}

/// Read the harness hook payload from stdin; junk or an interactive shell
/// normalizes to an empty object (never block waiting for input).
fn read_hook_payload() -> serde_json::Value {
    use std::io::Read;
    let empty = serde_json::Value::Object(serde_json::Map::new());
    if std::io::stdin().is_terminal() {
        return empty;
    }
    let mut text = String::new();
    if std::io::stdin().read_to_string(&mut text).is_err() {
        return empty;
    }
    serde_json::from_str(&text).unwrap_or(empty)
}

/// Maximum permalinks the first-run nudge names before trailing off.
const MAX_NUDGE_PROJECTS: usize = 10;

/// The permalinks registered in the index, for the first-run nudge.
///
/// Best-effort and strictly read-only: a missing or unreadable index yields an empty list
/// and the nudge keeps its generic wording. It must not *create* the index — `Store::open`
/// does, and a diagnostic that writes is a diagnostic you cannot trust.
async fn registered_permalinks(index: &Path) -> Vec<String> {
    if !index.exists() {
        return Vec::new();
    }
    let Ok(store) = Store::open(index).await else {
        return Vec::new();
    };
    store
        .projects()
        .await
        .map(|rows| rows.into_iter().map(|row| row.permalink).collect())
        .unwrap_or_default()
}

/// A profile's nudge or tip, with the permalinks this index actually has.
///
/// Naming the candidates is what makes the message actionable: the user learns the exact
/// value to put in the mapping file without running `auto-memory project list` first.
fn nudge_with_projects(hint: &str, candidates: &[String]) -> String {
    if candidates.is_empty() {
        return hint.to_owned();
    }
    let mut listed: Vec<&str> = candidates
        .iter()
        .take(MAX_NUDGE_PROJECTS)
        .map(String::as_str)
        .collect();
    if candidates.len() > MAX_NUDGE_PROJECTS {
        listed.push("…");
    }
    format!(
        "{hint}\n\n_Registered projects in this index: {}._",
        listed.join(", ")
    )
}

/// `auto-memory project <add|list|remove>`.
///
/// Project lifecycle was the one gap the MCP surface pointed at but the CLI did not
/// have: `create_memory_project` and `delete_project` refuse on a `--project`-constrained
/// server and tell the caller to use the CLI, and until now that meant hand-editing the
/// index. The argument shape is the reference's (`project add <name> <path>`) so the
/// refusal text only has to differ by the binary name.
/// `auto-memory config <show|set|unset>` — read and write the user config file.
///
/// Synchronous: nothing here opens the index. `show` reports the *file's* values
/// (plus the path), not the fully resolved chain — `doctor` owns resolution,
/// because resolving an index means touching it and a config command must not.
fn config_command(command: ConfigCommand) -> ExitCode {
    match command {
        ConfigCommand::Show(args) => config_show_command(args),
        ConfigCommand::Set(args) => config_set_command(args),
        ConfigCommand::Unset(args) => config_unset_command(args),
    }
}

fn config_show_command(args: ConfigShowArgs) -> ExitCode {
    let path = auto_memory::config::user_config_path();
    let loaded = auto_memory::config::load_user_config();
    let config = loaded.values().cloned().unwrap_or_default();
    if args.json {
        let payload = json!({
            "path": path.to_string_lossy(),
            "state": loaded.describe(),
            "index": config.index.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "default_project": config.default_project,
            "default_search_type": config.default_search_type,
            "cloud_host": config.cloud_host,
            "cloud_api_key": config.cloud_api_key.as_ref().map(|_| "********"),
            "default_workspace": config.default_workspace,
        });
        let _ = print_json(&payload);
        return ExitCode::SUCCESS;
    }
    match &loaded {
        auto_memory::config::UserConfig::Malformed { error, .. } => {
            eprintln!("{} is unusable: {error}", path.display());
            return ExitCode::FAILURE;
        }
        auto_memory::config::UserConfig::Absent { .. } => {
            println!("{} (not present)", path.display());
        }
        auto_memory::config::UserConfig::Loaded { .. } => {
            println!("{}", path.display());
        }
    }
    println!(
        "  index           {}",
        config
            .index
            .as_ref()
            .map_or_else(|| "(unset)".to_owned(), |p| p.display().to_string())
    );
    println!(
        "  default_project {}",
        config.default_project.as_deref().unwrap_or("(unset)")
    );
    println!(
        "  default_search_type {}",
        config.default_search_type.as_deref().unwrap_or("(unset)")
    );
    println!("  cloud_host      {}", config.cloud_host);
    println!(
        "  cloud_api_key   {}",
        if config.cloud_api_key.is_some() {
            "configured"
        } else {
            "(unset)"
        }
    );
    println!(
        "  default_workspace {}",
        config.default_workspace.as_deref().unwrap_or("(unset)")
    );
    ExitCode::SUCCESS
}

/// Reject unknown keys instead of writing them.
///
/// The file is a shared contract with the reference implementation and drops keys
/// this build does not know, so accepting a typo here would look like it worked
/// and then vanish on the next write.
fn config_key_error(key: &str) -> String {
    format!(
        "unknown config key: {key} (expected `index`, `default_project`, \
         `default_search_type`, `formatter_command`, `formatters.<ext>`, \
         `cloud_host`, `cloud_client_id`, `cloud_domain`, `cloud_api_key`, \
         `default_workspace`, or a boolean behavior key: `permalinks_include_project`, \
         `ensure_frontmatter_on_sync`, `index_changes`, `update_permalinks_on_move`, \
         `kebab_filenames`, `write_note_overwrite_default`, `enable_posix_tools`, \
         `format_on_save`, `cloud_promo_opt_out`)"
    )
}

fn config_bool(key: &str, value: &str) -> std::result::Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(format!(
            "invalid value '{value}' for {key} (expected true or false)"
        )),
    }
}

fn config_set_command(args: ConfigSetArgs) -> ExitCode {
    let ConfigSetArgs { key, value } = args;
    let mut config = match auto_memory::config::load_user_config() {
        auto_memory::config::UserConfig::Loaded { config, .. } => config,
        auto_memory::config::UserConfig::Absent { .. } => auto_memory::config::Config::default(),
        auto_memory::config::UserConfig::Malformed { path, error } => {
            // Overwriting a broken file would silently discard whatever the user
            // meant to keep; make them fix or remove it.
            eprintln!(
                "refusing to overwrite {}: {error}\nfix or remove the file, then retry",
                path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    match key.as_str() {
        "index" => config.index = Some(PathBuf::from(value)),
        "default_project" => config.default_project = Some(value),
        "default_search_type" => {
            let search_type = value.to_ascii_lowercase();
            if !matches!(search_type.as_str(), "text" | "vector" | "hybrid") {
                eprintln!(
                    "invalid default_search_type '{value}' (expected `text`, `vector`, or \
                     `hybrid`)"
                );
                return ExitCode::FAILURE;
            }
            config.default_search_type = Some(search_type);
        }
        "formatter_command" => config.formatter_command = Some(value),
        "cloud_host" => config.cloud_host = value,
        "cloud_client_id" => config.cloud_client_id = value,
        "cloud_domain" => config.cloud_domain = value,
        "cloud_api_key" => config.cloud_api_key = Some(value),
        "default_workspace" => config.default_workspace = Some(value),
        "cloud_promo_opt_out" => {
            let parsed = match config_bool(key.as_str(), &value) {
                Ok(parsed) => parsed,
                Err(message) => {
                    eprintln!("{message}");
                    return ExitCode::FAILURE;
                }
            };
            config.cloud_promo_opt_out = parsed;
        }
        "disable_permalinks" => {
            eprintln!(
                "`disable_permalinks` is a stale reference key (permalinks are always \
                 generated); remove it from the config instead"
            );
            return ExitCode::FAILURE;
        }
        key @ ("permalinks_include_project"
        | "ensure_frontmatter_on_sync"
        | "index_changes"
        | "update_permalinks_on_move"
        | "kebab_filenames"
        | "write_note_overwrite_default"
        | "enable_posix_tools"
        | "format_on_save") => {
            let parsed = match config_bool(key, &value) {
                Ok(parsed) => parsed,
                Err(message) => {
                    eprintln!("{message}");
                    return ExitCode::FAILURE;
                }
            };
            match key {
                "permalinks_include_project" => config.permalinks_include_project = parsed,
                "ensure_frontmatter_on_sync" => config.ensure_frontmatter_on_sync = parsed,
                "index_changes" => config.index_changes = parsed,
                "update_permalinks_on_move" => config.update_permalinks_on_move = parsed,
                "kebab_filenames" => config.kebab_filenames = parsed,
                "write_note_overwrite_default" => config.write_note_overwrite_default = parsed,
                "enable_posix_tools" => config.enable_posix_tools = parsed,
                "format_on_save" => config.format_on_save = parsed,
                _ => unreachable!("the match arm lists every boolean key"),
            }
        }
        _ if key.starts_with("formatters.") => {
            config
                .formatters
                .insert(key["formatters.".len()..].to_ascii_lowercase(), value);
        }
        other => {
            eprintln!("{}", config_key_error(other));
            return ExitCode::FAILURE;
        }
    }
    match auto_memory::config::save_user_config(&config) {
        Ok(path) => {
            println!("wrote {}", path.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("failed to write config: {error}");
            ExitCode::FAILURE
        }
    }
}

fn config_unset_command(args: ConfigUnsetArgs) -> ExitCode {
    let ConfigUnsetArgs { key } = args;
    let mut config = match auto_memory::config::load_user_config() {
        auto_memory::config::UserConfig::Loaded { config, .. } => config,
        auto_memory::config::UserConfig::Absent { .. } => {
            println!("nothing to unset: no config file");
            return ExitCode::SUCCESS;
        }
        auto_memory::config::UserConfig::Malformed { path, error } => {
            eprintln!(
                "refusing to rewrite {}: {error}\nfix or remove the file, then retry",
                path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    match key.as_str() {
        "index" => config.index = None,
        "default_project" => config.default_project = None,
        "default_search_type" => config.default_search_type = None,
        "formatter_command" => config.formatter_command = None,
        "cloud_host" => config.cloud_host = auto_memory::config::DEFAULT_CLOUD_HOST.to_owned(),
        "cloud_client_id" => {
            config.cloud_client_id = auto_memory::config::DEFAULT_CLOUD_CLIENT_ID.to_owned();
        }
        "cloud_domain" => {
            config.cloud_domain = auto_memory::config::DEFAULT_CLOUD_DOMAIN.to_owned();
        }
        "cloud_api_key" => config.cloud_api_key = None,
        "default_workspace" => config.default_workspace = None,
        "cloud_promo_opt_out" => config.cloud_promo_opt_out = false,
        "permalinks_include_project" => config.permalinks_include_project = true,
        "ensure_frontmatter_on_sync" => config.ensure_frontmatter_on_sync = true,
        "index_changes" => config.index_changes = true,
        "update_permalinks_on_move" => config.update_permalinks_on_move = false,
        "kebab_filenames" => config.kebab_filenames = false,
        "write_note_overwrite_default" => config.write_note_overwrite_default = false,
        "enable_posix_tools" => config.enable_posix_tools = true,
        "format_on_save" => config.format_on_save = false,
        "disable_permalinks" => {
            eprintln!(
                "`disable_permalinks` is a stale reference key (permalinks are always \
                 generated); remove it from the config instead"
            );
            return ExitCode::FAILURE;
        }
        _ if key.starts_with("formatters.") => {
            config
                .formatters
                .remove(key["formatters.".len()..].to_ascii_lowercase().as_str());
        }
        other => {
            eprintln!("{}", config_key_error(other));
            return ExitCode::FAILURE;
        }
    }
    match auto_memory::config::save_user_config(&config) {
        Ok(path) => {
            println!("wrote {}", path.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("failed to write config: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn project_command(command: ProjectCommand) -> ExitCode {
    match command {
        ProjectCommand::Add(args) => project_add_command(args).await,
        ProjectCommand::List(args) => project_list_command(args).await,
        ProjectCommand::Remove(args) => project_remove_command(args).await,
        ProjectCommand::Default(args) => project_default_command(args).await,
        ProjectCommand::Ls(args) => project_ls_command(args).await,
        ProjectCommand::Info(args) => project_info_command(args).await,
        ProjectCommand::Move(args) => project_move_command(args).await,
        ProjectCommand::Index(args) => project_index_command(args).await,
        ProjectCommand::SetCloud(args) => {
            cloud_cli::project_set_cloud(&args.name, args.workspace.as_deref()).await
        }
        ProjectCommand::SetLocal(args) => {
            cloud_cli::project_set_local(&args.name, args.local_path.as_deref()).await
        }
    }
}

/// Resolve one project row by name or permalink.
async fn project_lookup(
    index: Option<PathBuf>,
    identifier: &str,
) -> std::result::Result<(Store, auto_memory::storage::ProjectRow), String> {
    let Some((index, _user)) = cli_index(index) else {
        return Err("could not resolve the index".to_owned());
    };
    let store = Store::open(&index)
        .await
        .map_err(|error| format!("failed to open index {}: {error}", index.display()))?;
    let project = store
        .projects()
        .await
        .map_err(|error| format!("failed to read projects: {error}"))?
        .into_iter()
        .find(|row| row.name == identifier || row.permalink == identifier)
        .ok_or_else(|| format!("project not found: {identifier}"))?;
    Ok((store, project))
}

/// `project ls --name <name> [path]` — recursively list project files.
async fn project_ls_command(args: ProjectLsArgs) -> ExitCode {
    let ProjectLsArgs { name, path, index } = args;
    let (_, project) = match project_lookup(index, &name).await {
        Ok(target) => target,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let root = PathBuf::from(&project.path);
    if Path::new(&path).is_absolute() {
        eprintln!("Error: Path must be relative to the project root");
        return ExitCode::FAILURE;
    }
    let target = if path.trim().is_empty() {
        root.clone()
    } else {
        root.join(path.trim())
    };
    let canonical_root = match root.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Error: Path not found: {} ({error})", root.display());
            return ExitCode::FAILURE;
        }
    };
    let canonical_target = match target.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Error: Path not found: {} ({error})", target.display());
            return ExitCode::FAILURE;
        }
    };
    if !canonical_target.starts_with(&canonical_root) {
        eprintln!("Error: Path must stay within the project root");
        return ExitCode::FAILURE;
    }
    if !canonical_target.is_dir() {
        eprintln!("Error: Path is not a directory: {}", target.display());
        return ExitCode::FAILURE;
    }

    let mut files: Vec<(u64, String)> = Vec::new();
    for entry in walkdir::WalkDir::new(&canonical_target)
        .into_iter()
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(&canonical_root) else {
            continue;
        };
        let size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        files.push((size, relative.to_string_lossy().replace('\\', "/")));
    }
    files.sort_by(|left, right| left.1.cmp(&right.1));
    if files.is_empty() {
        println!("No files found in {name} (LOCAL)");
        return ExitCode::SUCCESS;
    }
    println!("\nFiles in {name} (LOCAL):");
    for (size, relative) in &files {
        println!("  {size:10} {relative}");
    }
    println!("\nTotal: {} files", files.len());
    ExitCode::SUCCESS
}

/// `project info <name>` — graph statistics for one project.
async fn project_info_command(args: ProjectInfoArgs) -> ExitCode {
    let ProjectInfoArgs { name, index, json } = args;
    let (store, project) = match project_lookup(index, &name).await {
        Ok(target) => target,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let stats = match store.project_stats(project.id).await {
        Ok(stats) => stats,
        Err(error) => {
            eprintln!("Error: failed to read statistics: {error}");
            return ExitCode::FAILURE;
        }
    };
    if json {
        let _ = print_json(&json!({
            "name": project.name,
            "permalink": project.permalink,
            "path": project.path,
            "statistics": {
                "total_entities": stats.entities,
                "total_observations": stats.observations,
                "total_relations": stats.relations,
                "total_unresolved_relations": stats.unresolved_relations,
                "isolated_entities": stats.isolated_entities,
            },
            "embedding_status": Value::Null,
        }));
        return ExitCode::SUCCESS;
    }
    println!("Project: {}", project.name);
    println!("Path:    {}", project.path);
    println!("Permalink: {}", project.permalink);
    println!("Knowledge Graph:");
    println!("  Entities:     {}", stats.entities);
    println!("  Observations: {}", stats.observations);
    println!("  Relations:    {}", stats.relations);
    println!("  Unresolved:   {}", stats.unresolved_relations);
    println!("  Isolated:     {}", stats.isolated_entities);
    ExitCode::SUCCESS
}

/// `project move <name> <new-path>` — update the configured path only.
async fn project_move_command(args: ProjectMoveArgs) -> ExitCode {
    let ProjectMoveArgs {
        name,
        new_path,
        index,
    } = args;
    let (store, project) = match project_lookup(index, &name).await {
        Ok(target) => target,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let expanded = if let Some(rest) = new_path.strip_prefix("~/") {
        std::env::var_os("HOME").map_or_else(
            || PathBuf::from(&new_path),
            |home| PathBuf::from(home).join(rest),
        )
    } else if new_path == "~" {
        std::env::var_os("HOME").map_or_else(|| PathBuf::from(&new_path), PathBuf::from)
    } else {
        PathBuf::from(&new_path)
    };
    let absolute = match std::path::absolute(&expanded) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Error: invalid path {new_path:?}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let path = absolute.to_string_lossy().replace('\\', "/");
    if let Err(error) = store
        .upsert_project(&project.name, &project.permalink, &path)
        .await
    {
        eprintln!("Error moving project: {error}");
        return ExitCode::FAILURE;
    }
    println!("moved project '{}' to {path}", project.name);
    println!();
    println!("IMPORTANT: only the project configuration was updated.");
    println!("Move the project's files to {path} yourself; the old copy is untouched.");
    ExitCode::SUCCESS
}

/// `project add <name> <path>` — register a vault, then index it.
async fn project_add_command(args: ProjectAddArgs) -> ExitCode {
    let ProjectAddArgs {
        name,
        path,
        index,
        permalink,
        no_index,
        default,
        json,
    } = args;
    // Store an absolute, symlink-resolved path. A relative path registered from one
    // working directory would make later commands (and `remove --delete-notes`) resolve
    // against a different directory.
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            return usage(&format!(
                "project path is not a directory: {} ({error})",
                path.display()
            ));
        }
    };
    if !path.is_dir() {
        return usage(&format!(
            "project path is not a directory: {}",
            path.display()
        ));
    }
    let permalink = permalink.unwrap_or_else(|| generate_permalink(&name));
    let Some((index, _user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };

    let mut store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    let existed = matches!(store.project_by_permalink(&permalink).await, Ok(Some(_)));

    // Registering without indexing leaves a project that every query reports as empty,
    // which reads as a bug; index by default and let `--no-index` opt out.
    let indexed = if no_index {
        store
            .upsert_project(&name, &permalink, &path.to_string_lossy())
            .await
            .map(|_| None::<Value>)
    } else {
        match ensure_project(&mut store, &name, &permalink, &path).await {
            Ok(project_id) => store
                .counts(project_id)
                .await
                .map(|counts| Some(serde_json::to_value(counts).unwrap_or(Value::Null))),
            Err(error) => Err(error),
        }
    };
    let indexed = match indexed {
        Ok(indexed) => indexed,
        Err(error) => {
            eprintln!("failed to register project: {error}");
            return ExitCode::FAILURE;
        }
    };

    if json {
        print_json(&json!({
            "name": name,
            "permalink": permalink,
            "path": path.to_string_lossy(),
            "index": index.to_string_lossy(),
            "action": if existed { "updated" } else { "added" },
            "indexed": indexed,
        }))
    } else {
        println!(
            "{} project '{name}' ({permalink}) -> {}",
            if existed { "updated" } else { "added" },
            path.display()
        );
        match indexed {
            Some(counts) => println!(
                "indexed {} entities / {} observations / {} relations into {}",
                counts["entities"],
                counts["observations"],
                counts["relations"],
                index.display()
            ),
            None => println!("not indexed (--no-index)"),
        }
        if default {
            match set_default_project(&permalink) {
                Ok(path) => println!("default project is now {permalink} ({})", path.display()),
                Err(error) => {
                    eprintln!("project registered, but setting the default failed: {error}");
                    return ExitCode::FAILURE;
                }
            }
        }
        ExitCode::SUCCESS
    }
}

/// `project default [<permalink>]` — print or set the default project.
async fn project_default_command(args: ProjectDefaultArgs) -> ExitCode {
    let ProjectDefaultArgs {
        permalink,
        index,
        json,
    } = args;

    let Some(permalink) = permalink else {
        // Read-only path: report what is set, and whether the index actually has it.
        // A dangling default is the failure mode worth surfacing — the config points
        // at a project this index does not know, so `mcp` would exit with
        // `project not found` on every start.
        let current = match auto_memory::config::load_user_config() {
            auto_memory::config::UserConfig::Loaded { config, .. } => config.default_project,
            auto_memory::config::UserConfig::Absent { .. } => None,
            auto_memory::config::UserConfig::Malformed { path, error } => {
                eprintln!("{} is unusable: {error}", path.display());
                return ExitCode::FAILURE;
            }
        };
        let Some(current) = current else {
            if json {
                let _ = print_json(&json!({ "default_project": null }));
            } else {
                println!("no default project set");
                println!("set one with: auto-memory project default <permalink>");
            }
            return ExitCode::SUCCESS;
        };
        let registered = match cli_index(index) {
            Some((index, _)) => match Store::open(&index).await {
                Ok(store) => store
                    .project_by_permalink(&current)
                    .await
                    .ok()
                    .flatten()
                    .is_some(),
                Err(_) => false,
            },
            None => false,
        };
        if json {
            let _ = print_json(&json!({
                "default_project": current,
                "registered": registered,
            }));
        } else {
            println!("{current}");
            if !registered {
                eprintln!(
                    "warning: '{current}' is not registered in this index; \
                     `auto-memory mcp` will fail with `project not found`"
                );
            }
        }
        return ExitCode::SUCCESS;
    };

    // Setting: refuse a permalink the index does not have. Writing it anyway would
    // move the failure to every later command, far from the typo.
    if let Some((index, _)) = cli_index(index) {
        match Store::open(&index).await {
            Ok(store) => match store.project_by_permalink(&permalink).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    eprintln!(
                        "project not found: {permalink}\nrun `auto-memory project list` to see the permalinks this index has"
                    );
                    return ExitCode::FAILURE;
                }
                Err(error) => {
                    eprintln!("failed to read project {permalink}: {error}");
                    return ExitCode::FAILURE;
                }
            },
            Err(error) => {
                eprintln!("failed to open index {}: {error}", index.display());
                return ExitCode::FAILURE;
            }
        }
    }

    match set_default_project(&permalink) {
        Ok(path) => {
            if json {
                let _ = print_json(&json!({
                    "default_project": permalink,
                    "config": path.to_string_lossy(),
                }));
            } else {
                println!("default project is now {permalink} ({})", path.display());
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// One `project list` row: the project, its default marker, and either the
/// index counts or the error that prevented reading them.
struct ProjectListRow {
    name: String,
    permalink: String,
    path: String,
    is_default: bool,
    counts: ProjectListCounts,
}

/// Counts are best-effort: a failure on one project must not hide the list.
enum ProjectListCounts {
    Counted(Counts),
    Unavailable(String),
}

impl ProjectListCounts {
    fn entities(&self) -> i64 {
        match self {
            Self::Counted(counts) => counts.entities,
            Self::Unavailable(_) => 0,
        }
    }
}

impl ProjectListRow {
    /// Keep the documented `--json` shape: counts on success, `error` in their
    /// place when the index could not be read.
    fn to_json(&self) -> Value {
        match &self.counts {
            ProjectListCounts::Counted(counts) => json!({
                "name": self.name.as_str(),
                "permalink": self.permalink.as_str(),
                "path": self.path.as_str(),
                "is_default": self.is_default,
                "entities": counts.entities,
                "observations": counts.observations,
                "relations": counts.relations,
            }),
            ProjectListCounts::Unavailable(error) => json!({
                "name": self.name.as_str(),
                "permalink": self.permalink.as_str(),
                "path": self.path.as_str(),
                "is_default": self.is_default,
                "error": error.as_str(),
            }),
        }
    }
}

/// `project list` — every registered project with its index counts.
async fn project_list_command(args: ProjectListArgs) -> ExitCode {
    let ProjectListArgs { index, json } = args;
    let Some((index, _user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    let store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    let projects = match store.projects().await {
        Ok(projects) => projects,
        Err(error) => {
            eprintln!("failed to read projects: {error}");
            return ExitCode::FAILURE;
        }
    };
    let default_project = match auto_memory::config::load_user_config() {
        auto_memory::config::UserConfig::Loaded { config, .. } => config.default_project,
        _ => None,
    };
    // Counts come per project; a failure there should not hide the project list.
    let mut rows: Vec<ProjectListRow> = Vec::with_capacity(projects.len());
    for project in &projects {
        let is_default = default_project.as_deref() == Some(project.permalink.as_str());
        let counts = match store.counts(project.id).await {
            Ok(counts) => ProjectListCounts::Counted(counts),
            Err(error) => ProjectListCounts::Unavailable(error.to_string()),
        };
        rows.push(ProjectListRow {
            name: project.name.clone(),
            permalink: project.permalink.clone(),
            path: project.path.clone(),
            is_default,
            counts,
        });
    }

    if json {
        let rows: Vec<Value> = rows.iter().map(ProjectListRow::to_json).collect();
        print_json(&json!({ "index": index.to_string_lossy(), "projects": rows }))
    } else {
        if rows.is_empty() {
            println!("no projects registered in {}", index.display());
            // The empty case is where a new user lands first; say what creates one
            // rather than leaving them with a bare negative.
            println!("create one with: auto-memory project add \"<name>\" <vault-dir>");
            return ExitCode::SUCCESS;
        }
        let width = rows
            .iter()
            .map(|row| row.name.len())
            .max()
            .unwrap_or(4)
            .max(4);
        println!(
            "  {:<width$}  {:<7}  {:>8}  {:<24}  path",
            "name", "default", "entities", "permalink"
        );
        for row in &rows {
            let marker = if row.is_default { "*" } else { "" };
            println!(
                "  {:<width$}  {:<7}  {:>8}  {:<24}  {}",
                row.name,
                marker,
                row.counts.entities(),
                row.permalink,
                row.path,
            );
        }
        // The whole point of this table for a first-time user is the permalink
        // column: read commands and the MCP `--project` flag take it, and passing
        // the `name` column instead fails with `project not found`. One line of
        // guidance here is cheaper than that discovery.
        println!();
        println!(
            "Read commands and the MCP server's `--project` take the **permalink** \
             (column 4), not `name`. `*` in the `default` column marks the default project."
        );
        ExitCode::SUCCESS
    }
}

/// `project remove <name>` — unregister a project and drop its derived rows.
///
/// The vault is left alone: it is the source of truth, and deleting a user's notes is
/// not something a project-lifecycle command should ever do.
async fn project_remove_command(args: ProjectRemoveArgs) -> ExitCode {
    let ProjectRemoveArgs {
        identifier,
        index,
        delete_notes,
        delete_local_files,
        yes: _,
        json,
    } = args;
    if delete_local_files {
        return usage(
            "--delete-local-files applies only to cloud projects; use --delete-notes to \
             delete a local project's files",
        );
    }
    let Some((index, _user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    let mut store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    // Accept either the name or the permalink: the reference's CLI takes the name, but
    // the permalink is what every other command here uses to identify a project.
    let permalink = match store.project_by_permalink(&identifier).await {
        Ok(Some(_)) => identifier.clone(),
        _ => generate_permalink(&identifier),
    };
    let project_path = match store.project_by_permalink(&permalink).await {
        Ok(Some(row)) => {
            let path = PathBuf::from(row.path);
            if delete_notes {
                // The caller asked to delete a directory recursively. A legacy relative
                // path would resolve against this process's cwd and could name an
                // unrelated same-named directory.
                if !path.is_absolute() {
                    eprintln!(
                        "refusing to delete the relative vault path {}; re-register the \
                         project with an absolute path first",
                        path.display()
                    );
                    return ExitCode::FAILURE;
                }
                Some(path.canonicalize().unwrap_or(path))
            } else {
                Some(path)
            }
        }
        Ok(None) => None,
        Err(error) => {
            eprintln!("failed to read project: {error}");
            return ExitCode::FAILURE;
        }
    };
    match store.delete_project(&permalink).await {
        Ok(true) => {
            let mut files_deleted = false;
            if delete_notes && let Some(path) = &project_path {
                match std::fs::remove_dir_all(path) {
                    Ok(()) => files_deleted = true,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        eprintln!(
                            "removed the project, but could not delete {}: {error}",
                            path.display()
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            if json {
                print_json(&json!({
                    "name": identifier,
                    "permalink": permalink,
                    "deleted": true,
                    "files_deleted": files_deleted,
                    "path": project_path.as_ref().map(|p| p.to_string_lossy()),
                }))
            } else if files_deleted {
                println!("removed project '{identifier}' ({permalink}) and its files");
                ExitCode::SUCCESS
            } else {
                println!("removed project '{identifier}' ({permalink}); the vault was not touched");
                ExitCode::SUCCESS
            }
        }
        Ok(false) => {
            eprintln!("project not found: {identifier}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("failed to remove project: {error}");
            ExitCode::FAILURE
        }
    }
}

/// One line of the `doctor` report.
struct Check {
    /// Stable machine-readable name (`index`, `vault`, `onnx_runtime`, …).
    name: &'static str,
    /// `ok`, `warn`, or `fail`.
    status: &'static str,
    /// What was found, or what to do about it.
    detail: String,
}

impl Check {
    fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: "ok",
            detail: detail.into(),
        }
    }

    fn warn(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: "warn",
            detail: detail.into(),
        }
    }

    fn fail(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: "fail",
            detail: detail.into(),
        }
    }
}

/// `auto-memory doctor` — report what is usable on this machine.
///
/// The pieces that make semantic search work are the two that are *not* in the box: an
/// ONNX Runtime shared library and a fastembed model cache. Both are optional, both are
/// discovered at run time, and before this command existed there was no way to see what
/// the discovery had actually chosen — a missing model surfaced as a one-line error
/// buried in whichever command needed it.
///
/// Exit code is `1` when a check *failed* (an index or vault that was named and is
/// unusable, a named project that is not registered). Missing semantic search is a
/// warning, not a failure: text search, context, schema, and the MCP server do not need
/// it, and treating an optional capability as a broken installation would make the
/// command useless in exactly the setups it exists for.
async fn doctor_command(args: DoctorArgs) -> ExitCode {
    let DoctorArgs {
        index,
        vault,
        project,
        model_cache: cache_dir,
        onnx_runtime,
        json,
    } = args;
    let mut checks = Vec::new();

    // --- configuration ---------------------------------------------------------
    //
    // First, because every later check depends on the values it supplies: "which
    // index is it even looking at" is the question a wrong-path report usually
    // answers, and the origin is the part the user cannot see from the flags.
    let user = load_user_config();
    checks.push(match &user {
        UserConfig::Malformed { path, error } => {
            Check::fail("config", format!("{} is unusable: {error}", path.display()))
        }
        other => Check::ok("config", other.describe()),
    });
    let resolved = resolve_index(index, index_from_environment(), &user);

    // --- index -----------------------------------------------------------------
    //
    // `Store::open` creates a missing index, so `doctor` must not call it on a path that
    // does not exist: a diagnostic that writes is a diagnostic you cannot trust.
    let index = resolved.value;
    let index_label = format!("{} (from {})", index.display(), resolved.origin);
    let store = if index.exists() {
        match Store::open(&index).await {
            Ok(store) => {
                checks.push(Check::ok("index", index_label));
                Some(store)
            }
            Err(error) => {
                checks.push(Check::fail(
                    "index",
                    format!("{}: {error}", index.display()),
                ));
                None
            }
        }
    } else {
        checks.push(Check::warn(
            "index",
            format!(
                "{index_label} does not exist yet — run `auto-memory project add <name> <path>` \
                 or `auto-memory reindex --vault <dir>`"
            ),
        ));
        None
    };
    if let Some(store) = &store {
        match store.schema_version().await {
            Ok(version) => checks.push(Check::ok(
                "schema",
                format!(
                    "version {version} (this build writes {})",
                    auto_memory::storage::schema::SCHEMA_VERSION
                ),
            )),
            Err(error) => checks.push(Check::fail("schema", error.to_string())),
        }
        match store.projects().await {
            Ok(projects) if projects.is_empty() => checks.push(Check::warn(
                "projects",
                "none registered — run `auto-memory project add <name> <path>`",
            )),
            Ok(projects) => checks.push(Check::ok(
                "projects",
                format!(
                    "{}: {}",
                    projects.len(),
                    projects
                        .iter()
                        .map(|project| project.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
            Err(error) => checks.push(Check::fail("projects", error.to_string())),
        }
    }

    let suggested_project = if project.is_some() {
        project.clone()
    } else if let Some(resolved) = resolve_project(None, None, &user) {
        Some(resolved.value)
    } else if let Some(store) = &store {
        match store.projects().await {
            Ok(projects) if projects.len() == 1 => projects.first().map(|row| row.name.clone()),
            _ => None,
        }
    } else {
        None
    };
    checks.push(codex_mcp_check(
        &index,
        vault.as_deref(),
        suggested_project.as_deref(),
    ));
    checks.push(codex_hooks_check());
    checks.push(claude_mcp_check(
        &index,
        vault.as_deref(),
        suggested_project.as_deref(),
    ));
    checks.push(claude_hooks_check());

    // --- vault and project (only when named) -----------------------------------
    if let Some(vault) = vault {
        if vault.is_dir() {
            let mut files = Vec::new();
            collect_files(&vault, &mut files);
            let markdown = files
                .iter()
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .count();
            if markdown == 0 {
                checks.push(Check::warn(
                    "vault",
                    format!("{} holds no markdown files", vault.display()),
                ));
            } else {
                checks.push(Check::ok(
                    "vault",
                    format!("{}: {markdown} markdown files", vault.display()),
                ));
            }
        } else {
            checks.push(Check::fail(
                "vault",
                format!("{} is not a directory", vault.display()),
            ));
        }
    }
    if let (Some(permalink), Some(store)) = (project.as_deref(), store.as_ref()) {
        match store
            .project_by_permalink(&generate_permalink(permalink))
            .await
        {
            Ok(Some(project)) => match store.counts(project.id).await {
                Ok(counts) if counts.entities == 0 => checks.push(Check::warn(
                    "project",
                    format!("'{}' is registered but its index is empty", project.name),
                )),
                Ok(counts) => checks.push(Check::ok(
                    "project",
                    format!(
                        "'{}': {} entities / {} observations / {} relations",
                        project.name, counts.entities, counts.observations, counts.relations
                    ),
                )),
                Err(error) => checks.push(Check::fail("project", error.to_string())),
            },
            Ok(None) => checks.push(Check::fail(
                "project",
                format!("'{permalink}' is not registered in {}", index.display()),
            )),
            Err(error) => checks.push(Check::fail("project", error.to_string())),
        }
    }

    // --- semantic search --------------------------------------------------------
    match resolve_onnx_runtime(onnx_runtime.as_deref()) {
        Some(path) => checks.push(Check::ok("onnx_runtime", format!("{}", path.display()))),
        None => {
            let searched: Vec<String> = onnx_runtime_search_paths()
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            checks.push(Check::warn(
                "onnx_runtime",
                format!(
                    "not found — semantic search is unavailable. Set {} to the library, or \
                     searched: {}",
                    auto_memory::runtime::ONNX_RUNTIME_ENV,
                    searched.join(", ")
                ),
            ));
        }
    }

    let cache = model_cache(cache_dir.as_deref());
    match reference_model_dir(&cache) {
        Some(model_dir) => checks.push(Check::ok(
            "model_cache",
            format!("{} ({})", cache.display(), model_dir.display()),
        )),
        None => {
            let roots: Vec<String> = model_cache_search_paths()
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            checks.push(Check::warn(
                "model_cache",
                format!(
                    "no {REFERENCE_MODEL_REPO} snapshot in {} — point --model-cache (or {}) at \
                     one, or searched: {}",
                    cache.display(),
                    auto_memory::runtime::MODEL_CACHE_ENV,
                    roots.join(", ")
                ),
            ));
        }
    }
    // The reranker is off by default, so a missing model is information, not a warning
    // worth acting on.
    if auto_memory::runtime::reference_rerank_dir(&cache).is_some() {
        checks.push(Check::ok("reranker_model", format!("{}", cache.display())));
    } else {
        checks.push(Check::warn(
            "reranker_model",
            "not installed (only needed for --reranker)",
        ));
    }

    // --- report -----------------------------------------------------------------
    let failed = checks.iter().any(|check| check.status == "fail");
    if json {
        let payload = json!({
            "ok": !failed,
            "checks": checks
                .iter()
                .map(|check| json!({
                    "name": check.name,
                    "status": check.status,
                    "detail": check.detail,
                }))
                .collect::<Vec<_>>(),
        });
        // The exit code has to survive the JSON surface too: `--json` is what a script
        // consumes, and it reads the status before it reads the body.
        let printed = print_json(&payload);
        return if failed {
            eprintln!("auto-memory doctor: at least one check failed");
            ExitCode::FAILURE
        } else {
            printed
        };
    }
    let width = checks
        .iter()
        .map(|check| check.name.len())
        .max()
        .unwrap_or(4);
    for check in &checks {
        let marker = match check.status {
            "ok" => "ok  ",
            "warn" => "warn",
            _ => "FAIL",
        };
        println!("{marker}  {:<width$}  {}", check.name, check.detail);
    }
    if failed {
        eprintln!("auto-memory doctor: at least one check failed");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Report whether Codex has the Auto Memory MCP server registered.
///
/// This is advisory: Auto Memory can be used by other MCP clients, and doctor must
/// never modify a user's Codex configuration. The executable is intentionally checked
/// separately from the server name: `auto-memory-rs` is the server/project identity,
/// while the installed executable is named `auto-memory`.
fn codex_mcp_check(index: &Path, vault: Option<&Path>, project: Option<&str>) -> Check {
    let config = codex_config_path();
    if !config.is_file() {
        return Check::warn(
            "codex_mcp",
            format!(
                "not configured at {}; run `{}`",
                config.display(),
                codex_mcp_add_command(index, vault, project)
            ),
        );
    }

    let text = match std::fs::read_to_string(&config) {
        Ok(text) => text,
        Err(error) => {
            return Check::warn(
                "codex_mcp",
                format!("cannot read {}: {error}", config.display()),
            );
        }
    };
    let document = match text.parse::<toml::Value>() {
        Ok(document) => document,
        Err(error) => {
            return Check::warn(
                "codex_mcp",
                format!("cannot parse {}: {error}", config.display()),
            );
        }
    };
    let servers = document.get("mcp_servers").and_then(toml::Value::as_table);
    let server = servers.and_then(|servers| servers.get("auto-memory-rs"));
    let Some(server) = server.and_then(toml::Value::as_table) else {
        let alternate = servers
            .and_then(|servers| servers.get("auto-memory"))
            .is_some();
        let hint = if alternate {
            "found `mcp_servers.auto-memory`; use the canonical server name `auto-memory-rs`"
        } else {
            "add `[mcp_servers.auto-memory-rs]`"
        };
        return Check::warn(
            "codex_mcp",
            format!(
                "Auto Memory MCP is not registered in {}; {hint}. Run `{}`",
                config.display(),
                codex_mcp_add_command(index, vault, project)
            ),
        );
    };

    let Some(command) = server.get("command").and_then(toml::Value::as_str) else {
        return Check::warn(
            "codex_mcp",
            format!(
                "`mcp_servers.auto-memory-rs` has no command in {}",
                config.display()
            ),
        );
    };
    let executable = Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command);
    if executable != "auto-memory" {
        return Check::warn(
            "codex_mcp",
            format!(
                "`mcp_servers.auto-memory-rs.command` is `{command}`; use the `auto-memory` binary"
            ),
        );
    }
    Check::ok(
        "codex_mcp",
        format!(
            "mcp_servers.auto-memory-rs in {} (command: {command})",
            config.display()
        ),
    )
}

fn codex_config_path() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")))
        .unwrap_or_else(|| PathBuf::from(".codex"))
        .join("config.toml")
}

fn codex_hooks_check() -> Check {
    let codex_home = codex_config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(".codex"));
    let config = codex_home.join("config.toml");
    let plugin_entries = codex_plugin_entries(&config);
    let mut configured = Vec::new();
    let mut scopes = vec![codex_home.clone()];
    if let Ok(cwd) = std::env::current_dir() {
        scopes.extend(cwd.ancestors().map(|path| path.join(".codex")));
    }
    for scope in scopes {
        for path in [scope.join("hooks.json"), scope.join("config.toml")] {
            if file_configures_auto_memory_hook(&path) {
                configured.push(path);
            }
        }
    }

    let mut plugin_hooks = Vec::new();
    let cache = codex_home.join("plugins/cache");
    for (entry_name, enabled) in &plugin_entries {
        if !enabled {
            continue;
        }
        let Some((plugin_name, marketplace_name)) = entry_name.split_once('@') else {
            continue;
        };
        if plugin_name != "auto-memory-rs" {
            continue;
        }
        let plugin_cache = cache.join(marketplace_name).join(plugin_name);
        if let Ok(versions) = std::fs::read_dir(plugin_cache) {
            for version in versions.flatten() {
                let hooks = version.path().join("hooks/hooks.json");
                if hooks.is_file() {
                    plugin_hooks.push(hooks);
                }
            }
        }
    }

    if !plugin_entries.is_empty() {
        let enabled_entries = plugin_entries
            .iter()
            .filter(|(_, enabled)| *enabled)
            .collect::<Vec<_>>();
        let entry_details = plugin_entries
            .iter()
            .map(|(name, enabled)| format!("{name} (enabled = {enabled})"))
            .collect::<Vec<_>>()
            .join(", ");
        if enabled_entries.is_empty() && configured.is_empty() {
            return Check::warn(
                "codex_hooks",
                format!(
                    "Auto Memory Codex plugin is registered but disabled in {}: {entry_details}. Enable it from Codex `/plugins`, or set `[plugins.\"auto-memory-rs@auto-memory\"]` to `enabled = true`.",
                    config.display()
                ),
            );
        }
        if !enabled_entries.is_empty() && plugin_hooks.is_empty() && configured.is_empty() {
            return Check::warn(
                "codex_hooks",
                format!(
                    "Auto Memory Codex plugin is enabled in {} ({entry_details}), but its installed hooks/hooks.json was not found under {}. Reinstall it with: {}",
                    config.display(),
                    cache.display(),
                    codex_plugin_install_hint()
                ),
            );
        }
    } else if plugin_hooks.is_empty() && configured.is_empty() {
        return Check::warn(
            "codex_hooks",
            format!(
                "Auto Memory Codex plugin is not registered in {}; install it with: {}. Then enable `[plugins.\"auto-memory-rs@auto-memory\"]` with `enabled = true` (or install it from Codex `/plugins`). User/project hook files and plugin cache were also checked.",
                config.display(),
                codex_plugin_install_hint()
            ),
        );
    }

    if !configured.is_empty() || !plugin_hooks.is_empty() {
        let paths = configured
            .iter()
            .chain(plugin_hooks.iter())
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Check::ok(
            "codex_hooks",
            format!(
                "Auto Memory hook definitions found: {paths}. Plugin entry: {}. Declares SessionStart briefing/checkpoint prompt and PreCompact; Codex hook trust must still be approved.",
                if plugin_entries.is_empty() {
                    "not registered (hooks found from another source)".to_owned()
                } else {
                    plugin_entries
                        .iter()
                        .map(|(name, enabled)| format!("{name} enabled={enabled}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ),
        );
    }

    Check::warn(
        "codex_hooks",
        format!(
            "no Auto Memory hooks found in user/project hooks.json or config.toml, or the installed plugin cache under {}. Install/enable the `auto-memory-rs` Codex plugin and review its hook trust; SessionStart supplies the brief/checkpoint prompt. Codex ignores PreCompact stdout.",
            cache.display()
        ),
    )
}

fn codex_plugin_entries(config: &Path) -> Vec<(String, bool)> {
    let Ok(contents) = std::fs::read_to_string(config) else {
        return Vec::new();
    };
    let Ok(document) = contents.parse::<toml::Value>() else {
        return Vec::new();
    };
    document
        .get("plugins")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|plugins| plugins.iter())
        .filter(|(name, _)| name.split('@').next() == Some("auto-memory-rs"))
        .map(|(name, config)| {
            let enabled = config
                .get("enabled")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            (name.clone(), enabled)
        })
        .collect()
}

fn codex_plugin_install_hint() -> String {
    let root = std::env::current_dir()
        .ok()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| ".".to_owned());
    format!(
        "`codex plugin marketplace add {root}`; then run `/plugins` in Codex and install `auto-memory-rs` from the `auto-memory` marketplace"
    )
}

// --- Claude Code integration checks ---

/// One installed — or merely enabled — Claude Code copy of the Auto Memory plugin.
struct ClaudeInstall {
    id: String,
    enabled: bool,
    scope: Option<String>,
    version: Option<String>,
    path: Option<PathBuf>,
}

/// What Claude Code's settings and installed-plugin registry say about Auto Memory.
struct ClaudeState {
    settings_path: PathBuf,
    installs: Vec<ClaudeInstall>,
    plugin_configs: serde_json::Map<String, Value>,
    auto_memory: serde_json::Map<String, Value>,
}

impl ClaudeState {
    fn enabled(&self) -> impl Iterator<Item = &ClaudeInstall> {
        self.installs.iter().filter(|install| install.enabled)
    }

    fn options(&self, id: &str) -> Option<&serde_json::Map<String, Value>> {
        self.plugin_configs
            .get(id)
            .and_then(|config| config.get("options"))
            .and_then(Value::as_object)
    }
}

fn claude_config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude")))
        .unwrap_or_else(|| PathBuf::from(".claude"))
}

fn is_auto_memory_plugin_id(id: &str) -> bool {
    id.split('@').next() == Some("auto-memory-rs")
}

fn read_json_object(path: &Path) -> Option<serde_json::Map<String, Value>> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(&text).ok()? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

fn claude_plugin_state() -> ClaudeState {
    let config_dir = claude_config_dir();
    let settings_path = config_dir.join("settings.json");
    let mut enabled_plugins = serde_json::Map::new();
    let mut plugin_configs = serde_json::Map::new();
    let mut auto_memory = serde_json::Map::new();
    let mut settings_sources = vec![settings_path.clone()];
    settings_sources.extend(claude_project_settings_paths());
    for path in settings_sources {
        let Some(settings) = read_json_object(&path) else {
            continue;
        };
        if let Some(plugins) = settings.get("enabledPlugins").and_then(Value::as_object) {
            enabled_plugins.extend(plugins.clone());
        }
        if let Some(configs) = settings.get("pluginConfigs").and_then(Value::as_object) {
            plugin_configs.extend(configs.clone());
        }
        if let Some(mapping) = settings.get("autoMemory").and_then(Value::as_object) {
            auto_memory.extend(mapping.clone());
        }
    }

    let mut installs = Vec::new();
    let installed_path = config_dir.join("plugins").join("installed_plugins.json");
    if let Some(plugins) = read_json_object(&installed_path)
        .as_ref()
        .and_then(|document| document.get("plugins"))
        .and_then(Value::as_object)
    {
        for (id, entries) in plugins {
            if !is_auto_memory_plugin_id(id) {
                continue;
            }
            let entries = entries
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![entries.clone()]);
            for entry in entries {
                let object = entry.as_object();
                installs.push(ClaudeInstall {
                    id: id.clone(),
                    enabled: enabled_plugins
                        .get(id)
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    scope: object
                        .and_then(|object| object.get("scope"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    version: object
                        .and_then(|object| object.get("version"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    path: object
                        .and_then(|object| object.get("installPath"))
                        .and_then(Value::as_str)
                        .map(PathBuf::from),
                });
            }
        }
    }
    // `enabledPlugins` can name a plugin whose install record is absent after a
    // partial install; keep it visible so the report can call it incomplete.
    for (id, enabled) in &enabled_plugins {
        if is_auto_memory_plugin_id(id)
            && enabled.as_bool().unwrap_or(false)
            && !installs.iter().any(|install| &install.id == id)
        {
            installs.push(ClaudeInstall {
                id: id.clone(),
                enabled: true,
                scope: None,
                version: None,
                path: None,
            });
        }
    }

    ClaudeState {
        settings_path,
        installs,
        plugin_configs,
        auto_memory,
    }
}

/// The nearest project-level `.claude/settings.json` and `settings.local.json`.
///
/// Claude Code resolves project settings from the checkout; the user settings are
/// merged first by [`claude_plugin_state`], and these override them.
fn claude_project_settings_paths() -> Vec<PathBuf> {
    let Ok(cwd) = std::env::current_dir() else {
        return Vec::new();
    };
    let config_dir = claude_config_dir();
    let user_settings = config_dir.join("settings.json");
    let user_local = config_dir.join("settings.local.json");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for ancestor in cwd.ancestors() {
        // `~/.claude` is user-level config, not a project mapping: it is already
        // loaded first, and must not be re-read as a higher-precedence project.
        if home.as_ref().is_some_and(|home| ancestor == home) {
            break;
        }
        let settings = ancestor.join(".claude/settings.json");
        let local = ancestor.join(".claude/settings.local.json");
        if settings == user_settings || settings == user_local {
            continue;
        }
        if settings.is_file() || local.is_file() {
            return [settings, local]
                .into_iter()
                .filter(|path| path.is_file())
                .collect();
        }
    }
    Vec::new()
}

fn claude_mcp_check(index: &Path, vault: Option<&Path>, project: Option<&str>) -> Check {
    let state = claude_plugin_state();
    if let Some((server, path)) = claude_manual_mcp_server() {
        return Check::ok(
            "claude_mcp",
            format!("MCP server `{server}` found in {}", path.display()),
        );
    }

    let enabled = state.enabled().collect::<Vec<_>>();
    let mut problems = Vec::new();
    for install in &enabled {
        match claude_plugin_mcp_problem(&state, install) {
            Ok(detail) => return Check::ok("claude_mcp", detail),
            Err(problem) => problems.push(problem),
        }
    }
    if !problems.is_empty() {
        return Check::warn("claude_mcp", problems.join("; "));
    }

    if !state.installs.is_empty() {
        let ids = state
            .installs
            .iter()
            .filter(|install| !install.enabled)
            .map(|install| install.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Check::warn(
            "claude_mcp",
            format!(
                "Auto Memory Claude plugin is installed but disabled ({ids}); run `claude plugin enable <plugin@marketplace>` or enable it from `/plugin`"
            ),
        );
    }

    Check::warn(
        "claude_mcp",
        format!(
            "Auto Memory MCP is not configured for Claude Code. {}",
            claude_plugin_install_hint(index, vault, project)
        ),
    )
}

/// A fully usable enabled plugin, or the first thing that makes it unusable.
fn claude_plugin_mcp_problem(
    state: &ClaudeState,
    install: &ClaudeInstall,
) -> Result<String, String> {
    let Some(path) = install.path.as_ref() else {
        return Err(format!(
            "{} is enabled but has no install path; run `claude plugin update {}` or reinstall it",
            install.id, install.id
        ));
    };
    if !path.is_dir() {
        return Err(format!(
            "{} is enabled but its install path {} does not exist; run `claude plugin update {}` or reinstall it",
            install.id,
            path.display(),
            install.id
        ));
    }
    let manifest_path = path.join(".claude-plugin").join("plugin.json");
    let Some(manifest) = read_json_object(&manifest_path) else {
        return Err(format!(
            "{} has no readable {}; reinstall the plugin",
            install.id,
            manifest_path.display()
        ));
    };
    if !manifest
        .get("mcpServers")
        .and_then(Value::as_object)
        .is_some_and(|servers| !servers.is_empty())
    {
        return Err(format!(
            "{} does not declare an MCP server in {}; update or reinstall it",
            install.id,
            manifest_path.display()
        ));
    }
    let Some(options) = state.options(&install.id) else {
        return Err(format!(
            "{} has no plugin options configured; run `claude plugin configure {}`",
            install.id, install.id
        ));
    };
    let missing = ["binary", "vault", "index", "project"]
        .into_iter()
        .filter(|key| {
            options
                .get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .is_none_or(str::is_empty)
        })
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!(
            "{} has unset options: {}; run `claude plugin configure {}`",
            install.id,
            missing.join(", "),
            install.id
        ));
    }
    let binary = options
        .get("binary")
        .and_then(Value::as_str)
        .unwrap_or("auto-memory")
        .trim();
    if let Some(problem) = claude_binary_problem(binary) {
        return Err(format!("{}: {problem}", install.id));
    }
    let project = options
        .get("project")
        .and_then(Value::as_str)
        .unwrap_or("(unset)");
    let index_arg = options
        .get("index")
        .and_then(Value::as_str)
        .unwrap_or("(unset)");
    Ok(format!(
        "plugin {} ({}, v{}) provides mcpServers.auto-memory; binary `{binary}`, project `{project}`, index {index_arg}",
        install.id,
        install.scope.as_deref().unwrap_or("unknown scope"),
        install.version.as_deref().unwrap_or("unknown version"),
    ))
}

fn claude_binary_problem(binary: &str) -> Option<String> {
    let path = Path::new(binary);
    if path.is_absolute() {
        return (!path.is_file()).then(|| format!("configured binary `{binary}` does not exist"));
    }
    if path.components().count() > 1 {
        return Some(format!(
            "configured binary `{binary}` is not an absolute path"
        ));
    }
    let found = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| directory.join(binary).is_file())
    });
    (!found).then(|| format!("configured binary `{binary}` is not on PATH"))
}

fn claude_manual_mcp_server() -> Option<(String, PathBuf)> {
    let mut candidates = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".claude.json"));
    }
    let cwd = std::env::current_dir().ok();
    if let Some(cwd) = cwd.as_ref() {
        for ancestor in cwd.ancestors() {
            candidates.push(ancestor.join(".mcp.json"));
        }
    }
    for path in candidates {
        let Some(document) = read_json_object(&path) else {
            continue;
        };
        if let Some(name) = auto_memory_mcp_server(document.get("mcpServers")) {
            return Some((name, path));
        }
        let Some(projects) = document.get("projects").and_then(Value::as_object) else {
            continue;
        };
        for (directory, config) in projects {
            let matches = cwd.as_ref().is_some_and(|cwd| {
                let directory = Path::new(directory);
                cwd == directory || cwd.starts_with(directory)
            });
            if matches && let Some(name) = auto_memory_mcp_server(config.get("mcpServers")) {
                return Some((name, path));
            }
        }
    }
    None
}

fn auto_memory_mcp_server(servers: Option<&Value>) -> Option<String> {
    servers?.as_object()?.iter().find_map(|(name, spec)| {
        (name.contains("auto-memory") || spec.to_string().contains("auto-memory"))
            .then(|| name.clone())
    })
}

fn claude_hooks_check() -> Check {
    let state = claude_plugin_state();
    let mut sources = Vec::new();
    for path in claude_settings_paths(&state) {
        if file_configures_auto_memory_hook(&path) {
            sources.push(path);
        }
    }
    let enabled = state.enabled().collect::<Vec<_>>();
    for install in &enabled {
        let Some(path) = install
            .path
            .as_ref()
            .map(|path| path.join("hooks").join("hooks.json"))
        else {
            continue;
        };
        if claude_hooks_complete(&path) {
            sources.push(path);
        }
    }
    if !sources.is_empty() {
        let paths = sources
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Check::ok(
            "claude_hooks",
            format!(
                "Auto Memory hook definitions found: {paths}. {} SessionStart supplies the brief; PreCompact records the event and writes the extractive checkpoint.",
                claude_auto_memory_mapping(&state)
            ),
        );
    }

    if enabled.is_empty() && !state.installs.is_empty() {
        let details = state
            .installs
            .iter()
            .map(|install| match install.path.as_ref() {
                Some(path) => format!("{} ({})", install.id, path.display()),
                None => install.id.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Check::warn(
            "claude_hooks",
            format!(
                "Auto Memory Claude plugin is installed but disabled ({details}); run `claude plugin enable <plugin@marketplace>` or enable it from `/plugin`"
            ),
        );
    }
    if !enabled.is_empty() {
        let ids = enabled
            .iter()
            .map(|install| install.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Check::warn(
            "claude_hooks",
            format!(
                "Auto Memory Claude plugin is enabled ({ids}) but its install path has no hooks/hooks.json with SessionStart and PreCompact; run `claude plugin update <plugin@marketplace>` or reinstall it"
            ),
        );
    }

    Check::warn(
        "claude_hooks",
        "no Auto Memory hooks found in Claude Code settings or an installed plugin. Install the plugin with `claude plugin install auto-memory-rs@auto-memory` (see `plugins/claude/README.md`); SessionStart supplies the brief and PreCompact records compaction.",
    )
}

fn claude_settings_paths(state: &ClaudeState) -> Vec<PathBuf> {
    let mut paths = vec![state.settings_path.clone()];
    paths.extend(claude_project_settings_paths());
    paths
}

fn claude_hooks_complete(path: &Path) -> bool {
    let Some(document) = read_json_object(path) else {
        return false;
    };
    let Some(hooks) = document.get("hooks").and_then(Value::as_object) else {
        return false;
    };
    ["SessionStart", "PreCompact"]
        .iter()
        .all(|event| hooks.contains_key(*event))
}

fn claude_auto_memory_mapping(state: &ClaudeState) -> String {
    state
        .auto_memory
        .get("primaryProject")
        .and_then(Value::as_str)
        .map(|project| format!("autoMemory.primaryProject is `{project}`."))
        .unwrap_or_else(|| {
            "No autoMemory.primaryProject is mapped; the plugin project option or auto-memory default_project supplies it.".to_owned()
        })
}

fn claude_plugin_install_hint(index: &Path, vault: Option<&Path>, project: Option<&str>) -> String {
    let root = std::env::current_dir()
        .ok()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| ".".to_owned());
    let mut install = format!(
        "`claude plugin marketplace add {root}`, then `claude plugin install auto-memory-rs@auto-memory --config binary=auto-memory --config index={}`",
        index.display()
    );
    if let Some(vault) = vault {
        install.push_str(&format!(" --config vault={}", vault.display()));
    }
    if let Some(project) = project {
        install.push_str(&format!(" --config project={project}"));
    }
    install.push('`');
    install
}

fn file_configures_auto_memory_hook(path: &Path) -> bool {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return false;
    };
    contents.contains("auto-memory hook")
        || contents.contains("session_start.sh")
        || contents.contains("pre_compact.sh")
}

fn codex_mcp_add_command(index: &Path, vault: Option<&Path>, project: Option<&str>) -> String {
    let mut command = format!(
        "codex mcp add auto-memory-rs -- auto-memory mcp --index {}",
        index.display()
    );
    if let Some(vault) = vault {
        command.push_str(&format!(" --vault {}", vault.display()));
    }
    if let Some(project) = project {
        command.push_str(&format!(" --project {project}"));
    }
    command
}

/// Every file under `directory`, recursively.
fn collect_files(directory: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn parse_command(path: &Path) -> ExitCode {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            eprintln!("failed to read {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    };
    match auto_memory::markdown::parse_document(path, &content) {
        Ok(document) => print_json(&document),
        Err(error) => {
            eprintln!("failed to parse {}: {error}", path.display());
            ExitCode::FAILURE
        }
    }
}

async fn reindex_command(args: ReindexArgs) -> ExitCode {
    let ReindexArgs {
        vault,
        index,
        project,
        full,
        search,
        embeddings,
        embed,
    } = args;
    // Reference flag resolution: neither flag means the text pass plus vectors when a
    // semantic runtime is configured; either flag alone runs only that side.
    let runtime_configured = embed.embedding_fixture.is_some()
        || embed.model_cache.is_some()
        || embed.onnx_runtime.is_some();
    let run_embeddings = embeddings || (!search && !embeddings && runtime_configured);
    let run_text = search || !embeddings;
    let provider = if run_embeddings {
        match embedding_provider(&embed) {
            Ok(provider) => Some(provider),
            Err(message) => {
                eprintln!("Error: {message}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let Some((index, user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    let mut store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    // Reference `bm reindex`: a named project (or vault) scopes the run; otherwise
    // every registered project is reindexed.
    let named_target = project.is_some() || vault.is_some();
    let targets: Vec<(String, String, PathBuf)> = if named_target {
        match resolve_project_target(&store, &user, project, vault).await {
            Ok(target) => vec![target],
            Err(message) => return usage(&message),
        }
    } else {
        let rows = match store.projects().await {
            Ok(rows) => rows,
            Err(error) => return usage(&format!("failed to read projects: {error}")),
        };
        if rows.is_empty() {
            return usage(&no_project_message(&store).await);
        }
        rows.into_iter()
            .map(|row| (row.name, row.permalink, PathBuf::from(row.path)))
            .collect()
    };
    let aggregate = targets.len() > 1;
    let behavior = user.values().cloned().unwrap_or_default();
    let mut projects = Vec::new();
    let mut single_text = None;
    let mut single_embedding = None;

    for (name, permalink, vault) in targets {
        // An absent vault (unmounted, moved, typo) must never read as "every note was
        // deleted": reconcile would prune the whole project.
        if !vault.is_dir() {
            eprintln!(
                "vault for project {name} is not a directory: {}; refusing to scan and \
                 leaving the index unchanged",
                vault.display()
            );
            return ExitCode::FAILURE;
        }
        let project_id = match store
            .upsert_project(&name, &permalink, &vault.to_string_lossy())
            .await
        {
            Ok(id) => id,
            Err(error) => {
                eprintln!("failed to register project {name}: {error}");
                return ExitCode::FAILURE;
            }
        };
        let mut service = IndexService::new(
            &mut store,
            project_id,
            &vault,
            IndexOptions::new(&permalink).with_config(&behavior),
        );

        // An embeddings-only pass still needs current text rows, so reconcile first
        // without reporting that prerequisite pass.
        if embeddings
            && !run_text
            && let Err(error) = service.reconcile().await
        {
            eprintln!("incremental reindex failed for {name}: {error}");
            return ExitCode::FAILURE;
        }

        let text_report = if run_text {
            let result = if full {
                service.full_rebuild().await.map(|report| json!(report))
            } else {
                service.reconcile().await.map(|report| json!(report))
            };
            match result {
                Ok(report) => Some(report),
                Err(error) => {
                    eprintln!(
                        "{} reindex failed for {name}: {error}",
                        if full { "full" } else { "incremental" }
                    );
                    return ExitCode::FAILURE;
                }
            }
        } else {
            None
        };

        let embedding_report = if run_embeddings {
            let provider = provider.as_ref().expect("provider built above");
            match service.reindex_embeddings(provider.as_ref()).await {
                Ok(report) => Some(json!(report)),
                Err(error) => {
                    eprintln!("embedding reindex failed for {name}: {error}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            None
        };

        if aggregate {
            projects.push(json!({
                "project": name,
                "permalink": permalink,
                "index": text_report,
                "embeddings": embedding_report,
            }));
        } else {
            single_text = text_report;
            single_embedding = embedding_report;
        }
    }

    if aggregate {
        return print_json(&json!({ "projects": projects }));
    }
    match (single_text, single_embedding) {
        (Some(text), Some(embedding)) => {
            print_json(&json!({ "index": text, "embeddings": embedding }))
        }
        (Some(text), None) => print_json(&text),
        (None, Some(embedding)) => print_json(&embedding),
        (None, None) => ExitCode::SUCCESS,
    }
}

/// `mcp --vault <dir> --index <db>`: serve the MCP tools on stdio or Streamable HTTP.
///
/// stdout carries protocol frames only; diagnostics go to stderr, so a client can
/// pipe the process directly. The stdio transport is the async one (`serve_async`),
/// so the signal handler can stop the loop between frames instead of killing a
/// request mid-write. `--http` swaps in the Streamable HTTP transport (served by
/// `rmcp` + `axum`), which stays up until the same shutdown signal arrives.
async fn mcp_command(args: McpArgs) -> ExitCode {
    let McpArgs {
        vault,
        index,
        project,
        project_dir,
        http,
        transport,
        host,
        port,
        path,
        tls_cert,
        tls_key,
        auth_token,
        auth_token_file,
        read_only,
        allow_host,
        allow_origin,
        no_embeddings,
        embed,
        rerank,
    } = args;
    let transport = match transport.as_deref() {
        Some("stdio") => McpTransport::Stdio,
        Some("streamable-http") | Some("http") => McpTransport::Http,
        Some("sse") => McpTransport::Sse,
        Some(other) => {
            return usage(&format!(
                "unknown transport: {other} (expected stdio, streamable-http, or sse)"
            ));
        }
        None if http => McpTransport::Http,
        None => McpTransport::Stdio,
    };
    let tls = match (tls_cert, tls_key) {
        (None, None) => None,
        (Some(cert), Some(key)) => Some(TlsConfig::new(cert, key)),
        _ => return usage("--tls-cert and --tls-key must be used together"),
    };
    if tls.is_some() && transport == McpTransport::Stdio {
        return usage(
            "--tls-cert/--tls-key require an HTTP transport \
             (--http, --transport streamable-http, or --transport sse)",
        );
    }
    let auth = match (auth_token, auth_token_file) {
        (None, None) => None,
        (Some(token), None) => Some(match AuthToken::new(token) {
            Ok(auth) => auth,
            Err(error) => return usage(&error.to_string()),
        }),
        (None, Some(path)) => Some(match AuthToken::from_file(&path) {
            Ok(auth) => auth,
            Err(error) => return usage(&error.to_string()),
        }),
        (Some(_), Some(_)) => {
            return usage("--auth-token and --auth-token-file are mutually exclusive");
        }
    };
    if auth.is_some() && transport == McpTransport::Stdio {
        return usage(
            "--auth-token/--auth-token-file require an HTTP transport \
             (--http, --transport streamable-http, or --transport sse)",
        );
    }
    // A Codex session starts its MCP server in the session cwd, so the same
    // `.codex/auto-memory.json` mapping that briefs the hook can also pin the
    // server without repeating the project in static MCP argv.
    let mapped_project = if project.is_none() {
        project_from_codex_mapping(project_dir.as_deref())
    } else {
        None
    };
    // An explicit `--project` and a repository mapping are equally deliberate
    // single-project scopes.
    let constrained = project.is_some() || mapped_project.is_some();
    let project = project.or(mapped_project);
    let Some((index, user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    let mut store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    let (name, permalink, vault) = match resolve_project_target(&store, &user, project, vault).await
    {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let project_id = match ensure_project(&mut store, &name, &permalink, &vault).await {
        Ok(project_id) => project_id,
        Err(error) => {
            eprintln!("failed to prepare the project: {error}");
            return ExitCode::FAILURE;
        }
    };

    let external_id = match store.project_by_permalink(&permalink).await {
        Ok(Some(project)) => project.external_id,
        Ok(None) => {
            eprintln!("project not registered: {permalink}");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("failed to read the project row: {error}");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(
        project = %name,
        permalink = %permalink,
        vault = %vault.display(),
        index = %index.display(),
        read_only,
        tls = tls.is_some(),
        auth = auth.is_some(),
        transport = match transport {
            McpTransport::Stdio => "stdio",
            McpTransport::Http => "streamable-http",
            McpTransport::Sse => "sse",
        },
        "mcp server starting"
    );
    // The providers are built once and handed to whichever transport runs, so the two
    // transports share one ONNX runtime instead of loading the model twice.
    // Semantic `search_type`s need the embedding runtime. It is attached by default
    // when the standard model cache and a loadable ONNX Runtime are both present: a
    // server that silently answers text-only when the machine is ready for semantic
    // search is a worse default than a one-off model load. An explicit path flag
    // still forces the load and reports its failure; `--no-embeddings` opts out,
    // which is what the test harness uses to keep sessions deterministic.
    let provider = if no_embeddings {
        None
    } else if embed.embedding_fixture.is_some()
        || embed.model_cache.is_some()
        || embed.onnx_runtime.is_some()
    {
        match embedding_provider(&embed) {
            Ok(provider) => Some(provider),
            Err(message) => {
                eprintln!("Error: {message}");
                return ExitCode::FAILURE;
            }
        }
    } else if model_cache(None).is_dir() && auto_memory::runtime::find_onnx_runtime().is_some() {
        match embedding_provider(&embed) {
            Ok(provider) => {
                tracing::info!("semantic search enabled from the default model cache");
                Some(provider)
            }
            Err(error) => {
                tracing::warn!(%error, "semantic search stays off");
                None
            }
        }
    } else {
        tracing::debug!("no default model cache or ONNX Runtime; semantic search stays off");
        None
    };
    // The reranker is opt-in, like the reference's `reranker_enabled=False` default.
    let reranker = if rerank.reranker || rerank.reranker_fixture.is_some() {
        match rerank_provider(&rerank, &embed) {
            Ok(provider) => Some(provider),
            Err(message) => {
                eprintln!("Error: {message}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let reranker_candidates = rerank.reranker_candidates;
    let reranker_max_chars = rerank.reranker_max_chars;

    if matches!(transport, McpTransport::Http | McpTransport::Sse) {
        let host = host.as_deref().unwrap_or(DEFAULT_HTTP_HOST);
        let port = port.unwrap_or(DEFAULT_HTTP_PORT);
        let path = path.as_deref().unwrap_or(DEFAULT_HTTP_PATH);
        let mut server = HttpServer::new(
            Arc::new(Mutex::new(store)),
            project_id,
            &name,
            &external_id,
            &permalink,
            &vault,
        );
        if read_only {
            server = server.with_read_only(true);
        }
        if let Some(auth) = auth {
            server = server.with_auth(auth);
        }
        server = server.with_constrained(constrained);
        if let Some(provider) = provider {
            server = server.with_provider(provider);
        }
        if let Some(reranker) = reranker {
            server = server.with_reranker(reranker);
            if let Some(candidates) = reranker_candidates {
                server = server.with_reranker_candidates(candidates);
            }
            if let Some(max_chars) = reranker_max_chars {
                server = server.with_reranker_max_document_chars(max_chars);
            }
        }
        // The DNS-rebinding guard is installed inside `serve_on_guarded` from the
        // listener's own address; these flags only widen it for a reverse proxy.
        let allow = HostAllowlist {
            hosts: allow_host,
            origins: allow_origin,
        };
        let listener = match bind(host, port).await {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("mcp http server failed: could not bind {host}:{port}: {error}");
                return ExitCode::FAILURE;
            }
        };
        let served = if transport == McpTransport::Sse {
            serve_sse_on_guarded_tls(server, listener, allow, tls, shutdown_signal()).await
        } else {
            serve_on_guarded_tls(server, listener, path, allow, tls, shutdown_signal()).await
        };
        return match served {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!(
                    "mcp {} server failed: {error}",
                    if transport == McpTransport::Sse {
                        "sse"
                    } else {
                        "http"
                    }
                );
                ExitCode::FAILURE
            }
        };
    }

    let mut server = McpServer::new(
        &mut store,
        project_id,
        &name,
        &external_id,
        &permalink,
        &vault,
    );
    if read_only {
        server = server.with_read_only(true);
    }
    server = server.with_constrained(constrained);
    if let Some(provider) = provider {
        server = server.with_provider(provider);
    }
    if let Some(reranker) = reranker {
        server = server.with_reranker(reranker);
        if let Some(candidates) = reranker_candidates {
            server = server.with_reranker_candidates(candidates);
        }
        if let Some(max_chars) = reranker_max_chars {
            server = server.with_reranker_max_document_chars(max_chars);
        }
    }
    // `tokio::io::Stdin` is `AsyncRead`; the line framing needs a buffer on top.
    let stdin = tokio::io::BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    match server.serve_async(stdin, stdout, shutdown_signal()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mcp server failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Resolve the project a Codex MCP session should serve when no `--project` was
/// passed: the nearest `.codex/auto-memory.json` `primaryProject` at or above
/// `project_dir`. The hook uses the same loader, so the brief and the tools cannot
/// disagree about which project a repository maps to.
fn project_from_codex_mapping(project_dir: Option<&Path>) -> Option<String> {
    let (settings, _) = load_harness_settings(Harness::Codex, project_dir?);
    settings.primary_project
}

/// Resolve on Ctrl-C or SIGTERM.
///
/// Used as the cooperative stop for both event loops: `mcp` finishes the request in
/// flight (or stops between frames) and exits cleanly, and `watch` breaks the loop,
/// applies the pending debounce window, and reports what it wrote. A signal that
/// cannot be installed must not take the server down, so the error is only reported.
///
/// SIGTERM matters for the daemon case: it is what `systemctl stop`, `docker stop`
/// and a plain `kill` send, and without a handler the process dies mid-window —
/// pending paths are not flushed and the batch count never reaches stdout.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    result = tokio::signal::ctrl_c() => {
                        if let Err(error) = result {
                            eprintln!("auto-memory: could not listen for Ctrl-C: {error}");
                            // Without a signal there is nothing to wait for; park so the
                            // caller's loop keeps running and the default disposition applies.
                            std::future::pending::<()>().await;
                        }
                        tracing::info!("Ctrl-C received, stopping");
                    }
                    _ = terminate.recv() => tracing::info!("SIGTERM received, stopping"),
                }
                return;
            }
            Err(error) => tracing::warn!(%error, "could not listen for SIGTERM"),
        }
    }
    if let Err(error) = tokio::signal::ctrl_c().await {
        eprintln!("auto-memory: could not listen for Ctrl-C: {error}");
        std::future::pending::<()>().await;
    }
}

/// `watch --vault <dir> --index <db>`: keep the index in sync with the vault.
///
/// Mirrors the reference watch service: an initial reconcile, then a debounced loop
/// (`--window-ms`, default 1000) over `notify` events. `--once` applies a single
/// batch and exits, which is handy for scripts and tests. The loop runs on the async
/// runtime, so Ctrl-C stops it *and* flushes the pending window before the process
/// exits, instead of dropping whatever was still debouncing.
async fn watch_command(args: WatchArgs) -> ExitCode {
    let WatchArgs {
        vault,
        index,
        project,
        window_ms,
        once,
        embeddings,
        embed,
    } = args;
    let Some((index, user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    let behavior = user.values().cloned().unwrap_or_default();
    if !behavior.index_changes && !once {
        // `index_changes=false` is the reference's switch for turning file watching off.
        return usage(
            "file watching is disabled by index_changes=false; set it to true, or run \
             `auto-memory reindex` for a one-off pass",
        );
    }
    let mut store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    let (name, permalink, vault) = match resolve_project_target(&store, &user, project, vault).await
    {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let project_id = match store
        .upsert_project(&name, &permalink, &vault.to_string_lossy())
        .await
    {
        Ok(id) => id,
        Err(error) => {
            eprintln!("failed to register project: {error}");
            return ExitCode::FAILURE;
        }
    };
    let window = window_ms.map_or(DEFAULT_WATCH_WINDOW, Duration::from_millis);
    // Reference behavior: a watcher with a semantic runtime embeds every accepted
    // change inline. `--embeddings` opts into loading the default model even when no
    // explicit runtime flag was given.
    let provider: Option<Arc<dyn EmbeddingProvider>> = if embeddings
        || embed.embedding_fixture.is_some()
        || embed.model_cache.is_some()
        || embed.onnx_runtime.is_some()
    {
        match embedding_provider(&embed) {
            Ok(provider) => {
                let provider: Box<dyn EmbeddingProvider> = provider;
                Some(Arc::from(provider))
            }
            Err(message) => {
                eprintln!("Error: {message}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let mut service = IndexService::new(
        &mut store,
        project_id,
        &vault,
        IndexOptions::new(&permalink).with_config(&behavior),
    );
    if let Some(provider) = provider {
        service = service.with_provider(provider);
    }
    tracing::info!(
        vault = %vault.display(),
        index = %index.display(),
        project = %permalink,
        window_ms = window.as_millis() as u64,
        once,
        "watching the vault"
    );
    // The reconcile is a full vault pass (read, parse, write); like the per-batch
    // indexing below it runs off the reactor.
    let reconciled = match service.reconcile().await {
        Ok(report) => report,
        Err(error) => {
            eprintln!("initial reconcile failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(
        added = reconciled.added,
        updated = reconciled.updated,
        unchanged = reconciled.unchanged,
        skipped = reconciled.skipped,
        removed = reconciled.removed,
        relations_resolved = reconciled.relations_resolved,
        "initial reconcile finished"
    );
    let watcher = VaultWatcher::new(service, &vault).with_window(window);
    if once {
        // The one-shot path is a bounded blocking collect; keep it off the reactor.
        return match watch_once(watcher, window).await {
            Ok(applied) => {
                log_batch("one-shot batch", &applied);
                print_json(&serde_json::json!({
                    "reconciled": reconciled,
                    "applied": applied,
                }))
            }
            Err(error) => {
                eprintln!("watch failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match watch_vault(watcher, shutdown_signal()).await {
        Ok(batches) => {
            tracing::info!(batches, "watch stopped");
            print_json(&serde_json::json!({ "batches": batches }))
        }
        Err(error) => {
            eprintln!("watch failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Log one applied batch, using the library's formatter so `watch --once` and the
/// daemon report identically.
fn log_batch(label: &str, report: &auto_memory::indexing::WatchReport) {
    auto_memory::indexing::log_watch_report(label, report);
}
async fn status_command(args: StatusArgs) -> ExitCode {
    let StatusArgs {
        index,
        project: permalink,
        json,
        verbose,
        wait,
        local: _local,
        cloud,
    } = args;
    if cloud {
        eprintln!("cloud routing is not supported by this port; use --local");
        return ExitCode::FAILURE;
    }
    let _ = wait;
    let Some((index, _user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    let store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    let project = match store.project_by_permalink(&permalink).await {
        Ok(Some(project)) => project,
        Ok(None) => {
            eprintln!("project not found: {permalink}");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("failed to read project: {error}");
            return ExitCode::FAILURE;
        }
    };
    // Upstream 0.24.0 (#1414): readiness is reported per stage, with a phase that tells a
    // never-indexed project from an idle one. A project with files but no indexed notes is
    // not "idle" — it has never been indexed, which is the state a caller has to fix.
    let counts = match store.counts(project.id).await {
        Ok(counts) => counts,
        Err(error) => {
            eprintln!("failed to read counts: {error}");
            return ExitCode::FAILURE;
        }
    };
    let vault = PathBuf::from(&project.path);
    let (embeddable, embedded) = match store.embedding_counts(project.id).await {
        Ok(counts) => counts,
        Err(error) => {
            eprintln!("failed to read embedding counts: {error}");
            return ExitCode::FAILURE;
        }
    };
    let embeddings_ready = embedded >= embeddable;
    let files_on_disk =
        auto_memory::indexing::document::indexable_files_honouring_ignore(&vault).len();
    let phase = if counts.entities == 0 && files_on_disk == 0 {
        "empty"
    } else if counts.entities == 0 {
        "never_indexed"
    } else {
        "idle"
    };
    let report = serde_json::json!({
        "project": project.name,
        "permalink": project.permalink,
        "path": project.path,
        "phase": phase,
        "stages": {
            // The files stage is ready when every markdown file has an entity row.
            "files": { "ready": files_on_disk as i64 <= counts.entities, "on_disk": files_on_disk, "indexed": counts.entities },
            // Relations are resolved in the same pass as the notes, so they are ready
            // whenever the notes are.
            "relations": { "ready": counts.entities > 0 || files_on_disk == 0, "resolved": counts.relations },
            // Embeddings are ready when every embeddable entity has a ready vector;
            // an opted-out note is not part of the owed set.
            "embeddings": { "ready": embeddings_ready, "vectors": embedded, "embeddable": embeddable, "pending": embeddable - embedded },
        },
        "entities": counts.entities,
        "observations": counts.observations,
        "relations": counts.relations,
    });
    if json {
        let _ = print_json(&report);
        return ExitCode::SUCCESS;
    }
    println!("project:   {}", project.name);
    println!("permalink: {}", project.permalink);
    if verbose {
        println!("path:      {}", project.path);
    }
    println!("phase:     {phase}");
    println!(
        "files:     {} on disk, {} indexed",
        files_on_disk, counts.entities
    );
    println!("relations: {}", counts.relations);
    println!("observations: {}", counts.observations);
    if verbose {
        println!(
            "stages:    files={} relations={} embeddings={}",
            if files_on_disk as i64 <= counts.entities {
                "ready"
            } else {
                "behind"
            },
            if counts.entities > 0 || files_on_disk == 0 {
                "ready"
            } else {
                "behind"
            },
            if embeddings_ready { "ready" } else { "behind" }
        );
    }
    ExitCode::SUCCESS
}

/// `context <url>`: resolve a `memory://` URL and print its graph context.
///
/// Defaults mirror the reference CLI (`--depth 1`, `--timeframe 7d`, page 1,
/// page size 10, max related 10) and errors print as `Error: …` with exit code 1.
async fn context_command(args: ContextArgs) -> ExitCode {
    let ContextArgs {
        url,
        index,
        project: permalink,
        depth,
        timeframe: window,
        page,
        page_size,
        max_related,
        plain,
        json: _json,
    } = args;
    let Some((index, _user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };

    let context = match (|| {
        let timeframe = window.as_deref().unwrap_or("7d");
        let since = timeframe::parse_timeframe(timeframe)?;
        let options = ContextOptions {
            depth: depth.unwrap_or(1),
            max_related: max_related.unwrap_or(10),
            page: page.unwrap_or(1),
            page_size: page_size.unwrap_or(10),
            since: Some(since),
        };
        options.validate()?;
        Ok::<_, Box<dyn std::error::Error>>(options)
    })() {
        Ok(value) => value,
        Err(error) => {
            eprintln!("Error: {error}");
            return ExitCode::FAILURE;
        }
    };

    let store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Error: failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    let project = match store.project_by_permalink(&permalink).await {
        Ok(Some(project)) => project,
        Ok(None) => {
            eprintln!("Error: project not found: {permalink}");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Error: failed to read project: {error}");
            return ExitCode::FAILURE;
        }
    };

    let context_options = context;
    let graph = match build_context(&store, project.id, &url, &context_options).await {
        Ok(graph) => graph,
        Err(error) => {
            eprintln!("Error: {error}");
            return ExitCode::FAILURE;
        }
    };

    let response = match serde_json::to_value(&graph) {
        Ok(response) => response,
        Err(error) => {
            eprintln!("Error: failed to serialize output: {error}");
            return ExitCode::FAILURE;
        }
    };
    if plain {
        println!("{}", render_plain(&response));
        return ExitCode::SUCCESS;
    }
    match serde_json::to_string_pretty(&response) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Error: failed to serialize output: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Open the index and resolve the project a POSIX verb should read.
///
/// The verbs default to `default_project`, then to the single registered project, so a
/// one-project install never has to pass `--project`.
async fn posix_target(
    index: Option<PathBuf>,
    project: Option<String>,
) -> std::result::Result<(Store, String, PathBuf), String> {
    let Some((index, user)) = cli_index(index) else {
        return Err("could not resolve the index".to_owned());
    };
    let store = Store::open(&index)
        .await
        .map_err(|error| format!("failed to open index {}: {error}", index.display()))?;
    let projects = store
        .projects()
        .await
        .map_err(|error| format!("failed to read projects: {error}"))?;
    let wanted = match project {
        Some(name) => Some(name),
        None => match auto_memory::config::resolve_project(None, None, &user) {
            Some(resolved) => Some(resolved.value),
            None if projects.len() == 1 => projects.first().map(|row| row.name.clone()),
            None if projects.is_empty() => {
                return Err("no projects registered; run `auto-memory project add`".to_owned());
            }
            None => {
                return Err(format!(
                    "several projects are registered ({}); pass --project",
                    projects
                        .iter()
                        .map(|row| row.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        },
    };
    let name = wanted.unwrap_or_default();
    let Some(row) = projects
        .iter()
        .find(|row| row.name == name || row.permalink == name)
    else {
        return Err(format!("project not found: {name}"));
    };
    let vault = PathBuf::from(&row.path);
    Ok((store, row.name.clone(), vault))
}

/// Every markdown note in `vault` as `(relative path, body)`.
fn vault_notes(vault: &Path) -> std::result::Result<Vec<(String, String)>, String> {
    let mut notes = Vec::new();
    for (relative, path) in auto_memory::indexing::document::markdown_files(vault) {
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) => {
                // One unreadable or non-UTF-8 note must not hide every other note from
                // the read-only verbs.
                eprintln!("skipping {}: {error}", path.display());
                continue;
            }
        };
        let body = auto_memory::markdown::serialize::split_frontmatter(&raw)
            .ok()
            .flatten()
            .map_or(raw.clone(), |(_, rest)| rest.to_owned());
        notes.push((relative, body));
    }
    notes.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(notes)
}

/// `auto-memory cat` — print a note, one section, or a line range.
async fn cat_command(args: CatArgs) -> ExitCode {
    let CatArgs {
        path,
        identifier,
        section,
        start_line,
        end_line,
        max_chars,
        max_tokens,
        include_frontmatter,
        json,
        posix,
    } = args;
    let Some(path) = identifier.or(path) else {
        return usage("cat requires a note identifier");
    };
    let (store, project, _vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let resolved =
        match auto_memory::application::posix::resolve_path(&store, &project, &path).await {
            Ok(resolved) => resolved,
            Err(error) => return usage(&error.to_string()),
        };
    let file_path = if resolved.relative.is_empty() {
        path.clone()
    } else {
        resolved.relative.clone()
    };
    let absolute = PathBuf::from(&resolved.project.path).join(&file_path);
    let Ok(raw) = std::fs::read_to_string(&absolute) else {
        return usage(&format!("no such note: {file_path}"));
    };
    let frontmatter = auto_memory::markdown::serialize::split_frontmatter(&raw)
        .ok()
        .flatten();
    let body = frontmatter
        .as_ref()
        .map_or(raw.clone(), |(_, rest)| rest.to_owned());
    let options = auto_memory::application::posix::CatOptions {
        section: section.clone(),
        start_line,
        end_line,
        max_chars: max_chars.or_else(|| max_tokens.map(|tokens| tokens.saturating_mul(4))),
    };
    match auto_memory::application::posix::cat(&file_path, &body, &options) {
        Ok(result) => {
            let mut rendered = auto_memory::application::posix::render_cat(&result);
            // The frontmatter block is part of a whole-note read, not of a section or
            // line range (which address the body).
            if include_frontmatter
                && section.is_none()
                && start_line.is_none()
                && end_line.is_none()
                && let Some((mapping, _)) = &frontmatter
            {
                rendered = format!(
                    "---\n{}---\n\n{rendered}",
                    auto_memory::markdown::serialize::dump_yaml(mapping)
                );
            }
            if json {
                return print_json(&json!({
                    "file_path": result.file_path,
                    "text": rendered,
                    "start_line": result.start_line,
                    "end_line": result.end_line,
                    "total_lines": result.total_lines,
                    "truncated": result.truncated,
                }));
            }
            print!("{rendered}");
            ExitCode::SUCCESS
        }
        Err(error) => usage(&error.to_string()),
    }
}

/// `auto-memory grep` — find matching lines.
async fn grep_command(args: GrepArgs) -> ExitCode {
    let GrepArgs {
        pattern,
        context_lines,
        max_matches,
        path,
        semantic,
        page,
        page_size,
        embed,
        posix,
    } = args;
    if page == 0 || page_size == 0 {
        return usage("page and page-size must be >= 1");
    }
    let (store, project_name, mut vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    // A mount-qualified path routes to that project's vault and relative scope.
    let mut path = path;
    let mut scope_project = project_name.clone();
    if let Some(scope) = path.as_deref() {
        let resolved =
            match auto_memory::application::posix::resolve_path(&store, &project_name, scope).await
            {
                Ok(resolved) => resolved,
                Err(error) => return usage(&error.to_string()),
            };
        vault = PathBuf::from(&resolved.project.path);
        scope_project = resolved.project.name.clone();
        path = (!resolved.relative.is_empty()).then_some(resolved.relative);
    }
    if semantic {
        let provider = match embedding_provider(&embed) {
            Ok(provider) => provider,
            Err(message) => return usage(&message),
        };
        let Some(row) = (match store.projects().await {
            Ok(rows) => rows,
            Err(error) => return usage(&error.to_string()),
        })
        .into_iter()
        .find(|row| row.name == scope_project) else {
            return usage(&format!("project not found: {scope_project}"));
        };
        let query_vector = match provider.embed_query(&pattern) {
            Ok(vector) => vector,
            Err(error) => return usage(&format!("failed to embed the query: {error}")),
        };
        let options = auto_memory::search::vector::VectorSearchOptions {
            page: page as u32,
            page_size: page_size as u32,
            ..auto_memory::search::vector::VectorSearchOptions::default()
        };
        let page = match auto_memory::search::vector::search_hybrid(
            &store,
            row.id,
            &pattern,
            &query_vector,
            provider.model_name(),
            &options,
            None,
        )
        .await
        {
            Ok(page) => page,
            Err(error) => return usage(&format!("semantic grep failed: {error}")),
        };
        if page.results.is_empty() {
            return ExitCode::FAILURE;
        }
        for row in &page.results {
            let detail = row
                .matched_chunk
                .as_deref()
                .or(row.content.as_deref())
                .unwrap_or(&row.title);
            println!("{}: {detail}", row.file_path);
        }
        return ExitCode::SUCCESS;
    }
    let notes = match vault_notes(&vault) {
        Ok(notes) => notes,
        Err(message) => return usage(&message),
    };
    let scoped: Vec<(String, String)> = match path.as_deref() {
        None => notes,
        Some(path) => {
            let wanted = path
                .trim_start_matches('/')
                .trim_end_matches('/')
                .to_owned();
            notes
                .into_iter()
                .filter(|(file_path, _)| {
                    file_path == &wanted || file_path.starts_with(&format!("{wanted}/"))
                })
                .collect()
        }
    };
    let found =
        auto_memory::application::posix::grep(&scoped, &pattern, context_lines, max_matches);
    let start = (page - 1).saturating_mul(page_size);
    let found: Vec<_> = found.into_iter().skip(start).take(page_size).collect();
    if found.is_empty() {
        // A grep that finds nothing prints nothing and exits 1, the way a shell tool does,
        // so a pipeline can branch on it.
        return ExitCode::FAILURE;
    }
    println!("{}", auto_memory::application::posix::render_grep(&found));
    ExitCode::SUCCESS
}

/// `auto-memory ls` — list a directory.
async fn ls_command(args: LsArgs) -> ExitCode {
    let LsArgs {
        path,
        tree,
        page,
        page_size,
        posix,
    } = args;
    if page == 0 || page_size == 0 {
        return usage("page and page-size must be >= 1");
    }
    let start = (page - 1).saturating_mul(page_size);
    let (store, project, _vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let trimmed = path.trim().trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() {
        let mounts = match auto_memory::application::posix::mounts(&store).await {
            Ok(mounts) => mounts,
            Err(error) => return usage(&error.to_string()),
        };
        if mounts.is_empty() {
            return usage("no projects registered");
        }
        for mount in mounts.iter().skip(start).take(page_size) {
            println!("{}/  {}", mount.name, mount.path);
        }
        return ExitCode::SUCCESS;
    }
    // A leading mount name (`ls /beta/notes`) lists that project, not the default one.
    let resolved =
        match auto_memory::application::posix::resolve_path(&store, &project, &path).await {
            Ok(resolved) => resolved,
            Err(error) => return usage(&error.to_string()),
        };
    let vault = PathBuf::from(&resolved.project.path);
    let trimmed = resolved.relative.as_str();
    let notes = match vault_notes(&vault) {
        Ok(notes) => notes,
        Err(message) => return usage(&message),
    };
    if tree {
        // `--tree` is the recursive spelling: every path under the prefix, indented.
        let prefix = if trimmed.is_empty() {
            String::new()
        } else {
            format!("{trimmed}/")
        };
        let mut paths: Vec<&String> = notes
            .iter()
            .map(|(file_path, _)| file_path)
            .filter(|file_path| file_path.starts_with(&prefix))
            .collect();
        paths.sort();
        for file_path in paths.into_iter().skip(start).take(page_size) {
            println!("{}", file_path.strip_prefix(&prefix).unwrap_or(file_path));
        }
        return ExitCode::SUCCESS;
    }
    let entries =
        auto_memory::application::posix::ls(notes.iter().map(|(path, _)| path.as_str()), trimmed);
    if entries.is_empty() {
        return usage(&format!("no files in '{trimmed}'"));
    }
    for entry in entries.iter().skip(start).take(page_size) {
        if entry.is_directory {
            println!("{}/", entry.name);
        } else {
            println!("{}", entry.name);
        }
    }
    ExitCode::SUCCESS
}

/// `auto-memory find` — find notes by metadata predicates.
async fn find_command(args: FindArgs) -> ExitCode {
    let FindArgs {
        predicate,
        meta,
        fields,
        path,
        name,
        depth,
        page,
        page_size,
        json,
        posix,
    } = args;
    if page == 0 || page_size == 0 {
        return usage("page and page-size must be >= 1");
    }
    let (store, project, _vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let mut path = path;
    let mut scope_project = project.clone();
    if let Some(scope) = path.as_deref() {
        let resolved =
            match auto_memory::application::posix::resolve_path(&store, &project, scope).await {
                Ok(resolved) => resolved,
                Err(error) => return usage(&error.to_string()),
            };
        scope_project = resolved.project.name.clone();
        path = (!resolved.relative.is_empty()).then_some(resolved.relative);
    }
    let Some(row) = (match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .into_iter()
    .find(|row| row.name == scope_project) else {
        return usage(&format!("project not found: {scope_project}"));
    };
    let mut predicates = Vec::new();
    for expression in predicate.iter().chain(meta.iter()) {
        match auto_memory::application::posix::MetadataPredicate::parse(expression) {
            Ok(parsed) => predicates.push(parsed),
            Err(error) => return usage(&error.to_string()),
        }
    }
    let fields: Vec<String> = fields
        .as_deref()
        .map(|list| {
            list.split(',')
                .map(|field| field.trim().to_owned())
                .collect()
        })
        .unwrap_or_default();
    let rows = match store.entities_with_metadata(row.id).await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    };
    let notes: Vec<auto_memory::application::posix::FindNote<'_>> = rows
        .iter()
        .map(|row| auto_memory::application::posix::FindNote {
            file_path: &row.file_path,
            title: &row.title,
            metadata: row.metadata.clone(),
        })
        .collect();
    let scope = path.as_deref().unwrap_or("");
    let scoped: Vec<auto_memory::application::posix::FindNote<'_>> = notes
        .into_iter()
        .filter(|note| {
            if !matches!(scope, "" | "/") {
                let wanted = scope.trim_matches('/');
                if note.file_path != wanted && !note.file_path.starts_with(&format!("{wanted}/")) {
                    return false;
                }
            }
            if let Some(pattern) = name.as_deref() {
                let file_name = note.file_path.rsplit('/').next().unwrap_or(note.file_path);
                if !auto_memory::indexing::watcher::glob_match(pattern, file_name) {
                    return false;
                }
            }
            if let Some(depth) = depth {
                let relative = if matches!(scope, "" | "/") {
                    note.file_path
                } else {
                    note.file_path
                        .strip_prefix(scope.trim_matches('/'))
                        .unwrap_or(note.file_path)
                        .trim_start_matches('/')
                };
                if relative.split('/').count() as u64 > depth.max(1) {
                    return false;
                }
            }
            true
        })
        .collect();
    let hits = auto_memory::application::posix::find(&scoped, &predicates, &fields);
    let start = (page - 1).saturating_mul(page_size);
    let hits: Vec<_> = hits.into_iter().skip(start).take(page_size).collect();
    if hits.is_empty() {
        return ExitCode::FAILURE;
    }
    if json {
        return print_json(&serde_json::json!(hits));
    }
    println!("{}", auto_memory::application::posix::render_find(&hits));
    ExitCode::SUCCESS
}

/// `auto-memory tail` — the last lines of recently updated notes.
async fn tail_command(args: TailArgs) -> ExitCode {
    let TailArgs {
        timeframe,
        lines,
        posix,
    } = args;
    if !(1..=100).contains(&lines) {
        return usage(&format!("lines must be between 1 and 100, got {lines}"));
    }
    let (store, project_name, _vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let project_id = match store.projects().await {
        Ok(projects) => match projects.into_iter().find(|row| row.name == project_name) {
            Some(row) => row.id,
            None => return usage(&format!("project not found: {project_name}")),
        },
        Err(error) => return usage(&format!("failed to read projects: {error}")),
    };
    let mut options = TextSearchOptions {
        query: None,
        entity_types: vec![SearchItemType::Entity],
        page: 1,
        page_size: lines as u32,
        ..TextSearchOptions::default()
    };
    options.after_date = auto_memory::domain::dateparser::parse_after_date(&timeframe);
    let page = match store.search_text(project_id, &options).await {
        Ok(page) => page,
        Err(error) => return usage(&format!("tail failed: {error}")),
    };
    if page.results.is_empty() {
        println!("No recent notes within {timeframe}.");
        return ExitCode::SUCCESS;
    }
    for row in &page.results {
        println!(
            "{}\t{}\t{}",
            row.file_path,
            row.title,
            row.updated_at.as_deref().unwrap_or("")
        );
    }
    ExitCode::SUCCESS
}

/// `auto-memory recent` — recent activity with the same graph context as the
/// MCP `recent_activity` tool.
async fn recent_command(args: RecentArgs) -> ExitCode {
    let RecentArgs {
        timeframe: window,
        types: requested_types,
        depth,
        page,
        page_size,
        json,
        posix,
    } = args;
    if page == 0 {
        return usage("page must be >= 1");
    }
    if page_size == 0 || page_size > 100 {
        return usage("page-size must be between 1 and 100");
    }
    if !(1..=5).contains(&depth) {
        return usage("depth must be between 1 and 5");
    }

    let (store, name, _vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let project = match store.projects().await {
        Ok(rows) => rows.into_iter().find(|row| row.name == name),
        Err(error) => return usage(&error.to_string()),
    };
    let Some(project) = project else {
        return usage(&format!("project not found: {name}"));
    };

    let type_filter_applied = !requested_types.is_empty();
    let mut types = Vec::new();
    for raw in &requested_types {
        match raw.to_lowercase().parse::<SearchItemType>() {
            Ok(item_type) => types.push(item_type),
            Err(_) => {
                return usage(&format!(
                    "unknown type: {raw} (expected entity, relation, or observation)"
                ));
            }
        }
    }
    if types.is_empty() {
        types.push(SearchItemType::Entity);
    }
    let since = match timeframe::parse_timeframe(&window) {
        Ok(since) => since,
        Err(error) => return usage(&error.to_string()),
    };
    let activity = match recent_context(
        &store,
        project.id,
        &ActivityOptions {
            types,
            depth,
            page,
            page_size,
            max_related: 10,
            since: Some(since),
            type_filter_applied,
        },
    )
    .await
    {
        Ok(activity) => activity,
        Err(error) => return usage(&error.to_string()),
    };

    if json {
        match serde_json::to_string_pretty(&recent_rows(&activity)) {
            Ok(text) => println!("{text}"),
            Err(error) => return usage(&format!("failed to serialize activity: {error}")),
        }
    } else {
        println!(
            "{}",
            render_activity_text(
                &project.name,
                &activity,
                &window,
                Some(&project.external_id),
                type_filter_applied,
            )
        );
    }
    ExitCode::SUCCESS
}

/// `auto-memory orphans` — entities without any relation.
async fn orphans_command(args: OrphansArgs) -> ExitCode {
    let OrphansArgs { json, posix } = args;
    let (store, name, _vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let Some(project) = (match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .into_iter()
    .find(|row| row.name == name) else {
        return usage(&format!("project not found: {name}"));
    };
    let rows = match store.orphan_entities(project.id).await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    };
    if json {
        let payload: Vec<Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "external_id": row.external_id,
                    "title": row.title,
                    "note_type": row.note_type,
                    "file_path": row.file_path,
                })
            })
            .collect();
        let _ = print_json(&Value::Array(payload));
        return ExitCode::SUCCESS;
    }
    if rows.is_empty() {
        println!("No orphan entities in project '{}'", project.name);
        return ExitCode::SUCCESS;
    }
    println!(
        "{}: Entities Without Relations ({} total)",
        project.name,
        rows.len()
    );
    println!("TITLE\tFILE PATH\tTYPE");
    for row in rows {
        println!("{}\t{}\t{}", row.title, row.file_path, row.note_type);
    }
    ExitCode::SUCCESS
}

/// `auto-memory inspect <chunks>`.
async fn inspect_command(command: InspectCommand) -> ExitCode {
    match command {
        InspectCommand::Chunks(args) => inspect_chunks_command(args).await,
        InspectCommand::Query(args) => inspect_query_command(args).await,
    }
}

async fn inspect_chunks_command(args: InspectChunksArgs) -> ExitCode {
    let InspectChunksArgs {
        identifier,
        json,
        posix,
    } = args;
    let (store, name, _vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let Some(project) = (match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .into_iter()
    .find(|row| row.name == name) else {
        return usage(&format!("project not found: {name}"));
    };
    let identifier = identifier
        .strip_prefix("memory://")
        .unwrap_or(&identifier)
        .trim_matches('/');
    let entity = match store.entity_by_permalink(project.id, identifier).await {
        Ok(Some(entity)) => Some(entity),
        Ok(None) => None,
        Err(error) => return usage(&error.to_string()),
    };
    let entity = if entity.is_some() {
        entity
    } else {
        match store.entity_by_file_path(project.id, identifier).await {
            Ok(Some(entity)) => Some(entity),
            Ok(None) => match store
                .entity_by_file_path(project.id, &format!("{identifier}.md"))
                .await
            {
                Ok(Some(entity)) => Some(entity),
                Ok(None) => match store.entities_by_title(project.id, identifier).await {
                    Ok(rows) => rows.into_iter().next(),
                    Err(error) => return usage(&error.to_string()),
                },
                Err(error) => return usage(&error.to_string()),
            },
            Err(error) => return usage(&error.to_string()),
        }
    };
    let Some(entity) = entity else {
        return usage(&format!("note not found: {identifier}"));
    };
    let inspection = match auto_memory::application::inspect::inspect_chunks(
        &store, project.id, &entity,
    )
    .await
    {
        Ok(inspection) => inspection,
        Err(error) => return usage(&error.to_string()),
    };
    if json {
        match serde_json::to_string_pretty(&inspection) {
            Ok(text) => println!("{text}"),
            Err(error) => return usage(&format!("failed to serialize inspection: {error}")),
        }
    } else {
        println!(
            "{}",
            auto_memory::application::inspect::render_chunks_text(&inspection)
        );
    }
    ExitCode::SUCCESS
}

async fn inspect_query_command(args: InspectQueryArgs) -> ExitCode {
    let InspectQueryArgs {
        query,
        mode,
        page,
        page_size,
        json,
        posix,
        embed,
    } = args;
    if page == 0 || page_size == 0 {
        return usage("page and page-size must be >= 1");
    }
    let (store, name, _vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let Some(project) = (match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .into_iter()
    .find(|row| row.name == name) else {
        return usage(&format!("project not found: {name}"));
    };

    let mode = mode.to_ascii_lowercase();
    let (stage, results, total, model) = match mode.as_str() {
        "text" => {
            let page = match store
                .search_text(
                    project.id,
                    &TextSearchOptions {
                        query: Some(query.clone()),
                        page,
                        page_size,
                        ..TextSearchOptions::default()
                    },
                )
                .await
            {
                Ok(page) => page,
                Err(error) => return usage(&error.to_string()),
            };
            ("fts", page.results, page.total, None)
        }
        "vector" | "hybrid" => {
            let provider = match embedding_provider(&embed) {
                Ok(provider) => provider,
                Err(message) => {
                    eprintln!("Error: {message}");
                    return ExitCode::FAILURE;
                }
            };
            let query_vector = match provider.embed_query(&query) {
                Ok(vector) => vector,
                Err(error) => {
                    eprintln!("Error: failed to embed the query: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let options = VectorSearchOptions {
                page,
                page_size,
                ..VectorSearchOptions::default()
            };
            let page = if mode == "hybrid" {
                search_hybrid(
                    &store,
                    project.id,
                    &query,
                    &query_vector,
                    provider.model_name(),
                    &options,
                    None,
                )
                .await
            } else {
                search_vector(
                    &store,
                    project.id,
                    &query_vector,
                    provider.model_name(),
                    &options,
                    None,
                )
                .await
            };
            let page = match page {
                Ok(page) => page,
                Err(error) => return usage(&error.to_string()),
            };
            (
                if mode == "hybrid" { "hybrid" } else { "vector" },
                page.results,
                page.total,
                Some(provider.model_name().to_owned()),
            )
        }
        other => {
            return usage(&format!(
                "unknown mode: {other} (expected text, vector, or hybrid)"
            ));
        }
    };

    let result_values: Vec<Value> = results
        .into_iter()
        .enumerate()
        .filter_map(|(rank, result)| {
            let mut value = serde_json::to_value(result).ok()?;
            value["rank"] = Value::from(rank + 1);
            Some(value)
        })
        .collect();
    let trace = json!({
        "query": { "text": query, "retrieval_mode": mode },
        "window": {
            "limit": page_size,
            "offset": (page - 1).saturating_mul(page_size),
            "candidate_limit": page_size,
            "rerank_pool": 0,
        },
        "engine": {
            "embedding_model": model,
            "vector_index": if mode == "text" {
                Value::Null
            } else {
                Value::from(auto_memory::storage::VECTOR_INDEX_NAME)
            },
            "ready_rows": Value::Null,
            "pending_rows": Value::Null,
            "other_identity_rows": Value::Null,
            "fusion_formula": if mode == "hybrid" { "max + 0.3 * min" } else { "" },
            "min_similarity": if mode == "text" { 0.0 } else { 0.55 },
            "min_similarity_source": "config",
            "reranker": {
                "enabled": false,
                "model": Value::Null,
                "candidates": 0,
                "applied": false,
                "skipped_reason": "not configured",
            },
        },
        "stages": [{
            "name": stage,
            "count_in": total,
            "count_out": result_values.len(),
            "dropped": total.saturating_sub(result_values.len()),
            "ms": Value::Null,
            "relaxed_fallback_used": Value::Null,
        }],
        "results": result_values,
        "rejections": [],
    });
    if json {
        let _ = print_json(&trace);
        return ExitCode::SUCCESS;
    }
    println!("Retrieval query: {query} ({mode})");
    println!(
        "Stage {stage}: {total} in, {} shown",
        trace["results"].as_array().map_or(0, Vec::len)
    );
    for result in trace["results"].as_array().into_iter().flatten() {
        println!(
            "  {}. [{}] {}  {}",
            result["rank"].as_u64().unwrap_or(0),
            result["type"].as_str().unwrap_or(""),
            result["title"].as_str().unwrap_or(""),
            result["file_path"].as_str().unwrap_or("")
        );
    }
    ExitCode::SUCCESS
}

/// `auto-memory tool <list|call>` — the MCP tool surface from the CLI.
async fn tool_command(command: ToolCommand) -> ExitCode {
    match command {
        ToolCommand::List => {
            for definition in auto_memory::adapters::mcp::server::tool_definitions() {
                let name = definition["name"].as_str().unwrap_or_default();
                let description = definition["description"].as_str().unwrap_or_default();
                println!("{name}\t{description}");
            }
            ExitCode::SUCCESS
        }
        ToolCommand::Call(args) => {
            let ToolCallArgs {
                name,
                arguments,
                json,
                posix,
            } = args;
            let arguments: Value = match serde_json::from_str(&arguments) {
                Ok(value @ Value::Object(_)) => value,
                Ok(_) => return usage("--arguments must be a JSON object"),
                Err(error) => return usage(&format!("invalid --arguments JSON: {error}")),
            };
            tool_call(&name, arguments, json, posix).await
        }
        ToolCommand::WriteNote(args) => tool_write_note(args).await,
        ToolCommand::ReadNote(args) => tool_read_note(args).await,
        ToolCommand::DeleteNote(args) => tool_delete_note(args).await,
        ToolCommand::EditNote(args) => tool_edit_note(args).await,
        ToolCommand::BuildContext(args) => tool_build_context(args).await,
        ToolCommand::RecentActivity(args) => tool_recent_activity(args).await,
        ToolCommand::SearchNotes(args) => tool_search_notes(args).await,
        ToolCommand::ListProjects(args) => {
            tool_call(
                "list_memory_projects",
                json!({"output_format": "json"}),
                true,
                args.posix,
            )
            .await
        }
        ToolCommand::ListWorkspaces(_) => cloud_cli::tool_list_workspaces().await,
        ToolCommand::SchemaValidate(args) => {
            let mut arguments = json!({"output_format": "json"});
            if let Some(target) = args.target {
                if target.contains('/') || target.contains('.') {
                    arguments["identifier"] = Value::String(target);
                } else {
                    arguments["note_type"] = Value::String(target);
                }
            }
            tool_call("schema_validate", arguments, true, args.posix).await
        }
        ToolCommand::SchemaInfer(args) => {
            tool_call(
                "schema_infer",
                json!({
                    "note_type": args.note_type,
                    "threshold": args.threshold,
                    "output_format": "json",
                }),
                true,
                args.posix,
            )
            .await
        }
        ToolCommand::SchemaDiff(args) => {
            let Some(note_type) = args.target else {
                return usage("schema-diff requires a note type");
            };
            tool_call(
                "schema_diff",
                json!({"note_type": note_type, "output_format": "json"}),
                true,
                args.posix,
            )
            .await
        }
    }
}

async fn tool_call(name: &str, arguments: Value, json: bool, posix: PosixArgs) -> ExitCode {
    let (mut store, project_name, vault) = match posix_target(posix.index, posix.project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let Some(project) = (match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .into_iter()
    .find(|row| row.name == project_name) else {
        return usage(&format!("project not found: {project_name}"));
    };
    let mut server = McpServer::new(
        &mut store,
        project.id,
        &project.name,
        &project.external_id,
        &project.permalink,
        &vault,
    );
    let frame = server
        .handle(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        }))
        .await;
    let Some(frame) = frame else {
        return ExitCode::SUCCESS;
    };
    if let Some(error) = frame.get("error") {
        eprintln!(
            "Error: {}",
            error["message"].as_str().unwrap_or("tool call failed")
        );
        return ExitCode::FAILURE;
    }
    let result = &frame["result"];
    let is_error = result["isError"].as_bool() == Some(true);
    if json {
        let payload = result
            .get("structuredContent")
            .filter(|value| !value.is_null())
            .map_or_else(|| result.clone(), Clone::clone);
        let payload = payload
            .as_object()
            .filter(|object| object.len() == 1 && object.contains_key("result"))
            .map_or(payload.clone(), |object| object["result"].clone());
        let _ = print_json(&payload);
    } else if let Some(content) = result["content"].as_array() {
        for item in content {
            if let Some(text) = item["text"].as_str() {
                println!("{text}");
            }
        }
    } else {
        let _ = print_json(result);
    }
    if is_error {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn read_stdin_text() -> String {
    use std::io::Read;
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    text
}

async fn tool_write_note(args: ToolWriteNoteArgs) -> ExitCode {
    let ToolWriteNoteArgs {
        title,
        folder,
        content,
        tags,
        note_type,
        overwrite,
        json,
        posix,
    } = args;
    let content = content.unwrap_or_else(read_stdin_text);
    tool_call(
        "write_note",
        json!({
            "title": title,
            "directory": folder,
            "content": content,
            "tags": tags,
            "note_type": note_type,
            "overwrite": overwrite,
        }),
        json,
        posix,
    )
    .await
}

async fn tool_read_note(args: ToolReadNoteArgs) -> ExitCode {
    let ToolReadNoteArgs {
        identifier,
        include_frontmatter,
        json,
        posix,
    } = args;
    let mut arguments = json!({
        "identifier": identifier,
        "include_frontmatter": include_frontmatter,
    });
    if json {
        arguments["output_format"] = Value::String("json".to_owned());
    }
    tool_call("read_note", arguments, json, posix).await
}

async fn tool_delete_note(args: ToolDeleteNoteArgs) -> ExitCode {
    let ToolDeleteNoteArgs {
        identifier,
        is_directory,
        json,
        posix,
    } = args;
    let mut arguments = json!({
        "identifier": identifier,
        "is_directory": is_directory,
        "output_format": "json",
    });
    if !json {
        arguments["output_format"] = Value::String("text".to_owned());
    }
    tool_call("delete_note", arguments, json, posix).await
}

async fn tool_edit_note(args: ToolEditNoteArgs) -> ExitCode {
    let ToolEditNoteArgs {
        identifier,
        operation,
        content,
        find_text,
        section,
        expected_replacements,
        no_replace_subsections,
        json,
        posix,
    } = args;
    let mut arguments = json!({
        "identifier": identifier,
        "operation": operation,
        "content": content,
        "expected_replacements": expected_replacements,
        "replace_subsections": !no_replace_subsections,
    });
    if let Some(find_text) = find_text {
        arguments["find_text"] = Value::String(find_text);
    }
    if let Some(section) = section {
        arguments["section"] = Value::String(section);
    }
    if json {
        arguments["output_format"] = Value::String("json".to_owned());
    }
    tool_call("edit_note", arguments, json, posix).await
}

async fn tool_build_context(args: ToolBuildContextArgs) -> ExitCode {
    let ToolBuildContextArgs {
        url,
        depth,
        timeframe,
        page,
        page_size,
        max_related,
        json,
        posix,
    } = args;
    tool_call(
        "build_context",
        json!({
            "url": url,
            "depth": depth,
            "timeframe": timeframe,
            "page": page,
            "page_size": page_size,
            "max_related": max_related,
            "output_format": if json { "json" } else { "text" },
        }),
        json,
        posix,
    )
    .await
}

async fn tool_recent_activity(args: ToolRecentActivityArgs) -> ExitCode {
    let ToolRecentActivityArgs {
        types,
        depth,
        timeframe,
        page,
        page_size,
        json,
        posix,
    } = args;
    let mut arguments = json!({
        "depth": depth,
        "timeframe": timeframe,
        "page": page,
        "page_size": page_size,
        "output_format": if json { "json" } else { "text" },
    });
    if !types.is_empty() {
        arguments["type"] = Value::Array(types.into_iter().map(Value::String).collect());
    }
    tool_call("recent_activity", arguments, json, posix).await
}

async fn tool_search_notes(args: ToolSearchNotesArgs) -> ExitCode {
    let ToolSearchNotesArgs {
        query,
        permalink,
        title,
        vector,
        hybrid,
        after_date,
        tags,
        status,
        note_types,
        entity_types,
        categories,
        meta,
        json,
        posix,
    } = args;
    let search_type = if hybrid {
        "hybrid"
    } else if vector {
        "vector"
    } else if permalink {
        "permalink"
    } else if title {
        "title"
    } else {
        "text"
    };
    let mut metadata = serde_json::Map::new();
    for expression in meta {
        let Some((key, value)) = expression.split_once('=') else {
            return usage("--meta expects key=value");
        };
        metadata.insert(key.to_owned(), Value::String(value.to_owned()));
    }
    tool_call(
        "search_notes",
        json!({
            "query": query,
            "search_type": search_type,
            "after_date": after_date,
            "tags": tags,
            "status": status,
            "note_types": note_types,
            "entity_types": entity_types,
            "categories": categories,
            "metadata_filters": metadata,
            "output_format": if json { "json" } else { "text" },
        }),
        json,
        posix,
    )
    .await
}

/// Drop the `- [category] ...` lines a concept's body carries.
///
/// The bundle renders observations from their parsed categories, so leaving the raw lines
/// in the body would show every observation twice.
fn strip_observation_lines(body: &str) -> String {
    body.lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            let Some(rest) = trimmed.strip_prefix("- [") else {
                return true;
            };
            // A categorized observation is `- [category] text`; a task checkbox is
            // `- [ ]` or `- [x]`, which stays prose.
            match rest.split_once(']') {
                Some((category, _)) => {
                    category.is_empty()
                        || category == "x"
                        || category == "X"
                        || category == " "
                        || !category
                            .chars()
                            .next()
                            .is_some_and(|first| first.is_alphanumeric())
                }
                None => true,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `project index <name>` — reindex one project's vault.
///
/// Upstream 0.24.0 (#1414): `bm project index NAME` reindexes one project, which is the
/// recovery path a watcher failure points at.
async fn project_index_command(args: ProjectIndexArgs) -> ExitCode {
    let ProjectIndexArgs { name, index, full } = args;
    let Some((index, user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    let mut store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    let Some(row) = (match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .into_iter()
    .find(|row| row.name == name || row.permalink == name) else {
        return usage(&format!("project not found: {name}"));
    };
    let vault = PathBuf::from(&row.path);
    if !vault.is_dir() {
        return usage(&format!(
            "vault for project {name} is not a directory: {}; refusing to scan and leaving \
             the index unchanged",
            vault.display()
        ));
    }
    let behavior = user.values().cloned().unwrap_or_default();
    let options = IndexOptions::new(&row.permalink).with_config(&behavior);
    let mut service = IndexService::new(&mut store, row.id, &vault, options);
    let result = if full {
        service
            .full_rebuild()
            .await
            .map(|report| format!("rebuilt {} note(s)", report.documents_indexed))
    } else {
        service.reconcile().await.map(|report| {
            format!(
                "reconciled: {} added, {} updated, {} removed",
                report.added, report.updated, report.removed
            )
        })
    };
    match result {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(error) => usage(&format!("could not index {name}: {error}")),
    }
}

/// `auto-memory prune` — remove index entries the ignore rules now exclude.
///
/// Upstream 0.24.0 (#1254). Indexing does not do this on its own, because an upgrade that
/// changed the ignore defaults would otherwise drop notes without anyone asking.
async fn prune_command(args: PruneArgs) -> ExitCode {
    let PruneArgs {
        index,
        project,
        dry_run,
        yes,
    } = args;
    let (mut store, project_name, vault) = match posix_target(index, project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let Some(row) = (match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .into_iter()
    .find(|row| row.name == project_name) else {
        return usage(&format!("project not found: {project_name}"));
    };
    if !vault.is_dir() {
        return usage(&format!(
            "vault for project {project_name} is not a directory: {}; refusing to prune",
            vault.display()
        ));
    }
    // The set of files the vault still holds, honouring the current ignore rules.
    let present: std::collections::HashSet<String> =
        auto_memory::indexing::document::indexable_files_honouring_ignore(&vault)
            .into_iter()
            .map(|(relative, _)| relative)
            .collect();
    // The set the index holds.
    let indexed = match store.entities_with_metadata(row.id).await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    };
    let stale: Vec<String> = indexed
        .into_iter()
        .map(|row| row.file_path)
        .filter(|file_path| !present.contains(file_path))
        .collect();
    if stale.is_empty() {
        println!("nothing to prune");
        return ExitCode::SUCCESS;
    }
    println!(
        "{} entr{} to prune:",
        stale.len(),
        if stale.len() == 1 { "y" } else { "ies" }
    );
    for file_path in &stale {
        println!("  {file_path}");
    }
    if dry_run {
        return ExitCode::SUCCESS;
    }
    if !yes {
        // A destructive verb asks first; a non-interactive run gets a refusal rather than
        // a hang.
        eprint!("Remove these entries? [y/N] ");
        use std::io::Write as _;
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer).is_err()
            || !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
        {
            println!("aborted");
            return ExitCode::FAILURE;
        }
    }
    let options = IndexOptions::new(&row.permalink);
    let mut service = IndexService::new(&mut store, row.id, &vault, options);
    let mut removed = 0usize;
    for file_path in &stale {
        match service.remove_file(file_path).await {
            Ok(_) => removed += 1,
            Err(error) => eprintln!("could not prune {file_path}: {error}"),
        }
    }
    println!(
        "pruned {removed} entr{}",
        if removed == 1 { "y" } else { "ies" }
    );
    ExitCode::SUCCESS
}

/// `auto-memory reset` — clear derived rows, keeping the project registry.
async fn reset_command(args: ResetArgs) -> ExitCode {
    let ResetArgs {
        index,
        reindex,
        yes,
    } = args;
    let Some((index, _user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    println!(
        "This deletes the index rows only; markdown notes are untouched. \
         Use --reindex to rebuild immediately."
    );
    if !yes {
        eprint!("Reset the database index? [y/N] ");
        use std::io::Write as _;
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer).is_err()
            || !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
        {
            println!("aborted");
            return ExitCode::FAILURE;
        }
    }

    let mut store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = store.reset_index().await {
        eprintln!("failed to reset index: {error}");
        return ExitCode::FAILURE;
    }
    println!("Database reset complete");

    if reindex {
        let projects = match store.projects().await {
            Ok(projects) => projects,
            Err(error) => {
                eprintln!("failed to read projects: {error}");
                return ExitCode::FAILURE;
            }
        };
        if projects.is_empty() {
            println!("No projects configured. Skipping reindex.");
        } else {
            println!(
                "Rebuilding search index for {} project(s)...",
                projects.len()
            );
            for project in projects {
                if let Err(error) = rebuild_vault(
                    &mut store,
                    project.id,
                    Path::new(&project.path),
                    &RebuildOptions::new(&project.permalink),
                )
                .await
                {
                    eprintln!("reindex failed for {}: {error}", project.name);
                    return ExitCode::FAILURE;
                }
            }
            println!("Reindex complete");
        }
    }
    ExitCode::SUCCESS
}

/// `auto-memory format` — run the configured formatter over project files.
async fn format_command(args: FormatArgs) -> ExitCode {
    let FormatArgs {
        path,
        project,
        index,
        command,
        dry_run,
    } = args;
    let user = load_user_config();
    if let UserConfig::Malformed { path, error } = &user {
        eprintln!("Error: unusable config {}: {error}", path.display());
        return ExitCode::FAILURE;
    }
    let (default_formatter, formatters) = match &user {
        UserConfig::Loaded { config, .. } => {
            (config.formatter_command.clone(), config.formatters.clone())
        }
        _ => (None, std::collections::BTreeMap::new()),
    };
    let default_formatter = command.or(default_formatter);
    if default_formatter.is_none() && formatters.is_empty() {
        eprintln!(
            "No formatter configured. Set one with:\n  \
             auto-memory config set formatter_command \"prettier --write {{file}}\"\n  \
             or: auto-memory config set formatters.md \"mdformat {{file}}\""
        );
        return ExitCode::FAILURE;
    }

    let files: Vec<PathBuf> = if let Some(path) = path {
        if !path.exists() {
            eprintln!("Path not found: {}", path.display());
            return ExitCode::FAILURE;
        }
        if path.is_file() {
            vec![path]
        } else {
            formattable_files(&path)
        }
    } else {
        let (_store, _project, vault) = match posix_target(index, project).await {
            Ok(target) => target,
            Err(message) => return usage(&message),
        };
        formattable_files(&vault)
    };

    if files.is_empty() {
        println!("No files found to format.");
        return ExitCode::SUCCESS;
    }
    if dry_run {
        for file in &files {
            println!("would format: {}", file.display());
        }
        return ExitCode::SUCCESS;
    }

    let mut formatted = 0;
    let mut skipped = 0;
    let mut errors = 0;
    for file in &files {
        let Some(command) = auto_memory::application::format::command_for_file(
            file,
            default_formatter.as_deref(),
            &formatters,
        ) else {
            skipped += 1;
            continue;
        };
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(&command)
            .output();
        match output {
            Ok(output) if output.status.success() => formatted += 1,
            Ok(output) => {
                errors += 1;
                eprintln!(
                    "{}: formatter exited {}: {}",
                    file.display(),
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            Err(error) => {
                errors += 1;
                eprintln!("{}: could not run formatter: {error}", file.display());
            }
        }
    }
    println!("Formatted: {formatted} file(s)");
    if skipped > 0 {
        println!("Skipped: {skipped} file(s) (no formatter for extension)");
    }
    if errors > 0 {
        eprintln!("Errors: {errors} file(s)");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn formattable_files(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(Result::ok)
        .map(|entry| entry.into_path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        matches!(
                            extension.to_ascii_lowercase().as_str(),
                            "md" | "json" | "canvas"
                        )
                    })
        })
        .collect();
    files.sort();
    files
}

/// `auto-memory okf <export|check>` — write or validate an OKF bundle.
async fn okf_command(command: OkfCommand) -> ExitCode {
    match command {
        OkfCommand::Export(args) => okf_export_command(args).await,
        OkfCommand::Check(args) => okf_check_command(args),
    }
}

async fn okf_export_command(args: OkfExportArgs) -> ExitCode {
    let OkfExportArgs {
        destination,
        index,
        project,
        replace,
        json,
    } = args;
    let (store, project_name, vault) = match posix_target(index, project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    // The project row only confirms the project exists: the bundle is built from the
    // vault, which is the durable state, so an export from a stale index cannot silently
    // drop a note written since the last reindex.
    if !(match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .iter()
    .any(|row| row.name == project_name)
    {
        return usage(&format!("project not found: {project_name}"));
    }
    // The export parses the *file*, not the stripped body: the frontmatter is the part of
    // the concept the bundle has to carry.
    let mut raw_notes = Vec::new();
    for (relative, path) in auto_memory::indexing::document::markdown_files(&vault) {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        raw_notes.push((relative, raw));
    }
    raw_notes.sort_by(|left, right| left.0.cmp(&right.0));
    let mut concepts = Vec::new();
    for (relative, raw) in &raw_notes {
        let Ok(document) = auto_memory::markdown::parse_document(relative, raw) else {
            continue;
        };
        let mut observations: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for observation in &document.observations {
            let category = observation
                .category
                .clone()
                .unwrap_or_else(|| "note".to_owned());
            observations
                .entry(category)
                .or_default()
                .push(observation.content.clone());
        }
        concepts.push(auto_memory::application::okf::Concept {
            source_path: relative.clone(),
            title: document.frontmatter.title.clone(),
            note_type: document.frontmatter.note_type.clone(),
            frontmatter: document
                .frontmatter
                .metadata
                .iter()
                .map(|(key, value)| {
                    // Keep the JSON type. The renderer serializes this value, so a colon,
                    // quote, or newline is quoted instead of breaking the bundle's YAML.
                    let rendered = serde_yaml_ng::to_value(value)
                        .unwrap_or_else(|_| serde_yaml_ng::Value::String(value.to_string()));
                    (key.clone(), rendered)
                })
                .collect(),
            observations,
            relations: document
                .relations
                .iter()
                .map(|relation| {
                    (
                        relation.relation_type.as_str().to_owned(),
                        relation.target.clone(),
                    )
                })
                .collect(),
            // The body carries the prose; the observations are rendered above it from the
            // parsed categories, so repeating their lines here would duplicate them.
            body: strip_observation_lines(&document.content),
            assets: Vec::new(),
        });
    }
    // Resolve every wikilink target to its concept path, so the rewrite can emit links
    // that actually resolve.
    let mut resolve = std::collections::BTreeMap::new();
    for concept in &concepts {
        resolve.insert(concept.title.clone(), concept.source_path.clone());
        resolve.insert(concept.source_path.clone(), concept.source_path.clone());
        let stem = concept
            .source_path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .trim_end_matches(".md")
            .to_owned();
        resolve.insert(stem, concept.source_path.clone());
    }
    let mut files = Vec::new();
    for concept in &concepts {
        let mut concept = concept.clone();
        concept.body = auto_memory::application::okf::rewrite_wikilinks(&concept.body, &resolve);
        files.push(auto_memory::application::okf::render_concept(&concept));
    }
    // A root index and a dated log, the two generated pages a bundle carries.
    let by_folder = |folder: &str| -> Vec<&auto_memory::application::okf::Concept> {
        concepts
            .iter()
            .filter(|concept| {
                let concept_folder = concept
                    .source_path
                    .rsplit_once('/')
                    .map(|(folder, _)| folder.to_owned())
                    .unwrap_or_default();
                concept_folder == folder
            })
            .collect()
    };
    files.push(auto_memory::application::okf::render_folder_index(
        "",
        &by_folder(""),
    ));
    let mut folders: Vec<String> = concepts
        .iter()
        .filter_map(|concept| {
            concept
                .source_path
                .rsplit_once('/')
                .map(|(folder, _)| folder.to_owned())
        })
        .collect();
    folders.sort();
    folders.dedup();
    for folder in folders {
        files.push(auto_memory::application::okf::render_folder_index(
            &folder,
            &by_folder(&folder),
        ));
    }
    files.push(auto_memory::application::okf::render_root_log(
        &auto_memory::domain::timeframe::now_storage_timestamp()[..10],
        &concepts.iter().collect::<Vec<_>>(),
    ));

    // The CLI flag becomes the enum the publisher takes, so the call site says what
    // happens to an existing bundle instead of passing a bare `bool`.
    let existing = if replace {
        auto_memory::application::okf::ExistingBundle::Replace
    } else {
        auto_memory::application::okf::ExistingBundle::Refuse
    };
    match auto_memory::application::okf::publish(&files, &destination, existing) {
        Ok(()) => {
            if json {
                println!(
                    "{{\"destination\": \"{}\", \"files\": {}}}",
                    destination.display(),
                    files.len()
                );
            } else {
                println!(
                    "exported {} file(s) to {}",
                    files.len(),
                    destination.display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => usage(&error.to_string()),
    }
}

fn okf_check_command(args: OkfCheckArgs) -> ExitCode {
    let OkfCheckArgs { bundle, json } = args;
    let Ok(entries) = std::fs::read_dir(&bundle) else {
        return usage(&format!("no such bundle: {}", bundle.display()));
    };
    let mut files = Vec::new();
    // Walk the bundle, so a nested concept is checked too.
    let mut pending: Vec<PathBuf> = vec![bundle.clone()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            return usage(&format!("could not read {}", directory.display()));
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                return usage(&format!("could not read {}", path.display()));
            };
            let relative = path
                .strip_prefix(&bundle)
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| path.to_string_lossy().into_owned());
            files.push(auto_memory::application::okf::BundleFile {
                path: relative,
                content,
            });
        }
    }
    let _ = entries;
    let issues = auto_memory::application::okf::validate_bundle(&files);
    if json {
        match serde_json::to_string_pretty(&issues) {
            Ok(rendered) => println!("{rendered}"),
            Err(error) => return usage(&error.to_string()),
        }
    } else if issues.is_empty() {
        println!("ok: {} file(s) validated", files.len());
    } else {
        for issue in &issues {
            println!("{}: [{}] {}", issue.file_path, issue.rule, issue.message);
        }
    }
    // A violation is a non-zero exit, so CI can gate on it.
    if issues.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `auto-memory wiki <status|validate|rebuild|init|update>` — project the navigation pages.
async fn wiki_command(command: WikiCommand) -> ExitCode {
    let (verb, args) = match command {
        WikiCommand::Status(args) => ("status", args),
        WikiCommand::Validate(args) => ("validate", args),
        WikiCommand::Rebuild(args) | WikiCommand::Init(args) | WikiCommand::Update(args) => {
            ("rebuild", args)
        }
    };
    let WikiArgs {
        index,
        project,
        all,
        dry_run,
        json,
    } = args;
    if all && project.is_some() {
        return usage("use either --project or --all, not both");
    }
    if all {
        let Some((index, _user)) = cli_index(index) else {
            return ExitCode::FAILURE;
        };
        let store = match Store::open(&index).await {
            Ok(store) => store,
            Err(error) => {
                eprintln!("failed to open index {}: {error}", index.display());
                return ExitCode::FAILURE;
            }
        };
        let rows = match store.projects().await {
            Ok(rows) => rows,
            Err(error) => return usage(&error.to_string()),
        };
        if rows.is_empty() {
            return usage(&no_project_message(&store).await);
        }
        let mut ok = true;
        for row in rows {
            let vault = PathBuf::from(&row.path);
            ok &= wiki_project(&store, &row, &vault, verb, json, dry_run).await;
        }
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let (store, project_name, vault) = match posix_target(index, project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let Some(row) = (match store.projects().await {
        Ok(rows) => rows,
        Err(error) => return usage(&error.to_string()),
    })
    .into_iter()
    .find(|row| row.name == project_name) else {
        return usage(&format!("project not found: {project_name}"));
    };
    if wiki_project(&store, &row, &vault, verb, json, dry_run).await {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Project one project's wiki pages; `true` when the verb succeeded.
async fn wiki_project(
    store: &auto_memory::storage::Store,
    row: &auto_memory::storage::records::ProjectRow,
    vault: &Path,
    verb: &str,
    json: bool,
    dry_run: bool,
) -> bool {
    // The projection reads the index for titles and tags, and the vault for the pages that
    // already exist — a page on disk that the index has not caught up with is still a
    // page a human may have written.
    let notes: Vec<auto_memory::application::wiki::NoteSummary> =
        match store.entities_with_metadata(row.id).await {
            Ok(rows) => rows
                .into_iter()
                .map(|row| auto_memory::application::wiki::NoteSummary {
                    tags: row
                        .metadata
                        .get("tags")
                        .map(|value| {
                            value
                                .split(',')
                                .map(|tag| tag.trim().to_owned())
                                .filter(|tag| !tag.is_empty())
                                .collect()
                        })
                        .unwrap_or_default(),
                    file_path: row.file_path,
                    title: row.title,
                })
                .collect(),
            Err(error) => {
                eprintln!("{error}");
                return false;
            }
        };
    // Upstream 0.24.0 (#1422): the log's entries come from the accepted-change journal,
    // so it lists changes in the order they happened rather than in file order.
    let changes = match store
        .recent_changes(row.id, auto_memory::application::wiki::LOG_ENTRIES)
        .await
    {
        Ok(changes) => changes,
        Err(error) => {
            eprintln!("{error}");
            return false;
        }
    };
    let mut existing = std::collections::BTreeMap::new();
    for outcome in
        auto_memory::application::wiki::plan(&notes, &changes, &std::collections::BTreeMap::new())
    {
        let file_path = outcome.file_path().to_owned();
        if let Ok(content) = std::fs::read_to_string(vault.join(&file_path)) {
            existing.insert(file_path, content);
        }
    }
    let outcomes = auto_memory::application::wiki::plan(&notes, &changes, &existing);

    match verb {
        "status" => {
            if json {
                match serde_json::to_string_pretty(&outcomes) {
                    Ok(rendered) => println!("{rendered}"),
                    Err(error) => {
                        eprintln!("{error}");
                        return false;
                    }
                }
                return true;
            }
            for outcome in &outcomes {
                println!("{}", render_wiki_outcome(outcome));
            }
            true
        }
        "validate" => {
            let issues = auto_memory::application::wiki::validate(&outcomes, &notes);
            if json {
                match serde_json::to_string_pretty(&issues) {
                    Ok(rendered) => println!("{rendered}"),
                    Err(error) => {
                        eprintln!("{error}");
                        return false;
                    }
                }
            } else if issues.is_empty() {
                println!("ok: the wiki projection is clean");
            } else {
                for issue in &issues {
                    println!("{}: {}", issue.file_path, issue.message);
                }
            }
            // A violation is a non-zero exit, so a CI job can gate on it.
            issues.is_empty()
        }
        _ => {
            let mut written = 0usize;
            let mut planned = 0usize;
            for outcome in &outcomes {
                match outcome {
                    auto_memory::application::wiki::PageOutcome::Create { page }
                    | auto_memory::application::wiki::PageOutcome::Update { page } => {
                        if dry_run {
                            planned += 1;
                            continue;
                        }
                        let target = vault.join(&page.file_path);
                        if let Some(parent) = target.parent()
                            && let Err(error) = std::fs::create_dir_all(parent)
                        {
                            eprintln!("could not create {}: {error}", parent.display());
                            return false;
                        }
                        if let Err(error) = std::fs::write(&target, &page.content) {
                            eprintln!("could not write {}: {error}", target.display());
                            return false;
                        }
                        written += 1;
                    }
                    auto_memory::application::wiki::PageOutcome::Conflict { file_path, reason } => {
                        eprintln!("skipped {file_path}: {reason}");
                    }
                    auto_memory::application::wiki::PageOutcome::Unchanged { .. } => {}
                }
            }
            if dry_run {
                println!("would write {planned} page(s)");
            } else {
                println!("wrote {written} page(s)");
            }
            true
        }
    }
}

/// One `wiki status` line.
fn render_wiki_outcome(outcome: &auto_memory::application::wiki::PageOutcome) -> String {
    use auto_memory::application::wiki::PageOutcome;
    match outcome {
        PageOutcome::Create { page } => format!("create    {}", page.file_path),
        PageOutcome::Update { page } => format!("update    {}", page.file_path),
        PageOutcome::Unchanged { file_path } => format!("unchanged {file_path}"),
        PageOutcome::Conflict { file_path, .. } => format!("conflict  {file_path}"),
    }
}

/// `auto-memory import document` — extract a document into a sidecar note.
async fn import_command(command: ImportCommand) -> ExitCode {
    match command {
        ImportCommand::Document(args) => import_document_command(args).await,
        ImportCommand::DocumentEnrich(args) => import_document_enrich_command(args).await,
        ImportCommand::Chatgpt(args) => import_chatgpt_command(args).await,
        ImportCommand::MemoryJson(args) => import_memory_json_command(args).await,
        ImportCommand::Claude(command) => match command {
            ClaudeImportCommand::Conversations(args) => import_claude_command(args).await,
            ClaudeImportCommand::Projects(args) => import_claude_projects_command(args).await,
        },
    }
}

async fn import_chatgpt_command(args: ImportChatgptArgs) -> ExitCode {
    let ImportChatgptArgs {
        conversations_json,
        folder,
        posix,
    } = args;
    if !conversations_json.is_file() {
        eprintln!("Error: File not found: {}", conversations_json.display());
        return ExitCode::FAILURE;
    }
    let (mut store, project) = match import_target(posix).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    match auto_memory::application::imports::import_chatgpt(
        &mut store,
        &project,
        &conversations_json,
        &folder,
    )
    .await
    {
        Ok(summary) => {
            println!("Imported {} conversations", summary.conversations);
            println!("Containing {} messages", summary.messages);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Error during import: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn import_claude_command(args: ImportClaudeArgs) -> ExitCode {
    let ImportClaudeArgs {
        conversations_json,
        folder,
        posix,
    } = args;
    if !conversations_json.is_file() {
        eprintln!("Error: File not found: {}", conversations_json.display());
        return ExitCode::FAILURE;
    }
    let (mut store, project) = match import_target(posix).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    match auto_memory::application::imports::import_claude(
        &mut store,
        &project,
        &conversations_json,
        &folder,
    )
    .await
    {
        Ok(summary) => {
            println!("Imported {} conversations", summary.conversations);
            println!("Containing {} messages", summary.messages);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Error during import: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn import_claude_projects_command(args: ImportClaudeProjectsArgs) -> ExitCode {
    let ImportClaudeProjectsArgs {
        projects_json,
        base_folder,
        posix,
    } = args;
    if !projects_json.is_file() {
        eprintln!("Error: File not found: {}", projects_json.display());
        return ExitCode::FAILURE;
    }
    let (mut store, project) = match import_target(posix).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    match auto_memory::application::imports::import_claude_projects(
        &mut store,
        &project,
        &projects_json,
        &base_folder,
    )
    .await
    {
        Ok(summary) => {
            println!("Imported {} project documents", summary.documents);
            println!("Imported {} prompt templates", summary.prompts);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Error during import: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn import_memory_json_command(args: ImportMemoryJsonArgs) -> ExitCode {
    let ImportMemoryJsonArgs {
        json_path,
        destination_folder,
        posix,
    } = args;
    if !json_path.is_file() {
        eprintln!("Error: File not found: {}", json_path.display());
        return ExitCode::FAILURE;
    }
    let (mut store, project) = match import_target(posix).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    match auto_memory::application::imports::import_memory_json(
        &mut store,
        &project,
        &json_path,
        &destination_folder,
    )
    .await
    {
        Ok(summary) => {
            println!("Created {} entities", summary.entities);
            println!("Added {} relations", summary.relations);
            println!("Skipped {} entities", summary.skipped_entities);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Error during import: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Resolve the import target and return the mutable store it writes through.
async fn import_target(
    posix: PosixArgs,
) -> std::result::Result<(Store, auto_memory::storage::records::ProjectRow), String> {
    let (store, name, _vault) = posix_target(posix.index, posix.project).await?;
    let project = store
        .projects()
        .await
        .map_err(|error| format!("failed to read projects: {error}"))?
        .into_iter()
        .find(|row| row.name == name)
        .ok_or_else(|| format!("project not found: {name}"))?;
    Ok((store, project))
}

async fn import_document_command(args: ImportDocumentArgs) -> ExitCode {
    let ImportDocumentArgs {
        path,
        index,
        project,
        dry_run,
        replace,
    } = args;
    // The index handle is needed for the project lookup and then for source/sidecar writes.
    let (mut store, project_name, vault) = match posix_target(index, project).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let Some(project_row) = (match store.projects().await {
        Ok(projects) => projects,
        Err(error) => return usage(&format!("failed to read projects: {error}")),
    })
    .into_iter()
    .find(|row| row.name == project_name) else {
        return usage(&format!("project not found: {project_name}"));
    };
    let project_id = project_row.id;
    let project_permalink = project_row.permalink;
    // A relative path resolves against the project root, matching `bm ls` and `bm cat`
    // (upstream 0.24.0 #1704).
    let absolute = if path.is_absolute() {
        path.clone()
    } else {
        vault.join(&path)
    };
    if !absolute.is_file() {
        return usage(&format!(
            "file not found: {} (resolved from the project root)",
            absolute.display()
        ));
    }
    // The sidecar is indexed under a project-relative path, so the source must live in
    // the vault too. An external absolute path would write and index a note outside the
    // project that the next reconcile then deletes.
    let source_relative = match absolute.strip_prefix(&vault) {
        Ok(relative) if !relative.as_os_str().is_empty() => {
            relative.to_string_lossy().replace('\\', "/")
        }
        _ => {
            return usage(&format!(
                "document must be inside the project vault ({}): {}",
                vault.display(),
                absolute.display()
            ));
        }
    };
    let Some(format) = auto_memory::application::ingest::DocumentFormat::of(&absolute) else {
        return usage(&format!(
            "unsupported document type: {source_relative}. Supported: csv, tsv, txt, log, \
             org, rst, adoc, pdf, docx, pptx, xlsx"
        ));
    };
    let mut service = IndexService::new(
        &mut store,
        project_id,
        &vault,
        IndexOptions::new(&project_permalink),
    );
    // H1: the source file owns its own entity row. Index it before extraction so the
    // sidecar's `derived_from` relation can resolve, even when the sidecar is unchanged.
    if !dry_run && let Err(error) = service.index_file(&source_relative).await {
        return usage(&format!("could not index {source_relative}: {error}"));
    }
    // Read once: the checksum must describe exactly the bytes the extractor saw.
    let source_bytes = match std::fs::read(&absolute) {
        Ok(bytes) => bytes,
        Err(error) => return usage(&format!("could not read {source_relative}: {error}")),
    };
    let started_at = auto_memory::application::ingest::timestamp();
    let checksum = format!(
        "sha256:{}",
        auto_memory::storage::checksum_bytes(&source_bytes)
    );
    let extraction =
        match auto_memory::application::ingest::extract_bytes(&absolute, format, &source_bytes) {
            Ok(extraction) => extraction,
            Err(error) => return usage(&error.to_string()),
        };
    // Extraction can take seconds. A source replaced meanwhile must not be recorded
    // under the previous snapshot's checksum.
    match std::fs::read(&absolute) {
        Ok(after) if after == source_bytes => {}
        Ok(_) => {
            return usage(&format!(
                "{source_relative} changed during extraction; run the import again"
            ));
        }
        Err(error) => {
            return usage(&format!("could not re-read {source_relative}: {error}"));
        }
    }
    // The first source index happened before the extraction read; refresh it so a
    // replacement between those two reads cannot leave a stale source checksum.
    if !dry_run && let Err(error) = service.index_file(&source_relative).await {
        return usage(&format!("could not index {source_relative}: {error}"));
    }
    let source = auto_memory::application::ingest::SourceIdentity {
        project_permalink: &project_permalink,
        file_path: &source_relative,
        checksum: &checksum,
        size_bytes: source_bytes.len(),
        started_at: &started_at,
    };
    let sidecar = auto_memory::application::ingest::build_sidecar(&source, &extraction);
    let run_id = auto_memory::application::ingest::run_id(&source, &extraction);
    let run = auto_memory::application::ingest::build_run_note(&source, &extraction, &run_id);

    let sidecar_absolute = vault.join(&sidecar.file_path);
    // Re-running is a no-op while the source and extraction identity are unchanged. A
    // hand-written or post-import edited note is never overwritten unless `--replace`
    // says so, and a pristine raw projection is refreshed automatically when the source
    // bytes or the extractor identity changed.
    if sidecar_absolute.is_file() {
        let Ok(existing) = std::fs::read_to_string(&sidecar_absolute) else {
            return usage(&format!("could not read {}", sidecar.file_path));
        };
        let pristine = auto_memory::application::ingest::recorded_run_id(&existing)
            .and_then(|recorded| {
                std::fs::read_to_string(
                    vault
                        .join("document-ingestion-runs")
                        .join(format!("{recorded}.md")),
                )
                .ok()
            })
            .is_some_and(|run_note| {
                auto_memory::application::ingest::run_note_records_sidecar(&run_note, &existing)
            });
        let unchanged = auto_memory::application::ingest::sidecar_is_unchanged(
            &existing,
            &extraction,
            &checksum,
        ) && pristine;
        if unchanged {
            println!("unchanged: {}", sidecar.file_path);
            return ExitCode::SUCCESS;
        }
        let replaceable = auto_memory::application::ingest::is_replaceable(&existing);
        if !replaceable && !replace {
            return usage(&format!(
                "{} already exists and was not written by an import; pass --replace to \
                 overwrite it",
                sidecar.file_path
            ));
        }
        if replaceable && !pristine && !replace {
            return usage(&format!(
                "{} has been edited since its ingestion run; move it aside or pass --replace \
                 to overwrite it",
                sidecar.file_path
            ));
        }
    }
    if dry_run {
        println!("would write: {}", sidecar.file_path);
        println!("would write: {}", run.file_path);
        return ExitCode::SUCCESS;
    }
    for note in [&sidecar, &run] {
        let target = vault.join(&note.file_path);
        if let Some(parent) = target.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            return usage(&format!("could not create {}: {error}", parent.display()));
        }
        if let Err(error) = std::fs::write(&target, &note.content) {
            return usage(&format!("could not write {}: {error}", target.display()));
        }
    }
    for note in [&sidecar, &run] {
        if let Err(error) = service.index_file(&note.file_path).await {
            return usage(&format!("could not index {}: {error}", note.file_path));
        }
    }
    println!("wrote: {}", sidecar.file_path);
    println!("wrote: {}", run.file_path);
    ExitCode::SUCCESS
}

async fn import_document_enrich_command(args: ImportDocumentEnrichArgs) -> ExitCode {
    let ImportDocumentEnrichArgs {
        path,
        input,
        posix,
        dry_run,
        needs_review,
    } = args;
    let (mut store, project) = match import_target(posix).await {
        Ok(target) => target,
        Err(message) => return usage(&message),
    };
    let vault = PathBuf::from(&project.path);
    let absolute = if path.is_absolute() {
        path.clone()
    } else {
        vault.join(&path)
    };
    if !absolute.is_file() {
        return usage(&format!(
            "sidecar not found: {} (resolved from the project root)",
            absolute.display()
        ));
    }
    let sidecar_relative = match absolute.strip_prefix(&vault) {
        Ok(relative) if !relative.as_os_str().is_empty() => {
            relative.to_string_lossy().replace('\\', "/")
        }
        _ => {
            return usage(&format!(
                "sidecar must be inside the project vault ({}): {}",
                vault.display(),
                absolute.display()
            ));
        }
    };
    if !sidecar_relative.ends_with(".md") {
        return usage("enrichment input must be an extracted-text Markdown sidecar");
    }
    let raw = match std::fs::read_to_string(&absolute) {
        Ok(raw) => raw,
        Err(error) => return usage(&format!("could not read {sidecar_relative}: {error}")),
    };
    let input_size = match std::fs::metadata(&input) {
        Ok(metadata) => metadata.len(),
        Err(error) => return usage(&format!("could not read {}: {error}", input.display())),
    };
    if input_size > auto_memory::application::document_enrichment::MAX_AGENT_OUTPUT_BYTES as u64 {
        return usage(&format!(
            "{} is larger than {} bytes",
            input.display(),
            auto_memory::application::document_enrichment::MAX_AGENT_OUTPUT_BYTES
        ));
    }
    let agent_json = match std::fs::read_to_string(&input) {
        Ok(json) => json,
        Err(error) => return usage(&format!("could not read {}: {error}", input.display())),
    };
    let stage = if needs_review {
        auto_memory::application::document_enrichment::EnrichmentStage::NeedsReview
    } else {
        auto_memory::application::document_enrichment::EnrichmentStage::Ready
    };
    let enriched = match auto_memory::application::document_enrichment::enrich_sidecar(
        &raw,
        &agent_json,
        stage,
    ) {
        Ok(enriched) => enriched,
        Err(error) => return usage(&error.to_string()),
    };
    let Some(run_id) = auto_memory::application::ingest::recorded_run_id(&raw) else {
        return usage("sidecar does not name an ingestion run");
    };
    let run_relative = format!("document-ingestion-runs/{run_id}.md");
    let run_absolute = vault.join(&run_relative);
    let raw_run = match std::fs::read_to_string(&run_absolute) {
        Ok(raw) => raw,
        Err(error) => {
            return usage(&format!(
                "could not read {run_relative}: {error}; re-import the document"
            ));
        }
    };
    if !auto_memory::application::ingest::run_note_records_sidecar(&raw_run, &raw) {
        return usage(
            "raw sidecar has been edited since its ingestion run; move it aside before enriching",
        );
    }
    let completed_at = auto_memory::application::ingest::timestamp();
    let enriched_run = match auto_memory::application::document_enrichment::enrich_run_note(
        &raw_run,
        &enriched,
        stage,
        &completed_at,
    ) {
        Ok(run) => run,
        Err(error) => return usage(&error.to_string()),
    };
    if dry_run {
        println!("would enrich: {sidecar_relative}");
        println!("would update: {run_relative}");
        return ExitCode::SUCCESS;
    }
    if let Err(error) = auto_memory::markdown::serialize::write_atomic(&absolute, &enriched) {
        return usage(&format!("could not write {sidecar_relative}: {error}"));
    }
    if let Err(error) = auto_memory::markdown::serialize::write_atomic(&run_absolute, &enriched_run)
    {
        return usage(&format!("could not write {run_relative}: {error}"));
    }
    let mut service = IndexService::new(
        &mut store,
        project.id,
        &vault,
        IndexOptions::new(&project.permalink),
    );
    for note in [&sidecar_relative, &run_relative] {
        if let Err(error) = service.index_file(note).await {
            return usage(&format!("could not index {note}: {error}"));
        }
    }
    println!("enriched: {sidecar_relative}");
    println!("updated: {run_relative}");
    ExitCode::SUCCESS
}

/// `auto-memory man` — print a manual page.
fn man_command(args: ManArgs) -> ExitCode {
    if args.topic.as_deref() == Some("install") {
        return install_man_pages(args.dir);
    }
    if let Some(query) = args
        .query
        .as_deref()
        .filter(|query| !query.trim().is_empty())
    {
        let needle = query.to_ascii_lowercase();
        let mut lines = Vec::new();
        for page in auto_memory::application::manual::pages() {
            if page.name.to_ascii_lowercase().contains(&needle)
                || page.summary.to_ascii_lowercase().contains(&needle)
                || page.body.to_ascii_lowercase().contains(&needle)
            {
                lines.push(format!("  {}  — {}", page.name, page.summary));
            }
        }
        if lines.is_empty() {
            return usage(&format!("no manual pages mention '{query}'"));
        }
        lines.insert(0, format!("Pages mentioning '{query}':"));
        println!("{}", lines.join("\n"));
        return ExitCode::SUCCESS;
    }
    if args.list || (args.topic.is_none() && args.page.is_none()) {
        print!("{}", auto_memory::application::manual::render_index());
        return ExitCode::SUCCESS;
    }
    let topic = args.page.or(args.topic).unwrap_or_default();
    match auto_memory::application::manual::find(&topic) {
        Some(page) => {
            print!("{}", page.body);
            ExitCode::SUCCESS
        }
        None => usage(&format!(
            "no manual entry for '{topic}'; try `auto-memory man --list`"
        )),
    }
}

fn install_man_pages(directory: Option<PathBuf>) -> ExitCode {
    let root = directory.unwrap_or_else(|| {
        std::env::var_os("HOME").map_or_else(
            || PathBuf::from(".local/share/man"),
            |home| PathBuf::from(home).join(".local/share/man"),
        )
    });
    let man1 = root.join("man1");
    let man3 = root.join("man3");
    for directory in [&man1, &man3] {
        if let Err(error) = std::fs::create_dir_all(directory) {
            eprintln!("could not create {}: {error}", directory.display());
            return ExitCode::FAILURE;
        }
    }

    let main_page = ".TH AUTO-MEMORY 1\n.SH NAME\nauto-memory \\- local-first markdown knowledge base\n\
        .SH SYNOPSIS\n.B auto-memory\nCOMMAND [OPTIONS]\n.SH DESCRIPTION\n\
        Markdown in an Obsidian vault is the durable state; SQLite holds a rebuildable \
        full-text and vector index. The MCP server exposes the graph to agents.\n\
        .SH SEE ALSO\nauto-memory-search-notes(3), auto-memory-read-note(3), auto-memory-man(3)\n";
    let path = man1.join("auto-memory.1");
    if let Err(error) = std::fs::write(&path, main_page) {
        eprintln!("could not write {}: {error}", path.display());
        return ExitCode::FAILURE;
    }
    println!("installed {}", path.display());

    for page in auto_memory::application::manual::pages() {
        let path = man3.join(format!("auto-memory-{}.3", page.name));
        let content = markdown_man_page(page.name, page.body);
        if let Err(error) = std::fs::write(&path, content) {
            eprintln!("could not write {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
        println!("installed {}", path.display());
    }

    if let Ok(output) = std::process::Command::new("manpath").output()
        && output.status.success()
    {
        let root = root.to_string_lossy();
        let listed = String::from_utf8_lossy(&output.stdout);
        if !listed
            .split(':')
            .any(|entry| entry.trim_end_matches('/') == root)
        {
            eprintln!(
                "warning: {root} is not on your manpath; add it with:\n  \
                 export MANPATH=\"{root}:$MANPATH\""
            );
        }
    }
    println!("\nTry: man auto-memory");
    ExitCode::SUCCESS
}

fn markdown_man_page(name: &str, body: &str) -> String {
    let mut out = format!(
        ".TH \"AUTO-MEMORY-{}\" \"3\"\n.SH NAME\n{name} \\- Auto Memory manual page\n",
        name.to_uppercase()
    );
    let mut in_code = false;
    for line in body.lines() {
        if line.starts_with("```") {
            out.push_str(if in_code { ".fi\n" } else { ".nf\n" });
            in_code = !in_code;
            continue;
        }
        if in_code {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if let Some(title) = line.strip_prefix("## ") {
            out.push_str(&format!(".SS {title}\n"));
        } else if let Some(title) = line.strip_prefix("# ") {
            out.push_str(&format!(".SH {title}\n"));
        } else if let Some(item) = line.strip_prefix("- ") {
            out.push_str(".IP \\(bu 2\n");
            out.push_str(&escape_man(item));
            out.push('\n');
        } else if line.starts_with('|') {
            out.push_str(&escape_man(line));
            out.push('\n');
        } else if line.is_empty() {
            out.push_str(".PP\n");
        } else {
            out.push_str(&escape_man(line));
            out.push('\n');
        }
    }
    out
}

fn escape_man(line: &str) -> String {
    let escaped = line.replace('\\', "\\\\");
    if escaped.starts_with('.') || escaped.starts_with('\'') {
        format!("\\&{escaped}")
    } else {
        escaped
    }
}

async fn search_command(args: SearchArgs) -> ExitCode {
    let SearchArgs {
        query,
        index,
        project: permalink,
        title,
        note_type,
        tag,
        status,
        category,
        entity_type,
        permalink: permalink_filter,
        meta,
        after_date,
        page,
        page_size,
        vector,
        hybrid,
        min_similarity,
        embed,
        rerank,
    } = args;
    let Some((index, _user)) = cli_index(index) else {
        return ExitCode::FAILURE;
    };
    let store = match Store::open(&index).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("failed to open index {}: {error}", index.display());
            return ExitCode::FAILURE;
        }
    };
    let project = match store.project_by_permalink(&permalink).await {
        Ok(Some(project)) => project,
        Ok(None) => {
            eprintln!("project not found: {permalink}");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("failed to read project: {error}");
            return ExitCode::FAILURE;
        }
    };

    let query_text = (!query.is_empty()).then(|| query.join(" "));
    let mut search = TextSearchOptions {
        query: query_text.clone(),
        page: page.unwrap_or(1),
        page_size: page_size.unwrap_or(10),
        ..TextSearchOptions::default()
    };
    if let Some(value) = title {
        search.title = Some(value);
    }
    if let Some(value) = note_type {
        search.note_types.push(value);
    }
    if let Some(value) = tag {
        search.tags.push(value);
    }
    if let Some(value) = category {
        search.categories.push(value);
    }
    if let Some(value) = status {
        search.status = Some(value);
    }
    if let Some(value) = entity_type {
        match value.parse::<SearchItemType>() {
            Ok(item_type) => search.entity_types = vec![item_type],
            Err(_) => return usage(&format!("unknown entity type: {value}")),
        }
    } else {
        // The reference's implicit default: a category filter scopes the search to
        // observation rows, because categories only exist there.
        search.entity_types = auto_memory::search::default_entity_types(&search.categories);
    }
    if let Some(value) = permalink_filter {
        if value.contains('*') {
            search.permalink_match = Some(value);
        } else {
            search.permalink = Some(value);
        }
    }
    if let Some(value) = meta {
        let Some((key, value)) = value.split_once('=') else {
            return usage("--meta expects key=value");
        };
        // `note_type` is the model column name; the frontmatter key is `type` (the
        // reference aliases it the same way on the MCP path).
        let key = if key == "note_type" { "type" } else { key };
        // `--meta` is the CLI's exact-match spelling; the operator forms are reachable
        // through the MCP `metadata_filters` object, which is where agents use them.
        search
            .metadata_filters
            .push(auto_memory::search::filters::FieldFilter {
                key: key.to_owned(),
                ops: vec![auto_memory::search::filters::FilterOp::Eq(
                    serde_json::Value::String(value.to_owned()),
                )],
            });
    }
    if let Some(value) = after_date {
        // Search bounds go through `dateparser`, not the timeframe parser the context
        // tools use; see `domain::dateparser` for why the two disagree.
        let Some(bound) = auto_memory::domain::dateparser::parse_after_date(&value) else {
            return usage(&format!("--after-date is not a date or window: {value}"));
        };
        search.after_date = Some(bound);
    }

    // Semantic modes reuse the filter set; the shared retrieval flow embeds the query
    // and executes the selected mode.
    let semantic = vector || hybrid;
    let mut provider = None;
    let mut reranker = None;
    if semantic {
        let loaded = match embedding_provider(&embed) {
            Ok(provider) => provider,
            Err(message) => {
                eprintln!("Error: {message}");
                return ExitCode::FAILURE;
            }
        };
        // The reranker is opt-in (`--reranker`, or a fixture), like the reference's
        // `reranker_enabled=False` default.
        let loaded_reranker = if rerank.reranker || rerank.reranker_fixture.is_some() {
            match rerank_provider(&rerank, &embed) {
                Ok(provider) => Some(provider),
                Err(message) => {
                    eprintln!("Error: {message}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            None
        };
        provider = Some(loaded);
        reranker = loaded_reranker;
    }

    let retrieval = if let Some(embedding) = provider.as_deref() {
        let Some(query) = query_text.as_deref() else {
            return usage("semantic search requires a query");
        };
        let rerank = reranker.as_ref().map(|provider| RerankOptions {
            provider: provider.as_ref(),
            candidates: rerank
                .reranker_candidates
                .unwrap_or(DEFAULT_RERANKER_CANDIDATES),
            max_document_chars: rerank
                .reranker_max_chars
                .unwrap_or(DEFAULT_RERANKER_MAX_DOCUMENT_CHARS),
        });
        Retrieval::Semantic(SemanticRequest {
            query,
            mode: if hybrid {
                SemanticMode::Hybrid
            } else {
                SemanticMode::Vector
            },
            min_similarity,
            embedding: embedding as &dyn EmbeddingProvider,
            rerank,
        })
    } else {
        Retrieval::Text
    };

    match search_project(
        &store,
        SearchRequest {
            project_id: project.id,
            options: search,
            retrieval,
        },
    )
    .await
    {
        Ok(page) => print_json(&serde_json::json!({
            "results": page.results,
            "total": page.total,
            "total_is_exact": page.total_is_exact,
            "has_more": page.has_more,
            "current_page": page.current_page,
            "page_size": page.page_size,
        })),
        Err(error) => {
            eprintln!("Error: search failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Build the embedding provider selected by the CLI flags.
///
/// `--embedding-fixture <json>` replays captured reference vectors (offline, no ONNX
/// runtime needed); otherwise the reference ONNX model is loaded from `--model-cache`.
fn embedding_provider(
    args: &EmbeddingArgs,
) -> Result<Box<dyn EmbeddingProvider + Send + Sync>, String> {
    if let Some(path) = &args.embedding_fixture {
        let json = std::fs::read_to_string(path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let provider = FixtureEmbeddingProvider::from_json(&json)
            .map_err(|error| format!("failed to load {}: {error}", path.display()))?;
        return Ok(Box::new(provider));
    }
    let cache = model_cache(args.model_cache.as_deref());
    let runtime = resolve_onnx_runtime(args.onnx_runtime.as_deref());
    let provider = OnnxEmbeddingProvider::load_from_cache(&cache, runtime.as_deref())
        .map_err(|error| format!("failed to load the embedding model: {error}"))?;
    Ok(Box::new(provider))
}

/// Build the cross-encoder reranker when the caller asked for one.
///
/// `--reranker-fixture FILE` supplies deterministic scores (a JSON map of query →
/// document → relevance) for tests and offline runs; otherwise the reference model is
/// loaded from the shared fastembed cache.
fn rerank_provider(
    args: &RerankArgs,
    embed: &EmbeddingArgs,
) -> Result<Box<dyn RerankProvider + Send + Sync>, String> {
    if let Some(path) = &args.reranker_fixture {
        let json = std::fs::read_to_string(path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let provider = FixtureRerankProvider::from_json(&json)
            .map_err(|error| format!("failed to load {}: {error}", path.display()))?;
        return Ok(Box::new(provider));
    }
    let cache = model_cache(embed.model_cache.as_deref());
    let runtime = resolve_onnx_runtime(embed.onnx_runtime.as_deref());
    let provider = OnnxRerankProvider::load_from_cache(&cache, runtime.as_deref())
        .map_err(|error| format!("failed to load the reranker: {error}"))?;
    Ok(Box::new(provider))
}

/// The model cache to read the embedding and reranker models from.
///
/// `--model-cache` wins, then `AUTO_MEMORY_MODEL_CACHE`, then the discovered default
/// (see `default_model_cache`) — which prefers the reference installation's cache so an
/// existing setup needs no download, and otherwise names this port's own directory.
fn model_cache(explicit: Option<&Path>) -> PathBuf {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os(MODEL_CACHE_ENV).map(PathBuf::from))
        .unwrap_or_else(default_model_cache)
}

fn print_json<T: serde::Serialize>(value: &T) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("failed to serialize output: {error}");
            ExitCode::FAILURE
        }
    }
}
