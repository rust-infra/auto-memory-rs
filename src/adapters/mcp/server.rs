//! Minimal MCP stdio server exposing the local core tools.
//!
//! Transport contract (`specs/mcp-spec.md` §1): newline-delimited JSON-RPC 2.0 on
//! **stdout**, logs and diagnostics on stderr. Implemented methods: `initialize`,
//! `notifications/initialized`, `ping`, `tools/list`, and `tools/call` for the note,
//! search, graph, and diagnostics tools this port supports.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use super::helpers::MAX_BINARY_CONTENT_BYTES;
use super::helpers::as_tool_error;
use super::helpers::capitalize;
use super::helpers::compact_context_payload;
use super::helpers::compact_search_payload;
use super::helpers::content_declares_type;
use super::helpers::content_items_result;
use super::helpers::dedent;
use super::helpers::document_title;
use super::helpers::encode_base64;
use super::helpers::format_not_found_message;
use super::helpers::format_related_results;
use super::helpers::guess_content_type;
use super::helpers::has_search_criteria;
use super::helpers::is_allowed_image_media_type;
use super::helpers::is_valid_project_directory;
use super::helpers::json_result;
use super::helpers::metadata_pairs;
use super::helpers::move_result;
use super::helpers::overwrite_error;
use super::helpers::page_payload;
use super::helpers::parse_activity_types;
use super::helpers::parse_entity_type_names;
use super::helpers::parse_opening_frontmatter;
use super::helpers::plain_text_result;
use super::helpers::required_str;
use super::helpers::revision_conflict_result;
use super::helpers::score_of;
use super::helpers::text_item;
use super::helpers::text_result;
use super::helpers::unwrapped_result;
use super::params::{
    BuildContextParams, CatParams, ChatgptFetchParams, ChatgptSearchParams,
    CreateMemoryProjectParams, DeleteNoteParams, DeleteProjectParams, EditNoteParams, FindParams,
    GrepParams, ListDirectoryParams, ListMemoryProjectsParams, LsParams, ManParams, MoveNoteParams,
    ReadContentParams, ReadNoteParams, RecentActivityParams, SchemaDiffParams, SchemaInferParams,
    SchemaValidateParams, SearchNotesParams, TailParams, ToolArguments, ViewNoteParams,
    WriteNoteParams,
};

use strum::{Display, EnumIter, EnumString, IntoEnumIterator, IntoStaticStr};

use crate::application::activity::{
    ActivityOptions, recent_context, recent_rows, render_activity_text,
};
use crate::application::context::{ContextOptions, build_context};
use crate::application::directory::{
    DirectoryOptions, DirectorySortOrder, list_directory, render_directory_text,
};
use crate::application::note::{NoteDocument, NoteMetadata, NoteService};
use crate::application::schema::SchemaService;
use crate::application::schema_tools;
use crate::application::search::{
    RerankOptions, Retrieval, SearchRequest, SemanticMode, SemanticRequest, search_project,
};
use crate::application::search_text::{
    SearchType, no_criteria_guidance, render_search_markdown, search_failed_guidance,
    semantic_disabled_guidance,
};
use crate::domain::permalink::generate_permalink;
use crate::domain::search::SearchItemType;
use crate::domain::timeframe;
use crate::error::{Error, Result};
use crate::indexing::{IndexOptions, IndexService};
use crate::markdown::{EditOperation, EditOptions};
use crate::runtime::rerank::{
    DEFAULT_RERANKER_CANDIDATES, DEFAULT_RERANKER_MAX_DOCUMENT_CHARS, RerankProvider,
};
use crate::search::embedding::EmbeddingProvider;
use crate::search::text::TextSearchOptions;
use crate::storage::Store;

/// JSON-RPC protocol version reported in `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Server name reported in `initialize`.
pub const SERVER_NAME: &str = "auto-memory-rs";

/// Orientation text delivered in `initialize` and over HTTP.
pub(crate) const SERVER_INSTRUCTIONS: &str = "\
Auto Memory is a persistent Markdown knowledge base shared by the user and their AI \
assistants. Start with `recent_activity` to orient yourself, search before creating a \
note, and read a note before updating it. The notes are the source of truth; the index \
is derived from them. `memory://ai_assistant_guide` has the full onboarding guide.";

/// The onboarding resource served at `memory://ai_assistant_guide`.
const AI_ASSISTANT_GUIDE: &str = "\
# AI Assistant Guide for Auto Memory

Auto Memory is a persistent Markdown knowledge base shared by the user and their AI
assistants. Use it for information that should survive this conversation: decisions,
discoveries, plans, preferences, and connected reference material.

## Start usefully

1. Call `recent_activity` to orient in the user's existing notes.
2. A server started with `--project` is pinned to that project. Otherwise pass
   `project` or `project_id` on a call to reach another registered project.
3. No recent activity does not prove the knowledge base is empty. If the user appears
   new, explain the shared-memory loop and offer a useful first note. Wait for
   agreement before creating it.

## Work with the user's knowledge

- Search before creating a note so related knowledge is reused instead of duplicated.
- Read a matching note before updating it, then use `edit_note` for focused changes.
- Use `write_note` for a new note. Use its `directory` parameter to choose the folder.
- Keep notes useful and connected; add observations, tags, or WikiLinks when they
  improve later retrieval, not to satisfy a quota.
- Confirm meaningful writes.

The tool descriptions and input schemas exposed by this MCP server are authoritative
for the installed tool names and arguments.
";

/// Pull `tag:<value>` shorthand out of a search query.
///
/// Reference `search_notes` parses the shorthand at the tool boundary so it works in
/// every mode, including hybrid/vector where a literal `tag:` would be meaningless.
/// Values may be comma-separated; leftover `AND`/`OR`/`NOT` connectors are dropped,
/// and any remaining text stays as the query. An explicit `tags` filter is merged.
fn extract_tag_shorthand(
    query: Option<&str>,
    tags: Option<Vec<String>>,
) -> (Option<String>, Option<Vec<String>>) {
    let Some(query) = query else {
        return (None, tags);
    };
    if !query.to_ascii_lowercase().contains("tag:") {
        return (Some(query.to_owned()), tags);
    }
    let mut extracted = Vec::new();
    let mut remainder = Vec::new();
    for token in query.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        let Some(index) = lower.find("tag:") else {
            remainder.push(token);
            continue;
        };
        for tag in token[index + 4..].split(',') {
            if !tag.is_empty() {
                extracted.push(tag.to_owned());
            }
        }
        let prefix = &token[..index];
        if !prefix.is_empty() {
            remainder.push(prefix);
        }
    }
    if extracted.is_empty() {
        return (Some(query.to_owned()), tags);
    }
    let mut merged: Vec<String> = Vec::new();
    for tag in tags.unwrap_or_default().into_iter().chain(extracted) {
        if !merged.contains(&tag) {
            merged.push(tag);
        }
    }
    let leftover = remainder
        .into_iter()
        .filter(|word| !matches!(word.to_ascii_uppercase().as_str(), "AND" | "OR" | "NOT"))
        .collect::<Vec<_>>()
        .join(" ");
    let query = (!leftover.trim().is_empty()).then(|| leftover.trim().to_owned());
    (query, Some(merged))
}

/// Stamp every result row with the project that produced it.
///
/// Reference `SearchResult`: `project_id` is the integer row id, `project_external_id`
/// the stable UUID, and a multi-project page additionally names the project for the
/// caller's next routed call.
fn stamp_project_fields(
    payload: &mut Value,
    project_id: i64,
    external_id: &str,
    name: Option<&str>,
) {
    let Some(rows) = payload["results"].as_array_mut() else {
        return;
    };
    for row in rows {
        let Some(object) = row.as_object_mut() else {
            continue;
        };
        object.insert("project_id".to_owned(), json!(project_id));
        object.insert("project_external_id".to_owned(), json!(external_id));
        match name {
            Some(name) => {
                object.insert("project".to_owned(), json!(name));
            }
            None => {
                object.remove("project");
            }
        }
    }
}

/// The text embedded to look for notes near a freshly created one.
///
/// Reference `_compose_similarity_probe`: title, a blank line, then the body without
/// frontmatter, capped at 900 characters.
fn similarity_probe(title: &str, content: &str) -> String {
    let body = crate::markdown::serialize::split_frontmatter(content)
        .ok()
        .flatten()
        .map_or_else(|| content.to_owned(), |(_, rest)| rest);
    let opening: String = body.chars().take(900).collect();
    format!("{title}\n\n{opening}")
}

/// Choose the notes worth mentioning as "similar existing" (upstream 0.24.0 #1259).
///
/// Split out of [`McpServer::similar_notes`] so the selection rule is testable without an
/// embedding runtime: the threshold, the self-exclusion, the already-linked skip and the
/// cap are all decisions, not plumbing.
fn select_similar_notes(
    rows: Vec<crate::domain::SearchResult>,
    written_path: &str,
    linked_targets: &[String],
    similarity_floor: f32,
    limit: usize,
) -> Vec<Value> {
    let mut similar = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    for row in rows {
        if row.file_path == written_path || row.score < similarity_floor {
            continue;
        }
        // One row per note: a note can contribute several chunks, and the caller
        // only needs each candidate named once.
        if !seen_paths.insert(row.file_path.clone()) {
            continue;
        }
        // A target is stored as authored, so compare against the path, the permalink and
        // the title a link could have named.
        let already_linked = linked_targets.iter().any(|target| {
            target == &row.file_path
                || row
                    .permalink
                    .as_deref()
                    .is_some_and(|permalink| target == permalink)
                || target == &row.title
                || row.file_path.ends_with(&format!("{target}.md"))
        });
        if already_linked {
            continue;
        }
        similar.push(json!({
            "title": row.title,
            "permalink": row.permalink,
            "file_path": row.file_path,
        }));
        if similar.len() >= limit {
            break;
        }
    }
    similar
}

/// One `resources/read` result.
fn resource_contents(uri: &str, mime_type: &str, text: String) -> Value {
    json!({
        "contents": [{
            "uri": uri,
            "mimeType": mime_type,
            "text": text,
        }]
    })
}

/// One prompt response: a single user message carrying the rendered guidance.
fn prompt_payload(description: &str, text: String) -> Value {
    json!({
        "description": description,
        "messages": [{
            "role": "user",
            "content": { "type": "text", "text": text },
        }],
    })
}

/// The recent-activity prompt guidance (the model calls the tool itself).
fn recent_activity_prompt(timeframe: &str) -> String {
    format!(
        "# Recent Activity Context\n\n\
         This is a memory retrieval session showing recent activity.\n\n\
         Call `recent_activity(timeframe=\"{timeframe}\")` to load it.\n\n\
         ---\n\n\
         ## Next Steps\n\n\
         1. **Explore specific items** — use `read_note(\"permalink\")`.\n\
         2. **Search for related content** — use `search_notes(\"topic\")`.\n\
         3. **Build context** — use `build_context(\"memory://path\")`.\n\n\
         ## Capture Opportunity\n\n\
         If this activity shows a pattern or development worth tracking, offer to record \
         it with `write_note`."
    )
}

/// The tools `tools/list` advertises and `tools/call` accepts.
///
/// The wire names are the compatibility contract (`specs/mcp-spec.md` §3–5); the
/// `strum` derives generate them from the variant names (`WriteNote` → `write_note`,
/// `AutoMemoryDiagnostics` → `auto_memory_diagnostics`), so the enum is the only
/// place a tool name is written down. `EnumIter` supplies the advertised order for
/// `tools/list` and the diagnostics report, `FromStr` parses a `tools/call` name, and
/// `call_tool` matches on the variant exhaustively — a tool that reaches one surface
/// but not the others is a compile error (or a test failure) instead of silent drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumIter, EnumString, IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum ToolName {
    /// `write_note` — create a markdown note in the vault.
    WriteNote,
    /// `read_note` — read a note by title or permalink.
    ReadNote,
    /// `edit_note` — append, prepend, find/replace, replace or insert a section.
    EditNote,
    /// `move_note` — move or rename a note (or a whole directory).
    MoveNote,
    /// `delete_note` — delete a note (or a whole directory) from vault and index.
    DeleteNote,
    /// `search_notes` — the FTS5/vector/hybrid search surface.
    SearchNotes,
    /// `search` — the OpenAI-client-only ChatGPT compatibility adapter.
    Search,
    /// `fetch` — the OpenAI-client-only ChatGPT compatibility adapter.
    Fetch,
    /// `build_context` — `memory://` graph context.
    BuildContext,
    /// `schema_validate` — validate notes against their Picoschema definitions.
    SchemaValidate,
    /// `schema_infer` — suggest a Picoschema definition from observed usage.
    SchemaInfer,
    /// `schema_diff` — detect drift between a definition and observed usage.
    SchemaDiff,
    /// `auto_memory_diagnostics` — version, project, and index report.
    AutoMemoryDiagnostics,
    /// `list_directory` — browse the vault directory tree.
    ListDirectory,
    /// `read_content` — read a file's raw content by path or permalink.
    ReadContent,
    /// `view_note` — render a note as a markdown artifact.
    ViewNote,
    /// `recent_activity` — recent rows for one project or across all projects.
    RecentActivity,
    /// `list_memory_projects` — list projects with their status.
    ListMemoryProjects,
    /// `create_memory_project` — create an Auto Memory project.
    CreateMemoryProject,
    /// `delete_project` — delete an Auto Memory project.
    DeleteProject,
    /// `cat` — read a note by path, section, or line range (upstream 0.24.0 #1398).
    Cat,
    /// `grep` — find matching lines across notes.
    Grep,
    /// `ls` — list a directory, with projects as mount points.
    Ls,
    /// `find` — find notes by metadata predicates.
    Find,
    /// `tail` — the last lines of recently updated notes.
    Tail,
    /// `man` — the packaged manual.
    Man,
}

/// How a tool renders its result (`output_format`).
///
/// The reference never rejects the value: an unknown one falls back to the tool's own
/// default (text everywhere, except `build_context`), so
/// [`OutputFormat::from_argument`] parses leniently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, EnumString, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum OutputFormat {
    /// The markdown/text surface (reference default).
    #[default]
    Text,
    /// The JSON payload.
    Json,
}

impl OutputFormat {
    /// The `output_format` argument of one tool call, falling back to `default` when the
    /// caller omits it, names a value the tool does not recognize, or spells it as
    /// something other than a string.
    ///
    /// The default is per tool: every tool renders text unless asked for JSON, except
    /// `build_context`, whose payload is JSON unless asked for text. The argument
    /// structs in `adapters::mcp::params` hand the raw argument over as an optional
    /// string.
    pub fn from_argument(value: Option<&str>, default: Self) -> Self {
        value
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    }

    /// Whether the caller asked for the JSON payload.
    pub fn is_json(self) -> bool {
        matches!(self, Self::Json)
    }
}

impl ToolName {
    /// Whether the tool can change the vault (hidden by `--read-only`).
    pub fn is_mutating(self) -> bool {
        matches!(
            self,
            Self::WriteNote
                | Self::EditNote
                | Self::MoveNote
                | Self::DeleteNote
                | Self::CreateMemoryProject
                | Self::DeleteProject
        )
    }

    /// Whether this is one of the POSIX-style read verbs
    /// (`enable_posix_tools` controls their visibility).
    pub fn is_posix(self) -> bool {
        matches!(
            self,
            Self::Cat | Self::Grep | Self::Ls | Self::Find | Self::Tail | Self::Man
        )
    }
}

/// One MCP session bound to a project.
/// The server's default scope, saved while one call is routed elsewhere.
struct SavedScope {
    project_id: i64,
    project_name: String,
    project_external_id: String,
    permalink: String,
    vault: std::path::PathBuf,
}

/// One MCP session: tools over one indexed project.
pub struct McpServer<'a> {
    store: &'a mut Store,
    project_id: i64,
    project_name: String,
    /// Project external id (UUID); the reference passes this to onboarding examples.
    project_external_id: String,
    permalink: String,
    vault: PathBuf,
    /// `clientInfo` reported by `initialize`, used by the ChatGPT-only adapters.
    client_info: Option<ClientInfo>,
    /// Cross-encoder reranker for the semantic search types, when one is configured.
    ///
    /// Stored as an `Arc` (rather than a `Box`) so one reranker can be shared by
    /// every HTTP session the Streamable HTTP transport spawns.
    reranker: Option<Arc<dyn RerankProvider + Send + Sync>>,
    /// How many top candidates the reranker rescores.
    reranker_candidates: usize,
    /// Per-candidate character cap for the reranker.
    reranker_max_document_chars: usize,
    /// When set, the mutating tools are neither advertised nor callable.
    read_only: bool,
    /// Embedding runtime for `search_type="vector"`/`"hybrid"`/`"semantic"`.
    ///
    /// `None` means semantic search is unavailable, which the tool reports as guidance
    /// rather than falling back to a text search. Shared across HTTP sessions for the
    /// same reason as [`Self::reranker`].
    provider: Option<Arc<dyn EmbeddingProvider + Send + Sync>>,
    /// Configured default for an un-typed `search_notes` call (reference
    /// `default_search_type`). `None` falls back to `hybrid` when a provider is
    /// attached, else `text`.
    default_search_type: Option<String>,
    /// User-level behavior configuration (POSIX visibility, overwrite default, filenames).
    config: crate::config::Config,
    /// When true, a per-call `project`/`project_id` is ignored (reference
    /// `BASIC_MEMORY_MCP_PROJECT` single-project mode). `auto-memory mcp --project`
    /// pins the server; without the flag one session may route between projects.
    constrained: bool,
}

/// What one `search_notes` call turned into.
enum SearchToolOutcome {
    /// A search page, rendered as JSON or markdown by the caller.
    Payload(Value),
    /// Guidance text (no criteria, an unknown `search_type`, semantic search disabled).
    Guidance(String),
}

/// The `initialize` `clientInfo` fields that decide client identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ClientInfo {
    /// Reported client name.
    name: Option<String>,
    /// Reported client title.
    title: Option<String>,
}

