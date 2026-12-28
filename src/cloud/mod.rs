//! Basic Memory Cloud integration: OAuth device login, the cloud HTTP API,
//! workspaces, public shares, snapshots, and the WebDAV / rclone transfer
//! surfaces (`upload`, `push`, `pull`, `sync`).
//!
//! The cloud surface is a client of the hosted service; the local core keeps
//! its own SQLite index as the source of truth. Everything in this module
//! mirrors the reference `basic_memory.cli.commands.cloud` package and the
//! workspace schemas, with field names and API paths unchanged so the two
//! clients interoperate with the same service.

pub mod auth;
pub mod ignore;
pub mod rclone;
pub mod transfer;
pub mod upload;
pub mod webdav;
pub mod webdav_transfer;

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{Config, ProjectEntry, ProjectMode};

pub use auth::{CliAuth, OAuthTokens};

/// Base URL of the cloud API (environment override beats the config value).
pub fn cloud_host(config: &Config) -> String {
    std::env::var("AUTO_MEMORY_CLOUD_HOST")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| config.cloud_host.clone())
}

/// Account-level API key, if one is configured through the environment or file.
pub fn cloud_api_key(config: &Config) -> Option<String> {
    if let Ok(value) = std::env::var("AUTO_MEMORY_CLOUD_API_KEY")
        && !value.is_empty()
    {
        return Some(value);
    }
    config
        .cloud_api_key
        .clone()
        .filter(|value| !value.is_empty())
}

/// Whether cloud credentials exist (an API key or a stored OAuth token file).
pub fn has_cloud_credentials(config: &Config) -> bool {
    if cloud_api_key(config).is_some() {
        return true;
    }
    CliAuth::new(config).load_tokens().is_some()
}

// --- Errors ---------------------------------------------------------------

/// An error returned by the cloud API client.
#[derive(Debug, Clone)]
pub enum CloudApiError {
    /// A generic API/transport failure.
    Api {
        /// Human-readable message.
        message: String,
        /// HTTP status code, when a response was received.
        status_code: Option<u16>,
        /// Parsed JSON error body, when available.
        detail: Option<Value>,
    },
    /// The account has no active subscription for the requested endpoint.
    SubscriptionRequired {
        /// Message from the service.
        message: String,
        /// Where the user can subscribe.
        subscribe_url: String,
    },
}

impl CloudApiError {
    /// The human-readable message.
    pub fn message(&self) -> &str {
        match self {
            Self::Api { message, .. } | Self::SubscriptionRequired { message, .. } => message,
        }
    }

    /// The HTTP status code, if there was one.
    pub fn status_code(&self) -> Option<u16> {
        match self {
            Self::Api { status_code, .. } => *status_code,
            Self::SubscriptionRequired { .. } => Some(403),
        }
    }

    /// Whether this is the subscription-required refusal.
    pub fn is_subscription_required(&self) -> bool {
        matches!(self, Self::SubscriptionRequired { .. })
    }

    /// The subscription URL, when this is a subscription refusal.
    pub fn subscribe_url(&self) -> Option<&str> {
        match self {
            Self::SubscriptionRequired { subscribe_url, .. } => Some(subscribe_url),
            Self::Api { .. } => None,
        }
    }
}

impl std::fmt::Display for CloudApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for CloudApiError {}

/// Result alias for cloud operations.
pub type CloudResult<T> = std::result::Result<T, CloudApiError>;

fn api_error(message: impl Into<String>, status_code: Option<u16>) -> CloudApiError {
    CloudApiError::Api {
        message: message.into(),
        status_code,
        detail: None,
    }
}

// --- Authentication headers -----------------------------------------------

/// Build the cloud auth headers: API key first, OAuth bearer token second.
pub async fn get_authenticated_headers(config: &Config) -> CloudResult<BTreeMap<String, String>> {
    if let Some(api_key) = cloud_api_key(config) {
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_owned(), format!("Bearer {api_key}"));
        return Ok(headers);
    }
    let auth = CliAuth::new(config);
    match auth.get_valid_token().await {
        Some(token) => {
            let mut headers = BTreeMap::new();
            headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
            Ok(headers)
        }
        None => Err(api_error(
            "Not authenticated. Run 'auto-memory cloud api-key save <key>' or 'auto-memory cloud login' first.",
            None,
        )),
    }
}

// --- API requests ---------------------------------------------------------

