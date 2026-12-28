//! The `auto-memory cloud ...` and `auto-memory workspace` CLI surface.
//!
//! Mirrors the reference `basic_memory.cli.commands.cloud` package: OAuth login,
//! API-key management, workspace listing, snapshots / restore, public shares,
//! WebDAV upload, and the rclone/WebDAV push/pull transfers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand, ValueEnum};

use auto_memory::cloud::auth::CliAuth;
use auto_memory::cloud::ignore::get_bmignore_path;
use auto_memory::cloud::rclone::{
    self, SyncProject, configure_rclone_remote, get_bmignore_prune_filter_path,
    get_project_bisync_state, install_rclone, normalize_project_path, project_bisync,
    project_check, project_diff, project_prune, project_prune_preview, project_sync,
    project_transfer, rclone_remote_exists, remote_name_for_workspace, shell_command,
};
use auto_memory::cloud::transfer::{ConflictStrategy, TransferDirection, TransferPlan};
use auto_memory::cloud::upload::upload_path;
use auto_memory::cloud::webdav_transfer::{webdav_project_diff, webdav_project_transfer};
use auto_memory::cloud::{
    BucketSnapshotBrowseResponse, CloudApiError, CloudClient, CloudResult, MountCredentials,
    TenantMountInfo, WorkspaceInfo, cloud_api_key, cloud_host, create_cloud_project,
    get_available_workspaces, has_cloud_credentials, make_api_request, match_workspace_identifier,
    project_entry, project_exists, resolve_configured_workspace,
    workspace_matches_exact_identifier, workspace_matches_identifier,
};
use auto_memory::config::{Config, ProjectEntry, ProjectMode, load_user_config, save_user_config};

const OSS_DISCOUNT_CODE: &str = "BMFOSS";

/// The top-level `auto-memory cloud` command tree.
#[derive(Subcommand)]
pub enum CloudCommand {
    /// Authenticate with WorkOS using the OAuth device authorization flow.
    Login,
    /// Remove stored OAuth tokens and clear the cached workspace.
    Logout,
    /// Check cloud authentication and connection status.
    Status,
    /// Set up cloud sync by installing rclone and configuring credentials.
    Setup(CloudSetupArgs),
    /// Enable or disable CLI cloud promo messages.
    Promo(CloudPromoArgs),
    /// Manage cloud API keys.
    #[command(subcommand)]
    ApiKey(CloudApiKeyCommand),
    /// Manage cloud workspaces.
    #[command(subcommand)]
    Workspace(CloudWorkspaceCommand),
    /// Manage bucket snapshots.
    #[command(subcommand)]
    Snapshot(CloudSnapshotCommand),
    /// Restore a file or folder from a snapshot.
    Restore(CloudRestoreArgs),
    /// Manage public share links for notes.
    #[command(subcommand)]
    Share(CloudShareCommand),
    /// Upload local files or directories to a cloud project via WebDAV.
    Upload(CloudUploadArgs),
    /// Fetch cloud changes into local (cloud -> local), git-pull style.
    Pull(CloudTransferArgs),
    /// Upload local changes to cloud (local -> cloud), additive and Team-safe.
    Push(CloudTransferArgs),
    /// Delete cloud files that match your local .bmignore patterns.
    Prune(CloudPruneArgs),
    /// Verify file integrity between local and cloud (no changes made).
    Check(CloudCheckArgs),
    /// Deprecated one-way mirror: local -> cloud.
    Sync(CloudMirrorArgs),
    /// Deprecated two-way mirror: local <-> cloud.
    Bisync(CloudBisyncArgs),
    /// Clear bisync state for a project.
    BisyncReset(CloudNameArg),
    /// Configure local sync for an existing cloud project.
    SyncSetup(CloudSyncSetupArgs),
}

/// `cloud setup`.
#[derive(Args)]
pub struct CloudSetupArgs {
    /// Set up sync for a specific workspace (slug, name, or tenant_id).
    #[arg(long, value_name = "WORKSPACE")]
    workspace: Option<String>,
    /// Reconfigure an rclone remote that already exists (mints new credentials).
    #[arg(long)]
    force: bool,
}

/// `cloud promo [--on|--off]`.
#[derive(Args)]
pub struct CloudPromoArgs {
    /// Enable cloud promo messages.
    #[arg(long)]
    on: bool,
    /// Disable cloud promo messages.
    #[arg(long)]
    off: bool,
}

/// `cloud api-key ...`.
#[derive(Subcommand)]
pub enum CloudApiKeyCommand {
    /// Save an existing API key (bmc_ prefixed) to local config.
    Save(CloudApiKeySaveArgs),
    /// Create a new API key via the cloud API and save it locally.
    Create(CloudApiKeyCreateArgs),
}

/// `cloud api-key save <key>`.
#[derive(Args)]
pub struct CloudApiKeySaveArgs {
    /// API key (bmc_ prefixed) for cloud access.
    api_key: String,
}

/// `cloud api-key create <name>`.
#[derive(Args)]
pub struct CloudApiKeyCreateArgs {
    /// Human-readable name for the API key.
    name: String,
}

/// `cloud workspace ...`.
#[derive(Subcommand)]
pub enum CloudWorkspaceCommand {
    /// List cloud workspaces available to the current OAuth session.
    List,
    /// Set the default cloud workspace.
    SetDefault(CloudWorkspaceSetDefaultArgs),
}

/// `cloud workspace set-default <identifier>`.
#[derive(Args)]
pub struct CloudWorkspaceSetDefaultArgs {
    /// Workspace name, slug, type, or tenant_id to set as default.
    identifier: String,
}

/// `cloud snapshot ...`.
#[derive(Subcommand)]
pub enum CloudSnapshotCommand {
    /// Create a new bucket snapshot.
    Create(CloudSnapshotCreateArgs),
    /// List bucket snapshots.
    List(CloudSnapshotListArgs),
    /// Delete a bucket snapshot.
    Delete(CloudSnapshotDeleteArgs),
    /// Show details of a specific snapshot.
    Show(CloudSnapshotShowArgs),
    /// Browse contents of a snapshot.
    Browse(CloudSnapshotBrowseArgs),
}

/// `cloud snapshot create <description>`.
#[derive(Args)]
pub struct CloudSnapshotCreateArgs {
    /// Description for the snapshot.
    description: String,
}

/// `cloud snapshot list [--limit N]`.
#[derive(Args)]
pub struct CloudSnapshotListArgs {
    /// Maximum number of snapshots to display.
    #[arg(long, short = 'l', default_value_t = 10, value_name = "N")]
    limit: usize,
}

/// `cloud snapshot delete <id> [--force]`.
#[derive(Args)]
pub struct CloudSnapshotDeleteArgs {
    /// The ID of the snapshot to delete.
    snapshot_id: String,
    /// Skip the confirmation prompt.
    #[arg(long, short = 'f')]
    force: bool,
}

/// `cloud snapshot show <id>`.
#[derive(Args)]
pub struct CloudSnapshotShowArgs {
    /// The ID of the snapshot to show.
    snapshot_id: String,
}

/// `cloud snapshot browse <id> [--prefix P]`.
#[derive(Args)]
pub struct CloudSnapshotBrowseArgs {
    /// The ID of the snapshot to browse.
    snapshot_id: String,
    /// Filter files by path prefix (e.g. 'notes/').
    #[arg(long, short = 'p', value_name = "PREFIX")]
    prefix: Option<String>,
}

/// `cloud restore <path> --snapshot <id>`.
#[derive(Args)]
pub struct CloudRestoreArgs {
    /// Path to restore (file or folder, e.g. 'notes/project.md' or 'research/').
    path: String,
    /// ID of the snapshot to restore from.
    #[arg(long = "snapshot", short = 's', value_name = "ID")]
    snapshot_id: String,
    /// Skip the confirmation prompt.
    #[arg(long, short = 'f')]
    force: bool,
}

/// `cloud share ...`.
#[derive(Subcommand)]
pub enum CloudShareCommand {
    /// Create a public share link for a note.
    Create(CloudShareCreateArgs),
    /// List public share links.
    List(CloudShareListArgs),
    /// Update a share link: enable/disable it or change its expiration.
    Update(CloudShareUpdateArgs),
    /// Revoke (delete) a public share link.
    Revoke(CloudShareRevokeArgs),
}

/// `cloud share create <project> <permalink>`.
#[derive(Args)]
pub struct CloudShareCreateArgs {
    /// Name of the project the note belongs to.
    project: String,
    /// Permalink of the note to share.
    permalink: String,
    /// Optional expiration date/time (ISO 8601, e.g. 2099-12-31).
    #[arg(long, short = 'e', value_name = "DATE")]
    expires_at: Option<String>,
    /// Workspace to route to: a workspace slug, display name, or tenant ID.
    #[arg(long, value_name = "WORKSPACE")]
    workspace: Option<String>,
}

/// `cloud share list [--project P]`.
#[derive(Args)]
pub struct CloudShareListArgs {
    /// Filter shares by project name.
    #[arg(long, short = 'p', value_name = "PROJECT")]
    project: Option<String>,
    /// Workspace to route to: a workspace slug, display name, or tenant ID.
    #[arg(long, value_name = "WORKSPACE")]
    workspace: Option<String>,
}

/// `cloud share update <token>`.
#[derive(Args)]
pub struct CloudShareUpdateArgs {
    /// The token of the share to update.
    token: String,
    /// Enable the share link.
    #[arg(long)]
    enable: bool,
    /// Disable the share link without deleting it.
    #[arg(long)]
    disable: bool,
    /// New expiration date/time (ISO 8601). Use 'none' to clear it.
    #[arg(long, short = 'e', value_name = "DATE")]
    expires_at: Option<String>,
    /// Workspace the share belongs to: a workspace slug, display name, or tenant ID.
    #[arg(long, value_name = "WORKSPACE")]
    workspace: Option<String>,
}

/// `cloud share revoke <token>`.
#[derive(Args)]
pub struct CloudShareRevokeArgs {
    /// The token of the share to revoke.
    token: String,
    /// Skip the confirmation prompt.
    #[arg(long, short = 'f')]
    force: bool,
    /// Workspace the share belongs to: a workspace slug, display name, or tenant ID.
    #[arg(long, value_name = "WORKSPACE")]
    workspace: Option<String>,
}

/// `cloud upload <path> --project <name>`.
#[derive(Args)]
pub struct CloudUploadArgs {
    /// Path to local file or directory to upload.
    path: PathBuf,
    /// Cloud project name (destination).
    #[arg(long, short = 'p', value_name = "PROJECT")]
    project: String,
    /// Create the project if it doesn't exist.
    #[arg(long, short = 'c')]
    create_project: bool,
    /// Index the project after upload (default).
    #[arg(long, overrides_with = "no_index")]
    index: bool,
    /// Skip indexing the project after upload.
    #[arg(long = "no-index", overrides_with = "index")]
    no_index: bool,
    /// Show detailed information about file filtering and upload.
    #[arg(long, short = 'v')]
    verbose: bool,
    /// Skip .gitignore patterns (still respects .bmignore).
    #[arg(long)]
    no_gitignore: bool,
    /// Show what would be uploaded without actually uploading.
    #[arg(long)]
    dry_run: bool,
}

