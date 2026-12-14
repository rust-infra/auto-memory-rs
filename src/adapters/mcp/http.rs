//! MCP Streamable HTTP transport, served by the official `rmcp` SDK.
//!
//! The protocol side — sessions, `Mcp-Session-Id` handling, SSE framing, JSON-RPC
//! over HTTP, `Accept`/`Content-Type` negotiation — belongs to
//! [`rmcp::transport::streamable_http_server`]; `axum` owns the listener. Only the
//! tool surface stays ours: `HttpSession::call_tool` hands the request to the same
//! `McpServer::call_tool` the stdio transport uses, and `tools/list` is built from
//! `advertised_tools`, so the two transports cannot drift.
//!
//! ## Sessions
//!
//! The default `rmcp` configuration is stateful: the first `initialize` creates a
//! session (returned in the `Mcp-Session-Id` header) and the factory in
//! [`serve_on`] builds one `HttpSession` per session. That session owns the
//! `clientInfo` it recorded during `initialize`, so two HTTP clients no longer share
//! one identity the way the earlier single-identity port did.
//!
//! ## Async core work
//!
//! Tool dispatch awaits the async application services and the tokio-rusqlite bridge.
//! CPU-heavy ONNX work can still move to the blocking pool on the multi-thread runtime
//! built by [`crate::runtime::executor`], which is what `main` uses.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::Listener;
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, GetPromptRequestParams, GetPromptResult, Implementation,
    InitializeRequestParams, InitializeResult, ListPromptsResult, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
    ReadResourceRequestParams, ReadResourceResult, ServerCapabilities, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig as RustlsServerConfig;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::UnboundedReceiverStream;

use super::server::{ClientInfo, McpServer, SERVER_INSTRUCTIONS, SERVER_NAME, advertised_tools};
use crate::error::{Error, Result};
use crate::runtime::rerank::{
    DEFAULT_RERANKER_CANDIDATES, DEFAULT_RERANKER_MAX_DOCUMENT_CHARS, RerankProvider,
};
use crate::search::embedding::EmbeddingProvider;
use crate::storage::Store;

/// Default `--host`: loopback only.
///
/// The endpoint is unauthenticated unless `--auth-token`/`--auth-token-file` is
/// supplied, so it should not be reachable from the network unless the operator
/// explicitly opts in with `--host 0.0.0.0`.
pub const DEFAULT_HTTP_HOST: &str = "127.0.0.1";
/// Default `--port`.
///
/// Deliberately not `8000`: that is the reference CLI's default, and picking a
/// distinct port keeps this transport from colliding with a locally running
/// reference server.
pub const DEFAULT_HTTP_PORT: u16 = 8765;
/// Default `--path`, mirroring the reference CLI.
pub const DEFAULT_HTTP_PATH: &str = "/mcp";

/// PEM files that enable TLS on the HTTP transports.
///
/// The certificate file is the full chain, leaf first; the key file may hold a
/// PKCS#8, PKCS#1, or SEC1 private key. Both are read once at startup, so a rotated
/// certificate needs a restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsConfig {
    /// Certificate chain in PEM form.
    pub cert: PathBuf,
    /// Private key in PEM form.
    pub key: PathBuf,
}

impl TlsConfig {
    /// Pair a certificate chain with its private key.
    pub fn new(cert: impl Into<PathBuf>, key: impl Into<PathBuf>) -> Self {
        Self {
            cert: cert.into(),
            key: key.into(),
        }
    }

    /// Load the PEM files and build the acceptor shared by every listener.
    fn acceptor(&self) -> Result<TlsAcceptor> {
        let certs = load_certs(&self.cert)?;
        let key = load_private_key(&self.key)?;
        // rustls 0.23.48 deprecated the ring provider because it has no post-quantum
        // support. The pure-Rust build is a deliberate constraint: aws-lc-rs would
        // add a C toolchain to every build, so accept the deprecation instead.
        #[allow(deprecated)]
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let config = RustlsServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| Error::InvalidArgument {
                message: format!("unsupported TLS protocol configuration: {error}"),
            })?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|error| Error::InvalidArgument {
                message: format!(
                    "invalid TLS certificate/key pair ({} / {}): {error}",
                    self.cert.display(),
                    self.key.display()
                ),
            })?;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

/// Bearer token required by the HTTP transports.
///
/// The value is compared in constant time and never rendered through `Debug`, so an
/// accidental log or panic message cannot print it.
#[derive(Clone)]
pub struct AuthToken {
    value: Arc<str>,
}

impl AuthToken {
    /// Build a token from a caller-supplied string.
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        let value = value.trim();
        if value.is_empty() {
            return Err(Error::InvalidArgument {
                message: "auth token must not be empty".to_owned(),
            });
        }
        Ok(Self {
            value: Arc::from(value),
        })
    }

    /// Read a token from a file, ignoring surrounding whitespace and newlines.
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path).map_err(|error| Error::InvalidArgument {
            message: format!("failed to read auth token file {}: {error}", path.display()),
        })?;
        Self::new(raw)
    }
}