/// Build a request client with the common timeout settings.
pub fn http_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Send one authenticated request to the cloud API.
///
/// Mirrors the reference `make_api_request`: credentials come from the API key
/// when present and from the OAuth token otherwise, `Accept-Encoding: identity`
/// is sent explicitly, and a 403 with `subscription_required` in either the flat
/// or the FastAPI `detail`-wrapped body becomes [`CloudApiError::SubscriptionRequired`].
pub async fn make_api_request(
    config: &Config,
    method: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    json_data: Option<&Value>,
) -> CloudResult<reqwest::Response> {
    make_api_request_with(
        config,
        method,
        url,
        headers,
        json_data,
        Duration::from_secs(30),
    )
    .await
}

/// [`make_api_request`] with an explicit timeout.
pub async fn make_api_request_with(
    config: &Config,
    method: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    json_data: Option<&Value>,
    timeout: Duration,
) -> CloudResult<reqwest::Response> {
    let mut all_headers = headers.clone();
    let auth_headers = get_authenticated_headers(config).await?;
    for (key, value) in auth_headers {
        all_headers.insert(key, value);
    }
    all_headers
        .entry("Accept-Encoding".to_owned())
        .or_insert_with(|| "identity".to_owned());

    let client = http_client(timeout);
    let method = reqwest::Method::from_bytes(method.to_ascii_uppercase().as_bytes())
        .map_err(|error| api_error(format!("API request failed: {error}"), None))?;
    let mut request = client.request(method, url);
    for (key, value) in &all_headers {
        request = request.header(key, value);
    }
    if let Some(body) = json_data {
        request = request.json(body);
    }
    let response = request
        .send()
        .await
        .map_err(|error| api_error(format!("API request failed: {error}"), None))?;

    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    // Read the error body so subscription-required refusals can be recognized.
    let status_code = status.as_u16();
    let text = response.text().await.unwrap_or_default();
    let error_detail: Option<Value> = serde_json::from_str(&text).ok();

    if status_code == 403
        && let Some(detail) = &error_detail
    {
        let detail_obj = detail.get("detail").unwrap_or(detail);
        if detail_obj.get("error").and_then(Value::as_str) == Some("subscription_required") {
            let message = detail_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Active subscription required")
                .to_owned();
            let subscribe_url = detail_obj
                .get("subscribe_url")
                .and_then(Value::as_str)
                .unwrap_or("https://basicmemory.com/pricing")
                .to_owned();
            return Err(CloudApiError::SubscriptionRequired {
                message,
                subscribe_url,
            });
        }
    }

    Err(CloudApiError::Api {
        message: format!("API request failed: HTTP status client error ({status}) for url ({url})"),
        status_code: Some(status_code),
        detail: error_detail,
    })
}

// --- Schemas --------------------------------------------------------------

/// One cloud project as returned by `/proxy/v2/projects/`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct CloudProject {
    /// Project name.
    pub name: String,
    /// Project path on the cloud (e.g. "app/data/research").
    pub path: String,
}

/// Response from `/proxy/v2/projects/`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CloudProjectList {
    /// The projects in the workspace.
    #[serde(default)]
    pub projects: Vec<CloudProject>,
}

/// A workspace (cloud tenant) the user can access.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct WorkspaceInfo {
    /// Workspace tenant identifier.
    pub tenant_id: String,
    /// Workspace type: `personal` or `organization`.
    pub workspace_type: String,
    /// Stable workspace slug for qualified project routing.
    #[serde(default)]
    pub slug: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Current user's role in the workspace.
    #[serde(default)]
    pub role: String,
    /// Whether this is the default cloud workspace.
    #[serde(default)]
    pub is_default: bool,
    /// Organization id for organization workspaces.
    #[serde(default)]
    pub organization_id: Option<String>,
    /// Whether the workspace has an active subscription.
    #[serde(default)]
    pub has_active_subscription: bool,
}

/// Response from `GET /workspaces/`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorkspaceListResponse {
    /// Available workspaces.
    #[serde(default)]
    pub workspaces: Vec<WorkspaceInfo>,
    /// Number of available workspaces.
    #[serde(default)]
    pub count: usize,
    /// Default workspace tenant id.
    #[serde(default)]
    pub default_workspace_id: Option<String>,
    /// Current workspace tenant id.
    #[serde(default)]
    pub current_workspace_id: Option<String>,
}