/// `cloud pull|push --name <name>`.
#[derive(Args)]
pub struct CloudTransferArgs {
    /// Project name to transfer.
    #[arg(long = "name", alias = "project", value_name = "NAME")]
    name: String,
    /// Conflict strategy: fail, keep-local, keep-cloud, or keep-both.
    #[arg(long = "on-conflict", value_enum, default_value_t = ConflictStrategyArg::Fail)]
    on_conflict: ConflictStrategyArg,
    /// Workspace (slug, name, or tenant_id) when the project name is ambiguous.
    #[arg(long, value_name = "WORKSPACE")]
    workspace: Option<String>,
    /// Preview changes without transferring.
    #[arg(long)]
    dry_run: bool,
    /// Show detailed output.
    #[arg(long, short = 'v')]
    verbose: bool,
}

/// Channel choices for `--on-conflict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConflictStrategyArg {
    /// Abort and list conflicts.
    Fail,
    /// Keep the local version.
    #[value(name = "keep-local")]
    KeepLocal,
    /// Keep the cloud version.
    #[value(name = "keep-cloud")]
    KeepCloud,
    /// Keep both versions.
    #[value(name = "keep-both")]
    KeepBoth,
}

impl From<ConflictStrategyArg> for ConflictStrategy {
    fn from(value: ConflictStrategyArg) -> Self {
        match value {
            ConflictStrategyArg::Fail => ConflictStrategy::Fail,
            ConflictStrategyArg::KeepLocal => ConflictStrategy::KeepLocal,
            ConflictStrategyArg::KeepCloud => ConflictStrategy::KeepCloud,
            ConflictStrategyArg::KeepBoth => ConflictStrategy::KeepBoth,
        }
    }
}

/// `cloud prune --name <name>`.
#[derive(Args)]
pub struct CloudPruneArgs {
    /// Project name to prune.
    #[arg(long = "name", alias = "project", value_name = "NAME")]
    name: String,
    /// Preview matching files without deleting.
    #[arg(long)]
    dry_run: bool,
    /// Delete without confirmation prompt.
    #[arg(long, short = 'y')]
    yes: bool,
    /// Show detailed output.
    #[arg(long, short = 'v')]
    verbose: bool,
}

/// `cloud check --name <name>`.
#[derive(Args)]
pub struct CloudCheckArgs {
    /// Project name to check.
    #[arg(long = "name", alias = "project", value_name = "NAME")]
    name: String,
    /// Check one direction only (faster).
    #[arg(long)]
    one_way: bool,
}

/// `cloud sync --name <name>` (deprecated).
#[derive(Args)]
pub struct CloudMirrorArgs {
    /// Project name to sync.
    #[arg(long = "name", alias = "project", value_name = "NAME")]
    name: String,
    /// Preview changes without syncing.
    #[arg(long)]
    dry_run: bool,
    /// Show detailed output.
    #[arg(long, short = 'v')]
    verbose: bool,
}

/// `cloud bisync --name <name>` (deprecated).
#[derive(Args)]
pub struct CloudBisyncArgs {
    /// Project name to bisync.
    #[arg(long = "name", alias = "project", value_name = "NAME")]
    name: String,
    /// Preview changes without syncing.
    #[arg(long)]
    dry_run: bool,
    /// Force new baseline.
    #[arg(long)]
    resync: bool,
    /// Show detailed output.
    #[arg(long, short = 'v')]
    verbose: bool,
}

/// A single positional project-name argument.
#[derive(Args)]
pub struct CloudNameArg {
    /// Project name.
    name: String,
}

/// `cloud sync-setup <name> <local_path>`.
#[derive(Args)]
pub struct CloudSyncSetupArgs {
    /// Project name.
    name: String,
    /// Local sync directory.
    local_path: String,
}

/// The top-level `auto-memory workspace` stub.
#[derive(Args)]
pub struct WorkspaceStubArgs {
    /// Ignored; keeps every `workspace ...` form on the stub.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    _args: Vec<String>,
}

// --- Config helpers --------------------------------------------------------

fn load_config_for_write() -> std::result::Result<Config, ExitCode> {
    match load_user_config() {
        auto_memory::config::UserConfig::Loaded { config, .. } => Ok(config),
        auto_memory::config::UserConfig::Absent { .. } => Ok(Config::default()),
        auto_memory::config::UserConfig::Malformed { path, error } => {
            eprintln!(
                "refusing to rewrite {}: {error}\nfix or remove the file, then retry",
                path.display()
            );
            Err(ExitCode::FAILURE)
        }
    }
}

fn load_config() -> Config {
    load_user_config().values().cloned().unwrap_or_default()
}