/// Read every certificate in a PEM chain.
fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let file = std::fs::File::open(path).map_err(|error| Error::InvalidArgument {
        message: format!("failed to open TLS certificate {}: {error}", path.display()),
    })?;
    let certs = rustls_pemfile::certs(&mut BufReader::new(file))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| Error::InvalidArgument {
            message: format!(
                "failed to parse TLS certificate {}: {error}",
                path.display()
            ),
        })?;
    if certs.is_empty() {
        return Err(Error::InvalidArgument {
            message: format!("no certificates found in {}", path.display()),
        });
    }
    Ok(certs)
}

/// Read the first private key in a PEM file.
fn load_private_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    let file = std::fs::File::open(path).map_err(|error| Error::InvalidArgument {
        message: format!("failed to open TLS private key {}: {error}", path.display()),
    })?;
    rustls_pemfile::private_key(&mut BufReader::new(file))
        .map_err(|error| Error::InvalidArgument {
            message: format!(
                "failed to parse TLS private key {}: {error}",
                path.display()
            ),
        })?
        .ok_or_else(|| Error::InvalidArgument {
            message: format!("no private key found in {}", path.display()),
        })
}

/// Shared backend behind every HTTP session.
///
/// One instance is built in `main` and cloned (as an `Arc`) into each session's
/// `HttpSession`. The [`Store`] sits behind an async mutex because tool dispatch needs
/// `&mut Store` and its SQLite methods are asynchronous; the provider and reranker are
/// already `Arc`-shared with the stdio server, so both transports use the same
/// instances.
pub struct HttpServer {
    store: Arc<AsyncMutex<Store>>,
    project_id: i64,
    project_name: String,
    project_external_id: String,
    permalink: String,
    vault: PathBuf,
    read_only: bool,
    constrained: bool,
    provider: Option<Arc<dyn EmbeddingProvider + Send + Sync>>,
    reranker: Option<Arc<dyn RerankProvider + Send + Sync>>,
    reranker_candidates: usize,
    reranker_max_document_chars: usize,
    auth: Option<AuthToken>,
}

impl HttpServer {
    /// Bind the HTTP transport to one indexed project.
    pub fn new(
        store: Arc<AsyncMutex<Store>>,
        project_id: i64,
        project_name: impl Into<String>,
        project_external_id: impl Into<String>,
        permalink: impl Into<String>,
        vault: impl Into<PathBuf>,
    ) -> Self {
        Self {
            store,
            project_id,
            project_name: project_name.into(),
            project_external_id: project_external_id.into(),
            permalink: permalink.into(),
            vault: vault.into(),
            read_only: false,
            constrained: true,
            provider: None,
            reranker: None,
            reranker_candidates: DEFAULT_RERANKER_CANDIDATES,
            reranker_max_document_chars: DEFAULT_RERANKER_MAX_DOCUMENT_CHARS,
            auth: None,
        }
    }