/// Response from `/tenant/mount/info`.
#[derive(Debug, Clone, Deserialize)]
pub struct TenantMountInfo {
    /// Tenant identifier.
    pub tenant_id: String,
    /// S3 bucket name for the tenant.
    pub bucket_name: String,
}

/// Response from `/tenant/mount/credentials`.
#[derive(Debug, Clone, Deserialize)]
pub struct MountCredentials {
    /// S3 access key.
    pub access_key: String,
    /// S3 secret key.
    pub secret_key: String,
}

/// Response from creating a cloud project.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CloudProjectCreateResponse {
    /// Status message.
    #[serde(default)]
    pub message: String,
    /// Status of the creation (`success` or `error`).
    #[serde(default)]
    pub status: String,
    /// Whether the created project became the default.
    #[serde(default)]
    pub default: bool,
    /// Previous default project, when any.
    #[serde(default)]
    pub old_project: Option<Value>,
    /// The newly created project.
    #[serde(default)]
    pub new_project: Option<Value>,
}

/// One project entry from `/proxy/v2/projects/` for routing helpers.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CloudProjectItem {
    /// Database id.
    #[serde(default)]
    pub id: i64,
    /// External UUID used by API references.
    #[serde(default, rename = "external_id")]
    pub external_id: String,
    /// Project name.
    #[serde(default)]
    pub name: String,
    /// Project path.
    #[serde(default)]
    pub path: String,
    /// Whether this is the default project.
    #[serde(default)]
    pub is_default: bool,
    /// Optional display name injected by the host layer.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Whether the project is private.
    #[serde(default)]
    pub is_private: bool,
}

impl CloudProjectItem {
    /// Permalink derived from the project name.
    pub fn permalink(&self) -> String {
        crate::domain::permalink::generate_permalink(&self.name)
    }
}

/// Response from `/v2/projects/` (the proxy-wrapped project list).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectList {
    /// Projects.
    #[serde(default)]
    pub projects: Vec<CloudProjectItem>,
    /// Default project name.
    #[serde(default)]
    pub default_project: Option<String>,
}

/// Response from project creation / switch endpoints.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectStatusResponse {
    /// Status message.
    #[serde(default)]
    pub message: String,
    /// Status (`success` or `error`).
    #[serde(default)]
    pub status: String,
    /// Whether this is the default project.
    #[serde(default)]
    pub default: bool,
    /// Previous project.
    #[serde(default)]
    pub old_project: Option<CloudProjectItem>,
    /// New project.
    #[serde(default)]
    pub new_project: Option<CloudProjectItem>,
    /// Background deletion status, when returned.
    #[serde(default)]
    pub deletion_status: Option<String>,
    /// Background note-file deletion status, when returned.
    #[serde(default)]
    pub file_delete_status: Option<String>,
    /// Background deletion job id, when returned.
    #[serde(default)]
    pub job_id: Option<String>,
}

/// Response from resolving a project identifier.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectResolveResponse {
    /// Database id.
    #[serde(default)]
    pub project_id: i64,
    /// External id.
    #[serde(default)]
    pub external_id: String,
    /// Name.
    #[serde(default)]
    pub name: String,
    /// Path.
    #[serde(default)]
    pub path: String,
    /// Default flag.
    #[serde(default)]
    pub is_default: bool,
}

/// Response from `POST /v2/projects/{id}/index`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectIndexResponse {
    /// Background mode message.
    #[serde(default)]
    pub message: Option<String>,
    /// Total files observed.
    #[serde(default)]
    pub total_files: i64,
    /// Files enqueued for indexing.
    #[serde(default)]
    pub enqueued_files: i64,
    /// Batches enqueued.
    #[serde(default)]
    pub enqueued_batches: i64,
    /// Files deleted as orphans.
    #[serde(default)]
    pub deleted_files: i64,
}

/// A snapshot entry from `/api/bucket-snapshots`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BucketSnapshotResponse {
    /// Snapshot id.
    #[serde(default)]
    pub id: String,
    /// Bucket name.
    #[serde(default)]
    pub bucket_name: String,
    /// Snapshot version.
    #[serde(default)]
    pub snapshot_version: String,
    /// Name.
    #[serde(default)]
    pub name: String,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Whether the snapshot is automatic.
    #[serde(default)]
    pub auto: bool,
    /// Creation timestamp.
    #[serde(default)]
    pub created_at: String,
}