impl ClientInfo {
    /// Parse `params.clientInfo`; `None` when the client reported nothing.
    fn from_initialize(params: &Value) -> Option<Self> {
        let info = params.get("clientInfo")?;
        Self::from_parts(
            info.get("name").and_then(Value::as_str).map(str::to_owned),
            info.get("title").and_then(Value::as_str).map(str::to_owned),
        )
    }

    /// Build from already-extracted name/title (the HTTP transport's typed
    /// `initialize` hands these over directly instead of a raw `Value`).
    ///
    /// Blank and whitespace-only values are dropped, matching [`Self::from_initialize`],
    /// and a pair with nothing left is reported as `None`.
    pub(crate) fn from_parts(name: Option<String>, title: Option<String>) -> Option<Self> {
        let clean = |value: Option<String>| -> Option<String> {
            let value = value?.trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        let info = Self {
            name: clean(name),
            title: clean(title),
        };
        (info.name.is_some() || info.title.is_some()).then_some(info)
    }

    /// The reported client name, for logging.
    pub(crate) fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Whether this is OpenAI's MCP client (`openai-mcp` or `openai-mcp/<version>`).
    fn is_openai_mcp(&self) -> bool {
        [&self.name, &self.title]
            .into_iter()
            .flatten()
            .any(|value| {
                let normalized = value.to_lowercase();
                normalized == "openai-mcp" || normalized.starts_with("openai-mcp/")
            })
    }
}

impl<'a> McpServer<'a> {
    /// Create a session for one indexed project.
    pub fn new(
        store: &'a mut Store,
        project_id: i64,
        project_name: impl Into<String>,
        project_external_id: impl Into<String>,
        permalink: impl Into<String>,
        vault: impl Into<PathBuf>,
    ) -> Self {
        let config = crate::config::load_user_config()
            .values()
            .cloned()
            .unwrap_or_default();
        Self {
            store,
            project_id,
            project_name: project_name.into(),
            project_external_id: project_external_id.into(),
            permalink: permalink.into(),
            vault: vault.into(),
            client_info: None,
            provider: None,
            default_search_type: config.default_search_type.clone(),
            config,
            constrained: true,
            reranker: None,
            reranker_candidates: DEFAULT_RERANKER_CANDIDATES,
            reranker_max_document_chars: DEFAULT_RERANKER_MAX_DOCUMENT_CHARS,
            read_only: false,
        }
    }

    /// Serve a read-only session: the mutating tools are hidden from `tools/list` and
    /// refused by `tools/call`.
    #[must_use]
    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Whether per-call `project`/`project_id` arguments are honored.
    ///
    /// The reference constrains a server started with `--project` and leaves it
    /// unconstrained otherwise; an unconstrained server still has a default scope for
    /// calls that name no project.
    #[must_use]
    pub fn with_constrained(mut self, constrained: bool) -> Self {
        self.constrained = constrained;
        self
    }

    /// The tools this session advertises.
    fn tools(&self) -> Vec<Value> {
        let mut tools = advertised_tools(self.read_only);
        if !self.config.enable_posix_tools {
            tools.retain(|tool| {
                tool["name"]
                    .as_str()
                    .and_then(|name| name.parse::<ToolName>().ok())
                    .is_none_or(|tool| !tool.is_posix())
            });
        }
        tools
    }

    /// Attach an embedding runtime, enabling the semantic `search_type`s.
    ///
    /// Accepts either the `Box<dyn ...>` the CLI builds or an `Arc<...>`; the HTTP
    /// transport shares one `Arc` across sessions.
    pub fn with_provider(
        mut self,
        provider: impl Into<Arc<dyn EmbeddingProvider + Send + Sync>>,
    ) -> Self {
        self.provider = Some(provider.into());
        self
    }

    /// Attach a cross-encoder reranker for the semantic search types.
    pub fn with_reranker(
        mut self,
        reranker: impl Into<Arc<dyn RerankProvider + Send + Sync>>,
    ) -> Self {
        self.reranker = Some(reranker.into());
        self
    }

    /// Record the `clientInfo` the caller reported.
    ///
    /// The stdio transport learns it from the raw `initialize` frame inside
    /// [`Self::handle`]; the HTTP transport gets it from rmcp's typed request and
    /// hands the parsed value over here.
    pub(crate) fn with_client_info(mut self, client_info: Option<ClientInfo>) -> Self {
        self.client_info = client_info;
        self
    }

    /// Override the reranker's candidate window (reference `reranker_candidates`).
    pub fn with_reranker_candidates(mut self, candidates: usize) -> Self {
        self.reranker_candidates = candidates;
        self
    }

    /// Override the reranker's per-document character cap.
    pub fn with_reranker_max_document_chars(mut self, max_document_chars: usize) -> Self {
        self.reranker_max_document_chars = max_document_chars;
        self
    }

    /// Serve requests until the input stream ends.
    ///
    /// Only protocol frames are written to `output`; anything else goes to stderr,
    /// which keeps the transport clean for MCP clients. This is the blocking entry
    /// point (library callers and embedding); the CLI runs [`Self::serve_async`].
    pub fn serve(&mut self, input: impl BufRead, mut output: impl Write) -> Result<()> {
        let runtime = crate::runtime::executor::runtime()?;
        for line in input.lines() {
            let line = line?;
            if let Some(response) = runtime.block_on(self.handle_line(&line)) {
                writeln!(output, "{response}")?;
                output.flush()?;
            }
        }
        Ok(())
    }

    /// Serve requests until the input ends or `shutdown` resolves (the CLI path).
    ///
    /// Frames are read on the runtime instead of a blocked thread, and each tool call
    /// awaits the async core services. SQLite runs on tokio-rusqlite's connection
    /// thread; CPU-heavy ONNX work can still move to the blocking pool. That requires a
    /// multi-thread runtime; see [`crate::runtime::executor`].
    ///
    /// `shutdown` is checked between frames, never mid-request: a call already in
    /// flight still answers, and no frame is written partially. Response order stays
    /// the request order — the tools serialize on one `Store` connection, so
    /// pipelining them onto the blocking pool would buy nothing but nondeterminism in
    /// a stdout contract that clients (and the golden captures) read as a sequence.
    pub async fn serve_async(
        &mut self,
        input: impl AsyncBufRead + Unpin,
        mut output: impl AsyncWrite + Unpin,
        shutdown: impl Future<Output = ()>,
    ) -> Result<()> {
        let mut lines = input.lines();
        tokio::pin!(shutdown);
        loop {
            let line = tokio::select! {
                line = lines.next_line() => line?,
                () = &mut shutdown => return Ok(()),
            };
            let Some(line) = line else {
                return Ok(());
            };
            let Some(response) = self.handle_line(&line).await else {
                continue;
            };
            output.write_all(response.to_string().as_bytes()).await?;
            output.write_all(b"\n").await?;
            output.flush().await?;
        }
    }

    /// Turn one transport line into a response frame.
    ///
    /// `None` covers the three frames that produce no response: a blank keep-alive
    /// line, a line that is not JSON (reported on stderr, never stdout), and a
    /// notification.
    async fn handle_line(&mut self, line: &str) -> Option<Value> {
        if line.trim().is_empty() {
            return None;
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(request) => request,
            Err(error) => {
                eprintln!("auto-memory mcp: ignoring malformed frame: {error}");
                return None;
            }
        };
        self.handle(&request).await
    }