    /// Build the shared `McpServer` over one locked store.
    fn session_server<'a>(&self, store: &'a mut Store) -> McpServer<'a> {
        let mut server = McpServer::new(
            store,
            self.project_id,
            &self.project_name,
            &self.project_external_id,
            &self.permalink,
            &self.vault,
        )
        .with_read_only(self.read_only)
        .with_constrained(self.constrained);
        if let Some(provider) = &self.provider {
            server = server.with_provider(Arc::clone(provider));
        }
        if let Some(reranker) = &self.reranker {
            server = server
                .with_reranker(Arc::clone(reranker))
                .with_reranker_candidates(self.reranker_candidates)
                .with_reranker_max_document_chars(self.reranker_max_document_chars);
        }
        server
    }

    /// Serve a read-only session: the mutating tools are hidden from `tools/list` and
    /// refused by `tools/call`.
    #[must_use]
    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Whether per-call `project`/`project_id` arguments are honored.
    #[must_use]
    pub fn with_constrained(mut self, constrained: bool) -> Self {
        self.constrained = constrained;
        self
    }

    /// Attach the embedding runtime shared with the stdio transport.
    #[must_use]
    pub fn with_provider(
        mut self,
        provider: impl Into<Arc<dyn EmbeddingProvider + Send + Sync>>,
    ) -> Self {
        self.provider = Some(provider.into());
        self
    }

    /// Attach the cross-encoder reranker shared with the stdio transport.
    #[must_use]
    pub fn with_reranker(
        mut self,
        reranker: impl Into<Arc<dyn RerankProvider + Send + Sync>>,
    ) -> Self {
        self.reranker = Some(reranker.into());
        self
    }

    /// How many top candidates the reranker rescores.
    #[must_use]
    pub fn with_reranker_candidates(mut self, candidates: usize) -> Self {
        self.reranker_candidates = candidates;
        self
    }

    /// Per-candidate character cap for the reranker.
    #[must_use]
    pub fn with_reranker_max_document_chars(mut self, max_chars: usize) -> Self {
        self.reranker_max_document_chars = max_chars;
        self
    }

    /// Require `Authorization: Bearer <token>` on every HTTP request.
    #[must_use]
    pub fn with_auth(mut self, auth: AuthToken) -> Self {
        self.auth = Some(auth);
        self
    }

    /// The tool definitions this session advertises, as rmcp's typed [`Tool`].
    ///
    /// Derived from [`advertised_tools`] on every call rather than cached, so the
    /// read-only filter and the wire definitions have exactly one source of truth.
    fn tools(&self) -> std::result::Result<Vec<Tool>, rmcp::ErrorData> {
        advertised_tools(self.read_only)
            .into_iter()
            .map(|definition| {
                serde_json::from_value(definition).map_err(|error| {
                    // The definitions are compile-time constants; this can only mean
                    // our JSON and rmcp's model drifted, which is a bug, not input.
                    rmcp::ErrorData::internal_error(
                        format!("the advertised tool definitions are not valid: {error}"),
                        None,
                    )
                })
            })
            .collect()
    }

    /// Dispatch one `tools/call` through the same [`McpServer`] the stdio transport
    /// uses.
    async fn dispatch_tool(
        &self,
        params: &Value,
        client_info: Option<ClientInfo>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        // Recovery, not propagation: a poisoned mutex only means one earlier request
        // panicked, and refusing every later call would turn that into an outage.
        let mut store = self.store.lock().await;
        let mut server = self
            .session_server(&mut store)
            .with_client_info(client_info);
        let name = params["name"].as_str().unwrap_or_default();
        let result = server.call_tool(params).await.map_err(|error| {
            tracing::warn!(%error, tool = name, "mcp http: tool call failed");
            rmcp::ErrorData::internal_error(error.to_string(), None)
        })?;
        tracing::debug!(tool = name, "mcp http: tool call answered");
        serde_json::from_value(result).map_err(|error| {
            rmcp::ErrorData::internal_error(
                format!("the tool result is not a valid MCP result: {error}"),
                None,
            )
        })
    }

    /// Handle one raw JSON-RPC frame for the legacy SSE transport.
    async fn handle_jsonrpc(&self, request: &Value) -> Option<Value> {
        let mut store = self.store.lock().await;
        self.session_server(&mut store).handle(request).await
    }
}

/// One MCP session, as `rmcp` drives it.
///
/// The `clientInfo` from `initialize` lives here rather than on [`HttpServer`] so it
/// is scoped to the client that reported it.
#[derive(Clone)]
struct HttpSession {
    backend: Arc<HttpServer>,
    client_info: Arc<StdMutex<Option<ClientInfo>>>,
}

impl HttpSession {
    fn new(backend: Arc<HttpServer>) -> Self {
        Self {
            backend,
            client_info: Arc::new(StdMutex::new(None)),
        }
    }