/// Response from listing snapshots.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BucketSnapshotListResponse {
    /// Snapshots.
    #[serde(default)]
    pub snapshots: Vec<BucketSnapshotResponse>,
    /// Total count.
    #[serde(default)]
    pub total: usize,
}

/// One file entry from snapshot browsing.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BucketSnapshotFileInfo {
    /// Object key.
    #[serde(default)]
    pub key: String,
    /// Size in bytes.
    #[serde(default)]
    pub size: u64,
    /// Last modified timestamp.
    #[serde(default)]
    pub last_modified: String,
    /// Entity tag.
    #[serde(default)]
    pub etag: Option<String>,
}

/// Response from browsing a snapshot.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BucketSnapshotBrowseResponse {
    /// Files under the prefix.
    #[serde(default)]
    pub files: Vec<BucketSnapshotFileInfo>,
    /// Prefix.
    #[serde(default)]
    pub prefix: String,
    /// Snapshot version.
    #[serde(default)]
    pub snapshot_version: String,
}

/// Response from restoring a snapshot.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BucketSnapshotRestoreResponse {
    /// Restored file keys.
    #[serde(default)]
    pub restored: Vec<String>,
    /// Snapshot version.
    #[serde(default)]
    pub snapshot_version: String,
    /// Snapshot id.
    #[serde(default)]
    pub snapshot_id: String,
}

// --- Workspace matching / formatting --------------------------------------

/// Exact identifier match: tenant id, slug (case-insensitive), or name (case-insensitive).
pub fn workspace_matches_exact_identifier(workspace: &WorkspaceInfo, identifier: &str) -> bool {
    if workspace.tenant_id == identifier {
        return true;
    }
    if workspace.slug.to_lowercase() == identifier.to_lowercase() {
        return true;
    }
    workspace.name.to_lowercase() == identifier.to_lowercase()
}

/// Match a workspace identifier by tenant id, slug, name (case-insensitive), or type.
pub fn workspace_matches_identifier(workspace: &WorkspaceInfo, identifier: &str) -> bool {
    workspace_matches_exact_identifier(workspace, identifier)
        || workspace.workspace_type.to_lowercase() == identifier.to_lowercase()
}

/// Match a human identifier with slug > tenant_id > name precedence.
///
/// Returns `None` when nothing matches or when a tier matches ambiguously.
pub fn match_workspace_identifier(
    workspaces: &[WorkspaceInfo],
    identifier: &str,
) -> Option<WorkspaceInfo> {
    let slug_matches: Vec<&WorkspaceInfo> = workspaces
        .iter()
        .filter(|ws| ws.slug.to_lowercase() == identifier.to_lowercase())
        .collect();
    if !slug_matches.is_empty() {
        return if slug_matches.len() == 1 {
            Some(slug_matches[0].clone())
        } else {
            None
        };
    }
    if let Some(found) = workspaces.iter().find(|ws| ws.tenant_id == identifier) {
        return Some(found.clone());
    }
    let name_matches: Vec<&WorkspaceInfo> = workspaces
        .iter()
        .filter(|ws| ws.name.to_lowercase() == identifier.to_lowercase())
        .collect();
    if name_matches.len() == 1 {
        return Some(name_matches[0].clone());
    }
    None
}