    /// Handle one JSON-RPC request; `None` for notifications.
    pub async fn handle(&mut self, request: &Value) -> Option<Value> {
        let method = request["method"].as_str().unwrap_or_default();
        let id = request.get("id").cloned();
        // A notification (`notifications/initialized` and friends) carries no id and
        // expects no response.
        let id = id?;
        let result = match method {
            "initialize" => {
                // The ChatGPT adapters are gated on the client identity reported here.
                self.client_info = ClientInfo::from_initialize(&request["params"]);
                Ok(json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    // Upstream 0.24.0 (#610): notes answer `resources/read`, and the
                    // manual is served beside them. `prompts` advertises the one
                    // onboarding prompt.
                    "capabilities": {
                        "tools": {},
                        "resources": { "subscribe": false, "listChanged": false },
                        "prompts": { "listChanged": false },
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": SERVER_INSTRUCTIONS,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tools() })),
            "tools/call" => self.call_tool(&request["params"]).await,
            "resources/list" => Ok(self.resources_list()),
            "resources/templates/list" => Ok(self.resource_templates_list()),
            "resources/read" => self.resources_read(&request["params"]).await,
            "prompts/list" => Ok(self.prompts_list()),
            "prompts/get" => self.prompts_get(&request["params"]).await,
            other => Err(Error::InvalidArgument {
                message: format!("unsupported method: {other}"),
            }),
        };
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32603, "message": error.to_string() },
            }),
        })
    }

    /// Dispatch one `tools/call`. Exposed to the HTTP transport, which translates
    /// rmcp's typed request into this same `{name, arguments}` shape.
    pub(crate) async fn call_tool(&mut self, params: &Value) -> Result<Value> {
        let name = params["name"].as_str().unwrap_or_default();
        // Reference-named diagnostics calls keep working through the rename.
        let name = if name == "basic_memory_diagnostics" {
            "auto_memory_diagnostics"
        } else {
            name
        };
        let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
        let tool = name
            .parse::<ToolName>()
            .map_err(|_| Error::InvalidArgument {
                message: format!("unknown tool: {name}"),
            })?;
        if self.read_only && tool.is_mutating() {
            return Err(Error::InvalidArgument {
                message: format!("tool not available in read-only mode: {name}"),
            });
        }
        if !self.config.enable_posix_tools && tool.is_posix() {
            return Err(Error::InvalidArgument {
                message: format!("tool not available while enable_posix_tools is false: {name}"),
            });
        }
        // An unconstrained server resolves a per-call `project`/`project_id` before
        // dispatch, and restores its default scope afterward even when the tool fails.
        let saved = self.enter_call_scope(&arguments).await?;
        let result = self.call_tool_scoped(tool, &arguments).await;
        self.restore_call_scope(saved);
        match result {
            // A locked note is a refusal the caller can act on, not an internal server
            // failure; surface it with `isError: true` like the other refused writes.
            Err(Error::Locked { path }) => Ok(as_tool_error(text_result(format!(
                "# Note Locked\n\nThe note is locked and cannot be modified: {path}"
            )))),
            other => other,
        }
    }

    /// Resolve and apply an explicit per-call project scope.
    async fn enter_call_scope(&mut self, arguments: &Value) -> Result<Option<SavedScope>> {
        if self.constrained {
            return Ok(None);
        }
        let requested = arguments
            .get("project_id")
            .and_then(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| value.as_i64().map(|id| id.to_string()))
            })
            .or_else(|| {
                arguments
                    .get("project")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        let Some(requested) = requested else {
            return Ok(None);
        };
        let projects = self.store.projects().await?;
        let Some(row) = projects.iter().find(|project| {
            project.external_id == requested
                || project.name == requested
                || project.permalink == requested
        }) else {
            return Err(Error::InvalidArgument {
                message: format!(
                    "unknown project '{requested}'. Known projects: {}",
                    projects
                        .iter()
                        .map(|project| project.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        };
        if row.id == self.project_id {
            return Ok(None);
        }
        let row = row.clone();
        Ok(Some(SavedScope {
            project_id: std::mem::replace(&mut self.project_id, row.id),
            project_name: std::mem::replace(&mut self.project_name, row.name),
            project_external_id: std::mem::replace(&mut self.project_external_id, row.external_id),
            permalink: std::mem::replace(&mut self.permalink, row.permalink),
            vault: std::mem::replace(&mut self.vault, std::path::PathBuf::from(row.path)),
        }))
    }

    fn restore_call_scope(&mut self, saved: Option<SavedScope>) {
        let Some(saved) = saved else {
            return;
        };
        self.project_id = saved.project_id;
        self.project_name = saved.project_name;
        self.project_external_id = saved.project_external_id;
        self.permalink = saved.permalink;
        self.vault = saved.vault;
    }

    /// Dispatch one tool with its arguments. The caller owns scope and read-only checks.
    async fn call_tool_scoped(&mut self, tool: ToolName, arguments: &Value) -> Result<Value> {
        // Every branch returns a complete MCP tool result. Text surfaces (for
        // example `build_context(output_format="text")`) must not be re-encoded as
        // JSON, so wrapping happens once, here and in the helpers below. The match is
        // exhaustive over `ToolName`, so a new variant cannot reach `tools/list`
        // without a dispatch arm — and each arm names the tool's argument type here, so
        // the object a handler reads is the one this call built.
        Ok(match tool {
            ToolName::ReadNote => {
                self.read_note(&ReadNoteParams::from_arguments(arguments))
                    .await?
            }
            ToolName::WriteNote => {
                self.write_note(&WriteNoteParams::from_arguments(arguments))
                    .await?
            }
            ToolName::EditNote => {
                self.edit_note(&EditNoteParams::from_arguments(arguments))
                    .await?
            }
            ToolName::MoveNote => {
                self.move_note(&MoveNoteParams::from_arguments(arguments))
                    .await?
            }
            ToolName::DeleteNote => {
                self.delete_note(&DeleteNoteParams::from_arguments(arguments))
                    .await?
            }
            ToolName::SearchNotes => {
                self.search_notes(&SearchNotesParams::from_arguments(arguments))
                    .await?
            }
            ToolName::Search => {
                self.chatgpt_search(&ChatgptSearchParams::from_arguments(arguments))
                    .await?
            }
            ToolName::Fetch => {
                self.chatgpt_fetch(&ChatgptFetchParams::from_arguments(arguments))
                    .await?
            }
            ToolName::BuildContext => {
                self.build_context(&BuildContextParams::from_arguments(arguments))
                    .await?
            }
            ToolName::ListDirectory => {
                self.list_directory(&ListDirectoryParams::from_arguments(arguments))
                    .await?
            }
            ToolName::ReadContent => {
                self.read_content(&ReadContentParams::from_arguments(arguments))
                    .await?
            }
            ToolName::ViewNote => {
                self.view_note(&ViewNoteParams::from_arguments(arguments))
                    .await?
            }
            ToolName::RecentActivity => {
                self.recent_activity(&RecentActivityParams::from_arguments(arguments))
                    .await?
            }
            ToolName::ListMemoryProjects => {
                self.list_memory_projects(&ListMemoryProjectsParams::from_arguments(arguments))
                    .await?
            }
            ToolName::CreateMemoryProject => {
                self.create_memory_project(&CreateMemoryProjectParams::from_arguments(arguments))
                    .await?
            }
            ToolName::DeleteProject => {
                self.delete_project(&DeleteProjectParams::from_arguments(arguments))
                    .await?
            }
            ToolName::SchemaValidate => {
                self.schema_validate(&SchemaValidateParams::from_arguments(arguments))
                    .await?
            }
            ToolName::SchemaInfer => {
                self.schema_infer(&SchemaInferParams::from_arguments(arguments))
                    .await?
            }
            ToolName::SchemaDiff => {
                self.schema_diff(&SchemaDiffParams::from_arguments(arguments))
                    .await?
            }
            ToolName::AutoMemoryDiagnostics => self.diagnostics().await?,
            ToolName::Cat => self.cat_tool(&CatParams::from_arguments(arguments)).await?,
            ToolName::Grep => {
                self.grep_tool(&GrepParams::from_arguments(arguments))
                    .await?
            }
            ToolName::Ls => self.ls_tool(&LsParams::from_arguments(arguments)).await?,
            ToolName::Find => {
                self.find_tool(&FindParams::from_arguments(arguments))
                    .await?
            }
            ToolName::Tail => {
                self.tail_tool(&TailParams::from_arguments(arguments))
                    .await?
            }
            ToolName::Man => self.man_tool(&ManParams::from_arguments(arguments)).await?,
        })
    }

    async fn read_note(&mut self, params: &ReadNoteParams) -> Result<Value> {
        let identifier = required_str(params.identifier.as_deref(), "identifier")?.to_owned();
        let output_format = params.output_format();
        let include_frontmatter = params.include_frontmatter.unwrap_or(false);
        let page = params.page();
        let page_size = params.page_size();

        // Upstream 0.24.0 (#1501): a bounded read returns numbered lines plus the next
        // range to read. It is a text rendering, so it is answered before the
        // `output_format` split — a caller that asks for lines wants the numbered body
        // whatever else it passed.
        if let Some(start) = params.start_line {
            let Some((_, raw)) = self.read_note_source(&identifier).await? else {
                return Ok(text_result(
                    self.note_text(&identifier, page, page_size).await?,
                ));
            };
            let range = crate::application::lines::read_lines(
                &raw,
                Some(start as usize),
                params.end_line.map(|end| end as usize),
            )?;
            return Ok(text_result(crate::application::lines::render_line_range(
                &identifier,
                &range,
            )));
        }
        if !output_format.is_json() {
            return Ok(text_result(
                self.note_text(&identifier, page, page_size).await?,
            ));
        }
        let include_content = params.include_content.unwrap_or(true);
        match self.read_note_source(&identifier).await? {
            Some((document, raw)) => {
                let (body, frontmatter) = parse_opening_frontmatter(&raw);
                // Upstream 0.24.0 (#1552, #1683): every JSON read carries the revision
                // and `updated_at`, so a caller can guard its next write with
                // `expected_checksum`. `include_content=false` drops the body and
                // frontmatter to keep a refresh cheap.
                if !include_content {
                    return json_result(json!({
                        "title": document.title,
                        "permalink": document.permalink,
                        "file_path": document.file_path,
                        "checksum": crate::storage::checksum_bytes(raw.as_bytes()),
                        "updated_at": document.updated_at,
                    }));
                }
                let checksum = crate::storage::checksum_bytes(raw.as_bytes());
                json_result(json!({
                    "title": document.title,
                    "permalink": document.permalink,
                    "file_path": document.file_path,
                    "content": if include_frontmatter { raw } else { body },
                    "frontmatter": frontmatter,
                    "checksum": checksum,
                    "updated_at": document.updated_at,
                }))
            }
            None => self.missing_note(&identifier, page, page_size).await,
        }
    }

    /// The reference's text surface: raw markdown, or not-found guidance.
    async fn note_text(&mut self, identifier: &str, page: u32, page_size: u32) -> Result<String> {
        if let Some((_, raw)) = self.read_note_source(identifier).await? {
            return Ok(raw);
        }
        if let Some(permalink) = self.find_by_exact_title(identifier).await?
            && let Some((_, raw)) = self.read_note_source(&permalink).await?
        {
            return Ok(raw);
        }
        let candidates = self.search_candidates(identifier, page, page_size).await?;
        if candidates.is_empty() {
            return Ok(format_not_found_message(&self.project_name, identifier));
        }
        Ok(format_related_results(
            &self.project_name,
            identifier,
            &candidates,
        ))
    }

    /// Resolve and read one note, returning `None` instead of an error when absent.
    async fn read_note_source(
        &mut self,
        identifier: &str,
    ) -> Result<Option<(NoteDocument, String)>> {
        let document = match self.notes().read_note(identifier).await {
            Ok(document) => document,
            Err(error) => {
                // Only a miss falls through to the lookup chain; an I/O failure is real.
                return match error {
                    Error::InvalidArgument { .. } => Ok(None),
                    other => Err(other),
                };
            }
        };
        let raw = std::fs::read_to_string(self.vault.join(&document.file_path))?;
        Ok(Some((document, raw)))
    }

    /// The JSON miss payload: nulls, plus suggestion rows when the search found any.
    async fn missing_note(&mut self, identifier: &str, page: u32, page_size: u32) -> Result<Value> {
        let candidates = self.search_candidates(identifier, page, page_size).await?;
        // Upstream 0.24.0 (#1495): a JSON read of a note that does not exist carries
        // `error: "NOTE_NOT_FOUND"`, so a caller can branch on the code instead of
        // inferring absence from a null title. The other fields stay null, which is the
        // shape the 0.23.2 corpus pins.
        let mut payload = json!({
            "title": Value::Null,
            "permalink": Value::Null,
            "file_path": Value::Null,
            "content": Value::Null,
            "frontmatter": Value::Null,
            "error": "NOTE_NOT_FOUND",
        });
        if !candidates.is_empty() {
            // The JSON surface names the fallback rows by title/permalink/file_path; the
            // `type` field only exists in the text surface's rendering.
            payload["related_results"] = Value::Array(
                candidates
                    .iter()
                    .map(|candidate| {
                        json!({
                            "title": candidate["title"],
                            "permalink": candidate["permalink"],
                            "file_path": candidate["file_path"],
                        })
                    })
                    .collect(),
            );
        }
        json_result(payload)
    }

    /// Walk title-search pages looking for a case-insensitive exact title match.
    async fn find_by_exact_title(&mut self, identifier: &str) -> Result<Option<String>> {
        const LOOKUP_PAGE_SIZE: u32 = 10;
        const MAX_PAGES: u32 = 10;
        for page in 1..=MAX_PAGES {
            let found = self
                .store
                .search_text(
                    self.project_id,
                    &TextSearchOptions {
                        title: Some(identifier.to_owned()),
                        page,
                        page_size: LOOKUP_PAGE_SIZE,
                        ..TextSearchOptions::default()
                    },
                )
                .await?;
            if let Some(row) = found
                .results
                .iter()
                .find(|row| row.title.trim().to_lowercase() == identifier.trim().to_lowercase())
            {
                return Ok(row.permalink.clone());
            }
            if !found.has_more {
                break;
            }
        }
        Ok(None)
    }

    /// Text-search suggestions, shaped for `format_related_results`.
    async fn search_candidates(
        &mut self,
        identifier: &str,
        page: u32,
        page_size: u32,
    ) -> Result<Vec<Value>> {
        let found = self
            .store
            .search_text(
                self.project_id,
                &TextSearchOptions {
                    query: Some(identifier.to_owned()),
                    page,
                    page_size,
                    ..TextSearchOptions::default()
                },
            )
            .await?;
        Ok(found
            .results
            .iter()
            .map(|row| {
                json!({
                    "title": row.title,
                    "type": <&str>::from(row.item_type),
                    "permalink": row.permalink,
                    "file_path": row.file_path,
                })
            })
            .collect())
    }

    /// note: write a markdown note and return the JSON or text result.
    async fn write_note(&mut self, params: &WriteNoteParams) -> Result<Value> {
        // note: required arguments fail; optional arguments use reference defaults.
        let title = required_str(params.title.as_deref(), "title")?.to_owned();
        // note: missing content creates an empty note.
        let content = params.content.clone().unwrap_or_default();
        let mut directory = params.directory.clone().unwrap_or_default();
        // note: normalize the explicit project root before validation.
        if directory == "/" {
            directory.clear();
        }
        // note: `None` consults the user's write_note_overwrite_default setting.
        let overwrite = params
            .overwrite
            .unwrap_or(self.config.write_note_overwrite_default);
        let output_format = params.output_format();

        // note: reject paths that escape the project; return a payload, not a transport error.
        if !directory.is_empty() && !is_valid_project_directory(&directory) {
            // Upstream 0.24.0 (#1683): a refused write is a tool error. The payload is
            // unchanged; only `isError` moves, so a client that checks it stops
            // counting a refusal as a write.
            if output_format.is_json() {
                return Ok(as_tool_error(json_result(json!({
                    "title": title,
                    "permalink": Value::Null,
                    "file_path": Value::Null,
                    "checksum": Value::Null,
                    "action": "created",
                    "error": "SECURITY_VALIDATION_ERROR",
                }))?));
            }
            return Ok(as_tool_error(text_result(format!(
                "# Error\n\nDirectory path '{directory}' is not allowed - paths must stay within \
                 project boundaries"
            ))));
        }

        // `note_type` supplies the frontmatter `type` unless the content already
        // declares one; explicit `tags` win over `metadata["tags"]` — both mirroring the
        // reference's merge order.
        let note_type = params
            .note_type
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("note")
            .to_owned();
        let note_type = (!content_declares_type(&content)).then_some(note_type);
        let tags = crate::markdown::frontmatter::parse_tags(params.tags());
        // note: merge general metadata first, then explicit tags.
        let metadata =
            NoteMetadata::from_pairs(metadata_pairs(params.metadata())?).with_tags(&tags);

        // note: append `.md` when the caller gives a bare title.
        let file_name = if title.to_ascii_lowercase().ends_with(".md") {
            title.clone()
        } else if self.config.kebab_filenames {
            // Reference `kebab_filenames`: generated filenames follow the permalink slug.
            format!("{}.md", generate_permalink(&title))
        } else {
            format!("{title}.md")
        };
        let file_path = if directory.is_empty() {
            file_name
        } else {
            format!("{}/{file_name}", directory.trim_matches('/'))
        };

        // note: check both vault and index because external changes may leave them out of sync.
        let existed = self.vault.join(&file_path).is_file()
            || self
                .store
                .entity_by_file_path(self.project_id, &file_path)
                .await?
                .is_some();
        let generated_permalink = generate_permalink(&title);
        if existed && !overwrite {
            // note: keep a deterministic permalink in the conflict response.
            // Upstream 0.24.0 (#1683): the conflict is an MCP tool error, with the same
            // JSON payload as before (`action: "conflict"`, `error: NOTE_ALREADY_EXISTS`).
            if output_format.is_json() {
                return Ok(as_tool_error(json_result(json!({
                    "title": title,
                    "permalink": generated_permalink,
                    "file_path": Value::Null,
                    "checksum": Value::Null,
                    "action": "conflict",
                    "error": "NOTE_ALREADY_EXISTS",
                }))?));
            }
            return Ok(as_tool_error(text_result(overwrite_error(
                &title,
                &generated_permalink,
                &self.project_name,
            ))));
        }

        // note: persist only after all validation has passed.
        let written = {
            let mut notes = self.notes();
            notes
                .write_note_guarded(
                    &file_path,
                    &content,
                    &metadata,
                    note_type.as_deref(),
                    overwrite,
                    params.expected_checksum.as_deref(),
                )
                .await
        };
        let written = match written {
            Ok(written) => written,
            // Upstream 0.24.0 (#1642): a lost revision race writes nothing and answers
            // with a conflict carrying the current checksum, as a tool error.
            Err(Error::RevisionConflict { expected, current }) => {
                return Ok(as_tool_error(revision_conflict_result(
                    output_format,
                    &title,
                    &file_path,
                    &expected,
                    &current,
                    &self.project_name,
                )?));
            }
            Err(other) => return Err(other),
        };
        let action = if existed { "updated" } else { "created" };
        let entity = self
            .store
            .entity_by_file_path(self.project_id, &written.file_path)
            .await?;

        // Upstream 0.24.0 (#1422, #1636): the journal feeds the Wiki projector's log.
        if let Some(entity) = &entity {
            self.store
                .record_change(
                    self.project_id,
                    entity.id,
                    if existed { "update" } else { "create" },
                    &written.file_path,
                    None,
                    None,
                )
                .await?;
        }
        if let Err(error) = self.sync_written_vectors(&written.file_path).await {
            tracing::warn!(%error, path = %written.file_path, "write-time embedding failed");
        }

        // Upstream 0.24.0 (#1259, #1718): a *create* on a server with semantic search
        // probes the vector index with the new note's title and opening content, and
        // reports notes it looks like. This is an advisory, never an overwrite: the
        // caller decides whether to merge, link, or ignore.
        let similar = if action == "created" {
            self.similar_notes(&title, &content, &written.file_path)
                .await?
        } else {
            Vec::new()
        };

        if output_format.is_json() {
            // Upstream 0.24.0 (#1586, #1683): the write reports the note's real
            // checksum, which is the value `expected_checksum` compares against. It
            // used to be `null`/`checksum: unknown`, so a guarded edit had nothing to
            // send back.
            let mut payload = json!({
                "title": written.title,
                "permalink": written.permalink,
                "file_path": written.file_path,
                "checksum": written.checksum,
                "action": action,
            });
            // The list is present only when there is something to say, so a caller that
            // checks for it sees a create with no near-duplicates as a plain create.
            if !similar.is_empty() {
                payload["similar_notes"] = json!(similar);
            }
            return json_result(payload);
        }

        // note: text output also includes index-derived observations and relations.
        let mut summary = vec![
            format!("# {} note", capitalize(action)),
            format!("project: {}", self.project_name),
            format!("file_path: {}", written.file_path),
            format!(
                "permalink: {}",
                written.permalink.clone().unwrap_or_default()
            ),
            "checksum: unknown".to_owned(),
        ];
        if let Some(entity) = &entity {
            // note: group observations by category for a compact summary.
            let observations = self.store.observations_for_entity(entity.id).await?;
            if !observations.is_empty() {
                let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
                for observation in &observations {
                    *counts.entry(observation.category.as_str()).or_default() += 1;
                }
                summary.push(String::new());
                summary.push("## Observations".to_owned());
                for (category, count) in counts {
                    summary.push(format!("- {category}: {count}"));
                }
            }
            // note: include only outgoing relations from the written entity.
            let relations: Vec<crate::storage::RelationRow> = self
                .store
                .relations(self.project_id)
                .await?
                .into_iter()
                .filter(|relation| relation.from_id == entity.id)
                .collect();
            if !relations.is_empty() {
                let unresolved = relations
                    .iter()
                    .filter(|relation| relation.to_id.is_none())
                    .count();
                let resolved = relations.len() - unresolved;
                summary.push(String::new());
                summary.push("## Relations".to_owned());
                summary.push(format!("- Resolved: {resolved}"));
                if unresolved > 0 {
                    // note: unresolved targets may be linked by a later sync.
                    summary.push(format!("- Unresolved: {unresolved}"));
                    summary.push(String::new());
                    summary.push(
                        "Note: Unresolved relations point to entities that don't exist yet."
                            .to_owned(),
                    );
                    summary.push(
                        "They will be automatically resolved when target entities are created \
                         or during sync operations."
                            .to_owned(),
                    );
                }
            }
        }
        if !tags.is_empty() {
            // note: reuse parsed tags so text output matches frontmatter.
            summary.push(String::new());
            summary.push("## Tags".to_owned());
            summary.push(format!("- {}", tags.join(", ")));
        }
        // Upstream 0.24.0 (#1259): the advisory is phrased as a question, because the
        // decision is the caller's, and it names the ways out rather than only the
        // problem.
        if !similar.is_empty() {
            summary.push(String::new());
            summary.push("## Similar existing notes".to_owned());
            summary.push(String::new());
            summary.push(
                "This new note looks like notes that already exist. Did you mean to write to                  one of them?"
                    .to_owned(),
            );
            summary.push(String::new());
            for note in &similar {
                summary.push(format!(
                    "- {} (`{}`)",
                    note["title"].as_str().unwrap_or_default(),
                    note["permalink"].as_str().unwrap_or_default()
                ));
            }
            summary.push(String::new());
            summary.push(
                "You can merge this content into an existing note with `edit_note` and delete                  this one, link the two with a relation, or ignore this message."
                    .to_owned(),
            );
        }
        Ok(text_result(format!(
            "{}\n\n[Session: Using project '{}']",
            summary.join("\n"),
            self.project_name
        )))
    }

    async fn edit_note(&mut self, params: &EditNoteParams) -> Result<Value> {
        let identifier = required_str(params.identifier.as_deref(), "identifier")?.to_owned();
        let operation =
            EditOperation::parse(required_str(params.operation.as_deref(), "operation")?)?;
        let content = params.content.clone().unwrap_or_default();
        let mut options = EditOptions::new();
        options.section = params.section.clone();
        options.find_text = params.find_text.clone();
        if let Some(expected) = params.expected_replacements {
            options.expected_replacements = expected as usize;
        }
        if let Some(replace) = params.replace_subsections {
            options.replace_subsections = replace;
        }
        let metadata = NoteMetadata::from_pairs(metadata_pairs(params.metadata())?);
        let output_format = params.output_format();
        let edited = {
            let mut notes = self.notes();
            notes
                .edit_note_guarded(
                    &identifier,
                    operation,
                    &content,
                    &options,
                    &metadata,
                    params.expected_checksum.as_deref(),
                )
                .await
        };
        let (document, file_created) = match edited {
            Ok(result) => result,
            // Upstream 0.24.0 (#1688): a refused edit is a tool error. A refusal comes
            // only from a write that rolled back, so the append is not in the note.
            Err(Error::RevisionConflict { expected, current }) => {
                return Ok(as_tool_error(revision_conflict_result(
                    output_format,
                    &identifier,
                    &identifier,
                    &expected,
                    &current,
                    &self.project_name,
                )?));
            }
            Err(other) => return Err(other),
        };

        // Upstream 0.24.0 (#1636): accepted edits and edit-created notes land in the
        // journal too; the Wiki log is meant to list every accepted change.
        if let Some(entity) = self
            .store
            .entity_by_file_path(self.project_id, &document.file_path)
            .await?
        {
            self.store
                .record_change(
                    self.project_id,
                    entity.id,
                    if file_created { "create" } else { "edit" },
                    &document.file_path,
                    None,
                    None,
                )
                .await?;
        }
        if let Err(error) = self.sync_written_vectors(&document.file_path).await {
            tracing::warn!(%error, path = %document.file_path, "edit-time embedding failed");
        }

        if output_format.is_json() {
            return json_result(json!({
                "title": document.title,
                "permalink": document.permalink,
                "file_path": document.file_path,
                // Upstream 0.24.0 (#1586): the real checksum, so a caller can chain a
                // guarded edit without a second read.
                "checksum": document.checksum,
                "operation": <&str>::from(operation),
                "fileCreated": file_created,
            }));
        }

        let op = <&str>::from(operation);
        let mut summary = if file_created {
            vec![
                format!("# Created note ({op})"),
                format!("project: {}", self.project_name),
                format!("file_path: {}", document.file_path),
                format!(
                    "permalink: {}",
                    document.permalink.clone().unwrap_or_default()
                ),
                "checksum: unknown".to_owned(),
                "fileCreated: true".to_owned(),
                format!(
                    "operation: Created note with {} lines",
                    content.split('\n').count()
                ),
            ]
        } else {
            let mut summary = vec![
                format!("# Edited note ({op})"),
                format!("project: {}", self.project_name),
                format!("file_path: {}", document.file_path),
                format!(
                    "permalink: {}",
                    document.permalink.clone().unwrap_or_default()
                ),
                "checksum: unknown".to_owned(),
            ];
            let lines_added = content.split('\n').count();
            let detail = match operation {
                EditOperation::Append => {
                    format!("operation: Added {lines_added} lines to end of note")
                }
                EditOperation::Prepend => {
                    format!("operation: Added {lines_added} lines to beginning of note")
                }
                EditOperation::FindReplace => {
                    "operation: Find and replace operation completed".to_owned()
                }
                EditOperation::ReplaceSection => format!(
                    "operation: Replaced content under section '{}'",
                    options.section.as_deref().unwrap_or_default()
                ),
                EditOperation::InsertBeforeSection => format!(
                    "operation: Inserted content before section '{}'",
                    options.section.as_deref().unwrap_or_default()
                ),
                EditOperation::InsertAfterSection => format!(
                    "operation: Inserted content after section '{}'",
                    options.section.as_deref().unwrap_or_default()
                ),
            };
            summary.push(detail);
            summary
        };
        // The reference's edit response carries no observation/relation collections, so
        // its conditional `## Observations` / `## Relations` sections never render here.
        let _ = &mut summary;
        Ok(text_result(format!(
            "{}\n\n[Session: Using project '{}']",
            summary.join("\n"),
            self.project_name
        )))
    }

    async fn move_note(&mut self, params: &MoveNoteParams) -> Result<Value> {
        let identifier = required_str(params.identifier.as_deref(), "identifier")?.to_owned();
        let is_directory = params.is_directory.unwrap_or(false);
        let destination_path = params.destination_path.as_deref();
        let destination_folder = params.destination_folder.as_deref();
        let output_format = params.output_format();

        if is_directory {
            // A directory move needs a full destination path: a folder name has no
            // filename to keep, so the reference refuses it with a specific code.
            let Some(destination) = destination_path else {
                if destination_folder.is_some() {
                    return move_result(
                        output_format,
                        json!({
                            "moved": false,
                            "title": Value::Null,
                            "permalink": Value::Null,
                            "file_path": Value::Null,
                            "source": identifier,
                            "destination": Value::Null,
                            "error": "DESTINATION_FOLDER_NOT_FOR_DIRECTORIES",
                        }),
                        &self.project_name,
                    );
                }
                return Err(Error::InvalidArgument {
                    message: "move_note requires destination_path or destination_folder".to_owned(),
                });
            };
            return self
                .move_directory(&identifier, destination, output_format)
                .await;
        }

        let Some(entity) =
            crate::graph::resolve_entity_path(self.store, self.project_id, &identifier).await?
        else {
            return move_result(
                output_format,
                json!({
                    "moved": false,
                    "title": Value::Null,
                    "permalink": Value::Null,
                    "file_path": Value::Null,
                    "source": identifier,
                    "destination": destination_path.or(destination_folder),
                    "error": format!("Entity not found: '{identifier}'"),
                }),
                &self.project_name,
            );
        };

        // `destination_folder` keeps the note's filename; `destination_path` is exact.
        let destination = match (destination_path, destination_folder) {
            (Some(path), _) => path.to_owned(),
            (None, Some(folder)) => {
                let name = entity
                    .file_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&entity.file_path);
                format!("{}/{name}", folder.trim_matches('/'))
            }
            (None, None) => {
                return Err(Error::InvalidArgument {
                    message: "move_note requires destination_path or destination_folder".to_owned(),
                });
            }
        };
        if destination == entity.file_path {
            return move_result(
                output_format,
                json!({
                    "moved": false,
                    "title": entity.title,
                    "permalink": entity.permalink,
                    "file_path": entity.file_path,
                    "source": identifier,
                    "destination": destination,
                    "error": "DESTINATION_SAME_AS_SOURCE",
                }),
                &self.project_name,
            );
        }

        let moved = {
            let mut notes = self.notes();
            notes.move_note(&identifier, &destination).await?
        };
        let previous_path = entity.file_path.clone();
        if let Some(moved_entity) = self
            .store
            .entity_by_file_path(self.project_id, &moved.file_path)
            .await?
        {
            self.store
                .record_change(
                    self.project_id,
                    moved_entity.id,
                    "move",
                    &moved.file_path,
                    Some(&previous_path),
                    None,
                )
                .await?;
        }
        if let Err(error) = self.sync_written_vectors(&moved.file_path).await {
            tracing::warn!(%error, path = %moved.file_path, "move-time embedding failed");
        }
        move_result(
            output_format,
            json!({
                "moved": true,
                "title": moved.title,
                "permalink": moved.permalink,
                "file_path": moved.file_path,
                "source": identifier,
                "destination": destination,
            }),
            &self.project_name,
        )
    }

    /// Move every note under a directory prefix to a new prefix.
    async fn move_directory(
        &mut self,
        identifier: &str,
        destination: &str,
        output_format: OutputFormat,
    ) -> Result<Value> {
        let prefix = identifier.trim_matches('/').trim_end_matches('/');
        let prefix_with_slash = format!("{prefix}/");
        let destination_prefix = destination.trim_matches('/').trim_end_matches('/');
        // Upstream 0.24.0: directory operations act on the indexed entities, not on a
        // fresh disk walk — that keeps them consistent with ignore rules and with what
        // search/list_directory can actually see.
        let mut files: Vec<String> = self
            .store
            .directory_rows(self.project_id, prefix)
            .await?
            .into_iter()
            .map(|row| row.file_path)
            .filter(|path| prefix.is_empty() || path.starts_with(&prefix_with_slash))
            .collect();
        files.sort();

        let mut moved: Vec<String> = Vec::new();
        let mut failed: Vec<String> = Vec::new();
        for file in &files {
            let suffix = &file[prefix_with_slash.len()..];
            let target = format!("{destination_prefix}/{suffix}");
            let is_file_entity = self
                .store
                .entity_by_file_path(self.project_id, file)
                .await?
                .is_some_and(|entity| entity.note_type == "file");
            if is_file_entity {
                let source_path = self.vault.join(file);
                let target_path = self.vault.join(&target);
                if target_path.exists() {
                    failed.push(file.clone());
                    continue;
                }
                if let Some(parent) = target_path.parent()
                    && std::fs::create_dir_all(parent).is_err()
                {
                    failed.push(file.clone());
                    continue;
                }
                if std::fs::rename(&source_path, &target_path).is_err() {
                    failed.push(file.clone());
                    continue;
                }
                let options = IndexOptions::new(&self.permalink).with_config(&self.config);
                let mut service =
                    IndexService::new(self.store, self.project_id, &self.vault, options);
                if service.move_file(file, &target).await.is_err() {
                    failed.push(file.clone());
                    continue;
                }
                drop(service);
                if let Some(entry) = self
                    .store
                    .entity_by_file_path(self.project_id, &target)
                    .await?
                {
                    self.store
                        .record_change(self.project_id, entry.id, "move", &target, Some(file), None)
                        .await?;
                }
                if let Err(error) = self.sync_written_vectors(&target).await {
                    tracing::warn!(%error, path = %target, "directory-move embedding failed");
                }
                moved.push(target);
                continue;
            }
            let mut notes = self.notes();
            match notes.move_note(file, &target).await {
                Ok(_) => {
                    if let Some(entry) = self
                        .store
                        .entity_by_file_path(self.project_id, &target)
                        .await?
                    {
                        self.store
                            .record_change(
                                self.project_id,
                                entry.id,
                                "move",
                                &target,
                                Some(file),
                                None,
                            )
                            .await?;
                    }
                    if let Err(error) = self.sync_written_vectors(&target).await {
                        tracing::warn!(%error, path = %target, "directory-move embedding failed");
                    }
                    moved.push(target);
                }
                Err(_) => failed.push(file.clone()),
            }
        }

        // The reference only carries `error` when nothing matched, so the key is absent
        // rather than null on success.
        let mut payload = json!({
            "moved": !files.is_empty() && failed.is_empty(),
            "title": Value::Null,
            "permalink": Value::Null,
            "file_path": Value::Null,
            "source": identifier,
            "destination": destination,
            "is_directory": true,
            "total_files": files.len(),
            "successful_moves": moved.len(),
            "failed_moves": failed.len(),
        });
        if files.is_empty() {
            payload["error"] = json!("Directory not found or empty: no files matched");
        }
        if output_format.is_json() {
            return json_result(payload);
        }

        if files.is_empty() {
            return Ok(text_result(format!(
                "# Directory Move Failed - No Files Found\n\n\
                 No files found for source directory `{identifier}`.\nTotal files: 0.\n\n\
                 <!-- Project: {} -->",
                self.project_name
            )));
        }
        let mut lines = vec![
            "# Directory Moved Successfully".to_owned(),
            String::new(),
            format!("**Source:** `{identifier}`"),
            format!("**Destination:** `{destination}`"),
            String::new(),
            "## Summary".to_owned(),
            format!("- Total files: {}", files.len()),
            format!("- Successfully moved: {}", moved.len()),
            format!("- Failed: {}", failed.len()),
        ];
        if !moved.is_empty() {
            lines.push(String::new());
            lines.push("## Moved Files".to_owned());
            for file in moved.iter().take(10) {
                lines.push(format!("- `{file}`"));
            }
            if moved.len() > 10 {
                lines.push(format!("- ... and {} more", moved.len() - 10));
            }
        }
        if !failed.is_empty() {
            lines.push(String::new());
            lines.push("## Errors".to_owned());
            for file in failed.iter().take(5) {
                lines.push(format!("- `{file}`"));
            }
        }
        lines.push(String::new());
        lines.push(format!("<!-- Project: {} -->", self.project_name));
        Ok(text_result(lines.join("\n")))
    }

    async fn delete_note(&mut self, params: &DeleteNoteParams) -> Result<Value> {
        let identifier = required_str(params.identifier.as_deref(), "identifier")?.to_owned();
        let is_directory = params.is_directory.unwrap_or(false);
        let output_format = params.output_format();
        if is_directory {
            return self.delete_directory(&identifier, output_format).await;
        }

        // Resolve first so the result can name what was removed.
        let entity =
            crate::graph::resolve_entity_path(self.store, self.project_id, &identifier).await?;
        let Some(entity) = entity else {
            return if output_format.is_json() {
                json_result(json!({
                    "deleted": false,
                    "title": Value::Null,
                    "permalink": Value::Null,
                    "file_path": Value::Null,
                }))
            } else {
                Ok(text_result("false"))
            };
        };
        // A locked note refuses before the journal can claim a delete that never
        // happened; the lock check reads the file, as the delete itself does.
        if let Ok(content) = std::fs::read_to_string(self.vault.join(&entity.file_path))
            && crate::markdown::frontmatter::text_is_locked(&content)
        {
            return Err(Error::Locked {
                path: entity.file_path.clone(),
            });
        }
        // Upstream 0.24.0 (#1636): a delete records its actor in the accepted-change
        // journal, as creates, updates, edits and moves already did. The row is written
        // *before* the entity row goes away, because the journal's `entity_id` references
        // it: recording after the delete would either violate the foreign key or lose the
        // link the log needs. A local runtime supplies no actor, so the column stays NULL
        // and the vault gains no provenance it did not ask for.
        self.store
            .record_change(
                self.project_id,
                entity.id,
                "delete",
                &entity.file_path,
                None,
                None,
            )
            .await?;
        {
            let mut notes = self.notes();
            notes.delete_note(&entity.file_path).await?;
        }
        self.store
            .delete_entity_vectors(self.project_id, entity.id)
            .await?;
        // Surviving notes' relation rows may still name this target; rebuild them so
        // search stops surfacing the deleted note.
        self.store
            .refresh_relation_search_rows(self.project_id)
            .await?;
        if output_format.is_json() {
            return json_result(json!({
                "deleted": true,
                "title": entity.title,
                "permalink": entity.permalink,
                "file_path": entity.file_path,
            }));
        }
        Ok(text_result("true"))
    }

    /// Delete every note under a directory path.
    ///
    /// The directory itself is left in place (the reference removes the files, not the
    /// folder), and the summary is the captured markdown block.
    async fn delete_directory(
        &mut self,
        identifier: &str,
        output_format: OutputFormat,
    ) -> Result<Value> {
        let prefix = identifier
            .trim_matches('/')
            .trim_end_matches('/')
            .to_owned();
        let prefix_with_slash = format!("{prefix}/");
        // The index is the snapshot: never-indexed or ignored files are not notes this
        // tool should delete, and every delete below goes through the same reindex path.
        let mut files: Vec<String> = self
            .store
            .directory_rows(self.project_id, &prefix)
            .await?
            .into_iter()
            .map(|row| row.file_path)
            .filter(|path| prefix.is_empty() || path.starts_with(&prefix_with_slash))
            .collect();
        files.sort();

        // Upstream 0.24.0: a directory delete is all-or-nothing on locks — one locked
        // note refuses the whole directory rather than letting the others disappear.
        for file in &files {
            if let Ok(content) = std::fs::read_to_string(self.vault.join(file))
                && crate::markdown::frontmatter::text_is_locked(&content)
            {
                return Err(Error::Locked { path: file.clone() });
            }
        }

        let mut deleted: Vec<String> = Vec::new();
        let mut failed: Vec<String> = Vec::new();
        for file in &files {
            let entity = self
                .store
                .entity_by_file_path(self.project_id, file)
                .await?;
            if entity
                .as_ref()
                .is_some_and(|entry| entry.note_type == "file")
            {
                if let Some(entry) = &entity {
                    self.store
                        .delete_entity_vectors(self.project_id, entry.id)
                        .await?;
                }
                match std::fs::remove_file(self.vault.join(file)) {
                    Ok(()) => {
                        self.store.remove_document(self.project_id, file).await?;
                        deleted.push(file.clone());
                    }
                    Err(_) => failed.push(file.clone()),
                }
                continue;
            }
            if let Some(entry) = entity {
                self.store
                    .delete_entity_vectors(self.project_id, entry.id)
                    .await?;
            }
            let mut notes = self.notes();
            match notes.delete_note(file).await {
                Ok(_) => deleted.push(file.clone()),
                Err(_) => failed.push(file.clone()),
            }
        }
        if !deleted.is_empty() {
            self.store
                .refresh_relation_search_rows(self.project_id)
                .await?;
        }

        if output_format.is_json() {
            let mut payload = json!({
                "deleted": !deleted.is_empty() && failed.is_empty(),
                "is_directory": true,
                "identifier": identifier,
                "total_files": files.len(),
                "successful_deletes": deleted.len(),
                "failed_deletes": failed.len(),
                "deleted_files": deleted,
                "errors": failed,
            });
            if files.is_empty() {
                payload["error"] = json!("Directory not found or empty: no files matched");
            }
            return json_result(payload);
        }

        if files.is_empty() {
            return Ok(text_result(format!(
                "# Directory Delete Failed - No Files Found\n\n\
                 No files found for directory `{identifier}`.\n\n\
                 <!-- Project: {} -->",
                self.project_name
            )));
        }
        let mut lines = vec![
            "# Directory Deleted Successfully".to_owned(),
            String::new(),
            format!("**Directory:** `{identifier}`"),
            String::new(),
            "## Summary".to_owned(),
            format!("- Total files: {}", files.len()),
            format!("- Successfully deleted: {}", deleted.len()),
            format!("- Failed: {}", failed.len()),
        ];
        if !deleted.is_empty() {
            lines.push(String::new());
            lines.push("## Deleted Files".to_owned());
            for file in deleted.iter().take(10) {
                lines.push(format!("- `{file}`"));
            }
            if deleted.len() > 10 {
                lines.push(format!("- ... and {} more", deleted.len() - 10));
            }
        }
        if !failed.is_empty() {
            lines.push(String::new());
            lines.push("## Errors".to_owned());
            for file in failed.iter().take(5) {
                lines.push(format!("- `{file}`"));
            }
            if failed.len() > 5 {
                lines.push(format!("- ... and {} more errors", failed.len() - 5));
            }
        }
        lines.push(String::new());
        lines.push(format!("<!-- Project: {} -->", self.project_name));
        Ok(text_result(lines.join("\n")))
    }

    async fn search_notes(&mut self, params: &SearchNotesParams) -> Result<Value> {
        // `tag:` shorthand is a tool-level argument, not FTS syntax: strip it before
        // the mode is chosen so vector/hybrid searches see the tags instead of text.
        let mut normalized = params.clone();
        let (query, tags) =
            extract_tag_shorthand(normalized.query.as_deref(), normalized.tags.take());
        normalized.query = query;
        normalized.tags = tags;
        let params = &normalized;

        let query = params.query.clone();
        let output_format = params.output_format();
        // `projects` implies the cross-project path even without `search_all_projects`:
        // naming any project has to be honored through the merge, and an unknown name must
        // fail the call rather than be ignored. A per-call `project`/`project_id` route
        // wins: the reference searches only that project even when `search_all_projects`
        // is also set.
        let routed = !self.constrained && (params.project.is_some() || params.project_id.is_some());
        // `search_all_projects` on a constrained server still takes the merged-page shape
        // (so the labels match the reference), but the merge is narrowed to the pinned
        // project below.
        let spans_projects = !routed
            && (params.search_all_projects.unwrap_or(false)
                || params
                    .projects
                    .as_ref()
                    .is_some_and(|projects| !projects.is_empty()));
        if spans_projects {
            return self.search_all_projects(params, output_format).await;
        }
        let compact = params.compact.unwrap_or(false);
        match self.search_outcome(params).await? {
            SearchToolOutcome::Payload(payload) => {
                let payload = if compact {
                    compact_search_payload(payload)
                } else {
                    payload
                };
                if output_format.is_json() {
                    return json_result(payload);
                }
                // Upstream 0.24.0 (#1534): tell "no match" from "nothing indexed". The
                // count is cheap and already cached by SQLite.
                let counts = self.store.counts(self.project_id).await?;
                Ok(text_result(
                    crate::application::search_text::render_search_markdown_with_index_state(
                        &payload,
                        &self.project_name,
                        query.as_deref(),
                        Some(&self.project_external_id),
                        counts.entities == 0,
                    ),
                ))
            }
            // Guidance is returned as text whatever `output_format` asked for: the
            // reference only consults it on the success path.
            SearchToolOutcome::Guidance(text) => Ok(text_result(text)),
        }
    }

    /// Classify one `search_notes` request.
    ///
    /// Mirrors the reference tool: `search_type` maps the query onto a field (text /
    /// title / permalink) or onto a retrieval mode (vector / semantic / hybrid); an
    /// unknown type and a request with no criteria both produce guidance rather than a
    /// payload; and the semantic modes need an embedding runtime, so without one they
    /// say so instead of quietly running a text search.
    async fn search_outcome(&mut self, params: &SearchNotesParams) -> Result<SearchToolOutcome> {
        match self.search_outcome_for(self.project_id, params).await? {
            SearchToolOutcome::Payload(mut payload) => {
                stamp_project_fields(
                    &mut payload,
                    self.project_id,
                    &self.project_external_id,
                    None,
                );
                Ok(SearchToolOutcome::Payload(payload))
            }
            guidance => Ok(guidance),
        }
    }

    /// Search every registered project and merge the pages.
    ///
    /// Ports `_search_all_projects`: each project runs the same request with
    /// `page=1, page_size = page * page_size`, the totals add up, `total_is_exact` is the
    /// AND of the parts and `has_more` the OR, and the merged rows are sorted by score
    /// descending before the requested page is sliced out. The text surface labels the
    /// page `all projects`.
    async fn search_all_projects(
        &mut self,
        params: &SearchNotesParams,
        output_format: OutputFormat,
    ) -> Result<Value> {
        // `page`/`page_size` arrive as u64 and the reference is a Python int, so a
        // huge page just yields an empty page. The rest of this function is u32
        // arithmetic; `as u32` used to *truncate* 2^32 to 0 and then underflow on
        // `page - 1`, which panicked and took the whole MCP server with it.
        let page = params.page.unwrap_or(1).max(1).min(u64::from(u32::MAX)) as u32;
        let page_size = params
            .page_size
            .unwrap_or(10)
            .max(1)
            .min(u64::from(u32::MAX)) as u32;
        let per_project_page_size = page.saturating_mul(page_size);
        let all_projects = self.store.projects().await?;
        let projects: Vec<crate::storage::records::ProjectRow> = if self.constrained {
            // Single-project mode: the fan-out shape is kept for labels/paging, but only
            // the pinned project may contribute rows.
            all_projects
                .iter()
                .filter(|project| project.id == self.project_id)
                .cloned()
                .collect()
        } else {
            // Upstream 0.24.0 (#1558): `projects` narrows the search to a chosen subset,
            // by name or external id. An unknown name is an error, not a silently
            // narrower search — a typo would otherwise read as "that project has
            // nothing".
            match &params.projects {
                Some(wanted) if !wanted.is_empty() => {
                    let mut selected = Vec::with_capacity(wanted.len());
                    for name in wanted {
                        let found = all_projects
                            .iter()
                            .find(|project| project.name == *name || project.external_id == *name);
                        let Some(found) = found else {
                            return Err(Error::InvalidArgument {
                                message: format!(
                                    "unknown project '{name}'. Known projects: {}",
                                    all_projects
                                        .iter()
                                        .map(|project| project.name.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ),
                            });
                        };
                        selected.push(found.clone());
                    }
                    selected
                }
                _ => all_projects,
            }
        };

        let mut merged: Vec<Value> = Vec::new();
        let mut total = 0usize;
        let mut total_is_exact = true;
        let mut any_project_has_more = false;
        for project in &projects {
            // Each project answers with its own JSON payload, one page wide enough to
            // hold the merged window; the merged page is the one that gets rendered in
            // the caller's format.
            let request = SearchNotesParams {
                search_all_projects: Some(false),
                page: Some(1),
                page_size: Some(u64::from(per_project_page_size)),
                output_format: Some(<&str>::from(OutputFormat::Json).to_owned()),
                ..params.clone()
            };
            let payload = match self.search_outcome_for(project.id, &request).await? {
                SearchToolOutcome::Payload(payload) => payload,
                // A project that answered with guidance contributes nothing, and the
                // merged total can no longer claim to be exact.
                SearchToolOutcome::Guidance(_) => {
                    total_is_exact = false;
                    continue;
                }
            };
            let rows = payload["results"].as_array().cloned().unwrap_or_default();
            let reported = payload["total"].as_u64().unwrap_or(0) as usize;
            total += if reported > 0 {
                reported
            } else {
                rows.len() + usize::from(payload["has_more"] == json!(true))
            };
            total_is_exact &= payload["total_is_exact"] == json!(true);
            any_project_has_more |= payload["has_more"] == json!(true);
            // Upstream 0.24.0 (#1558): every row on a page that spans projects says which
            // project it came from, so the next call can be routed to the right one.
            let mut payload = json!({ "results": rows });
            stamp_project_fields(
                &mut payload,
                project.id,
                &project.external_id,
                Some(&project.name),
            );
            merged.extend(payload["results"].as_array().cloned().unwrap_or_default());
        }

        // Stable descending sort by strength: bm25 is negative in SQLite, so the
        // magnitude is what compares across text and semantic modes (reference
        // `_result_score`).
        merged.sort_by(|left, right| {
            score_of(right)
                .abs()
                .partial_cmp(&score_of(left).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let start =
            usize::try_from(u64::from(page - 1) * u64::from(page_size)).unwrap_or(usize::MAX);
        let end = start.saturating_add(page_size as usize);
        let paged_results: Vec<Value> = merged
            .iter()
            .skip(start)
            .take(page_size as usize)
            .cloned()
            .collect();
        let payload = json!({
            "results": paged_results,
            "current_page": page,
            "page_size": page_size,
            "total": total,
            "total_is_exact": total_is_exact,
            "has_more": any_project_has_more || total > end || merged.len() > end,
        });
        let payload = if params.compact.unwrap_or(false) {
            compact_search_payload(payload)
        } else {
            payload
        };
        if output_format.is_json() {
            return json_result(payload);
        }
        Ok(text_result(render_search_markdown(
            &payload,
            "all projects",
            params.query.as_deref(),
            None,
        )))
    }

    /// Classify one `search_notes` request against a specific project.
    ///
    /// Split out so `search_all_projects` can run the same logic per project.
    async fn search_outcome_for(
        &mut self,
        project_id: i64,
        params: &SearchNotesParams,
    ) -> Result<SearchToolOutcome> {
        let query = params.query.clone();
        let effective_query = query
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let raw_search_type = match params.search_type.as_deref() {
            Some(value) => value.to_owned(),
            // Upstream 0.24.1: an un-typed search uses the configured default, else
            // `hybrid` when a semantic runtime is available, else `text`; a Boolean
            // expression always stays text.
            None if !effective_query.is_empty()
                && crate::search::query::has_boolean_operators(&effective_query) =>
            {
                "text".to_owned()
            }
            None => self.default_search_type.clone().unwrap_or_else(|| {
                if self.provider.is_some() {
                    "hybrid".to_owned()
                } else {
                    "text".to_owned()
                }
            }),
        };

        let supplied_entity_types = params.entity_types();
        let mut options = self.search_options(params)?;
        // `Some` means the request is semantic; `None` is full-text retrieval.
        let mut semantic_mode = None;

        // The mode only applies when there is an actual query string; a filter-only
        // request ignores `search_type` entirely, which is why the reference never
        // validates it in that case either.
        if !effective_query.is_empty() {
            let search_type = match raw_search_type.parse::<SearchType>() {
                Ok(search_type) => search_type,
                Err(_) => {
                    return Ok(SearchToolOutcome::Guidance(search_failed_guidance(
                        &self.project_name,
                        &effective_query,
                        &format!(
                            "Invalid search_type '{raw_search_type}'. Valid options: {}",
                            SearchType::valid_options()
                        ),
                    )));
                }
            };
            match search_type {
                SearchType::Text => options.query = Some(effective_query.clone()),
                SearchType::Vector | SearchType::Semantic => {
                    options.query = Some(effective_query.clone());
                    semantic_mode = Some(SemanticMode::Vector);
                }
                SearchType::Hybrid => {
                    options.query = Some(effective_query.clone());
                    semantic_mode = Some(SemanticMode::Hybrid);
                }
                // The reference maps the query onto *one* field: a `title`/`permalink`
                // search leaves `text` empty, so this port does the same. (The two legs
                // are combinable — `search::text` folds several MATCH predicates into
                // one table-level MATCH — but `search_type` keeps the reference's
                // one-field mapping, which the captures pin.)
                SearchType::Title => {
                    options.query = None;
                    options.title = Some(effective_query.clone());
                }
                SearchType::Permalink => {
                    options.query = None;
                    if effective_query.contains('*') {
                        options.permalink_match = Some(effective_query.clone());
                    } else {
                        options.permalink = Some(effective_query.clone());
                    }
                }
            }
        }

        // Upstream 0.24.0 (#1683): a query with AND/OR/NOT runs as full text unless the
        // caller named a search_type. The vector half of a hybrid search ignores Boolean
        // operators, so honoring one there silently answered a different question.
        if raw_search_type == "text"
            && !effective_query.is_empty()
            && crate::search::query::has_boolean_operators(&effective_query)
        {
            semantic_mode = None;
        }

        if !has_search_criteria(&options, supplied_entity_types) {
            return Ok(SearchToolOutcome::Guidance(
                no_criteria_guidance().to_owned(),
            ));
        }

        let retrieval = match semantic_mode {
            Some(mode) => {
                let Some(provider) = self.provider.as_deref() else {
                    return Ok(SearchToolOutcome::Guidance(semantic_disabled_guidance(
                        &self.project_name,
                        &effective_query,
                        &raw_search_type,
                    )));
                };
                Retrieval::Semantic(SemanticRequest {
                    query: effective_query.as_str(),
                    mode,
                    min_similarity: params.min_similarity.map(|value| value as f32),
                    embedding: provider as &dyn EmbeddingProvider,
                    rerank: self.reranker.as_ref().map(|provider| RerankOptions {
                        provider: provider.as_ref(),
                        candidates: self.reranker_candidates,
                        max_document_chars: self.reranker_max_document_chars,
                    }),
                })
            }
            None => Retrieval::Text,
        };

        let page = search_project(
            self.store,
            SearchRequest {
                project_id,
                options,
                retrieval,
            },
        )
        .await?;
        Ok(SearchToolOutcome::Payload(page_payload(&page)))
    }

    /// The `search_notes` JSON payload, shared with the ChatGPT `search` adapter.
    async fn search_payload(&mut self, params: &SearchNotesParams) -> Result<Value> {
        match self.search_outcome(params).await? {
            SearchToolOutcome::Payload(payload) => Ok(payload),
            SearchToolOutcome::Guidance(_) => Ok(json!({
                "results": [],
                "error": "No search criteria",
            })),
        }
    }

    /// Build the filter options one request asks for.
    fn search_options(&self, params: &SearchNotesParams) -> Result<TextSearchOptions> {
        let categories = params.categories().to_vec();
        let mut options = TextSearchOptions {
            query: params.query.clone(),
            // Clamp rather than truncate: `as u32` turned 2^32 into 0, and
            // `search_text`'s own `.max(1)` then silently served page 1 — or one row
            // per page — instead of what the caller asked for.
            page: params.page.unwrap_or(1).min(u64::from(u32::MAX)) as u32,
            page_size: params.page_size.unwrap_or(10).min(u64::from(u32::MAX)) as u32,
            categories: categories.clone(),
            ..TextSearchOptions::default()
        };
        if let Some(title) = params.title.as_deref() {
            options.title = Some(title.to_owned());
        }
        if let Some(permalink) = params.permalink.as_deref() {
            options.permalink = Some(permalink.to_owned());
        }
        if let Some(permalink_match) = params.permalink_match.as_deref() {
            options.permalink_match = Some(permalink_match.to_owned());
        }
        for value in params.note_types() {
            options.note_types.push(value.clone());
        }
        for value in params.tags() {
            options.tags.push(value.clone());
        }
        if let Some(status) = params.status.as_deref() {
            options.status = Some(status.to_owned());
        }
        if let Some(after) = params.after_date() {
            // An unparsable bound means "no date filter", as in the reference.
            options.after_date = crate::domain::dateparser::parse_after_date(after);
        }
        // Upstream 0.24.0 (#1676): the filter object is parsed into typed comparisons,
        // so `$gte`, `$in`, `$contains`, `$exists`, bare operator names and several
        // operators on one field all work. An unusable filter fails the call here
        // rather than silently widening it.
        if let Some(filters) = params.metadata_filters() {
            options.metadata_filters =
                crate::search::filters::parse_metadata_filters(&Value::Object(filters.clone()))?;
        }
        // Upstream 0.24.0 (#1426): valid-time filters. A malformed value is refused rather
        // than ignored — silently dropping a time bound answers a different question.
        if let Some(instant) = params.valid_at.as_deref() {
            let Some(date) = crate::domain::valid_time::normalize_date(instant) else {
                return Err(Error::InvalidArgument {
                    message: format!("valid_at is not a date: '{instant}'. Use YYYY-MM-DD."),
                });
            };
            options.valid_at = Some(date);
        }
        if let Some((start, end)) = params.valid_overlaps() {
            let (Some(start), Some(end)) = (
                crate::domain::valid_time::normalize_date(&start),
                crate::domain::valid_time::normalize_date(&end),
            ) else {
                return Err(Error::InvalidArgument {
                    message: "valid_overlaps needs two dates: [start, end]".to_owned(),
                });
            };
            if start >= end {
                return Err(Error::InvalidArgument {
                    message: format!("valid_overlaps start {start} must be before end {end}"),
                });
            }
            options.valid_overlaps = Some((start, end));
        }
        if let Some(raw) = params.time_kind.as_deref() {
            let Some(kind) = crate::domain::valid_time::TimeKind::parse(raw) else {
                return Err(Error::InvalidArgument {
                    message: format!(
                        "invalid time_kind '{raw}'. Valid options: effective, valid, \
                         occurred, due, mentioned"
                    ),
                });
            };
            options.time_kind = Some(kind);
        }
        // The reference's implicit default: a category filter scopes the search to
        // observation rows, because categories only exist there. A valid-time filter does
        // the same for the same reason (upstream 0.24.0 #1426) — and it is resolved here,
        // after the time filters are known, so the scope sees them. An explicit
        // `entity_types` always wins.
        let entity_types = params.entity_types();
        options.entity_types = if entity_types.is_empty() {
            crate::search::implicit_entity_types(
                &options.categories,
                options.valid_at.as_deref(),
                options.valid_overlaps.as_ref(),
                options.time_kind,
            )
        } else {
            let names: Vec<&str> = entity_types.iter().map(String::as_str).collect();
            parse_entity_type_names(&names)?
        };
        Ok(options)
    }

    async fn build_context(&mut self, params: &BuildContextParams) -> Result<Value> {
        let url = required_str(params.url.as_deref(), "url")?.to_owned();
        let timeframe = params.timeframe.as_deref().unwrap_or("7d");
        // `build_context` is the one tool that answers with its JSON payload by
        // default; `output_format="text"` opts into the markdown artifact.
        let output_format = params.output_format();
        let options = ContextOptions {
            // Clamp rather than truncate, so a value above `u32::MAX` still fails the
            // range validation instead of wrapping into an accepted one.
            depth: params.depth.unwrap_or(1).min(u64::from(u32::MAX)) as u32,
            max_related: params.max_related.unwrap_or(10).min(u64::from(u32::MAX)) as u32,
            page: params.page.unwrap_or(1).min(u64::from(u32::MAX)) as u32,
            page_size: params.page_size.unwrap_or(10).min(u64::from(u32::MAX)) as u32,
            since: Some(timeframe::parse_timeframe(timeframe)?),
        };
        let graph = build_context(self.store, self.project_id, &url, &options).await?;
        let mut response = serde_json::to_value(&graph)?;
        if params.compact.unwrap_or(false) {
            response = compact_context_payload(response);
        }
        if output_format == OutputFormat::Text {
            return Ok(text_result(crate::application::context::render_markdown(
                &response,
                &self.project_name,
            )));
        }
        json_result(response)
    }

    async fn list_directory(&mut self, params: &ListDirectoryParams) -> Result<Value> {
        let dir_name = params.dir_name().to_owned();
        let page_size = params.page_size();
        let sort = params
            .sort
            .as_deref()
            .map(DirectorySortOrder::parse)
            .transpose()?;
        let options = DirectoryOptions {
            dir_name: dir_name.clone(),
            depth: params.depth.unwrap_or(1).min(u64::from(u32::MAX)) as u32,
            file_name_glob: params.file_name_glob().map(str::to_owned),
            sort,
            page: params.page.unwrap_or(1).min(u64::from(u32::MAX)) as u32,
            page_size,
        };
        let listing = list_directory(self.store, self.project_id, &options).await?;
        if params.output_format().is_json() {
            return json_result(serde_json::to_value(&listing)?);
        }
        Ok(text_result(render_directory_text(
            &listing, &options, &dir_name,
        )))
    }

    /// `resources/list` — the note resources plus the manual.
    ///
    /// Upstream 0.24.0 (#610): every `memory://` URL the server hands out answers
    /// `resources/read`, and each manual page is a concrete resource so a client that
    /// browses `resources/list` sees it with its summary.
    fn resources_list(&self) -> Value {
        let mut resources: Vec<Value> = Vec::new();
        // The project info resource, which is what a client asks for first.
        resources.push(json!({
            "uri": format!("memory://local/{}/info", self.project_name),
            "name": format!("{} project info", self.project_name),
            "description": "Project name, permalink, and index counts.",
            "mimeType": "application/json",
        }));
        // The onboarding guide the server instructions point at.
        resources.push(json!({
            "uri": "memory://ai_assistant_guide",
            "name": "ai assistant guide",
            "description": "Bootstrap an AI assistant on Auto Memory and how to work with the user's notes.",
            "mimeType": "text/markdown",
        }));
        // The manual index and one resource per page.
        resources.push(json!({
            "uri": "memory://man",
            "name": "Auto Memory manual",
            "description": "One section-3 page per MCP tool.",
            "mimeType": "text/markdown",
        }));
        for page in crate::application::manual::pages() {
            resources.push(json!({
                "uri": format!("memory://man/{}", page.name),
                "name": format!("{}(3)", page.name),
                "description": page.summary,
                "mimeType": "text/markdown",
            }));
        }
        json!({ "resources": resources })
    }

    /// `resources/templates/list` — the URI shapes a client can construct.
    fn resource_templates_list(&self) -> Value {
        json!({
            "resourceTemplates": [
                {
                    "uriTemplate": "memory://{project}/{path}",
                    "name": "note",
                    "description": "A note's raw markdown by project-relative path.",
                    "mimeType": "text/markdown",
                },
                {
                    "uriTemplate": "memory://man/{page}",
                    "name": "manual page",
                    "description": "One section-3 page per MCP tool.",
                    "mimeType": "text/markdown",
                },
                {
                    "uriTemplate": "memory://{project}/info",
                    "name": "project info",
                    "description": "Project name, permalink, and index counts.",
                    "mimeType": "application/json",
                },
            ]
        })
    }

    /// `resources/read` — the note's raw markdown, or a manual page.    ///
    /// `memory://<project>/<path>` returns the note's raw markdown with its frontmatter,
    /// accepting a permalink, title, or file path. A miss points at `search_notes`; a
    /// binary file points at `read_content`.
    async fn resources_read(&mut self, params: &Value) -> Result<Value> {
        let uri = params["uri"].as_str().unwrap_or_default();
        let Some(rest) = uri.strip_prefix("memory://") else {
            return Err(Error::InvalidArgument {
                message: format!("unsupported resource URI '{uri}'. Expected memory://"),
            });
        };
        // Reference canonical form uses the `local` workspace sentinel:
        // `memory://local/<project>/info` / `memory://local/<project>/<path>`.
        let rest = rest.strip_prefix("local/").unwrap_or(rest);
        // The manual is matched first: `memory://man/...` would otherwise look like a
        // project named `man`.
        if rest == "man" {
            return Ok(resource_contents(
                uri,
                "text/markdown",
                crate::application::manual::render_index(),
            ));
        }
        if let Some(page) = rest.strip_prefix("man/") {
            return match crate::application::manual::find(page) {
                Some(page) => Ok(resource_contents(
                    uri,
                    "text/markdown",
                    page.body.to_owned(),
                )),
                None => Ok(resource_contents(
                    uri,
                    "text/markdown",
                    format!("No manual entry for '{page}'. Try memory://man."),
                )),
            };
        }
        if rest == "ai_assistant_guide" {
            return Ok(resource_contents(
                uri,
                "text/markdown",
                AI_ASSISTANT_GUIDE.to_owned(),
            ));
        }
        // `<project>/<path>`: strip the project prefix, then resolve inside it.
        let trimmed = rest.trim_matches('/');
        let (project, path) = match trimmed.split_once('/') {
            Some((project, path)) => (project, path),
            None => (trimmed, ""),
        };
        // `<project>/<project>/info` is the canonical form, and `<project>/info` the
        // shorthand a caller writes when it already knows which project it means.
        if path.is_empty() || path == "info" || path == format!("{project}/info") {
            let counts = self.store.counts(self.project_id).await?;
            return Ok(resource_contents(
                uri,
                "application/json",
                serde_json::to_string_pretty(&json!({
                    "name": self.project_name,
                    "permalink": self.permalink,
                    "external_id": self.project_external_id,
                    "entities": counts.entities,
                    "observations": counts.observations,
                    "relations": counts.relations,
                }))?,
            ));
        }
        if project != self.project_name {
            return Ok(resource_contents(
                uri,
                "text/markdown",
                format!(
                    "# Not Found\n\nNo project named '{project}' in this server. This \
                     server is pinned to '{}'.",
                    self.project_name
                ),
            ));
        }
        match self.read_note_source(path).await? {
            Some((_, raw)) => Ok(resource_contents(uri, "text/markdown", raw)),
            None => Ok(resource_contents(
                uri,
                "text/markdown",
                format!(
                    "# Not Found\n\nNo note at '{path}'. Try search_notes to find it, or \
                     read_content for a binary file."
                ),
            )),
        }
    }

    /// `prompts/list` — the reference's four prompts.
    fn prompts_list(&self) -> Value {
        json!({
            "prompts": [
                {
                    "name": "getting_started",
                    "description": "How to use this knowledge base: what to write, how to search, and which tool to reach for.",
                    "arguments": [{
                        "name": "project",
                        "description": "Project to orient in (defaults to the session's project).",
                        "required": false,
                    }],
                },
                {
                    "name": "search_knowledge_base",
                    "description": "Search across all content in the knowledge base.",
                    "arguments": [
                        {"name": "query", "description": "The search text.", "required": true},
                        {"name": "timeframe", "description": "How far back to search (e.g. '7d').", "required": false},
                    ],
                },
                {
                    "name": "recent_activity",
                    "description": "Get recent activity from the project.",
                    "arguments": [
                        {"name": "timeframe", "description": "How far back to look (e.g. '7d').", "required": false},
                        {"name": "project", "description": "Project to inspect.", "required": false},
                    ],
                },
                {
                    "name": "continue_conversation",
                    "description": "Continue a previous conversation.",
                    "arguments": [
                        {"name": "topic", "description": "Topic or keyword to search for.", "required": false},
                        {"name": "timeframe", "description": "How far back to look (e.g. '7d').", "required": false},
                    ],
                },
            ]
        })
    }

    /// `prompts/get` — the onboarding, search, activity and continuation prompts.
    async fn prompts_get(&mut self, params: &Value) -> Result<Value> {
        let name = params["name"].as_str().unwrap_or_default();
        let arguments = params["arguments"].as_object();
        let argument = |key: &str| {
            arguments
                .and_then(|arguments| arguments.get(key))
                .and_then(Value::as_str)
        };
        match name {
            "getting_started" => {
                let project = argument("project").unwrap_or(&self.project_name);
                Ok(prompt_payload(
                    "How to use this knowledge base",
                    format!(
                        "# Getting started with {project}\n\n\
                         This server exposes a Markdown knowledge base. The notes are the \
                         source of truth; the index is derived from them.\n\n\
                         ## Writing\n\n\
                         - `write_note` creates a note. Pass `expected_checksum` with \
                         `overwrite=True` to replace only the revision you read.\n\
                         - `edit_note` appends, prepends, or replaces part of a note.\n\
                         - An observation is a line like `- [decision] text`; a relation is \
                         `- relates_to [[Other Note]]`. Those two patterns are what make \
                         the note searchable as knowledge rather than text.\n\
                         - An observation may say when it holds: \
                         `- [decision] @effective:2026-06-10 text`.\n\n\
                         ## Reading\n\n\
                         - `search_notes` first; it is the fastest way to find out whether \
                         something is already known. `compact=True` returns identifiers \
                         without bodies.\n\
                         - `read_note` for one note, `build_context` to traverse its \
                         relations.\n\
                         - `cat`, `grep`, `ls`, `find`, `tail` for shell-shaped access.\n\
                         - `man` for any tool's full contract before first use.\n\n\
                         ## Before writing\n\n\
                         Search first. If the knowledge exists, extend that note with \
                         `edit_note` rather than creating a near-duplicate."
                    ),
                ))
            }
            "search_knowledge_base" => {
                let Some(query) = argument("query").filter(|query| !query.trim().is_empty()) else {
                    return Err(Error::InvalidArgument {
                        message: "search_knowledge_base requires a query".to_owned(),
                    });
                };
                self.search_prompt(query, argument("timeframe")).await
            }
            "recent_activity" => Ok(prompt_payload(
                "Recent activity context",
                recent_activity_prompt(argument("timeframe").unwrap_or("7d")),
            )),
            "continue_conversation" => {
                match argument("topic").filter(|topic| !topic.trim().is_empty()) {
                    Some(topic) => self.search_prompt(topic, argument("timeframe")).await,
                    None => Ok(prompt_payload(
                        "Continue from recent activity",
                        recent_activity_prompt(argument("timeframe").unwrap_or("7d")),
                    )),
                }
            }
            other => Err(Error::InvalidArgument {
                message: format!(
                    "unknown prompt '{other}'. Available: getting_started, \
                     search_knowledge_base, recent_activity, continue_conversation"
                ),
            }),
        }
    }

    /// Search the index and render the result page as prompt guidance.
    async fn search_prompt(&mut self, query: &str, timeframe: Option<&str>) -> Result<Value> {
        let mut options = TextSearchOptions {
            query: Some(query.to_owned()),
            page: 1,
            page_size: 20,
            ..TextSearchOptions::default()
        };
        if let Some(timeframe) = timeframe {
            options.after_date = crate::domain::dateparser::parse_after_date(timeframe);
        }
        let page = self.store.search_text(self.project_id, &options).await?;
        let mut text = format!("# Search Results: \"{query}\"\n\n");
        if page.results.is_empty() {
            text.push_str(&format!("No results found for '{query}'.\n"));
        } else {
            text.push_str(&format!("Found {} results:\n\n", page.results.len()));
            for row in &page.results {
                text.push_str(&format!("- **{}**", row.title));
                if let Some(permalink) = &row.permalink {
                    text.push_str(&format!("\n  permalink: {permalink}"));
                }
                if let Some(content) = &row.content {
                    let excerpt: String = content.chars().take(200).collect();
                    text.push_str(&format!("\n  {excerpt}"));
                }
                text.push('\n');
            }
        }
        text.push_str(
            "\n---\n\n## Next Steps\n\n\
             1. **Read a specific note** — use `read_note(\"permalink\")`.\n\
             2. **Build context** — use `build_context(\"memory://path\")`.\n\
             3. **Refine search** — use `search_notes(\"refined query\")`.\n\
             4. **Check recent activity** — use `recent_activity(timeframe=\"7d\")`.",
        );
        Ok(prompt_payload(
            &format!("Search results for \"{query}\""),
            text,
        ))
    }

    /// Payloads for the rmcp HTTP transport, which shares this session's logic.
    pub(crate) fn resource_list_payload(&self) -> Value {
        self.resources_list()
    }

    pub(crate) fn resource_template_payload(&self) -> Value {
        self.resource_templates_list()
    }

    pub(crate) async fn resource_read_payload(&mut self, uri: &str) -> Result<Value> {
        self.resources_read(&json!({ "uri": uri })).await
    }

    pub(crate) fn prompt_list_payload(&self) -> Value {
        self.prompts_list()
    }

    pub(crate) async fn prompt_get_payload(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<Value> {
        self.prompts_get(&json!({ "name": name, "arguments": arguments }))
            .await
    }

    /// Markdown paths in one vault, without reading note contents.
    fn vault_paths_at(&self, vault: &std::path::Path) -> Vec<(String, std::path::PathBuf)> {
        crate::indexing::document::markdown_files(vault)
    }

    /// Markdown notes under one vault, optionally narrowed to a file or directory.
    ///
    /// The POSIX tools read the vault rather than the index: `cat` and `grep` exist to show
    /// a caller the file as it is, and a stale index would make them lie. Apply the path scope
    /// before reading bodies, so a directory grep does not load unrelated notes.
    fn vault_notes_at(
        &self,
        vault: &std::path::Path,
        scope: Option<&str>,
    ) -> Result<Vec<(String, String)>> {
        let wanted = scope
            .map(|path| path.trim_matches('/'))
            .filter(|path| !path.is_empty());
        let mut notes = Vec::new();
        for (relative, path) in self.vault_paths_at(vault) {
            if let Some(wanted) = wanted
                && relative != wanted
                && !relative.starts_with(&format!("{wanted}/"))
            {
                continue;
            }
            let body = match std::fs::read_to_string(&path) {
                Ok(body) => body,
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "skipping unreadable note");
                    continue;
                }
            };
            // The tools address the note body, so the frontmatter block is stripped the
            // same way the index does it.
            let body = match crate::markdown::serialize::split_frontmatter(&body)
                .ok()
                .flatten()
            {
                Some((_, body)) => body,
                None => body,
            };
            notes.push((relative, body));
        }
        notes.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(notes)
    }

    /// Re-embed one written/moved note when a semantic runtime is attached.
    ///
    /// Reference accepted-note materialization embeds after indexing; doing it here
    /// keeps a newly written note searchable semantically without a project-wide
    /// `reindex --embeddings`. A failure is logged and never fails the write.
    async fn sync_written_vectors(&mut self, file_path: &str) -> Result<()> {
        let Some(provider) = self.provider.clone() else {
            return Ok(());
        };
        let Some(entity) = self
            .store
            .entity_by_file_path(self.project_id, file_path)
            .await?
        else {
            return Ok(());
        };
        let options = crate::indexing::IndexOptions::new(&self.permalink);
        let mut service =
            crate::indexing::IndexService::new(self.store, self.project_id, &self.vault, options);
        service
            .reindex_entity_embeddings(provider.as_ref(), entity.id)
            .await?;
        Ok(())
    }

    /// Notes a freshly created note looks like (upstream 0.24.0 #1259, #1718).
    ///
    /// The probe is the new note's title plus its opening content, embedded and searched
    /// against the vector index. Three rules keep the advisory useful rather than noisy:
    ///
    /// - the threshold is **0.70**, not search's relevance floor (0.55): on the default
    ///   model the nearest neighbour of almost any note clears 0.55, so that floor listed
    ///   unrelated notes. Measured on the default model, a rewrite of an existing note
    ///   scores 0.77–0.93 and an unrelated neighbour at most 0.67;
    /// - notes the new note already links to are skipped — the caller has made the
    ///   relationship explicit, so pointing it out is noise;
    /// - no scores are reported. A near-duplicate and a merely related note land in the
    ///   same band, so the decision belongs to the caller, which has the context the score
    ///   does not.
    ///
    /// A server with no embedding runtime answers with an empty list rather than an error:
    /// the note was written, and the advisory is not part of that contract.
    async fn similar_notes(
        &mut self,
        title: &str,
        content: &str,
        written_path: &str,
    ) -> Result<Vec<Value>> {
        /// Similarity below which a neighbour is not worth mentioning on the default model.
        const SIMILARITY_FLOOR: f32 = 0.70;
        let Some(provider) = self.provider.as_ref() else {
            return Ok(Vec::new());
        };
        // The probe is the title plus the body with any frontmatter removed, capped at
        // the reference's 900 characters.
        let probe = similarity_probe(title, content);
        // The advisory is not part of the write contract: a provider that cannot
        // embed the probe (an offline fixture, a model error) answers "no
        // suggestions" instead of failing a note that was already written.
        let Ok(query_vector) = provider.embed_query(&probe) else {
            return Ok(Vec::new());
        };
        let options = crate::search::vector::VectorSearchOptions {
            min_similarity: SIMILARITY_FLOOR,
            page: 1,
            page_size: 5,
            // Generated notes (folder indexes, logs, run logs) are rewritten by
            // their generator; nobody means to write into one.
            metadata_filters: vec![crate::search::filters::FieldFilter {
                key: "generated".to_owned(),
                ops: vec![crate::search::filters::FilterOp::IsNull],
            }],
            ..crate::search::vector::VectorSearchOptions::default()
        };
        let page = crate::search::vector::search_vector(
            self.store,
            self.project_id,
            &query_vector,
            provider.model_name(),
            &options,
            None,
        )
        .await?;

        // The relations the new note declares, so a note it already links to is skipped.
        let linked: Vec<String> = crate::markdown::parse_document(written_path, content)
            .map(|document| {
                document
                    .relations
                    .iter()
                    .map(|relation| relation.target.clone())
                    .collect()
            })
            .unwrap_or_default();

        Ok(select_similar_notes(
            page.results,
            written_path,
            &linked,
            SIMILARITY_FLOOR,
            3,
        ))
    }

    /// `cat` — print a note, one section of it, or a line range.
    async fn cat_tool(&mut self, params: &CatParams) -> Result<Value> {
        let path = required_str(params.path(), "path")?.to_owned();
        let resolved =
            crate::application::posix::resolve_path(self.store, &self.project_name, &path).await?;
        let file_path = if resolved.relative.is_empty() {
            path.clone()
        } else {
            resolved.relative.clone()
        };
        let absolute = std::path::PathBuf::from(&resolved.project.path).join(&file_path);
        let raw = std::fs::read_to_string(&absolute).map_err(|error| Error::InvalidArgument {
            message: if error.kind() == std::io::ErrorKind::NotFound {
                format!("no such note: {file_path}")
            } else {
                format!("could not read {file_path}: {error}")
            },
        })?;
        let (frontmatter, body) = match crate::markdown::serialize::split_frontmatter(&raw)
            .ok()
            .flatten()
        {
            Some((mapping, body)) => (Some(mapping), body),
            None => (None, raw),
        };
        let options = crate::application::posix::CatOptions {
            section: params.section.clone(),
            start_line: params.start_line.map(|line| line as usize),
            end_line: params.end_line.map(|line| line as usize),
            max_chars: params
                .max_chars
                .or_else(|| params.max_tokens.map(|tokens| tokens.saturating_mul(4)))
                .map(|chars| chars as usize),
        };
        let result = crate::application::posix::cat(&file_path, &body, &options)?;
        let mut rendered = crate::application::posix::render_cat(&result);
        // Reference `cat` includes frontmatter by default; a section or line range
        // addresses the body, so the block is only prepended to a whole-note read.
        if params.include_frontmatter.unwrap_or(true)
            && params.section.is_none()
            && params.start_line.is_none()
            && params.end_line.is_none()
            && let Some(mapping) = &frontmatter
        {
            rendered = format!(
                "---\n{}---\n\n{rendered}",
                crate::markdown::serialize::dump_yaml(mapping)
            );
        }
        Ok(text_result(rendered))
    }

    /// `grep` — find matching lines, case-insensitively.
    async fn grep_tool(&mut self, params: &GrepParams) -> Result<Value> {
        let pattern = required_str(params.pattern.as_deref(), "pattern")?.to_owned();
        let page_number = params.page.unwrap_or(1).max(1) as usize;
        let page_size = params.page_size.unwrap_or(100).max(1) as usize;
        // A mount-qualified path routes to that project before the literal or semantic
        // search runs.
        let mut scope_path = params.path.clone();
        let mut scope_vault = self.vault.clone();
        let mut scope_project_id = self.project_id;
        if let Some(path) = scope_path.clone() {
            let resolved =
                crate::application::posix::resolve_path(self.store, &self.project_name, &path)
                    .await?;
            scope_vault = std::path::PathBuf::from(&resolved.project.path);
            let Some(row) = self
                .store
                .projects()
                .await?
                .into_iter()
                .find(|row| row.name == resolved.project.name)
            else {
                return Err(Error::InvalidArgument {
                    message: format!("project not found: {}", resolved.project.name),
                });
            };
            scope_project_id = row.id;
            scope_path = (!resolved.relative.is_empty()).then_some(resolved.relative);
        }
        if params.semantic.unwrap_or(false) {
            let Some(provider) = self.provider.clone() else {
                return Err(Error::InvalidArgument {
                    message: "semantic grep requires an embedding runtime; start the server \
                              with --model-cache or --embedding-fixture"
                        .to_owned(),
                });
            };
            let query_vector = provider.embed_query(&pattern)?;
            let options = crate::search::vector::VectorSearchOptions {
                page: page_number as u32,
                page_size: page_size as u32,
                ..crate::search::vector::VectorSearchOptions::default()
            };
            let page = crate::search::vector::search_hybrid(
                self.store,
                scope_project_id,
                &pattern,
                &query_vector,
                provider.model_name(),
                &options,
                None,
            )
            .await?;
            if page.results.is_empty() {
                return Ok(text_result(format!("No matches for '{pattern}'.")));
            }
            let lines: Vec<String> = page
                .results
                .iter()
                .map(|row| {
                    let detail = row
                        .matched_chunk
                        .as_deref()
                        .or(row.content.as_deref())
                        .unwrap_or(&row.title);
                    format!("{}: {detail}", row.file_path)
                })
                .collect();
            return Ok(text_result(lines.join("\n")));
        }
        // A `path` narrows the search the same way a shell path argument does: a file
        // matches exactly, a directory prefix matches everything under it. Narrow before
        // opening the files so scoped grep never reads unrelated note bodies.
        let scope = scope_path
            .as_deref()
            .filter(|path| !matches!(*path, "/" | ""));
        let scoped = self.vault_notes_at(&scope_vault, scope)?;
        let context_lines = params.context_lines.unwrap_or(0) as usize;
        let max_matches = params.max_matches.unwrap_or(100).min(1000) as usize;
        let found = crate::application::posix::grep(&scoped, &pattern, context_lines, max_matches);
        let start = (page_number - 1).saturating_mul(page_size);
        let found: Vec<_> = found.into_iter().skip(start).take(page_size).collect();
        let rendered = crate::application::posix::render_grep(&found);
        if rendered.is_empty() {
            // Upstream 0.24.0 (#1685): grep matches keywords by default, so a pattern in no
            // note returns no results rather than a nearest-neighbour list.
            return Ok(text_result(format!("No matches for '{pattern}'.")));
        }
        Ok(text_result(rendered))
    }

    /// `ls` — list a directory, with projects as mount points.
    async fn ls_tool(&mut self, params: &LsParams) -> Result<Value> {
        let path = params.path.as_deref().unwrap_or("/");
        let trimmed = path.trim().trim_start_matches('/').trim_end_matches('/');
        let start = (params.page() - 1).saturating_mul(params.page_size());
        if trimmed.is_empty() {
            // `ls /` lists the mounts, so a caller can see what it can reach.
            let mounts = crate::application::posix::mounts(self.store).await?;
            if mounts.is_empty() {
                return Ok(text_result("No projects registered.".to_owned()));
            }
            let lines: Vec<String> = mounts
                .iter()
                .skip(start)
                .take(params.page_size())
                .map(|mount| format!("{}/  {}", mount.name, mount.path))
                .collect();
            return Ok(text_result(lines.join("\n")));
        }
        // A leading mount name lists that project's vault.
        let resolved =
            crate::application::posix::resolve_path(self.store, &self.project_name, path).await?;
        let vault = std::path::PathBuf::from(&resolved.project.path);
        let trimmed = resolved.relative.as_str();
        let paths: Vec<String> = self
            .vault_paths_at(&vault)
            .into_iter()
            .map(|(relative, _)| relative)
            .collect();
        let entries = crate::application::posix::ls(paths.iter().map(String::as_str), trimmed);
        if entries.is_empty() {
            return Ok(text_result(format!("No files in '{trimmed}'.")));
        }
        let lines: Vec<String> = entries
            .iter()
            .skip(start)
            .take(params.page_size())
            .map(|entry| {
                if entry.is_directory {
                    format!("{}/", entry.name)
                } else {
                    entry.name.clone()
                }
            })
            .collect();
        if lines.is_empty() {
            return Ok(text_result(format!(
                "No files in '{trimmed}' on this page."
            )));
        }
        Ok(text_result(lines.join("\n")))
    }

    /// `find` — find notes by metadata predicates.
    async fn find_tool(&mut self, params: &FindParams) -> Result<Value> {
        let mut predicates = Vec::new();
        for expression in params
            .predicate
            .as_deref()
            .unwrap_or_default()
            .iter()
            .chain(params.meta.as_deref().unwrap_or_default())
        {
            predicates.push(crate::application::posix::MetadataPredicate::parse(
                expression,
            )?);
        }
        let fields = params.fields.clone().unwrap_or_default();
        // A mount-qualified path routes the metadata scan to that project.
        let mut scope = params.path.clone();
        let mut project_id = self.project_id;
        if let Some(path) = scope.clone() {
            let resolved =
                crate::application::posix::resolve_path(self.store, &self.project_name, &path)
                    .await?;
            let Some(row) = self
                .store
                .projects()
                .await?
                .into_iter()
                .find(|row| row.name == resolved.project.name)
            else {
                return Err(Error::InvalidArgument {
                    message: format!("project not found: {}", resolved.project.name),
                });
            };
            project_id = row.id;
            scope = (!resolved.relative.is_empty()).then_some(resolved.relative);
        }
        // Metadata comes from the index: `find` filters on frontmatter, which is exactly
        // what the index stores.
        let rows = self.store.entities_with_metadata(project_id).await?;
        let notes: Vec<crate::application::posix::FindNote<'_>> = rows
            .iter()
            .map(|row| crate::application::posix::FindNote {
                file_path: &row.file_path,
                title: &row.title,
                metadata: row.metadata.clone(),
            })
            .collect();
        let scope = scope.as_deref().unwrap_or("");
        let scoped: Vec<crate::application::posix::FindNote<'_>> = notes
            .into_iter()
            .filter(|note| {
                if !matches!(scope, "" | "/") {
                    let wanted = scope.trim_matches('/');
                    if note.file_path != wanted
                        && !note.file_path.starts_with(&format!("{wanted}/"))
                    {
                        return false;
                    }
                }
                if let Some(pattern) = params.name.as_deref() {
                    let name = note.file_path.rsplit('/').next().unwrap_or(note.file_path);
                    if !crate::indexing::watcher::glob_match(pattern, name) {
                        return false;
                    }
                }
                if let Some(depth) = params.depth {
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
        let hits = crate::application::posix::find(&scoped, &predicates, &fields);
        let page = params.page.unwrap_or(1).max(1) as usize;
        let page_size = params.page_size.unwrap_or(10).max(1) as usize;
        let hits: Vec<_> = hits
            .into_iter()
            .skip((page - 1).saturating_mul(page_size))
            .take(page_size)
            .collect();
        if hits.is_empty() {
            return Ok(text_result("No notes match.".to_owned()));
        }
        Ok(text_result(crate::application::posix::render_find(&hits)))
    }

    /// `tail` — the last lines of recently updated notes.
    async fn tail_tool(&mut self, params: &TailParams) -> Result<Value> {
        let lines = params.lines();
        if !(1..=100).contains(&lines) {
            return Err(Error::InvalidArgument {
                message: format!("lines must be between 1 and 100, got {lines}"),
            });
        }
        // Reference `tail` lists recently changed notes, newest first; the search
        // index's `updated_at DESC` order with no query text is exactly that view.
        let mut options = TextSearchOptions {
            query: None,
            entity_types: vec![SearchItemType::Entity],
            page: 1,
            page_size: lines as u32,
            ..TextSearchOptions::default()
        };
        options.after_date = crate::domain::dateparser::parse_after_date(params.timeframe());
        let page = self.store.search_text(self.project_id, &options).await?;
        let rows: Vec<Value> = page
            .results
            .iter()
            .map(|row| {
                json!({
                    "type": <&str>::from(row.item_type),
                    "title": row.title,
                    "permalink": row.permalink,
                    "file_path": row.file_path,
                    "created_at": Value::Null,
                    "updated_at": row.updated_at,
                })
            })
            .collect();
        json_result(Value::Array(rows))
    }

    /// `man` — the packaged manual.
    async fn man_tool(&mut self, params: &ManParams) -> Result<Value> {
        let pages = crate::application::manual::pages();
        if let Some(query) = params
            .query
            .as_deref()
            .filter(|query| !query.trim().is_empty())
        {
            let needle = query.to_ascii_lowercase();
            let mut lines = Vec::new();
            for page in pages {
                if page.name.to_ascii_lowercase().contains(&needle)
                    || page.summary.to_ascii_lowercase().contains(&needle)
                    || page.body.to_ascii_lowercase().contains(&needle)
                {
                    lines.push(format!("  {}  — {}", page.name, page.summary));
                }
            }
            if lines.is_empty() {
                return Ok(text_result(format!("No manual pages mention '{query}'.")));
            }
            lines.insert(0, format!("Pages mentioning '{query}':"));
            return Ok(text_result(lines.join("\n")));
        }
        if params.list.unwrap_or(false) || (params.topic.is_none() && params.page.is_none()) {
            let mut lines = vec!["Available pages:".to_owned()];
            for page in pages {
                lines.push(format!("  {}  — {}", page.name, page.summary));
            }
            return Ok(text_result(lines.join("\n")));
        }
        let topic = params
            .page
            .as_deref()
            .or(params.topic.as_deref())
            .unwrap_or_default();
        match crate::application::manual::find(topic) {
            Some(page) => Ok(text_result(page.body.to_owned())),
            None => Ok(text_result(format!(
                "No manual entry for '{topic}'. Try man(list=True)."
            ))),
        }
    }

    async fn read_content(&mut self, params: &ReadContentParams) -> Result<Value> {
        let raw_path = params
            .path()
            .ok_or_else(|| Error::InvalidArgument {
                message: "path is required".to_owned(),
            })?
            .to_owned();
        let relative = self.notes().resolve_any(&raw_path).await?;
        let bytes = std::fs::read(self.vault.join(&relative))?;
        let content_type = guess_content_type(&relative);

        if content_type.starts_with("text/") || content_type == "application/json" {
            // Text responses carry the transport's charset suffix, so the media type
            // is `text/markdown; charset=utf-8` rather than a bare `text/markdown`.
            let declared = if content_type.starts_with("text/") {
                format!("{content_type}; charset=utf-8")
            } else {
                content_type
            };
            let payload = json!({
                "type": "text",
                "text": String::from_utf8_lossy(&bytes),
                "content_type": declared,
                "encoding": "utf-8",
            });
            // `read_content` is the one tool the reference does not wrap: its
            // declared return type is a plain `dict`.
            return Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload)? }],
                "isError": false,
                "structuredContent": payload,
            }));
        }

        // The reference resizes and re-encodes images with Pillow before returning
        // them. Re-encoding cannot be made byte-compatible from Rust, so the local
        // core returns the original bytes and labels the true media type instead.
        //
        // Upstream 0.24.0 (#1805, GHSA-74r2-7ff9-mjj2) narrowed the decodable formats
        // to PNG/JPEG/WebP because its Pillow pin cannot take a newer one. The
        // allowlist is applied here too, so a GIF or TIFF is refused with the same
        // message rather than answered with bytes the reference would not return.
        if content_type.starts_with("image/") {
            if !is_allowed_image_media_type(&content_type) {
                return unwrapped_result(json!({
                    "type": "error",
                    "error": format!(
                        "Unsupported image format '{content_type}'. read_content returns \
                         PNG, JPEG and WebP images only."
                    ),
                }));
            }
            return unwrapped_result(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": content_type,
                    "data": encode_base64(&bytes),
                },
            }));
        }

        if bytes.len() > MAX_BINARY_CONTENT_BYTES {
            return unwrapped_result(json!({
                "type": "error",
                "error": format!(
                    "Document size {} bytes exceeds maximum allowed size",
                    bytes.len()
                ),
            }));
        }

        unwrapped_result(json!({
            "type": "document",
            "source": {
                "type": "base64",
                "media_type": content_type,
                "data": encode_base64(&bytes),
            },
        }))
    }

    async fn recent_activity(&mut self, params: &RecentActivityParams) -> Result<Value> {
        let page_size = params.page_size();
        if page_size > 100 {
            return Err(Error::InvalidArgument {
                message: format!("page_size must be <= 100, got {page_size}"),
            });
        }
        let types = parse_activity_types(params.activity_types())?;
        let type_filter_applied = !types.is_empty();
        let timeframe = params.timeframe().to_owned();
        let options = ActivityOptions {
            types: if type_filter_applied {
                types
            } else {
                vec![SearchItemType::Entity]
            },
            depth: params.depth.unwrap_or(1).min(u64::from(u32::MAX)) as u32,
            page: params.page(),
            page_size: page_size as u32,
            max_related: 10,
            since: Some(timeframe::parse_timeframe(&timeframe)?),
            type_filter_applied,
        };
        let activity = recent_context(self.store, self.project_id, &options).await?;
        if params.output_format().is_json() {
            return json_result(serde_json::to_value(recent_rows(&activity))?);
        }
        Ok(text_result(render_activity_text(
            &self.project_name,
            &activity,
            &timeframe,
            Some(&self.project_external_id),
            type_filter_applied,
        )))
    }

    async fn list_memory_projects(&mut self, params: &ListMemoryProjectsParams) -> Result<Value> {
        let projects = self.store.projects().await?;
        let configured_default = match crate::config::load_user_config() {
            crate::config::UserConfig::Loaded { config, .. } => config.default_project,
            _ => None,
        };
        let default_permalink = if self.constrained {
            Some(self.permalink.clone())
        } else if configured_default
            .as_ref()
            .is_some_and(|permalink| projects.iter().any(|p| &p.permalink == permalink))
        {
            configured_default
        } else {
            Some(self.permalink.clone())
        };
        let merged = projects
            .iter()
            .map(|project| {
                let is_default = default_permalink.as_deref() == Some(project.permalink.as_str());
                json!({
                    "name": project.name,
                    "external_id": project.external_id,
                    "path": project.path,
                    "local_path": project.path,
                    "cloud_path": Value::Null,
                    "source": "local",
                    "is_default": is_default,
                    "is_private": false,
                    "display_name": Value::Null,
                    "workspace_name": Value::Null,
                    "workspace_type": Value::Null,
                    "workspace_tenant_id": Value::Null,
                    "workspace_slug": Value::Null,
                    "workspace_is_default": false,
                    // `_sync_support_metadata(None)`.
                    "sync_supported": true,
                    "sync_reason": Value::Null,
                    "local_usage": "sync-supported",
                    "qualified_name": Value::Null,
                })
            })
            .collect::<Vec<_>>();
        let default_project = projects
            .iter()
            .find(|project| default_permalink.as_deref() == Some(project.permalink.as_str()))
            .map(|project| project.name.clone());
        if params.output_format().is_json() {
            return json_result(json!({
                "projects": merged,
                "default_project": default_project,
                "constrained_project": if self.constrained {
                    json!(self.project_name)
                } else {
                    Value::Null
                },
            }));
        }
        if !self.constrained {
            let mut lines = vec!["Projects:".to_owned()];
            for project in &projects {
                lines.push(format!(
                    "  {}  {}{}",
                    project.name,
                    project.path,
                    if project.id == self.project_id {
                        "  (default)"
                    } else {
                        ""
                    }
                ));
            }
            return Ok(text_result(lines.join("\n")));
        }
        Ok(text_result(format!(
            "Project: {}\n\nNote: This MCP server is constrained to a single project.\nAll operations will automatically use this project.",
            self.project_name
        )))
    }

    /// Create a project unless the server is pinned to one by `--project`.
    async fn create_memory_project(&mut self, params: &CreateMemoryProjectParams) -> Result<Value> {
        let project_name = required_str(params.project_name.as_deref(), "project_name")?;
        if self.constrained {
            if params.output_format().is_json() {
                return json_result(json!({
                    "name": project_name,
                    "path": params.project_path.as_deref().unwrap_or_default(),
                    "is_default": false,
                    "created": false,
                    "already_exists": false,
                    "error": "PROJECT_CONSTRAINED",
                    "message": format!(
                        "Project creation disabled - MCP server is constrained to project '{}'.",
                        self.project_name
                    ),
                }));
            }
            return Ok(text_result(format!(
                "# Error\n\nProject creation disabled - MCP server is constrained to project '{}'.\nUse the CLI to create projects: `auto-memory project add \"{project_name}\" \"{}\"`",
                self.project_name,
                params.project_path.as_deref().unwrap_or_default()
            )));
        }

        let project_path = required_str(params.project_path.as_deref(), "project_path")?;
        let permalink = crate::domain::permalink::generate_permalink(project_name);
        let already_exists = self.store.project_by_permalink(&permalink).await?.is_some();
        let path = std::path::PathBuf::from(project_path);
        std::fs::create_dir_all(&path)?;
        let path = path.canonicalize()?;
        let project_path = path.to_string_lossy().into_owned();
        let project_id = self
            .store
            .upsert_project(project_name, &permalink, &project_path)
            .await?;
        let mut service = IndexService::new(
            self.store,
            project_id,
            &path,
            IndexOptions::new(&permalink).with_config(&self.config),
        );
        let report = service.reconcile().await?;
        drop(service);
        let set_default = params.set_default.unwrap_or(false);
        if set_default {
            crate::config::set_default_project(&permalink)
                .map_err(|message| Error::InvalidArgument { message })?;
        }
        let is_default = set_default
            || match crate::config::load_user_config() {
                crate::config::UserConfig::Loaded { config, .. } => {
                    config.default_project.as_deref() == Some(permalink.as_str())
                }
                _ => false,
            };
        if params.output_format().is_json() {
            return json_result(json!({
                "name": project_name,
                "path": project_path,
                "permalink": permalink,
                "is_default": is_default,
                "created": !already_exists,
                "already_exists": already_exists,
                "indexed": report,
            }));
        }
        Ok(text_result(format!(
            "# Project {}\n\n- name: {project_name}\n- path: {project_path}\n- permalink: {permalink}",
            if already_exists { "Updated" } else { "Created" }
        )))
    }

    /// Delete a project unless the server is pinned to one by `--project`.
    async fn delete_project(&mut self, params: &DeleteProjectParams) -> Result<Value> {
        let project_name = required_str(params.project_name.as_deref(), "project_name")?;
        if self.constrained {
            return Ok(text_result(format!(
                "# Error\n\nProject deletion disabled - MCP server is constrained to project '{}'.\nUse the CLI to delete projects: `auto-memory project remove \"{project_name}\"`",
                self.project_name
            )));
        }
        let projects = self.store.projects().await?;
        let Some(row) = projects
            .iter()
            .find(|project| project.name == project_name || project.permalink == project_name)
        else {
            return Ok(text_result(format!(
                "# Error\n\nProject not found: '{project_name}'"
            )));
        };
        let permalink = row.permalink.clone();
        let delete_notes = params.delete_notes.unwrap_or(false);
        let project_path = std::path::PathBuf::from(&row.path);
        if delete_notes && !project_path.is_absolute() {
            return Err(Error::InvalidArgument {
                message: format!(
                    "refusing to delete the relative vault path {}; re-register the \
                     project with an absolute path first",
                    project_path.display()
                ),
            });
        }
        self.store.delete_project(&permalink).await?;
        if delete_notes {
            let path = project_path.canonicalize().unwrap_or(project_path);
            match std::fs::remove_dir_all(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(Error::InvalidArgument {
                        message: format!(
                            "removed the project, but could not delete {}: {error}",
                            path.display()
                        ),
                    });
                }
            }
            return Ok(text_result(format!(
                "# Project Removed\n\n- name: {project_name}\n- permalink: {permalink}\n\nThe note files were deleted."
            )));
        }
        Ok(text_result(format!(
            "# Project Removed\n\n- name: {project_name}\n- permalink: {permalink}\n\nThe note files were left on disk."
        )))
    }

    async fn view_note(&mut self, params: &ViewNoteParams) -> Result<Value> {
        let identifier = required_str(params.identifier.as_deref(), "identifier")?.to_owned();
        // `view_note` is a thin wrapper over `read_note`'s text surface: the raw
        // markdown is embedded in an artifact instruction block, and a miss returns
        // the "Note Not Found" guidance verbatim rather than wrapping it.
        let content = self.note_text(&identifier, 1, 10).await?;
        if content.contains("# Note Not Found") {
            return Ok(text_result(content));
        }
        // `dedent` leaves the template's own indentation in place whenever the
        // inserted markdown contains a column-zero line, which is the normal case;
        // the trailing `.strip()` then eats the leading newline. Reproduced from
        // `mcp/tools/view_note.py`.
        let template = format!(
            "\n        Note retrieved: \"{identifier}\"\n        \n        Display this note as a markdown artifact for the user.\n    \n        Content:\n        ---\n        {content}\n        ---\n        "
        );
        Ok(text_result(dedent(&template).trim().to_owned()))
    }

    async fn diagnostics(&mut self) -> Result<Value> {
        let counts = self.store.counts(self.project_id).await?;
        // The reference declares this tool with `output_schema=None`, so its payload is a
        // markdown report and the frame carries no `structuredContent`; the report's
        // machine-specific values are replaced by this port's own.
        let config = json!({
            "server": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
            "protocol_version": MCP_PROTOCOL_VERSION,
            "project": { "name": self.project_name, "permalink": self.permalink },
            "vault": self.vault.to_string_lossy(),
            "counts": {
                "entities": counts.entities,
                "observations": counts.observations,
                "relations": counts.relations,
            },
            "tools": ToolName::iter().map(<&str>::from).collect::<Vec<_>>(),
        });
        let report = [
            "# Auto Memory Diagnostics".to_owned(),
            String::new(),
            "## Version".to_owned(),
            format!("- auto-memory-rs: {}", env!("CARGO_PKG_VERSION")),
            format!("- Protocol: {MCP_PROTOCOL_VERSION}"),
            String::new(),
            "## System".to_owned(),
            format!("- OS: {}", std::env::consts::OS),
            format!("- Architecture: {}", std::env::consts::ARCH),
            String::new(),
            "## Configuration".to_owned(),
            format!("- Project: {} ({})", self.project_name, self.permalink),
            format!("- Vault: {}", self.vault.display()),
            String::new(),
            "```json".to_owned(),
            serde_json::to_string_pretty(&config)?,
            "```".to_owned(),
        ]
        .join("\n");
        Ok(plain_text_result(report))
    }

    fn notes(&mut self) -> NoteService<'_> {
        NoteService::new(
            self.store,
            self.project_id,
            &self.vault,
            IndexOptions::new(&self.permalink).with_config(&self.config),
        )
    }

    /// Whether the connected client identified itself as OpenAI's MCP client.
    fn is_openai_mcp_client(&self) -> bool {
        self.client_info
            .as_ref()
            .is_some_and(ClientInfo::is_openai_mcp)
    }

    /// `search` — the ChatGPT/OpenAI compatibility adapter.
    ///
    /// A non-OpenAI client is not an error: the reference answers with a well-formed
    /// payload telling the caller to use `search_notes`, and an OpenAI client gets the
    /// same ten results as `search_notes(page=1, page_size=10)` reshaped into
    /// `{id, title, url}` rows.
    async fn chatgpt_search(&mut self, params: &ChatgptSearchParams) -> Result<Value> {
        let query = required_str(params.query.as_deref(), "query")?.to_owned();
        if !self.is_openai_mcp_client() {
            return content_items_result(vec![text_item(json!({
                "results": [],
                "error": "Unsupported MCP client",
                "error_message": "The search compatibility tool is only available to \
                                   OpenAI MCP clients. Use search_notes instead.",
            }))]);
        }

        let payload = self
            .search_payload(&SearchNotesParams {
                query: Some(query.clone()),
                page: Some(1),
                page_size: Some(10),
                output_format: Some(<&str>::from(OutputFormat::Json).to_owned()),
                ..SearchNotesParams::default()
            })
            .await?;
        let raw = payload["results"].as_array().cloned().unwrap_or_default();
        let formatted = raw
            .iter()
            .enumerate()
            .map(|(index, result)| {
                let permalink = result["permalink"].as_str().unwrap_or_default().to_owned();
                let title = result["title"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                json!({
                    "id": if permalink.is_empty() {
                        format!("doc-{index}")
                    } else {
                        permalink.clone()
                    },
                    "title": if title.is_empty() { "Untitled".to_owned() } else { title },
                    "url": permalink,
                })
            })
            .collect::<Vec<_>>();

        content_items_result(vec![text_item(json!({
            "results": formatted,
            "total_count": raw.len(),
            "query": query,
        }))])
    }

    /// `fetch` — the ChatGPT/OpenAI compatibility adapter.
    ///
    /// An OpenAI client gets the raw markdown of the note plus a derived title; a miss
    /// still returns a document, flagged through `metadata.error`.
    async fn chatgpt_fetch(&mut self, params: &ChatgptFetchParams) -> Result<Value> {
        let id = required_str(params.id.as_deref(), "id")?.to_owned();
        if !self.is_openai_mcp_client() {
            return content_items_result(vec![text_item(json!({
                "id": id,
                "title": "Unsupported MCP Client",
                "text": "The fetch compatibility tool is only available to OpenAI MCP \
                         clients. Use read_note instead.",
                "url": id,
                "metadata": { "error": "Unsupported MCP client" },
            }))]);
        }

        // `_identifier_for_read_note`: a path-like id is routed as a memory URL, while
        // a bare title or an existing memory URL is passed through untouched.
        let identifier = if id.starts_with("memory://") || !id.contains('/') {
            id.clone()
        } else {
            format!("memory://{id}")
        };
        let content = self.note_text(&identifier, 1, 10).await?;
        let metadata = if content.trim_start().starts_with("# Note Not Found") {
            json!({ "error": "Document not found" })
        } else {
            json!({ "format": "markdown" })
        };
        content_items_result(vec![text_item(json!({
            "id": id,
            "title": document_title(&content, &id),
            "text": content,
            "url": id,
            "metadata": metadata,
        }))])
    }

    /// `schema_validate`: one note, one type, or every schema-covered type.
    async fn schema_validate(&mut self, params: &SchemaValidateParams) -> Result<Value> {
        let note_type = params.note_type.clone();
        let identifier = params.identifier.clone();
        let output_format = params.output_format();

        let service = SchemaService::new(self.store, self.project_id, &self.vault);
        let outcome =
            schema_tools::validate(&service, note_type.as_deref(), identifier.as_deref()).await;
        if output_format.is_json() {
            return json_result(outcome.payload());
        }
        Ok(text_result(outcome.text()))
    }

    /// `schema_infer`: frequency analysis plus a suggested Picoschema block.
    async fn schema_infer(&mut self, params: &SchemaInferParams) -> Result<Value> {
        let note_type = required_str(params.note_type.as_deref(), "note_type")?.to_owned();
        let threshold = params.threshold.unwrap_or(0.25);
        let output_format = params.output_format();

        let service = SchemaService::new(self.store, self.project_id, &self.vault);
        let outcome = schema_tools::infer(&service, &note_type, threshold).await;
        if output_format.is_json() {
            return json_result(outcome.payload());
        }
        Ok(text_result(outcome.text()))
    }

    /// `schema_diff`: declared fields versus observed usage.
    async fn schema_diff(&mut self, params: &SchemaDiffParams) -> Result<Value> {
        let note_type = required_str(params.note_type.as_deref(), "note_type")?.to_owned();
        let output_format = params.output_format();

        let service = SchemaService::new(self.store, self.project_id, &self.vault);
        let outcome = schema_tools::diff(&service, &note_type).await;
        if output_format.is_json() {
            return json_result(outcome.payload());
        }
        Ok(text_result(outcome.text()))
    }
}