fn save_config(config: &Config) -> std::result::Result<(), ExitCode> {
    match save_user_config(config) {
        Ok(_) => Ok(()),
        Err(error) => {
            eprintln!("failed to write config: {error}");
            Err(ExitCode::FAILURE)
        }
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::FAILURE
}

fn confirm(prompt: &str) -> bool {
    use std::io::Write as _;
    print!("{prompt} [y/N]: ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn print_subscription_required(error: &CloudApiError) -> ExitCode {
    if let CloudApiError::SubscriptionRequired {
        message,
        subscribe_url,
    } = error
    {
        println!("\nSubscription Required\n");
        println!("{message}\n");
        println!("Subscribe at: {subscribe_url}\n");
    }
    ExitCode::FAILURE
}

fn now_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

fn format_iso_timestamp(value: &str) -> String {
    if value.is_empty() {
        return "-".to_owned();
    }
    match chrono::DateTime::parse_from_rfc3339(value) {
        Ok(parsed) => parsed.format("%Y-%m-%d %H:%M:%S").to_string(),
        Err(_) => value.to_owned(),
    }
}

fn parse_expires_at(value: &str) -> std::result::Result<String, String> {
    // Accept a bare date (`2099-12-31`) or a full ISO timestamp.
    let parsed = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .or_else(|| chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S").ok())
        .or_else(|| chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S").ok());
    match parsed {
        Some(naive) => Ok(naive.format("%Y-%m-%dT%H:%M:%S").to_string()),
        None => Err(format!(
            "Invalid --expires-at value '{value}'. Use ISO format, e.g. 2099-12-31 or 2099-12-31T23:59:00."
        )),
    }
}

/// Return whether `value` parses as a UUID in any standard textual form.
fn is_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok()
}

// --- Login / logout / status ----------------------------------------------

async fn login_command() -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    let mut auth = CliAuth::new(&config);
    if !auth.login().await {
        println!("Login failed");
        return ExitCode::FAILURE;
    }
    println!("Verifying subscription access...");
    match make_api_request(
        &config,
        "GET",
        &format!("{}/proxy/health", host.trim_end_matches('/')),
        &BTreeMap::new(),
        None,
    )
    .await
    {
        Ok(_) => {
            println!("Cloud authentication successful");
            println!("Cloud host ready: {host}");
            ExitCode::SUCCESS
        }
        Err(error) if error.is_subscription_required() => {
            println!("\nSubscription Required\n");
            println!("{}\n", error.message());
            println!("OSS discount code: {OSS_DISCOUNT_CODE} (20% off for 3 months)\n");
            if let Some(url) = error.subscribe_url() {
                println!("Subscribe at: {url}\n");
            }
            println!("Once you have an active subscription, run 'auto-memory cloud login' again.");
            ExitCode::FAILURE
        }
        Err(error) => {
            println!("\nAuthenticated, but couldn't verify cloud access.\n");
            println!("{error}\n");
            println!(
                "Your workspace may still be provisioning. Wait a moment, then check with \
                 'auto-memory cloud status' or retry 'auto-memory cloud login'.\n"
            );
            println!("If this persists, contact support at https://basicmemory.com.");
            ExitCode::FAILURE
        }
    }
}

fn logout_command() -> ExitCode {
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    let auth = CliAuth::new(&config);
    auth.logout();
    if config.default_workspace.is_some() {
        config.default_workspace = None;
        if let Err(code) = save_config(&config) {
            return code;
        }
    }
    println!("API key (if configured) remains available for cloud project routing.");
    ExitCode::SUCCESS
}

async fn status_command() -> ExitCode {
    let config = load_config();
    let auth = CliAuth::new(&config);
    let tokens = auth.load_tokens();
    let host = cloud_host(&config);

    println!("Cloud Status");
    println!("  Host: {host}");
    println!(
        "  API Key: {}",
        if cloud_api_key(&config).is_some() {
            "configured"
        } else {
            "not set"
        }
    );
    let oauth_status = match &tokens {
        Some(tokens) if tokens.is_valid() => "token valid",
        Some(_) => "token expired",
        None => "not logged in",
    };
    println!("  OAuth: {oauth_status}");

    let has_credentials = cloud_api_key(&config).is_some() || tokens.is_some();
    if !has_credentials {
        println!(
            "\nNo cloud credentials found. Run: auto-memory cloud login or \
             auto-memory cloud api-key save <key>"
        );
        return ExitCode::SUCCESS;
    }

    let url = format!("{}/proxy/health", host.trim_end_matches('/'));
    match make_api_request(&config, "GET", &url, &BTreeMap::new(), None).await {
        Ok(_) => {
            println!("\nCloud connected");
        }
        Err(_) => {
            println!("\nCloud not connected");
            println!(
                "Try re-authenticating with 'auto-memory cloud login' or \
                 'auto-memory cloud api-key save'."
            );
        }
    }
    ExitCode::SUCCESS
}

// --- Setup / promo / API keys ---------------------------------------------

async fn resolve_setup_workspace(
    config: &Config,
    identifier: &str,
) -> std::result::Result<WorkspaceInfo, ExitCode> {
    let workspaces = match get_available_workspaces(config).await {
        Ok(workspaces) => workspaces,
        Err(error) => {
            eprintln!("Error: {error}");
            return Err(ExitCode::FAILURE);
        }
    };
    if workspaces.is_empty() {
        eprintln!("No accessible cloud workspaces found for this account");
        return Err(ExitCode::FAILURE);
    }
    let matches: Vec<&WorkspaceInfo> = workspaces
        .iter()
        .filter(|workspace| workspace_matches_exact_identifier(workspace, identifier))
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    if matches.is_empty() {
        eprintln!("No workspace matches '{identifier}'");
        println!("\nAvailable workspaces:");
        println!(
            "{}",
            auto_memory::cloud::format_workspace_choices(&workspaces)
        );
    } else {
        eprintln!("'{identifier}' matches multiple workspaces");
        println!("\nDisambiguate with the workspace slug or tenant_id:");
        let owned: Vec<WorkspaceInfo> = matches.into_iter().cloned().collect();
        println!(
            "{}",
            auto_memory::cloud::format_workspace_selection_choices(&owned)
        );
    }
    Err(ExitCode::FAILURE)
}

async fn get_mount_info(
    config: &Config,
    workspace_id: Option<&str>,
) -> std::result::Result<TenantMountInfo, String> {
    let host = cloud_host(config);
    let url = format!("{}/tenant/mount/info", host.trim_end_matches('/'));
    let mut headers = BTreeMap::new();
    if let Some(workspace_id) = workspace_id
        && !workspace_id.is_empty()
    {
        headers.insert("X-Workspace-ID".to_owned(), workspace_id.to_owned());
    }
    let response = make_api_request(config, "GET", &url, &headers, None)
        .await
        .map_err(|error| format!("Failed to get tenant info: {error}"))?;
    response
        .json::<TenantMountInfo>()
        .await
        .map_err(|error| format!("Failed to get tenant info: {error}"))
}

async fn generate_mount_credentials(
    config: &Config,
    tenant_id: &str,
) -> std::result::Result<MountCredentials, String> {
    let host = cloud_host(config);
    let url = format!("{}/tenant/mount/credentials", host.trim_end_matches('/'));
    let mut headers = BTreeMap::new();
    headers.insert("X-Workspace-ID".to_owned(), tenant_id.to_owned());
    let response = make_api_request(config, "POST", &url, &headers, None)
        .await
        .map_err(|error| format!("Failed to generate credentials: {error}"))?;
    response
        .json::<MountCredentials>()
        .await
        .map_err(|error| format!("Failed to generate credentials: {error}"))
}

async fn setup_command(args: CloudSetupArgs) -> ExitCode {
    println!("Basic Memory Cloud Setup");
    println!("Setting up cloud sync with rclone...\n");
    if let Err(error) = install_rclone() {
        eprintln!("\nSetup failed: {error}");
        return ExitCode::FAILURE;
    }
    let config = load_config();
    let (workspace_id, remote_name): (Option<String>, String) = if let Some(workspace) =
        &args.workspace
    {
        let target = match resolve_setup_workspace(&config, workspace).await {
            Ok(target) => target,
            Err(code) => return code,
        };
        let remote_name = match remote_name_for_workspace(Some(&target.slug), target.is_default) {
            Ok(name) => name,
            Err(error) => {
                eprintln!("\nSetup failed: {error}");
                return ExitCode::FAILURE;
            }
        };
        println!("Workspace: {} ({})", target.name, target.slug);
        (Some(target.tenant_id), remote_name)
    } else {
        let remote_name = remote_name_for_workspace(None, true)
            .unwrap_or_else(|_| "basic-memory-cloud".to_owned());
        (None, remote_name)
    };

    if rclone_remote_exists(&remote_name) && !args.force {
        eprintln!("rclone remote '{remote_name}' is already configured.");
        eprintln!(
            "Re-running setup mints new credentials and overwrites it. Pass --force to reconfigure."
        );
        return ExitCode::FAILURE;
    }

    println!("\nStep 2: Getting tenant information...");
    let tenant_info = match get_mount_info(&config, workspace_id.as_deref()).await {
        Ok(info) => info,
        Err(error) => {
            eprintln!("\nSetup failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!("Found tenant: {}", tenant_info.tenant_id);

    println!("\nStep 3: Generating sync credentials...");
    let creds = match generate_mount_credentials(&config, &tenant_info.tenant_id).await {
        Ok(creds) => creds,
        Err(error) => {
            eprintln!("\nSetup failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!("Generated secure credentials");

    println!("\nStep 4: Configuring rclone remote...");
    configure_rclone_remote(
        &creds.access_key,
        &creds.secret_key,
        "https://fly.storage.tigris.dev",
        "auto",
        &remote_name,
    );

    println!("\nCloud setup completed successfully!");
    println!("\nNext steps:");
    println!("1. Configure sync for a project:");
    println!("   auto-memory cloud sync-setup research ~/Documents/research");
    println!("\n2. Preview a pull (recommended):");
    println!("   auto-memory cloud pull --name research --dry-run");
    println!("\n3. Fetch cloud changes / upload local changes:");
    println!("   auto-memory cloud pull --name research");
    println!("   auto-memory cloud push --name research");
    println!("\nTip: Always use --dry-run first to preview changes before syncing");
    ExitCode::SUCCESS
}

fn promo_command(args: CloudPromoArgs) -> ExitCode {
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    // `--off` disables; `--on` (or no flag) enables.
    let enabled = !(args.off && !args.on);
    config.cloud_promo_opt_out = !enabled;
    if let Err(code) = save_config(&config) {
        return code;
    }
    if enabled {
        println!("Cloud promo messages enabled");
    } else {
        println!("Cloud promo messages disabled");
    }
    ExitCode::SUCCESS
}

fn api_key_save_command(args: CloudApiKeySaveArgs) -> ExitCode {
    if !args.api_key.starts_with("bmc_") {
        eprintln!("Error: API key must start with 'bmc_'");
        return ExitCode::FAILURE;
    }
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    config.cloud_api_key = Some(args.api_key);
    if let Err(code) = save_config(&config) {
        return code;
    }
    println!("API key saved");
    println!("Projects set to cloud mode will use this key for authentication");
    println!("Set a project to cloud mode: auto-memory project set-cloud <name>");
    ExitCode::SUCCESS
}

async fn api_key_create_command(args: CloudApiKeyCreateArgs) -> ExitCode {
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    let host = cloud_host(&config);
    let url = format!("{}/api/keys", host.trim_end_matches('/'));
    println!("Creating API key '{}'...", args.name);
    let payload = serde_json::json!({ "name": args.name });
    let response =
        match make_api_request(&config, "POST", &url, &BTreeMap::new(), Some(&payload)).await {
            Ok(response) => response,
            Err(error) => {
                eprintln!("Error creating API key: {error}");
                return ExitCode::FAILURE;
            }
        };
    let data: serde_json::Value = match response.json().await {
        Ok(data) => data,
        Err(error) => {
            eprintln!("Error creating API key: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Some(api_key) = data.get("key").and_then(|value| value.as_str()) else {
        eprintln!("Error: No key returned from API");
        return ExitCode::FAILURE;
    };
    config.cloud_api_key = Some(api_key.to_owned());
    if let Err(code) = save_config(&config) {
        return code;
    }
    println!("API key '{}' created and saved", args.name);
    println!("Projects set to cloud mode will use this key for authentication");
    println!("Set a project to cloud mode: auto-memory project set-cloud <name>");
    ExitCode::SUCCESS
}

// --- Workspaces ------------------------------------------------------------

async fn workspace_list_command() -> ExitCode {
    let config = load_config();
    let workspaces = match get_available_workspaces(&config).await {
        Ok(workspaces) => workspaces,
        Err(error) => {
            eprintln!("Error: {error}");
            return ExitCode::FAILURE;
        }
    };
    if workspaces.is_empty() {
        println!("No accessible workspaces found.");
        return ExitCode::SUCCESS;
    }
    let default_ws = config.default_workspace.as_deref();
    println!("Available Workspaces");
    println!(
        "{:<16} {:<12} {:<12} {:<10} {:<38} Default",
        "Name", "Slug", "Type", "Role", "Workspace ID"
    );
    for workspace in &workspaces {
        let is_default = default_ws == Some(workspace.tenant_id.as_str());
        println!(
            "{:<16} {:<12} {:<12} {:<10} {:<38} {}",
            workspace.name,
            workspace.slug,
            workspace.workspace_type,
            workspace.role,
            workspace.tenant_id,
            if is_default { "[X]" } else { "" }
        );
    }
    println!("Use the Slug or Workspace ID anywhere a command asks for --workspace.");
    ExitCode::SUCCESS
}

async fn workspace_set_default_command(args: CloudWorkspaceSetDefaultArgs) -> ExitCode {
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    let workspaces = match get_available_workspaces(&config).await {
        Ok(workspaces) => workspaces,
        Err(error) => {
            eprintln!("Error: {error}");
            return ExitCode::FAILURE;
        }
    };
    if workspaces.is_empty() {
        println!("No accessible workspaces found.");
        return ExitCode::FAILURE;
    }
    let matches: Vec<&WorkspaceInfo> = workspaces
        .iter()
        .filter(|workspace| workspace_matches_identifier(workspace, &args.identifier))
        .collect();
    if matches.is_empty() {
        eprintln!("Error: Workspace '{}' not found", args.identifier);
        println!(
            "Available:\n{}",
            auto_memory::cloud::format_workspace_choices(&workspaces)
        );
        return ExitCode::FAILURE;
    }
    if matches.len() > 1 {
        eprintln!(
            "Error: Workspace '{}' matches multiple workspaces.",
            args.identifier
        );
        let owned: Vec<WorkspaceInfo> = matches.into_iter().cloned().collect();
        println!(
            "Choose one of these matching workspaces by slug:\n{}",
            auto_memory::cloud::format_workspace_selection_choices(&owned)
        );
        return ExitCode::FAILURE;
    }
    let selected = matches[0];
    config.default_workspace = Some(selected.tenant_id.clone());
    if let Err(code) = save_config(&config) {
        return code;
    }
    println!(
        "Default workspace set to '{}' ({})",
        selected.name, selected.tenant_id
    );
    ExitCode::SUCCESS
}

// --- Snapshots / restore ---------------------------------------------------

async fn json_body(response: reqwest::Response) -> std::result::Result<serde_json::Value, String> {
    response
        .json::<serde_json::Value>()
        .await
        .map_err(|error| error.to_string())
}

async fn snapshot_create_command(args: CloudSnapshotCreateArgs) -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    println!("Creating snapshot...");
    let payload = serde_json::json!({"description": args.description});
    let response = match make_api_request(
        &config,
        "POST",
        &format!("{}/api/bucket-snapshots", host.trim_end_matches('/')),
        &BTreeMap::new(),
        Some(&payload),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            eprintln!("Failed to create snapshot: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Ok(data) = json_body(response).await else {
        eprintln!("Failed to create snapshot: invalid JSON response");
        return ExitCode::FAILURE;
    };
    println!("Snapshot created successfully");
    println!("  ID: {}", str_field(&data, "id", "unknown"));
    println!(
        "  Version: {}",
        str_field(&data, "snapshot_version", "unknown")
    );
    println!(
        "  Created: {}",
        format_iso_timestamp(&str_field(&data, "created_at", ""))
    );
    println!("  Description: {}", args.description);
    ExitCode::SUCCESS
}

fn str_field(data: &serde_json::Value, key: &str, default: &str) -> String {
    match data.get(key) {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Null) | None => default.to_owned(),
        Some(other) => other.to_string(),
    }
}

async fn snapshot_list_command(args: CloudSnapshotListArgs) -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    println!("Fetching snapshots...");
    let response = match make_api_request(
        &config,
        "GET",
        &format!("{}/api/bucket-snapshots", host.trim_end_matches('/')),
        &BTreeMap::new(),
        None,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            eprintln!("Failed to list snapshots: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Ok(data) = json_body(response).await else {
        eprintln!("Failed to list snapshots: invalid JSON response");
        return ExitCode::FAILURE;
    };
    let snapshots = data
        .get("snapshots")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let total = data
        .get("total")
        .and_then(|value| value.as_u64())
        .map(|value| value as usize)
        .unwrap_or(snapshots.len());
    if snapshots.is_empty() {
        println!("No snapshots found");
        println!("\nCreate a snapshot with: auto-memory cloud snapshot create \"description\"");
        return ExitCode::SUCCESS;
    }
    println!("Bucket Snapshots ({total} total)");
    println!("{:<38} {:<30} {:<6} Created", "ID", "Description", "Auto");
    for snapshot in snapshots.iter().take(args.limit) {
        let id = str_field(snapshot, "id", "unknown");
        let desc = snapshot
            .get("description")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .or_else(|| snapshot.get("name").and_then(|value| value.as_str()))
            .unwrap_or("-");
        let auto = if snapshot
            .get("auto")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            "yes"
        } else {
            "no"
        };
        let created = format_iso_timestamp(&str_field(snapshot, "created_at", ""));
        println!("{:<38} {:<30} {:<6} {}", id, desc, auto, created);
    }
    if total > args.limit {
        println!(
            "\nShowing {} of {total} snapshots. Use --limit to see more.",
            args.limit
        );
    }
    ExitCode::SUCCESS
}

async fn snapshot_delete_command(args: CloudSnapshotDeleteArgs) -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    if !args.force {
        println!("Fetching snapshot details...");
        if let Ok(response) = make_api_request(
            &config,
            "GET",
            &format!(
                "{}/api/bucket-snapshots/{}",
                host.trim_end_matches('/'),
                args.snapshot_id
            ),
            &BTreeMap::new(),
            None,
        )
        .await
            && let Ok(data) = json_body(response).await
        {
            let desc = data
                .get("description")
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
                .or_else(|| data.get("name").and_then(|value| value.as_str()))
                .unwrap_or("unnamed");
            println!("\nSnapshot to delete:");
            println!("  ID: {}", args.snapshot_id);
            println!("  Description: {desc}");
            println!(
                "  Created: {}",
                format_iso_timestamp(&str_field(&data, "created_at", ""))
            );
        }
        if !confirm("\nAre you sure you want to delete this snapshot?") {
            println!("Deletion cancelled");
            return ExitCode::SUCCESS;
        }
    }
    println!("Deleting snapshot...");
    match make_api_request(
        &config,
        "DELETE",
        &format!(
            "{}/api/bucket-snapshots/{}",
            host.trim_end_matches('/'),
            args.snapshot_id
        ),
        &BTreeMap::new(),
        None,
    )
    .await
    {
        Ok(_) => {
            println!("Snapshot {} deleted successfully", args.snapshot_id);
            ExitCode::SUCCESS
        }
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            if error.status_code() == Some(404) {
                eprintln!("Snapshot not found: {}", args.snapshot_id);
            } else {
                eprintln!("Failed to delete snapshot: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

async fn snapshot_show_command(args: CloudSnapshotShowArgs) -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    let response = match make_api_request(
        &config,
        "GET",
        &format!(
            "{}/api/bucket-snapshots/{}",
            host.trim_end_matches('/'),
            args.snapshot_id
        ),
        &BTreeMap::new(),
        None,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            if error.status_code() == Some(404) {
                eprintln!("Snapshot not found: {}", args.snapshot_id);
            } else {
                eprintln!("Failed to get snapshot details: {error}");
            }
            return ExitCode::FAILURE;
        }
    };
    let Ok(data) = json_body(response).await else {
        eprintln!("Failed to get snapshot details: invalid JSON response");
        return ExitCode::FAILURE;
    };
    println!("Snapshot Details");
    println!("  ID: {}", str_field(&data, "id", "unknown"));
    println!("  Bucket: {}", str_field(&data, "bucket_name", "unknown"));
    println!(
        "  Version: {}",
        str_field(&data, "snapshot_version", "unknown")
    );
    println!("  Name: {}", str_field(&data, "name", "-"));
    let description = data
        .get("description")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("-");
    println!("  Description: {description}");
    println!(
        "  Auto: {}",
        if data
            .get("auto")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            "yes"
        } else {
            "no"
        }
    );
    println!(
        "  Created: {}",
        format_iso_timestamp(&str_field(&data, "created_at", ""))
    );
    ExitCode::SUCCESS
}

async fn snapshot_browse_command(args: CloudSnapshotBrowseArgs) -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    let mut url = format!(
        "{}/api/bucket-snapshots/{}/browse",
        host.trim_end_matches('/'),
        args.snapshot_id
    );
    if let Some(prefix) = &args.prefix {
        url.push_str("?prefix=");
        url.push_str(&percent_encode_query(prefix));
    }
    let response = match make_api_request(&config, "GET", &url, &BTreeMap::new(), None).await {
        Ok(response) => response,
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            if error.status_code() == Some(404) {
                eprintln!("Snapshot not found: {}", args.snapshot_id);
            } else {
                eprintln!("Failed to browse snapshot: {error}");
            }
            return ExitCode::FAILURE;
        }
    };
    let browse: BucketSnapshotBrowseResponse = match response.json().await {
        Ok(browse) => browse,
        Err(error) => {
            eprintln!("Failed to browse snapshot: {error}");
            return ExitCode::FAILURE;
        }
    };
    if browse.files.is_empty() {
        if let Some(prefix) = &args.prefix {
            println!("No files found with prefix '{prefix}'");
        } else {
            println!("No files found in snapshot");
        }
        return ExitCode::SUCCESS;
    }
    println!("Snapshot Contents ({} files)", browse.files.len());
    for file in &browse.files {
        println!("  {} ({} KB)", file.key, file.size / 1024);
    }
    println!(
        "\nUse 'auto-memory cloud restore <path> --snapshot {}' to restore files",
        args.snapshot_id
    );
    ExitCode::SUCCESS
}

fn percent_encode_query(value: &str) -> String {
    use url::form_urlencoded;
    form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

async fn restore_command(args: CloudRestoreArgs) -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    let normalized_path = args.path.trim_start_matches('/').to_owned();
    if !args.force {
        println!("Preparing to restore from snapshot {}", args.snapshot_id);
        println!("  Path: {normalized_path}");
        let mut browse_url = format!(
            "{}/api/bucket-snapshots/{}/browse",
            host.trim_end_matches('/'),
            args.snapshot_id
        );
        if !normalized_path.is_empty() {
            browse_url.push_str("?prefix=");
            browse_url.push_str(&percent_encode_query(&normalized_path));
        }
        match make_api_request(&config, "GET", &browse_url, &BTreeMap::new(), None).await {
            Ok(response) => {
                if let Ok(browse) = response.json::<BucketSnapshotBrowseResponse>().await {
                    if browse.files.is_empty() {
                        println!("\nNo files found matching '{normalized_path}' in snapshot");
                        return ExitCode::SUCCESS;
                    }
                    if browse.files.len() <= 10 {
                        println!("\n  Files to restore:");
                        for file in &browse.files {
                            println!("    - {}", file.key);
                        }
                    } else {
                        println!("\n  {} files will be restored", browse.files.len());
                        println!("  First 5 files:");
                        for file in browse.files.iter().take(5) {
                            println!("    - {}", file.key);
                        }
                        println!("    ... and {} more", browse.files.len() - 5);
                    }
                }
            }
            Err(error) => {
                if error.status_code() == Some(404) {
                    eprintln!("Snapshot not found: {}", args.snapshot_id);
                    return ExitCode::FAILURE;
                }
            }
        }
        println!("\nWarning: Restored files will overwrite existing files!");
        if !confirm("\nProceed with restore?") {
            println!("Restore cancelled");
            return ExitCode::SUCCESS;
        }
    }
    println!("Restoring from snapshot {}...", args.snapshot_id);
    let payload = serde_json::json!({ "path": normalized_path });
    let response = match make_api_request(
        &config,
        "POST",
        &format!(
            "{}/api/bucket-snapshots/{}/restore",
            host.trim_end_matches('/'),
            args.snapshot_id
        ),
        &BTreeMap::new(),
        Some(&payload),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            if error.status_code() == Some(404) {
                eprintln!("Snapshot not found: {}", args.snapshot_id);
            } else {
                eprintln!("Failed to restore: {error}");
            }
            return ExitCode::FAILURE;
        }
    };
    let Ok(data) = json_body(response).await else {
        eprintln!("Failed to restore: invalid JSON response");
        return ExitCode::FAILURE;
    };
    let restored: Vec<String> = data
        .get("restored")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let returned_snapshot_id = data
        .get("snapshot_id")
        .and_then(|value| value.as_str())
        .unwrap_or(&args.snapshot_id);
    if restored.is_empty() {
        println!("No files were restored");
        println!("No files matching '{normalized_path}' found in snapshot");
        return ExitCode::SUCCESS;
    }
    println!("Successfully restored {} file(s)", restored.len());
    if restored.len() <= 10 {
        for path in &restored {
            println!("  - {path}");
        }
    } else {
        println!("  First 5 restored files:");
        for path in restored.iter().take(5) {
            println!("  - {path}");
        }
        println!("  ... and {} more", restored.len() - 5);
    }
    println!("\nSnapshot ID: {returned_snapshot_id}");
    ExitCode::SUCCESS
}

// --- Shares ----------------------------------------------------------------

/// Resolve a workspace identifier (slug, name, tenant_id) to its tenant UUID.
async fn resolve_workspace_to_tenant_id(
    config: &Config,
    identifier: &str,
) -> std::result::Result<String, ExitCode> {
    let workspaces = match get_available_workspaces(config).await {
        Ok(workspaces) => workspaces,
        Err(error) => {
            eprintln!("Error: {error}");
            return Err(ExitCode::FAILURE);
        }
    };
    match match_workspace_identifier(&workspaces, identifier) {
        Some(workspace) => Ok(workspace.tenant_id),
        None => {
            // Distinguish an ambiguous match from a missing one.
            let slug_matches = workspaces
                .iter()
                .filter(|ws| ws.slug.eq_ignore_ascii_case(identifier))
                .count();
            let name_matches = workspaces
                .iter()
                .filter(|ws| ws.name.eq_ignore_ascii_case(identifier))
                .count();
            if slug_matches > 1 || name_matches > 1 {
                let matches: Vec<WorkspaceInfo> = workspaces
                    .iter()
                    .filter(|ws| {
                        ws.slug.eq_ignore_ascii_case(identifier)
                            || ws.name.eq_ignore_ascii_case(identifier)
                    })
                    .cloned()
                    .collect();
                let candidates: Vec<String> = matches
                    .iter()
                    .map(|ws| format!("  - {} (tenant_id: {})", ws.slug, ws.tenant_id))
                    .collect();
                println!(
                    "Workspace '{identifier}' is ambiguous; it matches multiple workspaces.\n\
                     Re-run with a unique workspace slug or tenant_id:\n{}",
                    candidates.join("\n")
                );
            } else {
                let available: Vec<String> = workspaces
                    .iter()
                    .map(|ws| format!("  - {}", ws.slug))
                    .collect();
                println!(
                    "Workspace '{identifier}' was not found.\n\
                     Use one of these workspace slugs (or a tenant_id):\n{}",
                    available.join("\n")
                );
            }
            Err(ExitCode::FAILURE)
        }
    }
}

/// Build the routing headers for a cloud API call that accepts `X-Workspace-ID`.
async fn workspace_headers(
    config: &Config,
    project_name: Option<&str>,
    workspace: Option<&str>,
) -> std::result::Result<BTreeMap<String, String>, ExitCode> {
    let Some(resolved) = resolve_configured_workspace(config, project_name, workspace) else {
        return Ok(BTreeMap::new());
    };
    let tenant_id = if is_uuid(&resolved) {
        resolved
    } else {
        resolve_workspace_to_tenant_id(config, &resolved).await?
    };
    let mut headers = BTreeMap::new();
    headers.insert("X-Workspace-ID".to_owned(), tenant_id);
    Ok(headers)
}

fn print_share_details(data: &serde_json::Value) {
    let expires = data.get("expires_at").and_then(|value| value.as_str());
    println!("  Token: {}", str_field(data, "token", "unknown"));
    println!(
        "  URL: {}",
        data.get("share_url")
            .and_then(|value| value.as_str())
            .unwrap_or("-")
    );
    println!(
        "  Project: {}",
        data.get("project_name")
            .and_then(|value| value.as_str())
            .unwrap_or("-")
    );
    println!(
        "  Note: {}",
        data.get("note_permalink")
            .and_then(|value| value.as_str())
            .unwrap_or("-")
    );
    println!(
        "  Enabled: {}",
        if data
            .get("enabled")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            "yes"
        } else {
            "no"
        }
    );
    println!("  Expires: {}", format_iso_timestamp(expires.unwrap_or("")));
    println!(
        "  Views: {}",
        data.get("view_count")
            .and_then(|value| value.as_i64())
            .unwrap_or(0)
    );
    println!(
        "  Created: {}",
        format_iso_timestamp(&str_field(data, "created_at", ""))
    );
}

async fn share_create_command(args: CloudShareCreateArgs) -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    let mut payload = serde_json::json!({
        "project_name": args.project,
        "note_permalink": args.permalink,
    });
    if let Some(expires_at) = &args.expires_at {
        match parse_expires_at(expires_at) {
            Ok(parsed) => payload["expires_at"] = serde_json::Value::String(parsed),
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::FAILURE;
            }
        }
    }
    let headers =
        match workspace_headers(&config, Some(&args.project), args.workspace.as_deref()).await {
            Ok(headers) => headers,
            Err(code) => return code,
        };
    println!("Creating share link...");
    let response = match make_api_request(
        &config,
        "POST",
        &format!("{}/api/shares", host.trim_end_matches('/')),
        &headers,
        Some(&payload),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            if error.status_code() == Some(404) {
                eprintln!(
                    "Note not found: {} (project: {})",
                    args.permalink, args.project
                );
            } else {
                eprintln!("Failed to create share link: {error}");
            }
            return ExitCode::FAILURE;
        }
    };
    let Ok(data) = json_body(response).await else {
        eprintln!("Failed to create share link: invalid JSON response");
        return ExitCode::FAILURE;
    };
    println!("Share link created successfully");
    print_share_details(&data);
    ExitCode::SUCCESS
}

async fn share_list_command(args: CloudShareListArgs) -> ExitCode {
    let config = load_config();
    let host = cloud_host(&config);
    let mut url = format!("{}/api/shares", host.trim_end_matches('/'));
    if let Some(project) = &args.project {
        url.push_str("?project_name=");
        url.push_str(&percent_encode_query(project));
    }
    let headers = match workspace_headers(
        &config,
        args.project.as_deref(),
        args.workspace.as_deref(),
    )
    .await
    {
        Ok(headers) => headers,
        Err(code) => return code,
    };
    println!("Fetching share links...");
    let response = match make_api_request(&config, "GET", &url, &headers, None).await {
        Ok(response) => response,
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            eprintln!("Failed to list share links: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Ok(data) = json_body(response).await else {
        eprintln!("Failed to list share links: invalid JSON response");
        return ExitCode::FAILURE;
    };
    let shares = data
        .get("shares")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let total = data
        .get("total")
        .and_then(|value| value.as_u64())
        .map(|value| value as usize)
        .unwrap_or(shares.len());
    if shares.is_empty() {
        println!("No share links found");
        println!("\nCreate a share with: auto-memory cloud share create <project> <permalink>");
        return ExitCode::SUCCESS;
    }
    println!("Public Shares ({total} total)");
    println!(
        "{:<14} {:<14} {:<18} {:<8} {:<20} {:<6} URL",
        "Token", "Project", "Note", "Enabled", "Expires", "Views"
    );
    for share in &shares {
        let token = str_field(share, "token", "unknown");
        let project = share
            .get("project_name")
            .and_then(|value| value.as_str())
            .unwrap_or("-");
        let note = share
            .get("note_permalink")
            .and_then(|value| value.as_str())
            .unwrap_or("-");
        let enabled = if share
            .get("enabled")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            "yes"
        } else {
            "no"
        };
        let expires = share
            .get("expires_at")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let views = share
            .get("view_count")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let url = share
            .get("share_url")
            .and_then(|value| value.as_str())
            .unwrap_or("-");
        println!(
            "{:<14} {:<14} {:<18} {:<8} {:<20} {:<6} {}",
            token,
            project,
            note,
            enabled,
            format_iso_timestamp(expires),
            views,
            url
        );
    }
    ExitCode::SUCCESS
}

async fn share_update_command(args: CloudShareUpdateArgs) -> ExitCode {
    if args.enable && args.disable {
        eprintln!("Cannot use --enable and --disable together");
        return ExitCode::FAILURE;
    }
    if !args.enable && !args.disable && args.expires_at.is_none() {
        eprintln!("Nothing to update. Pass --enable, --disable, or --expires-at.");
        return ExitCode::FAILURE;
    }
    let mut payload = serde_json::Map::new();
    if args.enable {
        payload.insert("enabled".to_owned(), serde_json::Value::Bool(true));
    }
    if args.disable {
        payload.insert("enabled".to_owned(), serde_json::Value::Bool(false));
    }
    if let Some(expires_at) = &args.expires_at {
        let value = if expires_at.eq_ignore_ascii_case("none") {
            serde_json::Value::Null
        } else {
            match parse_expires_at(expires_at) {
                Ok(parsed) => serde_json::Value::String(parsed),
                Err(message) => {
                    eprintln!("{message}");
                    return ExitCode::FAILURE;
                }
            }
        };
        payload.insert("expires_at".to_owned(), value);
    }
    let config = load_config();
    let host = cloud_host(&config);
    let headers = match workspace_headers(&config, None, args.workspace.as_deref()).await {
        Ok(headers) => headers,
        Err(code) => return code,
    };
    println!("Updating share link...");
    let response = match make_api_request(
        &config,
        "PATCH",
        &format!("{}/api/shares/{}", host.trim_end_matches('/'), args.token),
        &headers,
        Some(&serde_json::Value::Object(payload)),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            if error.status_code() == Some(404) {
                eprintln!("Share not found: {}", args.token);
            } else {
                eprintln!("Failed to update share link: {error}");
            }
            return ExitCode::FAILURE;
        }
    };
    let Ok(data) = json_body(response).await else {
        eprintln!("Failed to update share link: invalid JSON response");
        return ExitCode::FAILURE;
    };
    println!("Share link updated successfully");
    print_share_details(&data);
    ExitCode::SUCCESS
}