/// Format workspace choices for prompt-style errors.
pub fn format_workspace_choices(workspaces: &[WorkspaceInfo]) -> String {
    workspaces
        .iter()
        .map(|item| {
            format!(
                "- {} (slug={}, type={}, role={}, tenant_id={})",
                item.name, item.slug, item.workspace_type, item.role, item.tenant_id
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Format matching workspaces with copyable unique identifiers first.
pub fn format_workspace_selection_choices(workspaces: &[WorkspaceInfo]) -> String {
    workspaces
        .iter()
        .map(|item| {
            format!(
                "- {} ({}, role={})\n  workspace: {}\n  tenant_id: {}",
                item.name, item.workspace_type, item.role, item.slug, item.tenant_id
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// --- Workspace resolution -------------------------------------------------

/// The workspace resolution chain: explicit → project workspace_id → default.
pub fn resolve_configured_workspace(
    config: &Config,
    project_name: Option<&str>,
    workspace: Option<&str>,
) -> Option<String> {
    if let Some(explicit) = workspace {
        return Some(explicit.to_owned());
    }
    if let Some(name) = project_name
        && let Some(entry) = project_entry(config, name)
        && let Some(id) = &entry.workspace_id
    {
        return Some(id.clone());
    }
    config.default_workspace.clone()
}

/// Look up a project entry by name or by its generated permalink.
pub fn project_entry<'a>(config: &'a Config, project_name: &str) -> Option<&'a ProjectEntry> {
    if let Some(entry) = config.projects.get(project_name) {
        return Some(entry);
    }
    let wanted = crate::domain::permalink::generate_permalink(project_name);
    config
        .projects
        .iter()
        .find(|(name, _)| crate::domain::permalink::generate_permalink(name) == wanted)
        .map(|(_, entry)| entry)
}

/// Set a project's routing mode, creating a minimal entry when needed.
pub fn set_project_mode(config: &mut Config, project_name: &str, mode: ProjectMode) {
    if let Some(entry) = config.projects.get_mut(project_name) {
        entry.mode = mode;
    } else {
        config.projects.insert(
            project_name.to_owned(),
            ProjectEntry {
                mode,
                ..ProjectEntry::default()
            },
        );
    }
}

/// The routing mode for a project: unknown projects default to cloud (local
/// projects are always registered in config).
pub fn get_project_mode(config: &Config, project_name: &str) -> ProjectMode {
    project_entry(config, project_name)
        .map(|entry| entry.mode)
        .unwrap_or(ProjectMode::Cloud)
}

// --- Control-plane & proxy helpers ---------------------------------------

/// Fetch workspaces from `GET {host}/workspaces/`.
pub async fn get_available_workspaces(config: &Config) -> CloudResult<Vec<WorkspaceInfo>> {
    let host = cloud_host(config);
    let url = format!("{}/workspaces/", host.trim_end_matches('/'));
    let response = make_api_request(config, "GET", &url, &BTreeMap::new(), None).await?;
    let list: WorkspaceListResponse = response
        .json()
        .await
        .map_err(|error| api_error(format!("Workspace discovery failed: {error}"), None))?;
    Ok(list.workspaces)
}

/// Base URL for the cloud proxy (`{host}/proxy`).
pub fn proxy_base_url(config: &Config) -> String {
    format!("{}/proxy", cloud_host(config).trim_end_matches('/'))
}

/// Base URL for the cloud control plane (`{host}`).
pub fn control_plane_base_url(config: &Config) -> String {
    cloud_host(config).trim_end_matches('/').to_owned()
}

fn workspace_routing_headers(workspace: Option<&str>) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(workspace) = workspace
        && !workspace.is_empty()
    {
        headers.insert("X-Workspace-ID".to_owned(), workspace.to_owned());
    }
    headers
}

/// Fetch the cloud project list for a workspace.
///
/// The control-plane project API lives under `/proxy/v2/projects/`; this uses
/// the cloud client shape (`GET {host}/proxy/v2/projects/`).
pub async fn fetch_cloud_projects(
    config: &Config,
    project_name: Option<&str>,
    workspace: Option<&str>,
) -> std::result::Result<CloudProjectList, String> {
    let host = proxy_base_url(config);
    let url = format!("{host}/v2/projects/");
    let resolved = resolve_configured_workspace(config, project_name, workspace);
    let headers = workspace_routing_headers(resolved.as_deref());
    let response = make_api_request(config, "GET", &url, &headers, None)
        .await
        .map_err(|error| format!("Failed to fetch cloud projects: {error}"))?;
    let payload: Value = response
        .json()
        .await
        .map_err(|error| format!("Failed to fetch cloud projects: {error}"))?;
    serde_json::from_value(payload)
        .map_err(|error| format!("Failed to fetch cloud projects: {error}"))
}

/// Create a cloud project via `POST {host}/proxy/v2/projects/`.
pub async fn create_cloud_project(
    config: &Config,
    project_name: &str,
    workspace: Option<&str>,
    visibility: &str,
) -> std::result::Result<CloudProjectCreateResponse, String> {
    let host = proxy_base_url(config);
    let url = format!("{host}/v2/projects/");
    let project_path = crate::domain::permalink::generate_permalink(project_name);
    let resolved = resolve_configured_workspace(config, Some(project_name), workspace);
    let headers = workspace_routing_headers(resolved.as_deref());
    let payload = serde_json::json!({
        "name": project_name,
        "path": project_path,
        "set_default": false,
        "visibility": visibility,
    });
    let response = make_api_request(config, "POST", &url, &headers, Some(&payload))
        .await
        .map_err(|error| format!("Failed to create cloud project '{project_name}': {error}"))?;
    response
        .json::<CloudProjectCreateResponse>()
        .await
        .map_err(|error| format!("Failed to create cloud project '{project_name}': {error}"))
}

/// Whether a project exists on the cloud.
pub async fn project_exists(
    config: &Config,
    project_name: &str,
    workspace: Option<&str>,
) -> std::result::Result<bool, String> {
    let projects = fetch_cloud_projects(config, Some(project_name), workspace).await?;
    Ok(projects.projects.iter().any(|p| p.name == project_name))
}

// --- Proxy / control-plane project operations ----------------------------

/// A typed view of a cloud project resolved from the API.
#[derive(Debug, Clone, Deserialize)]
pub struct ResolvedCloudProject {
    /// Project name.
    #[serde(default)]
    pub name: String,
    /// External UUID.
    #[serde(default)]
    pub external_id: String,
    /// Path.
    #[serde(default)]
    pub path: String,
    /// Whether default.
    #[serde(default)]
    pub is_default: bool,
}

/// Resolve a project identifier through `POST {proxy}/v2/projects/resolve`.
pub async fn resolve_cloud_project(
    config: &Config,
    identifier: &str,
    workspace: Option<&str>,
) -> CloudResult<ResolvedCloudProject> {
    let host = proxy_base_url(config);
    let url = format!("{host}/v2/projects/resolve");
    let headers = workspace_routing_headers(workspace);
    let payload = serde_json::json!({"identifier": identifier});
    let response = make_api_request(config, "POST", &url, &headers, Some(&payload)).await?;
    let resolved: ProjectResolveResponse = response
        .json()
        .await
        .map_err(|error| api_error(format!("API request failed: {error}"), None))?;
    Ok(ResolvedCloudProject {
        name: resolved.name,
        external_id: resolved.external_id,
        path: resolved.path,
        is_default: resolved.is_default,
    })
}

/// List cloud projects (proxy-wrapped `/v2/projects/`).
pub async fn list_cloud_projects(
    config: &Config,
    workspace: Option<&str>,
) -> CloudResult<ProjectList> {
    let host = proxy_base_url(config);
    let url = format!("{host}/v2/projects/");
    let headers = workspace_routing_headers(workspace);
    let response = make_api_request(config, "GET", &url, &headers, None).await?;
    response
        .json::<ProjectList>()
        .await
        .map_err(|error| api_error(format!("API request failed: {error}"), None))
}

/// Create a project through the proxy API (`POST /v2/projects/`).
pub async fn create_project_api(
    config: &Config,
    data: &Value,
    workspace: Option<&str>,
) -> CloudResult<ProjectStatusResponse> {
    let host = proxy_base_url(config);
    let url = format!("{host}/v2/projects/");
    let headers = workspace_routing_headers(workspace);
    let response = make_api_request(config, "POST", &url, &headers, Some(data)).await?;
    response
        .json::<ProjectStatusResponse>()
        .await
        .map_err(|error| api_error(format!("API request failed: {error}"), None))
}

/// Delete a cloud project through the proxy API.
pub async fn delete_project_api(
    config: &Config,
    external_id: &str,
    delete_notes: bool,
    workspace: Option<&str>,
) -> CloudResult<ProjectStatusResponse> {
    let host = proxy_base_url(config);
    let mut url = format!("{host}/v2/projects/{external_id}");
    if delete_notes {
        url.push_str("?delete_notes=true");
    }
    let headers = workspace_routing_headers(workspace);
    let response = make_api_request(config, "DELETE", &url, &headers, None).await?;
    response
        .json::<ProjectStatusResponse>()
        .await
        .map_err(|error| api_error(format!("API request failed: {error}"), None))
}

/// Trigger project indexing through the proxy API.
pub async fn index_project_api(
    config: &Config,
    external_id: &str,
    force_full: bool,
    run_in_background: bool,
    workspace: Option<&str>,
) -> CloudResult<ProjectIndexResponse> {
    let host = proxy_base_url(config);
    let mut url = format!("{host}/v2/projects/{external_id}/index");
    let mut params = Vec::new();
    if force_full {
        params.push("force_full=true");
    }
    if !run_in_background {
        params.push("run_in_background=false");
    }
    if !params.is_empty() {
        url.push('?');
        url.push_str(&params.join("&"));
    }
    let headers = workspace_routing_headers(workspace);
    let response = make_api_request(config, "POST", &url, &headers, None).await?;
    response
        .json::<ProjectIndexResponse>()
        .await
        .map_err(|error| api_error(format!("API request failed: {error}"), None))
}

/// Project index status (`GET /v2/projects/{id}/status`) as raw JSON.
pub async fn project_status_api(
    config: &Config,
    external_id: &str,
    workspace: Option<&str>,
) -> CloudResult<Value> {
    let host = proxy_base_url(config);
    let url = format!("{host}/v2/projects/{external_id}/status");
    let headers = workspace_routing_headers(workspace);
    let response = make_api_request(config, "GET", &url, &headers, None).await?;
    response
        .json::<Value>()
        .await
        .map_err(|error| api_error(format!("API request failed: {error}"), None))
}

/// Fetch cloud index freshness for a workspace from the admin endpoint.
pub async fn fetch_cloud_project_index_status(
    config: &Config,
    workspace_id: &str,
) -> CloudResult<Value> {
    let host = control_plane_base_url(config);
    let url = format!("{host}/admin/tenants/{workspace_id}/index-status");
    let response = make_api_request(config, "GET", &url, &BTreeMap::new(), None).await?;
    response
        .json::<Value>()
        .await
        .map_err(|error| api_error(format!("API request failed: {error}"), None))
}

// --- Shared HTTP client ----------------------------------------------------

/// A reqwest client bound to one cloud base URL with default auth/workspace headers.
///
/// Mirrors the reference `httpx.AsyncClient(base_url=..., headers=...)` used by
/// the WebDAV and upload code: `url(path)` joins a path under the base URL, and
/// every request carries the bearer token and optional `X-Workspace-ID`.
#[derive(Clone)]
pub struct CloudClient {
    /// Underlying HTTP client.
    pub client: reqwest::Client,
    /// Base URL without a trailing slash.
    pub base_url: String,
    /// Default headers applied to every request.
    pub headers: BTreeMap<String, String>,
}

impl CloudClient {
    /// Resolve the bearer token and build a client for `base_url`.
    pub async fn new(
        config: &Config,
        base_url: &str,
        workspace: Option<&str>,
    ) -> CloudResult<Self> {
        let mut headers = get_authenticated_headers(config).await?;
        if let Some(workspace) = workspace
            && !workspace.is_empty()
        {
            headers.insert("X-Workspace-ID".to_owned(), workspace.to_owned());
        }
        Ok(Self {
            client: http_client(Duration::from_secs(30)),
            base_url: base_url.trim_end_matches('/').to_owned(),
            headers,
        })
    }

    /// Control-plane client (`{host}` with optional workspace routing).
    pub async fn control_plane(config: &Config, workspace: Option<&str>) -> CloudResult<Self> {
        // Resolve the workspace before building the client when a workspace selector is
        // not already a tenant UUID is the caller's job; callers pass the tenant id.
        Self::new(config, &control_plane_base_url(config), workspace).await
    }

    /// Proxy client (`{host}/proxy` with optional workspace routing).
    pub async fn proxy(config: &Config, workspace: Option<&str>) -> CloudResult<Self> {
        Self::new(config, &proxy_base_url(config), workspace).await
    }

    /// Full URL for a path relative to the base URL.
    pub fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            path.to_owned()
        } else if path.starts_with('/') {
            format!("{}{}", self.base_url, path)
        } else {
            format!("{}/{}", self.base_url, path)
        }
    }

    /// Build a request with the default headers applied.
    pub fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut builder = self.client.request(method, self.url(path));
        for (key, value) in &self.headers {
            builder = builder.header(key, value);
        }
        builder
    }
}

/// Redact URL credentials for display (`scheme://user:pass@host` → `scheme://***@host`).
pub fn redact_url(raw: &str) -> String {
    if let Some(scheme_end) = raw.find("://") {
        let rest = &raw[scheme_end + 3..];
        if let Some(at) = rest.find('@')
            && rest[..at].contains(':')
        {
            return format!("{}://***@{}", &raw[..scheme_end], &rest[at + 1..]);
        }
    }
    raw.to_owned()
}