/// Tool definitions for `tools/list`, one per [`ToolName`] in declaration order.
pub fn tool_definitions() -> Vec<Value> {
    ToolName::iter().map(ToolName::definition).collect()
}

/// Tool definitions as a specific session advertises them.
///
/// A read-only session omits the mutating tools; the HTTP transport uses this to
/// build rmcp's `Tool` list without opening a [`McpServer`] (which borrows a `Store`).
pub(crate) fn advertised_tools(read_only: bool) -> Vec<Value> {
    ToolName::iter()
        .filter(|tool| !read_only || !tool.is_mutating())
        .map(ToolName::definition)
        .collect()
}

/// Register (or refresh) the project row for a vault before serving.
pub async fn ensure_project(
    store: &mut Store,
    name: &str,
    permalink: &str,
    vault: &std::path::Path,
) -> Result<i64> {
    let project_id = store
        .upsert_project(name, permalink, &vault.to_string_lossy())
        .await?;
    let config = crate::config::load_user_config()
        .values()
        .cloned()
        .unwrap_or_default();
    let mut service = IndexService::new(
        store,
        project_id,
        vault,
        IndexOptions::new(permalink).with_config(&config),
    );
    service.reconcile().await?;
    Ok(project_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_shorthand_moves_tags_out_of_every_query_shape() {
        // A tag-only query leaves no text, so it works in vector/hybrid modes too.
        assert_eq!(
            extract_tag_shorthand(Some("tag:coffee tag:brewing"), None),
            (None, Some(vec!["coffee".to_owned(), "brewing".to_owned()]))
        );
        // Connectors around tag tokens are not search text.
        assert_eq!(
            extract_tag_shorthand(Some("rust tag:coffee AND tag:brewing"), None),
            (
                Some("rust".to_owned()),
                Some(vec!["coffee".to_owned(), "brewing".to_owned()])
            )
        );
        // A comma list is two tags, not one literal.
        assert_eq!(
            extract_tag_shorthand(Some("tag:coffee,brewing"), None),
            (None, Some(vec!["coffee".to_owned(), "brewing".to_owned()]))
        );
        // An explicit tags filter merges without duplicating.
        assert_eq!(
            extract_tag_shorthand(Some("tag:coffee"), Some(vec!["coffee".to_owned()])),
            (None, Some(vec!["coffee".to_owned()]))
        );
    }

    #[test]
    fn a_query_without_tag_shorthand_is_untouched() {
        assert_eq!(
            extract_tag_shorthand(Some("coffee brewing"), Some(vec!["x".to_owned()])),
            (
                Some("coffee brewing".to_owned()),
                Some(vec!["x".to_owned()])
            )
        );
        assert_eq!(extract_tag_shorthand(None, None), (None, None));
    }

    /// `tools/list`, `tools/call`, and the diagnostics report share one name set.
    ///
    /// `call_tool` matches on `ToolName` exhaustively, so this covers the remaining
    /// surface: every variant is advertised exactly once with a description and an
    /// object input schema, and the wire names still spell the compatibility contract
    /// (`specs/mcp-spec.md` §3–5) that clients and the reference golden depend on. The
    /// list below is the contract, deliberately not derived from the enum, so a
    /// renamed variant cannot quietly rename a tool on the wire.
    /// A search row for the similar-notes selection rule.
    fn similar_row(title: &str, file_path: &str, score: f32) -> crate::domain::SearchResult {
        crate::domain::SearchResult {
            title: title.to_owned(),
            item_type: crate::domain::SearchItemType::Entity,
            score,
            entity: None,
            external_id: None,
            permalink: Some(format!("oracle/{}", file_path.trim_end_matches(".md"))),
            content: None,
            content_length: None,
            content_truncated: None,
            matched_chunk: None,
            file_path: file_path.to_owned(),
            updated_at: None,
            metadata: None,
            entity_id: None,
            observation_id: None,
            relation_id: None,
            category: None,
            from_entity: None,
            to_entity: None,
            relation_type: None,
        }
    }

    #[test]
    fn a_neighbour_below_the_floor_is_not_mentioned() {
        // Upstream 0.24.0 #1718: the floor is 0.70, not search's 0.55 relevance floor.
        // An unrelated neighbour of almost any note clears 0.55 on the default model.
        let rows = vec![
            similar_row("Unrelated", "unrelated.md", 0.55),
            similar_row("Related", "related.md", 0.72),
        ];
        let selected = select_similar_notes(rows, "new.md", &[], 0.70, 3);
        assert_eq!(selected.len(), 1, "{selected:?}");
        assert_eq!(selected[0]["title"], serde_json::json!("Related"));
    }

    #[test]
    fn the_written_note_is_never_its_own_suggestion() {
        let rows = vec![similar_row("New", "new.md", 0.99)];
        let selected = select_similar_notes(rows, "new.md", &[], 0.70, 3);
        assert!(selected.is_empty(), "{selected:?}");
    }

    #[test]
    fn the_similarity_probe_strips_frontmatter_and_caps_the_body() {
        let content = format!("---\ntags: [demo]\n---\n\n{}\n", "x".repeat(1200));
        let probe = similarity_probe("Title", &content);
        assert!(probe.starts_with("Title\n\n"), "{probe:.30}");
        assert!(!probe.contains("tags"), "frontmatter must be stripped");
        // Title + blank line + at most 900 body characters.
        assert_eq!(probe.chars().count(), "Title\n\n".chars().count() + 900);
        assert!(probe.contains('x'), "the body survives the strip");
    }

    #[test]
    fn a_note_with_several_chunks_is_suggested_once() {
        let rows = vec![
            similar_row("Related", "related.md", 0.95),
            similar_row("Related", "related.md", 0.90),
        ];
        let selected = select_similar_notes(rows, "new.md", &[], 0.70, 3);
        assert_eq!(selected.len(), 1, "{selected:?}");
    }

    #[test]
    fn a_note_the_new_note_already_links_to_is_skipped() {
        // Upstream 0.24.0 #1718: the caller made the relationship explicit already.
        let rows = vec![similar_row("Linked", "linked.md", 0.95)];
        let linked = vec!["linked".to_owned()];
        let selected = select_similar_notes(rows, "new.md", &linked, 0.70, 3);
        assert!(selected.is_empty(), "{selected:?}");
    }

    #[test]
    fn a_link_by_title_or_path_also_skips_the_note() {
        let by_title = vec![similar_row("Linked By Title", "somewhere.md", 0.95)];
        assert!(
            select_similar_notes(by_title, "new.md", &["Linked By Title".to_owned()], 0.70, 3)
                .is_empty()
        );
        let by_path = vec![similar_row("Other", "notes/other.md", 0.95)];
        assert!(
            select_similar_notes(by_path, "new.md", &["notes/other.md".to_owned()], 0.70, 3)
                .is_empty()
        );
    }

    #[test]
    fn at_most_three_suggestions_are_reported() {
        let rows: Vec<_> = (0..6)
            .map(|index| similar_row(&format!("Note {index}"), &format!("n{index}.md"), 0.9))
            .collect();
        let selected = select_similar_notes(rows, "new.md", &[], 0.70, 3);
        assert_eq!(selected.len(), 3, "{selected:?}");
    }

    #[test]
    fn a_suggestion_carries_no_score() {
        // A near-duplicate and a merely related note land in the same band, so the number
        // would imply a precision the model does not have.
        let rows = vec![similar_row("Related", "related.md", 0.85)];
        let selected = select_similar_notes(rows, "new.md", &[], 0.70, 3);
        assert!(selected[0].get("score").is_none(), "{selected:?}");
        assert!(selected[0]["permalink"].is_string());
        assert!(selected[0]["file_path"].is_string());
    }

    #[test]
    fn tool_names_cover_the_advertised_definitions() {
        let names: Vec<&str> = ToolName::iter().map(<&str>::from).collect();
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "duplicate tool names: {names:?}");
        assert_eq!(
            names,
            [
                "write_note",
                "read_note",
                "edit_note",
                "move_note",
                "delete_note",
                "search_notes",
                "search",
                "fetch",
                "build_context",
                "schema_validate",
                "schema_infer",
                "schema_diff",
                "auto_memory_diagnostics",
                "list_directory",
                "read_content",
                "view_note",
                "recent_activity",
                "list_memory_projects",
                "create_memory_project",
                "delete_project",
                // Upstream 0.24.0 (#1398): the POSIX-style read tools, on by default.
                "cat",
                "grep",
                "ls",
                "find",
                "tail",
                "man",
            ],
            "the wire names moved"
        );

        for tool in ToolName::iter() {
            assert_eq!(tool.to_string().parse::<ToolName>().ok(), Some(tool));
        }
        assert_eq!(
            "nope".parse::<ToolName>(),
            Err(strum::ParseError::VariantNotFound)
        );

        let definitions = tool_definitions();
        let advertised: Vec<&str> = definitions
            .iter()
            .map(|definition| definition["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            advertised, names,
            "tools/list must follow declaration order"
        );

        for definition in &definitions {
            let name = definition["name"].as_str().expect("tool name");
            assert!(
                definition["description"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty()),
                "{name} has no description"
            );
            assert_eq!(
                definition["inputSchema"]["type"], "object",
                "{name} input schema"
            );
            assert!(
                definition["inputSchema"]["properties"].is_object(),
                "{name} properties"
            );
            assert!(
                definition["inputSchema"]["required"].is_array(),
                "{name} required list"
            );
        }
    }
}