    /// The identity this session recorded, if the client reported one.
    fn client_info(&self) -> Option<ClientInfo> {
        self.client_info
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl ServerHandler for HttpSession {
    fn get_info(&self) -> InitializeResult {
        InitializeResult {
            // Pinned to the stdio transport's `MCP_PROTOCOL_VERSION` so a client sees
            // the same `initialize` result whichever transport it connected over.
            protocol_version: ProtocolVersion::V_2024_11_05,
            capabilities: ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
            server_info: Implementation {
                name: SERVER_NAME.to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                ..Default::default()
            },
            instructions: Some(SERVER_INSTRUCTIONS.to_owned()),
        }
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<InitializeResult, rmcp::ErrorData> {
        // rmcp's typed request replaces the raw `params.clientInfo` the stdio
        // transport parses; both funnel into `ClientInfo` so identity decisions (the
        // ChatGPT adapters) cannot differ by transport.
        let client_info = ClientInfo::from_parts(
            Some(request.client_info.name.clone()),
            request.client_info.title.clone(),
        );
        tracing::info!(
            client = client_info.as_ref().and_then(ClientInfo::name),
            "mcp http: session initialized"
        );
        *self
            .client_info
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = client_info;
        if context.peer.peer_info().is_none() {
            context.peer.set_peer_info(request);
        }
        Ok(self.get_info())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, rmcp::ErrorData> {
        Ok(ListToolsResult::with_all_items(self.backend.tools()?))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        let name = request.name.to_string();
        let params = json!({
            "name": name,
            "arguments": request.arguments.unwrap_or_default(),
        });
        let client_info = self.client_info();
        Arc::clone(&self.backend)
            .dispatch_tool(&params, client_info)
            .await
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, rmcp::ErrorData> {
        let mut store = self.backend.store.lock().await;
        let server = self.backend.session_server(&mut store);
        serde_json::from_value(server.resource_list_payload())
            .map_err(|error| rmcp::ErrorData::internal_error(error.to_string(), None))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourceTemplatesResult, rmcp::ErrorData> {
        let mut store = self.backend.store.lock().await;
        let server = self.backend.session_server(&mut store);
        serde_json::from_value(server.resource_template_payload())
            .map_err(|error| rmcp::ErrorData::internal_error(error.to_string(), None))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceResult, rmcp::ErrorData> {
        let mut store = self.backend.store.lock().await;
        let mut server = self.backend.session_server(&mut store);
        let payload = server
            .resource_read_payload(&request.uri)
            .await
            .map_err(|error| rmcp::ErrorData::internal_error(error.to_string(), None))?;
        serde_json::from_value(payload)
            .map_err(|error| rmcp::ErrorData::internal_error(error.to_string(), None))
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, rmcp::ErrorData> {
        let mut store = self.backend.store.lock().await;
        let server = self.backend.session_server(&mut store);
        serde_json::from_value(server.prompt_list_payload())
            .map_err(|error| rmcp::ErrorData::internal_error(error.to_string(), None))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetPromptResult, rmcp::ErrorData> {
        let mut store = self.backend.store.lock().await;
        let mut server = self.backend.session_server(&mut store);
        let arguments = request
            .arguments
            .map(Value::Object)
            .unwrap_or(Value::Object(Default::default()));
        let payload = server
            .prompt_get_payload(&request.name, arguments)
            .await
            .map_err(|error| rmcp::ErrorData::internal_error(error.to_string(), None))?;
        serde_json::from_value(payload)
            .map_err(|error| rmcp::ErrorData::internal_error(error.to_string(), None))
    }
}

/// Resolve `host:port` and bind the listener.
///
/// Kept separate from [`serve_on`] so a caller (and the tests) can bind an ephemeral
/// port, read [`TcpListener::local_addr`], and only then start serving.
pub async fn bind(host: &str, port: u16) -> std::io::Result<TcpListener> {
    let addr = tokio::net::lookup_host((host, port))
        .await?
        .next()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("could not resolve {host}:{port}"),
            )
        })?;
    TcpListener::bind(addr).await
}

/// A TCP listener that completes a rustls handshake before handing the stream to
/// `axum::serve`.
///
/// A failed handshake belongs to one client, not the server, so it is logged and the
/// accept loop continues. `axum::serve` treats an accept error as fatal, so the retry
/// has to happen here rather than in a layer above it.
struct TlsListener {
    inner: TcpListener,
    acceptor: TlsAcceptor,
}

impl Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = match self.inner.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(%error, "mcp tls listener accept failed");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                }
            };
            match self.acceptor.accept(stream).await {
                Ok(stream) => return (stream, addr),
                Err(error) => tracing::warn!(%addr, %error, "mcp tls handshake failed"),
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// Serve the Streamable HTTP transport on an already-bound listener.
///
/// `shutdown` stops the listener and cancels every live session, so SSE streams do
/// not keep the process alive past Ctrl-C.
pub async fn serve_on(
    server: HttpServer,
    listener: TcpListener,
    path: &str,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    serve_on_guarded(server, listener, path, HostAllowlist::default(), shutdown).await
}

struct SseState {
    backend: Arc<HttpServer>,
    sessions: StdMutex<HashMap<String, mpsc::UnboundedSender<Value>>>,
}

async fn sse_connect(
    State(state): State<Arc<SseState>>,
) -> Sse<impl tokio_stream::Stream<Item = std::result::Result<Event, Infallible>>> {
    let id = uuid::Uuid::now_v7().to_string();
    let (sender, receiver) = mpsc::unbounded_channel();
    {
        let mut sessions = state
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        sessions.insert(id.clone(), sender);
    }
    let endpoint = Event::default()
        .event("endpoint")
        .data(format!("/messages/?session_id={id}"));
    let messages = UnboundedReceiverStream::new(receiver).map(|value| {
        Ok::<_, Infallible>(
            Event::default()
                .event("message")
                .data(serde_json::to_string(&value).unwrap_or_default()),
        )
    });
    Sse::new(tokio_stream::iter([Ok(endpoint)]).chain(messages))
}

async fn sse_messages(
    State(state): State<Arc<SseState>>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let Some(id) = query.get("session_id") else {
        return (StatusCode::BAD_REQUEST, "missing session_id").into_response();
    };
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, "invalid JSON-RPC").into_response();
    };
    let sender = state
        .sessions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .cloned();
    let Some(sender) = sender else {
        return (StatusCode::NOT_FOUND, "unknown session").into_response();
    };
    let Some(response) = state.backend.handle_jsonrpc(&request).await else {
        return StatusCode::ACCEPTED.into_response();
    };
    if sender.send(response).is_err() {
        state
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        return (StatusCode::GONE, "session closed").into_response();
    }
    StatusCode::ACCEPTED.into_response()
}

/// Serve the legacy SSE transport (`GET /sse`, `POST /messages/`).
///
/// The endpoint event names the message URL; JSON-RPC responses are delivered on
/// the SSE stream, matching the MCP SSE transport older clients expect.
pub async fn serve_sse_on_guarded(
    server: HttpServer,
    listener: TcpListener,
    allow: HostAllowlist,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    serve_sse_on_guarded_tls(server, listener, allow, None, shutdown).await
}

/// Serve the legacy SSE transport, optionally behind TLS.
pub async fn serve_sse_on_guarded_tls(
    server: HttpServer,
    listener: TcpListener,
    allow: HostAllowlist,
    tls: Option<TlsConfig>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let acceptor = tls.as_ref().map(TlsConfig::acceptor).transpose()?;
    let addr = listener.local_addr()?;
    let loopback = addr.ip().is_loopback();
    let scheme = if acceptor.is_some() { "https" } else { "http" };
    let auth = server.auth.clone();
    tracing::info!(
        %addr,
        loopback,
        scheme,
        auth = auth.is_some(),
        "mcp sse transport listening"
    );
    if !loopback && auth.is_none() {
        tracing::warn!(
            %addr,
            "mcp sse is bound beyond loopback without authentication; anyone who can \
             reach this address can call every tool"
        );
    }
    let state = Arc::new(SseState {
        backend: Arc::new(server),
        sessions: StdMutex::new(HashMap::new()),
    });
    let mut router = Router::new()
        .route("/sse", get(sse_connect))
        .route("/messages", post(sse_messages))
        .route("/messages/", post(sse_messages))
        .with_state(state);
    let guard = (loopback || !allow.is_empty()).then(|| {
        HostGuard::new(addr.to_string())
            .with_allowed_hosts(allow.hosts)
            .with_allowed_origins(allow.origins)
    });
    if let Some(guard) = guard {
        router = router.layer(middleware::from_fn(move |request: Request, next: Next| {
            let guard = guard.clone();
            async move { enforce_host_guard(guard, request, next).await }
        }));
    }
    if let Some(auth) = auth {
        router = router.layer(middleware::from_fn(move |request: Request, next: Next| {
            let auth = auth.clone();
            async move { enforce_bearer(auth, request, next).await }
        }));
    }
    if let Some(acceptor) = acceptor {
        axum::serve(
            TlsListener {
                inner: listener,
                acceptor,
            },
            router,
        )
        .with_graceful_shutdown(shutdown)
        .await?;
    } else {
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown)
            .await?;
    }
    Ok(())
}

/// Extra `Host`/`Origin` values a reverse proxy needs, beyond the bound address.
#[derive(Clone, Debug, Default)]
pub struct HostAllowlist {
    /// Accepted `Host` header values.
    pub hosts: Vec<String>,
    /// Accepted `Origin` values.
    pub origins: Vec<String>,
}

impl HostAllowlist {
    /// Whether the operator asked for anything beyond the bound address.
    fn is_empty(&self) -> bool {
        self.hosts.is_empty() && self.origins.is_empty()
    }
}

/// Serve the Streamable HTTP transport with an explicit DNS-rebinding guard.
///
/// The guard is always built from the listener's own address, so the accepted `Host`
/// is the one clients actually dialed. `allow` widens it for a reverse proxy. Exposed
/// separately from [`serve_on`] so the tests can drive both the refused and the
/// accepted paths without reaching into private state.
pub async fn serve_on_guarded(
    server: HttpServer,
    listener: TcpListener,
    path: &str,
    allow: HostAllowlist,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    serve_on_guarded_tls(server, listener, path, allow, None, shutdown).await
}

/// Serve the Streamable HTTP transport with an explicit guard and optional TLS.
pub async fn serve_on_guarded_tls(
    server: HttpServer,
    listener: TcpListener,
    path: &str,
    allow: HostAllowlist,
    tls: Option<TlsConfig>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let path = normalize_path(path)?;
    let acceptor = tls.as_ref().map(TlsConfig::acceptor).transpose()?;
    let addr = listener.local_addr()?;
    let loopback = addr.ip().is_loopback();
    let scheme = if acceptor.is_some() { "https" } else { "http" };
    let auth = server.auth.clone();
    tracing::info!(
        %addr,
        path = %path,
        read_only = server.read_only,
        loopback,
        scheme,
        auth = auth.is_some(),
        "mcp streamable http transport listening"
    );
    if !loopback && auth.is_none() {
        // The upstream v0.24.0 breaking change: binding beyond loopback is an explicit
        // opt-in, and the operator should hear about it every time.
        tracing::warn!(
            %addr,
            "mcp http is bound beyond loopback without authentication; anyone who can \
             reach this address can call every tool"
        );
    }
    let config = StreamableHttpServerConfig::default();
    // Cloned before the config is moved into the service; cancelling it terminates
    // the SSE streams the service hands out, which is what lets graceful shutdown
    // finish instead of waiting on an idle client's open stream.
    let cancellation = config.cancellation_token.clone();
    let backend = Arc::new(server);
    let service = StreamableHttpService::new(
        move || -> std::io::Result<HttpSession> { Ok(HttpSession::new(Arc::clone(&backend))) },
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let mut router = Router::new().nest_service(&path, service);
    // Only a loopback bind gets the guard by default: a non-loopback bind is already
    // an explicit decision to expose the endpoint, and an allowlist there would break
    // reverse proxies unless the operator names them.
    let guard = (loopback || !allow.is_empty()).then(|| {
        HostGuard::new(addr.to_string())
            .with_allowed_hosts(allow.hosts)
            .with_allowed_origins(allow.origins)
    });
    if let Some(guard) = guard {
        router = router.layer(middleware::from_fn(move |request: Request, next: Next| {
            let guard = guard.clone();
            async move { enforce_host_guard(guard, request, next).await }
        }));
    }
    if let Some(auth) = auth {
        router = router.layer(middleware::from_fn(move |request: Request, next: Next| {
            let auth = auth.clone();
            async move { enforce_bearer(auth, request, next).await }
        }));
    }
    let shutdown = async move {
        shutdown.await;
        cancellation.cancel();
    };
    if let Some(acceptor) = acceptor {
        axum::serve(
            TlsListener {
                inner: listener,
                acceptor,
            },
            router,
        )
        .with_graceful_shutdown(shutdown)
        .await?;
    } else {
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown)
            .await?;
    }
    Ok(())
}

/// Bind `host:port` and serve until `shutdown` resolves.
pub async fn serve(
    server: HttpServer,
    host: &str,
    port: u16,
    path: &str,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let listener = bind(host, port).await?;
    serve_on(server, listener, path, shutdown).await
}

/// DNS-rebinding guard for the unauthenticated HTTP transports.
///
/// A browser on the machine can resolve an attacker's hostname to `127.0.0.1` and
/// then speak to this server with the browser's own credentials-free `fetch`, calling
/// every MCP tool including the mutating ones. Binding to loopback does not stop that,
/// so a loopback bind additionally requires the request's `Host` to name the bound
/// listener and its `Origin` (when present) to be same-origin with that host. This
/// mirrors upstream's GHSA-4gfv-c2mm-mvj2 fix and FastMCP's `Host`/`Origin` guard.
///
/// A non-loopback bind is an explicit opt-in to network exposure (the container image
/// passes `--host 0.0.0.0`), so the guard is not installed there: the operator already
/// decided the endpoint is reachable, and an allowlist would break reverse proxies.
#[derive(Clone, Debug)]
pub struct HostGuard {
    /// `host:port` the listener is bound to, lowercased.
    bound: String,
    /// Extra `Host` values accepted verbatim, from `--allow-host`.
    allowed_hosts: Vec<String>,
    /// Extra `Origin` values accepted verbatim, from `--allow-origin`.
    allowed_origins: Vec<String>,
}

impl HostGuard {
    /// Build a guard for a listener bound to `bound` (`host:port`).
    pub fn new(bound: impl Into<String>) -> Self {
        Self {
            bound: bound.into().to_ascii_lowercase(),
            allowed_hosts: Vec::new(),
            allowed_origins: Vec::new(),
        }
    }

    /// Accept these additional `Host` header values (a reverse proxy's public name).
    #[must_use]
    pub fn with_allowed_hosts(mut self, hosts: impl IntoIterator<Item = String>) -> Self {
        self.allowed_hosts = hosts
            .into_iter()
            .map(|host| host.trim().to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        self
    }

    /// Accept these additional `Origin` values.
    #[must_use]
    pub fn with_allowed_origins(mut self, origins: impl IntoIterator<Item = String>) -> Self {
        self.allowed_origins = origins
            .into_iter()
            .map(|origin| origin.trim().trim_end_matches('/').to_ascii_lowercase())
            .filter(|origin| !origin.is_empty())
            .collect();
        self
    }

    /// Whether a request may proceed.
    ///
    /// A missing `Host` is accepted: HTTP/1.0 clients and some test harnesses omit it,
    /// and the rebinding attack needs a *present* attacker-controlled `Host`.
    pub fn permits(&self, headers: &HeaderMap) -> bool {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.trim().to_ascii_lowercase());
        if let Some(host) = &host
            && !self.host_matches(host)
        {
            return false;
        }

        // `Origin` is only sent by browsers, so its presence is exactly the case the
        // guard exists for. A non-browser client omits it and stays unaffected.
        match headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
        {
            None => true,
            Some(origin) => self.origin_matches(origin.trim().trim_end_matches('/')),
        }
    }

    fn host_matches(&self, host: &str) -> bool {
        if host == self.bound || self.allowed_hosts.iter().any(|allowed| allowed == host) {
            return true;
        }
        // A port-less `Host` names the default port. Accept it when it names the bound
        // host or an allowed host, because neither is attacker-controlled. A different
        // explicit port is a different listener and stays refused.
        let (host_name, host_port) = split_host_port(host);
        if host_port.is_some() {
            return false;
        }
        let (bound_name, _) = split_host_port(&self.bound);
        if host_name.eq_ignore_ascii_case(bound_name) {
            return true;
        }
        self.allowed_hosts
            .iter()
            .any(|allowed| split_host_port(allowed).0.eq_ignore_ascii_case(host_name))
    }

    fn origin_matches(&self, origin: &str) -> bool {
        if self
            .allowed_origins
            .iter()
            .any(|allowed| allowed == &origin.to_ascii_lowercase())
        {
            return true;
        }
        let Some(rest) = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
        else {
            // `Origin: null` (sandboxed iframe, file://) never comes from this origin.
            return false;
        };
        rest.to_ascii_lowercase() == self.bound
            || self.allowed_hosts.iter().any(|host| host == rest)
    }
}

/// Split `host:port` into its host name and optional port.
///
/// Bracketed IPv6 keeps its colons, so `[::1]:8765` splits into `("::1", Some("8765"))`
/// and `[::1]` into `("::1", None)`. A non-IPv6 value without a port returns `None` for
/// the port rather than guessing.
fn split_host_port(host: &str) -> (&str, Option<&str>) {
    if let Some(rest) = host.strip_prefix('[') {
        if let Some((name, after)) = rest.split_once(']') {
            return (
                name,
                after.strip_prefix(':').filter(|port| !port.is_empty()),
            );
        }
        return (host, None);
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') && !port.is_empty() => (name, Some(port)),
        _ => (host, None),
    }
}

/// Require the configured bearer token before the request reaches the transport.
async fn enforce_bearer(auth: AuthToken, request: Request, next: Next) -> Response {
    if bearer_matches(request.headers(), &auth) {
        return next.run(request).await;
    }
    let mut response =
        (StatusCode::UNAUTHORIZED, "missing or invalid bearer token").into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

/// Whether the headers carry `Authorization: Bearer <expected>`.
fn bearer_matches(headers: &HeaderMap, expected: &AuthToken) -> bool {
    let Some(value) = headers.get(header::AUTHORIZATION) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };
    let Some((scheme, token)) = value.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer")
        && bool::from(token.trim().as_bytes().ct_eq(expected.value.as_bytes()))
}

/// Reject a request the [`HostGuard`] refuses.
///
/// The response body is deliberately terse: a probing page learns only that it was
/// refused, not which value would have been accepted.
async fn enforce_host_guard(guard: HostGuard, request: Request, next: Next) -> Response {
    if guard.permits(request.headers()) {
        return next.run(request).await;
    }
    (
        StatusCode::FORBIDDEN,
        "Forbidden: foreign Host or Origin header (DNS-rebinding protection)",
    )
        .into_response()
}

/// Validate and normalize the mount path.
///
/// `axum` panics when nesting at `/`, so an unusable `--path` is reported as an
/// error here rather than crashing the server on startup. A trailing slash is
/// dropped, which is the one malformation that has an obvious correction.
fn normalize_path(path: &str) -> Result<String> {
    let normalized = path.trim_end_matches('/');
    if normalized.is_empty() || !normalized.starts_with('/') {
        return Err(Error::InvalidArgument {
            message: format!("--path must be an absolute HTTP path such as /mcp (got {path:?})"),
        });
    }
    Ok(normalized.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::permalink::generate_permalink;
    use crate::indexing::{RebuildOptions, rebuild_vault};

    /// A server over the fixture vault, backed by an in-memory index.
    async fn server(read_only: bool, tag: &str) -> (tempfile::TempDir, HttpServer) {
        let dir = tempfile::Builder::new()
            .prefix(&format!("auto-memory-rs-http-{tag}-"))
            .tempdir()
            .expect("scratch dir");
        let vault = dir.path().join("vault");
        copy_dir(&repo_fixtures_vault(), &vault);
        let mut store = Store::open_in_memory().await.expect("store");
        let permalink = generate_permalink("oracle");
        let project_id = store
            .upsert_project("oracle", &permalink, &vault.to_string_lossy())
            .await
            .expect("project");
        rebuild_vault(
            &mut store,
            project_id,
            &vault,
            &RebuildOptions::new(&permalink),
        )
        .await
        .expect("rebuild");
        let external_id = store
            .project_by_permalink(&permalink)
            .await
            .expect("read project")
            .expect("project row")
            .external_id;
        let server = HttpServer::new(
            Arc::new(AsyncMutex::new(store)),
            project_id,
            "oracle",
            external_id,
            permalink,
            &vault,
        )
        .with_read_only(read_only);
        (dir, server)
    }

    fn repo_fixtures_vault() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vault")
    }

    fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).expect("create dir");
        for entry in std::fs::read_dir(from).expect("read dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).expect("copy file");
            }
        }
    }

    #[test]
    fn path_must_be_absolute_and_is_normalized() {
        assert!(normalize_path("/mcp").is_ok());
        assert_eq!(normalize_path("/mcp/").expect("normalized"), "/mcp");
        assert!(normalize_path("").is_err());
        assert!(normalize_path("/").is_err());
        assert!(normalize_path("mcp").is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tools_match_the_stdio_definitions_and_hide_mutating_tools_when_read_only() {
        let (_full_dir, full) = server(false, "tools-full").await;
        let names: Vec<String> = full
            .tools()
            .expect("tools")
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect();
        assert!(names.contains(&"write_note".to_owned()));

        let (_ro_dir, read_only) = server(true, "tools-readonly").await;
        let names: Vec<String> = read_only
            .tools()
            .expect("tools")
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect();
        assert!(!names.contains(&"write_note".to_owned()));
        assert!(names.contains(&"read_note".to_owned()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dispatch_tool_reaches_the_core_and_shapes_an_mcp_result() {
        let (_dir, server) = server(false, "dispatch").await;
        let params = json!({ "name": "read_note", "arguments": { "identifier": "notes/welcome" } });
        let result = server
            .dispatch_tool(&params, None)
            .await
            .expect("tool result");
        assert_eq!(result.is_error, Some(false));
        assert_eq!(result.content.len(), 1);
        assert!(result.structured_content.is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dispatch_tool_refuses_a_mutating_tool_in_read_only_mode() {
        let (_dir, server) = server(true, "dispatch-readonly").await;
        let params = json!({
            "name": "write_note",
            "arguments": { "title": "x", "content": "y" },
        });
        assert!(server.dispatch_tool(&params, None).await.is_err());
    }

    /// A `HeaderMap` carrying the headers a browser would send.
    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                value.parse().expect("header value"),
            );
        }
        map
    }

    #[test]
    fn host_guard_accepts_the_bound_loopback_address() {
        let guard = HostGuard::new("127.0.0.1:8765");
        assert!(guard.permits(&headers(&[("host", "127.0.0.1:8765")])));
        // A browser posting from a page served by the same origin.
        assert!(guard.permits(&headers(&[
            ("host", "127.0.0.1:8765"),
            ("origin", "http://127.0.0.1:8765"),
        ])));
        // No `Host` at all: an HTTP/1.0 client, not the rebinding attack.
        assert!(guard.permits(&HeaderMap::new()));
    }

    #[test]
    fn host_guard_refuses_a_foreign_host() {
        let guard = HostGuard::new("127.0.0.1:8765");
        // The attack: a page on evil.example resolves to 127.0.0.1 and the browser
        // sends its own hostname in `Host`.
        assert!(!guard.permits(&headers(&[("host", "evil.example")])));
        assert!(!guard.permits(&headers(&[("host", "evil.example:8765")])));
    }

    #[test]
    fn host_guard_refuses_a_foreign_origin_even_with_a_matching_host() {
        let guard = HostGuard::new("127.0.0.1:8765");
        assert!(!guard.permits(&headers(&[
            ("host", "127.0.0.1:8765"),
            ("origin", "http://evil.example"),
        ])));
        // A sandboxed iframe's opaque origin never comes from this listener.
        assert!(!guard.permits(&headers(&[("host", "127.0.0.1:8765"), ("origin", "null"),])));
    }

    #[test]
    fn host_guard_allowlist_widens_the_accepted_values() {
        let guard = HostGuard::new("127.0.0.1:8765")
            .with_allowed_hosts(vec!["memory.internal".to_owned()])
            .with_allowed_origins(vec!["https://memory.internal".to_owned()]);
        assert!(guard.permits(&headers(&[
            ("host", "memory.internal"),
            ("origin", "https://memory.internal"),
        ])));
        // The bound address keeps working alongside the allowlist.
        assert!(guard.permits(&headers(&[("host", "127.0.0.1:8765")])));
        assert!(!guard.permits(&headers(&[("host", "other.internal")])));
    }

    #[test]
    fn host_guard_accepts_a_portless_host_for_the_bound_address() {
        // Browsers omit the port on the default port; the host part still names the
        // listener this guard was built from.
        assert!(HostGuard::new("127.0.0.1:80").permits(&headers(&[("host", "127.0.0.1")])));
        assert!(HostGuard::new("[::1]:80").permits(&headers(&[("host", "[::1]")])));
        // A different explicit port is a different listener.
        assert!(!HostGuard::new("127.0.0.1:80").permits(&headers(&[("host", "127.0.0.1:81")])));
    }

    #[test]
    fn host_guard_accepts_a_portless_spelling_of_an_allowed_host() {
        let guard = HostGuard::new("127.0.0.1:8765")
            .with_allowed_hosts(vec!["proxy.example.com:443".to_owned()]);
        assert!(guard.permits(&headers(&[("host", "proxy.example.com")])));
        assert!(!guard.permits(&headers(&[("host", "evil.example.com")])));
    }

    #[test]
    fn client_info_round_trips_into_the_session_identity() {
        let info =
            ClientInfo::from_parts(Some("openai-mcp".to_owned()), None).expect("client info");
        assert_eq!(info.name(), Some("openai-mcp"));
        assert!(ClientInfo::from_parts(Some("  ".to_owned()), None).is_none());
    }
}