async fn share_revoke_command(args: CloudShareRevokeArgs) -> ExitCode {
    if !args.force
        && !confirm(&format!(
            "Are you sure you want to revoke share '{}'?",
            args.token
        ))
    {
        println!("Revocation cancelled");
        return ExitCode::SUCCESS;
    }
    let config = load_config();
    let host = cloud_host(&config);
    let headers = match workspace_headers(&config, None, args.workspace.as_deref()).await {
        Ok(headers) => headers,
        Err(code) => return code,
    };
    println!("Revoking share link...");
    match make_api_request(
        &config,
        "DELETE",
        &format!("{}/api/shares/{}", host.trim_end_matches('/'), args.token),
        &headers,
        None,
    )
    .await
    {
        Ok(_) => {
            println!("Share {} revoked successfully", args.token);
            ExitCode::SUCCESS
        }
        Err(error) => {
            if error.is_subscription_required() {
                return print_subscription_required(&error);
            }
            if error.status_code() == Some(404) {
                eprintln!("Share not found: {}", args.token);
            } else {
                eprintln!("Failed to revoke share link: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

// --- Upload ----------------------------------------------------------------

async fn upload_command(args: CloudUploadArgs) -> ExitCode {
    let config = load_config();
    let workspace = resolve_configured_workspace(&config, Some(&args.project), None);
    let project_already_exists =
        match project_exists(&config, &args.project, workspace.as_deref()).await {
            Ok(exists) => exists,
            Err(error) => {
                eprintln!("Failed to check cloud project '{}': {error}", args.project);
                return ExitCode::FAILURE;
            }
        };
    if !project_already_exists {
        if args.create_project {
            println!("Creating cloud project '{}'...", args.project);
            if let Err(error) =
                create_cloud_project(&config, &args.project, workspace.as_deref(), "workspace")
                    .await
            {
                eprintln!("Failed to create project: {error}");
                return ExitCode::FAILURE;
            }
            println!("Created project '{}'", args.project);
        } else {
            eprintln!("Project '{}' does not exist.", args.project);
            println!(
                "Options:\n  1. Create it first: auto-memory project add {} --cloud\n  \
                 2. Use --create-project flag to create automatically",
                args.project
            );
            return ExitCode::FAILURE;
        }
    }
    if let Some(workspace) = &workspace {
        println!("Using workspace: {workspace}");
    }
    if args.dry_run {
        println!(
            "DRY RUN: Showing what would be uploaded to '{}'",
            args.project
        );
    } else {
        println!(
            "Uploading {} to project '{}'...",
            args.path.display(),
            args.project
        );
    }
    let client = if args.dry_run {
        None
    } else {
        match CloudClient::control_plane(&config, workspace.as_deref()).await {
            Ok(client) => Some(client),
            Err(error) => {
                eprintln!("Upload failed: {error}");
                return ExitCode::FAILURE;
            }
        }
    };
    let success = upload_path(
        &args.path,
        &args.project,
        args.verbose,
        !args.no_gitignore,
        args.dry_run,
        client.as_ref(),
    )
    .await;
    if !success {
        eprintln!("Upload failed");
        return ExitCode::FAILURE;
    }
    if args.dry_run {
        println!("DRY RUN complete - no files were uploaded");
    } else {
        println!("Successfully uploaded to '{}'", args.project);
    }
    let index = args.index || !args.no_index;
    if index && !args.dry_run {
        println!("Indexing project '{}'...", args.project);
        match index_cloud_project(&config, &args.project, workspace.as_deref()).await {
            Ok(index) => {
                if let Some(message) = &index.message {
                    println!("{message}");
                } else {
                    println!(
                        "Indexed {}/{} files (batches: {}, deleted orphans: {})",
                        index.enqueued_files,
                        index.total_files,
                        index.enqueued_batches,
                        index.deleted_files
                    );
                }
            }
            Err(error) => {
                println!("Warning: indexing failed: {error}");
                println!("Files uploaded but may not be indexed yet");
            }
        }
    }
    ExitCode::SUCCESS
}

async fn index_cloud_project(
    config: &Config,
    project_name: &str,
    workspace: Option<&str>,
) -> CloudResult<auto_memory::cloud::ProjectIndexResponse> {
    let resolved =
        auto_memory::cloud::resolve_cloud_project(config, project_name, workspace).await?;
    auto_memory::cloud::index_project_api(config, &resolved.external_id, false, true, workspace)
        .await
}

// --- Workspace/project helpers for transfers -------------------------------

async fn resolve_target_workspace(
    config: &Config,
    name: &str,
    workspace_override: Option<&str>,
) -> std::result::Result<WorkspaceInfo, String> {
    let workspaces = get_available_workspaces(config)
        .await
        .map_err(|error| error.to_string())?;
    if workspaces.is_empty() {
        return Err("No accessible cloud workspaces found for this account".to_owned());
    }
    if let Some(override_id) = workspace_override {
        let matches: Vec<&WorkspaceInfo> = workspaces
            .iter()
            .filter(|item| workspace_matches_exact_identifier(item, override_id))
            .collect();
        if matches.len() == 1 {
            return Ok(matches[0].clone());
        }
        if matches.is_empty() {
            return Err(format!(
                "No accessible workspace matches '{override_id}'.\n{}",
                auto_memory::cloud::format_workspace_choices(&workspaces)
            ));
        }
        let owned: Vec<WorkspaceInfo> = matches.into_iter().cloned().collect();
        return Err(format!(
            "'{override_id}' matches multiple workspaces; use a slug or tenant_id:\n{}",
            auto_memory::cloud::format_workspace_selection_choices(&owned)
        ));
    }
    let entry = project_entry(config, name);
    let workspace_id = entry
        .and_then(|entry| entry.workspace_id.clone())
        .or_else(|| config.default_workspace.clone());
    if let Some(workspace_id) = workspace_id {
        let workspace = workspaces
            .iter()
            .find(|item| item.tenant_id == workspace_id)
            .cloned();
        return match workspace {
            Some(workspace) => Ok(workspace),
            None => Err(format!(
                "Configured workspace '{workspace_id}' for project '{name}' is not accessible"
            )),
        };
    }
    let default_workspaces: Vec<&WorkspaceInfo> =
        workspaces.iter().filter(|item| item.is_default).collect();
    if default_workspaces.len() == 1 {
        return Ok(default_workspaces[0].clone());
    }
    if workspaces.len() == 1 {
        return Ok(workspaces[0].clone());
    }
    Err(format!(
        "Project '{name}' does not have an unambiguous cloud workspace. \
         Set a default workspace with `auto-memory cloud workspace set-default <workspace>` \
         or attach the project with `auto-memory project set-cloud <name> --workspace <workspace>`."
    ))
}

async fn require_personal_workspace(
    config: &Config,
    name: &str,
    unsupported_message: &str,
) -> std::result::Result<WorkspaceInfo, ExitCode> {
    let workspace = match resolve_target_workspace(config, name, None).await {
        Ok(workspace) => workspace,
        Err(error) => {
            eprintln!("Error resolving workspace for project '{name}': {error}");
            return Err(ExitCode::FAILURE);
        }
    };
    if workspace.workspace_type != "personal" {
        eprintln!("{}", unsupported_message.replace("{name}", name));
        return Err(ExitCode::FAILURE);
    }
    Ok(workspace)
}

async fn get_cloud_project(
    config: &Config,
    name: &str,
    workspace_id: Option<&str>,
) -> std::result::Result<Option<auto_memory::cloud::CloudProjectItem>, String> {
    let list = auto_memory::cloud::list_cloud_projects(config, workspace_id)
        .await
        .map_err(|error| error.to_string())?;
    let wanted = auto_memory::domain::permalink::generate_permalink(name);
    Ok(list.projects.into_iter().find(|project| {
        auto_memory::domain::permalink::generate_permalink(&project.name) == wanted
    }))
}

fn require_local_sync_path(config: &Config, name: &str) -> std::result::Result<String, ExitCode> {
    let entry = project_entry(config, name);
    let local_sync_path = entry.and_then(|entry| {
        entry
            .local_sync_path
            .clone()
            .filter(|path| !path.is_empty())
            .or_else(|| (!entry.path.is_empty()).then(|| entry.path.clone()))
    });
    match local_sync_path {
        Some(path) if Path::new(&path).is_absolute() => Ok(path),
        _ => {
            eprintln!("Error: Project '{name}' has no local sync path configured");
            println!(
                "\nConfigure sync with: {}",
                shell_command(&[
                    "auto-memory",
                    "cloud",
                    "sync-setup",
                    name,
                    "~/path/to/local"
                ])
            );
            Err(ExitCode::FAILURE)
        }
    }
}

fn get_sync_project(
    config: &Config,
    name: &str,
    project_data: &auto_memory::cloud::CloudProjectItem,
    remote_name: &str,
) -> std::result::Result<SyncProject, ExitCode> {
    let local_sync_path = require_local_sync_path(config, name)?;
    Ok(SyncProject {
        name: project_data.name.clone(),
        path: normalize_project_path(&project_data.path),
        local_sync_path: Some(local_sync_path),
        remote_name: remote_name.to_owned(),
    })
}

// --- Push / pull -----------------------------------------------------------

const MIRROR_DEPRECATION_NOTICE: &str = "`auto-memory cloud {command}` is deprecated and will be removed in a future release.\nUse `auto-memory cloud pull --name {name}` (fetch) / `auto-memory cloud push --name {name}` (additive upload) instead. They work on Personal and Team workspaces.";
const TEAM_WORKSPACE_BISYNC_UNSUPPORTED: &str = "`auto-memory cloud bisync` is deprecated and does not run on Team workspaces.\nUse `auto-memory cloud pull --name {name}` / `auto-memory cloud push --name {name}` instead.";
const TEAM_WORKSPACE_SYNC_UNSUPPORTED: &str = "`auto-memory cloud sync` is deprecated and does not run on Team workspaces: it mirrors local onto the shared bucket and can delete a teammate's files.\nUse `auto-memory cloud pull --name {name}` (fetch) / `auto-memory cloud push --name {name}` (additive upload) instead.";
const TEAM_WORKSPACE_PRUNE_UNSUPPORTED: &str = "The prune operation deletes files from the shared bucket based on your local .bmignore, which could remove a teammate's files, so it is only supported on Personal workspaces.\nTeam workspaces use the additive `auto-memory cloud push --name {name}` / `auto-memory cloud pull --name {name}` transfers, which never delete.";

const RCLONE_COMPARE_FAILURE: &str = "rclone could not compare {count} file(s)";
const WEBDAV_COMPARE_FAILURE: &str =
    "the cloud reported no comparable checksum or timestamp for {count} file(s)";

fn print_conflict_abort(direction: TransferDirection, plan: &TransferPlan) {
    println!(
        "{} aborted: {} file(s) differ between local and cloud.",
        direction.capitalized(),
        plan.conflicts.len()
    );
    for path in &plan.conflicts {
        println!("  * {path}");
    }
    println!("\nRe-run with one of:");
    println!("  --on-conflict keep-cloud  take the cloud version");
    println!("  --on-conflict keep-local  keep your local version");
    println!("  --on-conflict keep-both   keep both (writes <name>.conflict-<date>)");
}

fn check_plan(
    direction: TransferDirection,
    plan: &TransferPlan,
    on_conflict: ConflictStrategy,
    compare_failure: &str,
) -> std::result::Result<(), ExitCode> {
    if !plan.errors.is_empty() {
        eprintln!(
            "{} aborted: {}",
            direction.capitalized(),
            compare_failure.replace("{count}", &plan.errors.len().to_string())
        );
        for path in &plan.errors {
            eprintln!("  ! {path}");
        }
        return Err(ExitCode::FAILURE);
    }
    if !plan.conflicts.is_empty() && on_conflict == ConflictStrategy::Fail {
        print_conflict_abort(direction, plan);
        return Err(ExitCode::FAILURE);
    }
    Ok(())
}

fn report_transfer_complete(name: &str, direction: TransferDirection, plan: &TransferPlan) {
    println!("{name} {} completed successfully", direction.as_str());
    if !plan.dest_only.is_empty() {
        let kept_on = match direction {
            TransferDirection::Pull => "local",
            TransferDirection::Push => "cloud",
        };
        println!(
            "{} file(s) exist only on {kept_on} and were left untouched (deletions are not propagated).",
            plan.dest_only.len()
        );
    }
}

async fn run_webdav_directional_transfer(
    config: &Config,
    name: &str,
    direction: TransferDirection,
    workspace: &WorkspaceInfo,
    on_conflict: ConflictStrategy,
    dry_run: bool,
    verbose: bool,
) -> ExitCode {
    let project_data = match get_cloud_project(config, name, Some(&workspace.tenant_id)).await {
        Ok(Some(project)) => project,
        Ok(None) => {
            eprintln!("Error: Project '{name}' not found");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let local_root = match require_local_sync_path(config, name) {
        Ok(path) => PathBuf::from(path),
        Err(code) => return code,
    };
    let plan = match webdav_project_diff(
        config,
        &project_data.name,
        &local_root,
        direction,
        &workspace.tenant_id,
    )
    .await
    {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{} error: {error}", direction.capitalized());
            return ExitCode::FAILURE;
        }
    };
    if let Err(code) = check_plan(direction, &plan, on_conflict, WEBDAV_COMPARE_FAILURE) {
        return code;
    }
    let arrow = match direction {
        TransferDirection::Pull => "cloud -> local",
        TransferDirection::Push => "local -> cloud",
    };
    println!("{} {name} ({arrow})...", direction.capitalized());
    if let Err(error) = webdav_project_transfer(
        config,
        &project_data.name,
        &local_root,
        direction,
        &plan,
        &workspace.tenant_id,
        on_conflict,
        &now_stamp(),
        dry_run,
        verbose,
    )
    .await
    {
        eprintln!("{} error: {error}", direction.capitalized());
        return ExitCode::FAILURE;
    }
    report_transfer_complete(name, direction, &plan);
    ExitCode::SUCCESS
}

async fn run_directional_transfer(
    name: &str,
    direction: TransferDirection,
    on_conflict: ConflictStrategy,
    dry_run: bool,
    verbose: bool,
    workspace_override: Option<&str>,
) -> ExitCode {
    let config = load_config();
    if !has_cloud_credentials(&config) {
        eprintln!("Error: cloud credentials are required for this command");
        eprintln!("Run 'auto-memory cloud login' or 'auto-memory cloud api-key save <key>' first");
        return ExitCode::FAILURE;
    }
    let target_workspace = match resolve_target_workspace(&config, name, workspace_override).await {
        Ok(workspace) => workspace,
        Err(error) => {
            eprintln!("Error resolving workspace for project '{name}': {error}");
            return ExitCode::FAILURE;
        }
    };

    if target_workspace.workspace_type != "personal" {
        return run_webdav_directional_transfer(
            &config,
            name,
            direction,
            &target_workspace,
            on_conflict,
            dry_run,
            verbose,
        )
        .await;
    }

    let remote_name = match remote_name_for_workspace(
        Some(&target_workspace.slug),
        target_workspace.is_default,
    ) {
        Ok(name) => name,
        Err(error) => {
            eprintln!("{dir} error: {error}", dir = direction.capitalized());
            return ExitCode::FAILURE;
        }
    };
    if !rclone_remote_exists(&remote_name) {
        eprintln!(
            "Workspace '{}' is not set up for sync.",
            target_workspace.slug
        );
        let mut parts = vec!["auto-memory", "cloud", "setup"];
        if !target_workspace.is_default {
            parts.push("--workspace");
            parts.push(target_workspace.slug.as_str());
        }
        println!("\nRun: {}", shell_command(&parts));
        return ExitCode::FAILURE;
    }
    let tenant_info = match get_mount_info(&config, Some(&target_workspace.tenant_id)).await {
        Ok(info) => info,
        Err(error) => {
            eprintln!("{dir} error: {error}", dir = direction.capitalized());
            return ExitCode::FAILURE;
        }
    };
    let project_data =
        match get_cloud_project(&config, name, Some(&target_workspace.tenant_id)).await {
            Ok(Some(project)) => project,
            Ok(None) => {
                eprintln!("Error: Project '{name}' not found");
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!("{dir} error: {error}", dir = direction.capitalized());
                return ExitCode::FAILURE;
            }
        };
    let sync_project = match get_sync_project(&config, name, &project_data, &remote_name) {
        Ok(project) => project,
        Err(code) => return code,
    };

    let plan = match project_diff(&sync_project, &tenant_info.bucket_name, direction) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{dir} error: {error}", dir = direction.capitalized());
            return ExitCode::FAILURE;
        }
    };
    if let Err(code) = check_plan(direction, &plan, on_conflict, RCLONE_COMPARE_FAILURE) {
        return code;
    }
    let arrow = match direction {
        TransferDirection::Pull => "cloud -> local",
        TransferDirection::Push => "local -> cloud",
    };
    println!("{} {name} ({arrow})...", direction.capitalized());
    let success = match project_transfer(
        &sync_project,
        &tenant_info.bucket_name,
        direction,
        &plan,
        on_conflict,
        &now_stamp(),
        dry_run,
        verbose,
    ) {
        Ok(success) => success,
        Err(error) => {
            eprintln!("{dir} error: {error}", dir = direction.capitalized());
            return ExitCode::FAILURE;
        }
    };
    if !success {
        eprintln!("{name} {} failed", direction.as_str());
        return ExitCode::FAILURE;
    }
    report_transfer_complete(name, direction, &plan);
    ExitCode::SUCCESS
}

// --- Prune / check ---------------------------------------------------------

async fn prune_command(args: CloudPruneArgs) -> ExitCode {
    let config = load_config();
    if !has_cloud_credentials(&config) {
        eprintln!("Error: cloud credentials are required for this command");
        eprintln!("Run 'auto-memory cloud login' or 'auto-memory cloud api-key save <key>' first");
        return ExitCode::FAILURE;
    }
    let target_workspace =
        match require_personal_workspace(&config, &args.name, TEAM_WORKSPACE_PRUNE_UNSUPPORTED)
            .await
        {
            Ok(workspace) => workspace,
            Err(code) => return code,
        };
    let remote_name = match remote_name_for_workspace(
        Some(&target_workspace.slug),
        target_workspace.is_default,
    ) {
        Ok(name) => name,
        Err(error) => {
            eprintln!("Prune error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let tenant_info = match get_mount_info(&config, Some(&target_workspace.tenant_id)).await {
        Ok(info) => info,
        Err(error) => {
            eprintln!("Prune error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let project_data =
        match get_cloud_project(&config, &args.name, Some(&target_workspace.tenant_id)).await {
            Ok(Some(project)) => project,
            Ok(None) => {
                eprintln!("Error: Project '{}' not found", args.name);
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!("Prune error: {error}");
                return ExitCode::FAILURE;
            }
        };
    let sync_project = SyncProject {
        name: project_data.name.clone(),
        path: normalize_project_path(&project_data.path),
        local_sync_path: None,
        remote_name,
    };
    println!(
        "Scanning {} for cloud files matching {}...",
        args.name,
        get_bmignore_path().display()
    );
    let prune_filter_path = match get_bmignore_prune_filter_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Prune error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let _ = prune_filter_path;
    let matches = match project_prune_preview(&sync_project, &tenant_info.bucket_name) {
        Ok(matches) => matches,
        Err(error) => {
            eprintln!("Prune error: {error}");
            return ExitCode::FAILURE;
        }
    };
    if matches.is_empty() {
        println!("No cloud files in {} match .bmignore", args.name);
        return ExitCode::SUCCESS;
    }
    println!("{} cloud file(s) match .bmignore:", matches.len());
    for path in &matches {
        println!("  - {path}");
    }
    if args.dry_run {
        println!("\nDry run: nothing deleted. Re-run without --dry-run to delete.");
        return ExitCode::SUCCESS;
    }
    if !args.yes
        && !confirm(&format!(
            "\nDelete these {} file(s) from cloud?",
            matches.len()
        ))
    {
        println!("Prune cancelled - nothing deleted");
        return ExitCode::SUCCESS;
    }
    match project_prune(
        &sync_project,
        &tenant_info.bucket_name,
        &matches,
        args.verbose,
    ) {
        Ok(true) => {
            println!("Pruned ignored files from {}", args.name);
            ExitCode::SUCCESS
        }
        Ok(false) => {
            eprintln!("{} prune failed", args.name);
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("Prune error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn check_command(args: CloudCheckArgs) -> ExitCode {
    let config = load_config();
    if !has_cloud_credentials(&config) {
        eprintln!("Error: cloud credentials are required for this command");
        eprintln!("Run 'auto-memory cloud login' or 'auto-memory cloud api-key save <key>' first");
        return ExitCode::FAILURE;
    }
    let tenant_info = match get_mount_info(&config, None).await {
        Ok(info) => info,
        Err(error) => {
            eprintln!("Check error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let project_data = match get_cloud_project(&config, &args.name, None).await {
        Ok(Some(project)) => project,
        Ok(None) => {
            eprintln!("Error: Project '{}' not found", args.name);
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Check error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let sync_project = match get_sync_project(
        &config,
        &args.name,
        &project_data,
        rclone::DEFAULT_RCLONE_REMOTE,
    ) {
        Ok(project) => project,
        Err(code) => return code,
    };
    println!("Checking {} integrity...", args.name);
    match project_check(&sync_project, &tenant_info.bucket_name, args.one_way) {
        Ok(true) => println!("{} files match", args.name),
        Ok(false) => println!("!{} has differences", args.name),
        Err(error) => {
            eprintln!("Check error: {error}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

// --- Deprecated mirrors / sync-setup --------------------------------------

fn warn_mirror_deprecated(command: &str, name: &str) {
    let notice = MIRROR_DEPRECATION_NOTICE
        .replace("{command}", command)
        .replace("{name}", &shell_command(&[name]));
    eprintln!("{notice}");
}

async fn sync_command(args: CloudMirrorArgs) -> ExitCode {
    let config = load_config();
    warn_mirror_deprecated("sync", &args.name);
    if !has_cloud_credentials(&config) {
        eprintln!("Error: cloud credentials are required for this command");
        eprintln!("Run 'auto-memory cloud login' or 'auto-memory cloud api-key save <key>' first");
        return ExitCode::FAILURE;
    }
    let target_workspace = match require_personal_workspace(
        &config,
        &args.name,
        TEAM_WORKSPACE_SYNC_UNSUPPORTED,
    )
    .await
    {
        Ok(workspace) => workspace,
        Err(code) => return code,
    };
    let remote_name = match remote_name_for_workspace(
        Some(&target_workspace.slug),
        target_workspace.is_default,
    ) {
        Ok(name) => name,
        Err(error) => {
            eprintln!("Sync error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let tenant_info = match get_mount_info(&config, Some(&target_workspace.tenant_id)).await {
        Ok(info) => info,
        Err(error) => {
            eprintln!("Sync error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let project_data =
        match get_cloud_project(&config, &args.name, Some(&target_workspace.tenant_id)).await {
            Ok(Some(project)) => project,
            Ok(None) => {
                eprintln!("Error: Project '{}' not found", args.name);
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!("Sync error: {error}");
                return ExitCode::FAILURE;
            }
        };
    let sync_project = match get_sync_project(&config, &args.name, &project_data, &remote_name) {
        Ok(project) => project,
        Err(code) => return code,
    };
    println!("Syncing {} (local -> cloud)...", args.name);
    match project_sync(
        &sync_project,
        &tenant_info.bucket_name,
        args.dry_run,
        args.verbose,
    ) {
        Ok(true) => {
            println!("{} synced successfully", args.name);
            ExitCode::SUCCESS
        }
        Ok(false) => {
            eprintln!("{} sync failed", args.name);
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("Sync error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn bisync_command(args: CloudBisyncArgs) -> ExitCode {
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    warn_mirror_deprecated("bisync", &args.name);
    if !has_cloud_credentials(&config) {
        eprintln!("Error: cloud credentials are required for this command");
        eprintln!("Run 'auto-memory cloud login' or 'auto-memory cloud api-key save <key>' first");
        return ExitCode::FAILURE;
    }
    let _target_workspace =
        match require_personal_workspace(&config, &args.name, TEAM_WORKSPACE_BISYNC_UNSUPPORTED)
            .await
        {
            Ok(workspace) => workspace,
            Err(code) => return code,
        };
    let tenant_info = match get_mount_info(&config, None).await {
        Ok(info) => info,
        Err(error) => {
            eprintln!("Bisync error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let project_data = match get_cloud_project(&config, &args.name, None).await {
        Ok(Some(project)) => project,
        Ok(None) => {
            eprintln!("Error: Project '{}' not found", args.name);
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Bisync error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let sync_project = match get_sync_project(
        &config,
        &args.name,
        &project_data,
        rclone::DEFAULT_RCLONE_REMOTE,
    ) {
        Ok(project) => project,
        Err(code) => return code,
    };
    println!("Bisync {} (local <-> cloud)...", args.name);
    match project_bisync(
        &sync_project,
        &tenant_info.bucket_name,
        args.dry_run,
        args.resync,
        args.verbose,
    ) {
        Ok(true) => {
            println!("{} bisync completed successfully", args.name);
            if let Some(entry) = config.projects.get_mut(&args.name) {
                entry.last_sync = Some(chrono::Local::now().to_rfc3339());
                entry.bisync_initialized = true;
            }
            if let Err(code) = save_config(&config) {
                return code;
            }
            ExitCode::SUCCESS
        }
        Ok(false) => {
            eprintln!("{} bisync failed", args.name);
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("Bisync error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn bisync_reset_command(args: CloudNameArg) -> ExitCode {
    let config = load_config();
    warn_mirror_deprecated("bisync-reset", &args.name);
    if has_cloud_credentials(&config)
        && require_personal_workspace(&config, &args.name, TEAM_WORKSPACE_BISYNC_UNSUPPORTED)
            .await
            .is_err()
    {
        return ExitCode::FAILURE;
    }
    let state_path = get_project_bisync_state(&args.name);
    if !state_path.exists() {
        println!("No bisync state found for project '{}'", args.name);
        return ExitCode::SUCCESS;
    }
    match std::fs::remove_dir_all(&state_path) {
        Ok(()) => {
            println!("Cleared bisync state for project '{}'", args.name);
            println!("\nNext steps:");
            println!(
                "  1. Preview: {}",
                shell_command(&[
                    "auto-memory",
                    "cloud",
                    "bisync",
                    "--name",
                    &args.name,
                    "--resync",
                    "--dry-run"
                ])
            );
            println!(
                "  2. Sync: {}",
                shell_command(&[
                    "auto-memory",
                    "cloud",
                    "bisync",
                    "--name",
                    &args.name,
                    "--resync"
                ])
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Error clearing bisync state: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn sync_setup_command(args: CloudSyncSetupArgs) -> ExitCode {
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    if !has_cloud_credentials(&config) {
        eprintln!("Error: cloud credentials are required for this command");
        eprintln!("Run 'auto-memory cloud login' or 'auto-memory cloud api-key save <key>' first");
        return ExitCode::FAILURE;
    }
    match get_cloud_project(&config, &args.name, None).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            eprintln!(
                "Error configuring sync: Project '{}' not found on cloud",
                args.name
            );
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Error configuring sync: {error}");
            return ExitCode::FAILURE;
        }
    }
    let expanded = expand_tilde(&args.local_path);
    let resolved = match std::path::absolute(&expanded) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Error configuring sync: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = std::fs::create_dir_all(&resolved) {
        eprintln!("Error configuring sync: {error}");
        return ExitCode::FAILURE;
    }
    let posix = path_to_posix(&resolved);
    if let Some(entry) = config.projects.get_mut(&args.name) {
        entry.path = posix.clone();
        entry.local_sync_path = Some(posix.clone());
        entry.bisync_initialized = false;
        entry.last_sync = None;
    } else {
        config.projects.insert(
            args.name.clone(),
            ProjectEntry {
                path: posix.clone(),
                local_sync_path: Some(posix.clone()),
                ..ProjectEntry::default()
            },
        );
    }
    if let Err(code) = save_config(&config) {
        return code;
    }
    // Register the project in the local DB so the local MCP server can use it.
    // Failure is ignored: the project may already exist locally.
    if let Some((index, _)) = crate::cli_index(None)
        && let Ok(store) = auto_memory::storage::Store::open(&index).await
    {
        let permalink = auto_memory::domain::permalink::generate_permalink(&args.name);
        let _ = store.upsert_project(&args.name, &permalink, &posix).await;
    }
    println!("Sync configured for project '{}'", args.name);
    println!("\nLocal sync path: {}", resolved.display());
    println!("\nNext steps:");
    println!(
        "  1. Preview a pull: {}",
        shell_command(&[
            "auto-memory",
            "cloud",
            "pull",
            "--name",
            &args.name,
            "--dry-run"
        ])
    );
    println!(
        "  2. Fetch from cloud: {}",
        shell_command(&["auto-memory", "cloud", "pull", "--name", &args.name])
    );
    println!(
        "  3. Upload local changes: {}",
        shell_command(&["auto-memory", "cloud", "push", "--name", &args.name])
    );
    ExitCode::SUCCESS
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if path == "~"
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home);
    }
    PathBuf::from(path)
}

fn path_to_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

// --- Project set-cloud / set-local ----------------------------------------

/// `project set-cloud <name> [--workspace W]`.
pub async fn project_set_cloud(name: &str, workspace: Option<&str>) -> ExitCode {
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    if !config.projects.contains_key(name) {
        eprintln!("Error: Project '{name}' not found in config");
        return ExitCode::FAILURE;
    }
    let has_api_key = cloud_api_key(&config).is_some();
    let has_oauth = !has_api_key && CliAuth::new(&config).load_tokens().is_some();
    if !has_api_key && !has_oauth {
        eprintln!("Error: No cloud credentials found");
        eprintln!("Run 'auto-memory cloud api-key save <key>' or 'auto-memory cloud login' first");
        return ExitCode::FAILURE;
    }
    let resolved_workspace_id = match resolve_workspace_id_for_project(&config, workspace).await {
        Ok(id) => id,
        Err(code) => return code,
    };
    let previous_path = config.projects[name].path.clone();
    let detached = detach_local_project_row(name).await;
    if let Some(entry) = config.projects.get_mut(name) {
        entry.mode = ProjectMode::Cloud;
        if let Some(id) = resolved_workspace_id.clone() {
            entry.workspace_id = Some(id);
        }
        entry.path.clear();
        entry.local_sync_path = None;
        entry.bisync_initialized = false;
        entry.last_sync = None;
    }
    if let Err(code) = save_config(&config) {
        return code;
    }
    println!("Project '{name}' set to cloud mode");
    if let Some(id) = resolved_workspace_id {
        println!("Workspace: {id}");
    }
    if detached && !previous_path.is_empty() {
        println!("Local index entry removed. Files at {previous_path} are preserved on disk.");
    }
    println!("MCP tools and CLI commands for this project will route through cloud");
    ExitCode::SUCCESS
}

async fn resolve_workspace_id_for_project(
    config: &Config,
    workspace: Option<&str>,
) -> std::result::Result<Option<String>, ExitCode> {
    if let Some(workspace) = workspace {
        let workspaces = match get_available_workspaces(config).await {
            Ok(workspaces) => workspaces,
            Err(error) => {
                eprintln!("Error: {error}");
                return Err(ExitCode::FAILURE);
            }
        };
        let matches: Vec<&WorkspaceInfo> = workspaces
            .iter()
            .filter(|ws| workspace_matches_identifier(ws, workspace))
            .collect();
        if matches.is_empty() {
            eprintln!("Error: Workspace '{workspace}' not found");
            if !workspaces.is_empty() {
                println!(
                    "Available:\n{}",
                    auto_memory::cloud::format_workspace_choices(&workspaces)
                );
            }
            return Err(ExitCode::FAILURE);
        }
        if matches.len() > 1 {
            eprintln!("Error: Workspace '{workspace}' matches multiple workspaces.");
            let owned: Vec<WorkspaceInfo> = matches.into_iter().cloned().collect();
            println!(
                "Choose one of these matching workspaces by slug:\n{}",
                auto_memory::cloud::format_workspace_selection_choices(&owned)
            );
            return Err(ExitCode::FAILURE);
        }
        return Ok(Some(matches[0].tenant_id.clone()));
    }
    if let Some(default) = &config.default_workspace {
        return Ok(Some(default.clone()));
    }
    if let Ok(workspaces) = get_available_workspaces(config).await
        && workspaces.len() == 1
    {
        return Ok(Some(workspaces[0].tenant_id.clone()));
    }
    Ok(None)
}

async fn detach_local_project_row(name: &str) -> bool {
    let Some((index, _)) = crate::cli_index(None) else {
        return false;
    };
    let Ok(mut store) = auto_memory::storage::Store::open(&index).await else {
        return false;
    };
    let permalink = auto_memory::domain::permalink::generate_permalink(name);
    matches!(store.delete_project(&permalink).await, Ok(true))
}

/// `project set-local <name> [--local-path P]`.
pub async fn project_set_local(name: &str, local_path: Option<&str>) -> ExitCode {
    let Ok(mut config) = load_config_for_write() else {
        return ExitCode::FAILURE;
    };
    let Some(entry) = config.projects.get(name) else {
        eprintln!("Error: Project '{name}' not found in config");
        return ExitCode::FAILURE;
    };
    let candidate = local_path
        .map(str::to_owned)
        .filter(|value| !value.is_empty())
        .or_else(|| (!entry.path.is_empty()).then(|| entry.path.clone()));
    let Some(candidate) = candidate else {
        eprintln!(
            "Error: --local-path is required for '{name}' (no previous local path is recorded)"
        );
        return ExitCode::FAILURE;
    };
    let expanded = expand_tilde(&candidate);
    let resolved = match std::path::absolute(&expanded) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Error configuring local mode: {error}");
            return ExitCode::FAILURE;
        }
    };
    let posix = path_to_posix(&resolved);
    attach_local_project_row(name, &posix).await;
    if let Some(entry) = config.projects.get_mut(name) {
        entry.mode = ProjectMode::Local;
        entry.workspace_id = None;
        entry.path = posix.clone();
    }
    if let Err(code) = save_config(&config) {
        return code;
    }
    println!("Project '{name}' set to local mode");
    println!("Path: {posix}");
    println!("MCP tools and CLI commands for this project will use local transport");
    ExitCode::SUCCESS
}

async fn attach_local_project_row(name: &str, path: &str) {
    let Some((index, _)) = crate::cli_index(None) else {
        return;
    };
    let Ok(store) = auto_memory::storage::Store::open(&index).await else {
        return;
    };
    let permalink = auto_memory::domain::permalink::generate_permalink(name);
    let _ = store.upsert_project(name, &permalink, path).await;
}

// --- Top-level dispatch ----------------------------------------------------

/// Dispatch one `cloud` subcommand.
pub async fn cloud_command(command: CloudCommand) -> ExitCode {
    match command {
        CloudCommand::Login => login_command().await,
        CloudCommand::Logout => logout_command(),
        CloudCommand::Status => status_command().await,
        CloudCommand::Setup(args) => setup_command(args).await,
        CloudCommand::Promo(args) => promo_command(args),
        CloudCommand::ApiKey(CloudApiKeyCommand::Save(args)) => api_key_save_command(args),
        CloudCommand::ApiKey(CloudApiKeyCommand::Create(args)) => {
            api_key_create_command(args).await
        }
        CloudCommand::Workspace(CloudWorkspaceCommand::List) => workspace_list_command().await,
        CloudCommand::Workspace(CloudWorkspaceCommand::SetDefault(args)) => {
            workspace_set_default_command(args).await
        }
        CloudCommand::Snapshot(CloudSnapshotCommand::Create(args)) => {
            snapshot_create_command(args).await
        }
        CloudCommand::Snapshot(CloudSnapshotCommand::List(args)) => {
            snapshot_list_command(args).await
        }
        CloudCommand::Snapshot(CloudSnapshotCommand::Delete(args)) => {
            snapshot_delete_command(args).await
        }
        CloudCommand::Snapshot(CloudSnapshotCommand::Show(args)) => {
            snapshot_show_command(args).await
        }
        CloudCommand::Snapshot(CloudSnapshotCommand::Browse(args)) => {
            snapshot_browse_command(args).await
        }
        CloudCommand::Restore(args) => restore_command(args).await,
        CloudCommand::Share(CloudShareCommand::Create(args)) => share_create_command(args).await,
        CloudCommand::Share(CloudShareCommand::List(args)) => share_list_command(args).await,
        CloudCommand::Share(CloudShareCommand::Update(args)) => share_update_command(args).await,
        CloudCommand::Share(CloudShareCommand::Revoke(args)) => share_revoke_command(args).await,
        CloudCommand::Upload(args) => upload_command(args).await,
        CloudCommand::Pull(args) => {
            let on_conflict = ConflictStrategy::from(args.on_conflict);
            run_directional_transfer(
                &args.name,
                TransferDirection::Pull,
                on_conflict,
                args.dry_run,
                args.verbose,
                args.workspace.as_deref(),
            )
            .await
        }
        CloudCommand::Push(args) => {
            let on_conflict = ConflictStrategy::from(args.on_conflict);
            run_directional_transfer(
                &args.name,
                TransferDirection::Push,
                on_conflict,
                args.dry_run,
                args.verbose,
                args.workspace.as_deref(),
            )
            .await
        }
        CloudCommand::Prune(args) => prune_command(args).await,
        CloudCommand::Check(args) => check_command(args).await,
        CloudCommand::Sync(args) => sync_command(args).await,
        CloudCommand::Bisync(args) => bisync_command(args).await,
        CloudCommand::BisyncReset(args) => bisync_reset_command(args).await,
        CloudCommand::SyncSetup(args) => sync_setup_command(args).await,
    }
}

/// The top-level `auto-memory workspace ...` redirect stub.
pub fn workspace_stub(args: &WorkspaceStubArgs) -> ExitCode {
    let _ = args;
    eprintln!(
        "'auto-memory workspace' is not a command. Workspace verbs live under 'auto-memory cloud workspace':"
    );
    eprintln!("  auto-memory cloud workspace list");
    eprintln!("  auto-memory cloud workspace set-default <name>");
    ExitCode::FAILURE
}

/// `auto-memory tool list-workspaces`: cloud workspaces as JSON.
pub async fn tool_list_workspaces() -> ExitCode {
    let config = load_config();
    match get_available_workspaces(&config).await {
        Ok(workspaces) => {
            let workspaces = if workspaces.is_empty() {
                vec![WorkspaceInfo {
                    tenant_id: "personal".to_owned(),
                    workspace_type: "personal".to_owned(),
                    slug: "personal".to_owned(),
                    name: "Personal".to_owned(),
                    role: "owner".to_owned(),
                    is_default: true,
                    organization_id: None,
                    has_active_subscription: true,
                }]
            } else {
                workspaces
            };
            let default_workspace_id = workspaces
                .iter()
                .find(|workspace| workspace.is_default)
                .map(|workspace| workspace.tenant_id.clone());
            let payload = serde_json::json!({
                "workspaces": workspaces,
                "count": workspaces.len(),
                "default_workspace_id": default_workspace_id,
                "current_workspace_id": serde_json::Value::Null,
            });
            match serde_json::to_string_pretty(&payload) {
                Ok(text) => {
                    println!("{text}");
                    ExitCode::SUCCESS
                }
                Err(error) => fail(&format!("failed to serialize output: {error}")),
            }
        }
        Err(error) => {
            eprintln!("Error during list_workspaces: {error}");
            ExitCode::FAILURE
        }
    }
}
