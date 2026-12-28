//! rclone-based cloud sync: config, filter generation, the installer, and
//! the project-scoped sync/check/copy/prune/bisync primitives.
//!
//! Mirrors `basic_memory.cli.commands.cloud.rclone_config`,
//! `rclone_commands`, `rclone_installer`, and the rclone-filter helpers from
//! `bisync_commands`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::cloud::auth::data_dir;
use crate::cloud::ignore::{create_default_bmignore, get_bmignore_path};
use crate::cloud::transfer::{
    ConflictStrategy, TransferDirection, TransferPlan, conflict_copy_name, strategy_overwrites_dest,
};

/// The default rclone remote name for the default tenant.
pub const DEFAULT_RCLONE_REMOTE: &str = "basic-memory-cloud";
/// Minimum rclone version supporting `--create-empty-src-dirs`.
pub const MIN_RCLONE_VERSION_EMPTY_DIRS: (u32, u32, u32) = (1, 64, 0);
/// Tigris edge-caching consistency headers.
pub const TIGRIS_CONSISTENCY_HEADERS: [&str; 2] = ["--header", "X-Tigris-Consistent: true"];

/// An error from an rclone/bisync operation.
#[derive(Debug, Clone)]
pub struct RcloneError(pub String);

impl std::fmt::Display for RcloneError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for RcloneError {}

fn bisync_error(message: impl Into<String>) -> RcloneError {
    RcloneError(message.into())
}

// --- Small helpers ---------------------------------------------------------

/// Render a command line for display, with every argument shell-quoted.
pub fn shell_command(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| shell_quote(part))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-./:+,=@%".contains(&byte))
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The reference `normalize_project_path`: strip an `/app/data/` mount prefix
/// and make sure a Unix path has a leading slash. Windows paths are unchanged.
pub fn normalize_project_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return path.to_owned();
    }
    let mut normalized = path.trim_start_matches('/').to_owned();
    if let Some(rest) = normalized.strip_prefix("app/data/") {
        normalized = rest.to_owned();
    } else if normalized == "app/data" {
        normalized.clear();
    }
    if !normalized.starts_with('/') {
        normalized.insert(0, '/');
    }
    normalized
}

/// Whether the `rclone` executable is on `PATH`.
pub fn is_rclone_installed() -> bool {
    which("rclone")
}

fn which(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|directory| {
        let candidate = directory.join(program);
        candidate.is_file()
    })
}

// --- rclone config ---------------------------------------------------------

/// Path of the user's `rclone.conf`.
pub fn get_rclone_config_path() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let config_dir = home
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("rclone");
    let _ = std::fs::create_dir_all(&config_dir);
    config_dir.join("rclone.conf")
}

/// Copy an existing `rclone.conf` beside itself with a `.backup-<pid>` suffix.
pub fn backup_rclone_config() -> Option<PathBuf> {
    let config_path = get_rclone_config_path();
    if !config_path.exists() {
        return None;
    }
    let backup_path = config_path.with_file_name(format!(
        "{}.backup-{}",
        config_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "rclone.conf".to_owned()),
        std::process::id()
    ));
    if std::fs::copy(&config_path, &backup_path).is_ok() {
        println!("Created backup: {}", backup_path.display());
        Some(backup_path)
    } else {
        None
    }
}

/// A minimal INI document preserving section and key order.
#[derive(Debug, Clone, Default)]
pub struct RcloneConfig {
    sections: Vec<(String, Vec<(String, String)>)>,
}

impl RcloneConfig {
    /// Whether a section with this name exists.
    pub fn has_section(&self, name: &str) -> bool {
        self.sections.iter().any(|(section, _)| section == name)
    }

    /// Set one key in a section, creating the section when needed.
    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        let index = match self.sections.iter().position(|(name, _)| name == section) {
            Some(index) => index,
            None => {
                self.sections.push((section.to_owned(), Vec::new()));
                self.sections.len() - 1
            }
        };
        let entries = &mut self.sections[index].1;
        if let Some((_, existing)) = entries.iter_mut().find(|(existing, _)| existing == key) {
            *existing = value.to_owned();
        } else {
            entries.push((key.to_owned(), value.to_owned()));
        }
    }

    /// Render as `configparser.write` does.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (name, entries) in &self.sections {
            out.push_str(&format!("[{name}]\n"));
            for (key, value) in entries {
                out.push_str(&format!("{key} = {value}\n"));
            }
            out.push('\n');
        }
        out
    }
}

/// Load `rclone.conf` (an absent file yields an empty document).
pub fn load_rclone_config() -> RcloneConfig {
    let path = get_rclone_config_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return RcloneConfig::default();
    };
    parse_rclone_config(&text)
}

fn parse_rclone_config(text: &str) -> RcloneConfig {
    let mut config = RcloneConfig::default();
    let mut current: Option<usize> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let name = line[1..line.len() - 1].trim().to_owned();
            config.sections.push((name, Vec::new()));
            current = Some(config.sections.len() - 1);
            continue;
        }
        if let Some(index) = current
            && let Some((key, value)) = line.split_once('=')
        {
            config.sections[index]
                .1
                .push((key.trim().to_owned(), value.trim().to_owned()));
        }
    }
    config
}

/// Save `rclone.conf`.
pub fn save_rclone_config(config: &RcloneConfig) {
    let path = get_rclone_config_path();
    if let Err(error) = std::fs::write(&path, config.render()) {
        eprintln!("Failed to write rclone config {}: {error}", path.display());
        return;
    }
    println!("Updated rclone config: {}", path.display());
}

/// Return the rclone remote name for a workspace.
pub fn remote_name_for_workspace(
    slug: Option<&str>,
    is_default: bool,
) -> Result<String, RcloneError> {
    if is_default || slug.is_none_or(str::is_empty) {
        return Ok(DEFAULT_RCLONE_REMOTE.to_owned());
    }
    let slug = slug.unwrap_or_default();
    if !slug
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(bisync_error(format!(
            "Workspace slug '{slug}' cannot be used as an rclone remote name \
             (allowed: letters, digits, hyphens, underscores)."
        )));
    }
    Ok(format!("{DEFAULT_RCLONE_REMOTE}-{slug}"))
}

/// Whether a remote section is already configured.
pub fn rclone_remote_exists(remote_name: &str) -> bool {
    load_rclone_config().has_section(remote_name)
}

/// Configure an S3 remote for one tenant's bucket.
pub fn configure_rclone_remote(
    access_key: &str,
    secret_key: &str,
    endpoint: &str,
    region: &str,
    remote_name: &str,
) -> String {
    backup_rclone_config();
    let mut config = load_rclone_config();
    config.set(remote_name, "type", "s3");
    config.set(remote_name, "provider", "Other");
    config.set(remote_name, "access_key_id", access_key);
    config.set(remote_name, "secret_access_key", secret_key);
    config.set(remote_name, "endpoint", endpoint);
    config.set(remote_name, "region", region);
    config.set(remote_name, "encoding", "Slash,InvalidUtf8");
    save_rclone_config(&config);
    println!("Configured rclone remote: {remote_name}");
    remote_name.to_owned()
}

// --- .bmignore → rclone filter conversion ---------------------------------

fn rclone_exclude_filters(pattern: &str) -> Vec<String> {
    if pattern.ends_with('/') {
        return vec![format!("- {pattern}"), format!("- {pattern}**")];
    }
    let path_pattern = pattern.strip_suffix("/**").unwrap_or(pattern);
    vec![format!("- {path_pattern}"), format!("- {path_pattern}/**")]
}

fn rclone_include_filters(pattern: &str) -> Vec<String> {
    if pattern.ends_with('/') {
        return vec![format!("+ {pattern}**")];
    }
    let path_pattern = pattern.strip_suffix("/**").unwrap_or(pattern);
    vec![format!("+ {path_pattern}"), format!("+ {path_pattern}/**")]
}

/// Convert `.bmignore` into an rclone exclude filter file (mtime-cached).
pub fn convert_bmignore_to_rclone_filters(
    force: bool,
    fail_on_read_error: bool,
) -> Result<PathBuf, RcloneError> {
    create_default_bmignore();
    let bmignore_path = get_bmignore_path();
    let rclone_filter_path = bmignore_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".bmignore.rclone");

    if rclone_filter_path.exists() && !force {
        let bmignore_mtime = std::fs::metadata(&bmignore_path).and_then(|meta| meta.modified());
        let rclone_mtime = std::fs::metadata(&rclone_filter_path).and_then(|meta| meta.modified());
        if let (Ok(bmignore_mtime), Ok(rclone_mtime)) = (bmignore_mtime, rclone_mtime)
            && rclone_mtime >= bmignore_mtime
        {
            return Ok(rclone_filter_path);
        }
    }

    let mut patterns: Vec<String> = Vec::new();
    let read = std::fs::read_to_string(&bmignore_path);
    match read {
        Ok(contents) => {
            for raw in contents.lines() {
                let line = raw.trim();
                if line.is_empty() || line.starts_with('#') {
                    patterns.push(line.to_owned());
                    continue;
                }
                patterns.extend(rclone_exclude_filters(line));
            }
        }
        Err(error) => {
            if fail_on_read_error {
                return Err(bisync_error(format!(
                    "Failed to read {}: {error}",
                    bmignore_path.display()
                )));
            }
            patterns = vec![
                "# Error reading .bmignore, using minimal filters".to_owned(),
                "- .git".to_owned(),
                "- .git/**".to_owned(),
            ];
        }
    }
    let body = format!("{}\n", patterns.join("\n"));
    std::fs::write(&rclone_filter_path, body).map_err(|error| {
        bisync_error(format!(
            "Failed to write {}: {error}",
            rclone_filter_path.display()
        ))
    })?;
    Ok(rclone_filter_path)
}

/// Convert `.bmignore` into the inverted include-all-except filter for prune.
pub fn convert_bmignore_to_rclone_prune_filters() -> Result<PathBuf, RcloneError> {
    create_default_bmignore();
    let bmignore_path = get_bmignore_path();
    let prune_filter_path = bmignore_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".bmignore.rclone-prune");
    let contents = std::fs::read_to_string(&bmignore_path).map_err(|error| {
        bisync_error(format!(
            "Failed to read {}: {error}",
            bmignore_path.display()
        ))
    })?;
    let mut patterns: Vec<String> = Vec::new();
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            patterns.push(line.to_owned());
            continue;
        }
        patterns.extend(rclone_include_filters(line));
    }
    patterns.push("- *".to_owned());
    std::fs::write(&prune_filter_path, format!("{}\n", patterns.join("\n"))).map_err(|error| {
        bisync_error(format!(
            "Failed to write {}: {error}",
            prune_filter_path.display()
        ))
    })?;
    Ok(prune_filter_path)
}

/// Path of the cached rclone exclude filter file.
pub fn get_bmignore_filter_path(
    force: bool,
    fail_on_read_error: bool,
) -> Result<PathBuf, RcloneError> {
    convert_bmignore_to_rclone_filters(force, fail_on_read_error)
}

/// Path of the inverted rclone prune filter file.
pub fn get_bmignore_prune_filter_path() -> Result<PathBuf, RcloneError> {
    convert_bmignore_to_rclone_prune_filters()
}

/// Per-project bisync state directory.
pub fn get_project_bisync_state(project_name: &str) -> PathBuf {
    data_dir().join("bisync-state").join(project_name)
}

/// Whether a bisync state directory exists and is non-empty.
pub fn bisync_initialized(project_name: &str) -> bool {
    let path = get_project_bisync_state(project_name);
    path.exists()
        && std::fs::read_dir(&path)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false)
}

// --- rclone installer ------------------------------------------------------

fn run_command(command: &[&str]) -> Result<std::process::Output, RcloneError> {
    println!("Running: {}", shell_command(command));
    match Command::new(command[0]).args(&command[1..]).output() {
        Ok(output) => {
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                println!("Command failed: {}", stderr.trim());
                Err(bisync_error(format!(
                    "Command failed: {}",
                    shell_command(command)
                )))
            } else {
                let stdout = String::from_utf8_lossy(&output.stdout);
                if !stdout.trim().is_empty() {
                    println!("Output: {}", stdout.trim());
                }
                Ok(output)
            }
        }
        Err(error) => {
            if error.kind() == std::io::ErrorKind::NotFound {
                Err(bisync_error(format!(
                    "Command not found: {}",
                    shell_command(command)
                )))
            } else {
                Err(bisync_error(format!(
                    "Command failed: {}",
                    shell_command(command)
                )))
            }
        }
    }
}

/// Install rclone on macOS with Homebrew or MacPorts.
pub fn install_rclone_macos() -> Result<(), RcloneError> {
    let mut errors: Vec<String> = Vec::new();
    if which("brew") {
        println!("Installing rclone via Homebrew...");
        match run_command(&["brew", "install", "rclone"]) {
            Ok(_) => {
                println!("rclone installed via Homebrew");
                return Ok(());
            }
            Err(error) => {
                errors.push(format!("Homebrew failed: {error}"));
                println!("Homebrew installation failed, trying MacPorts...");
            }
        }
    }
    if which("port") {
        println!("Installing rclone via MacPorts...");
        match run_command(&["sudo", "port", "install", "rclone"]) {
            Ok(_) => {
                println!("rclone installed via MacPorts");
                return Ok(());
            }
            Err(error) => {
                errors.push(format!("MacPorts failed: {error}"));
                println!("MacPorts installation failed");
            }
        }
    }
    let details = if errors.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nAttempts:\n{}",
            errors
                .iter()
                .map(|error| format!("- {error}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    Err(bisync_error(format!(
        "Could not install rclone automatically with an available package manager.\n\n\
         Install rclone manually with one of:\n  \
         brew install rclone\n  \
         sudo port install rclone\n  \
         Download from https://rclone.org/downloads/ and add rclone to PATH{details}"
    )))
}

/// Install rclone on Linux with the available package managers.
pub fn install_rclone_linux() -> Result<(), RcloneError> {
    let mut errors: Vec<String> = Vec::new();
    let managers: &[(&str, &[&str])] = &[
        ("apt", &["sudo", "apt", "install", "-y", "rclone"]),
        ("dnf", &["sudo", "dnf", "install", "-y", "rclone"]),
        ("yum", &["sudo", "yum", "install", "-y", "rclone"]),
        ("pacman", &["sudo", "pacman", "-S", "--noconfirm", "rclone"]),
        (
            "zypper",
            &["sudo", "zypper", "--non-interactive", "install", "rclone"],
        ),
        ("snap", &["sudo", "snap", "install", "rclone"]),
    ];
    let next_names = ["dnf", "yum", "pacman", "zypper", "snap", ""];
    for (index, (manager, command)) in managers.iter().enumerate() {
        if !which(manager) {
            continue;
        }
        println!("Installing rclone via {manager}...");
        if *manager == "apt" {
            let _ = run_command(&["sudo", "apt", "update"]).map_err(|error| {
                errors.push(format!("apt failed: {error}"));
            });
        }
        match run_command(command) {
            Ok(_) => {
                println!("rclone installed via {manager}");
                return Ok(());
            }
            Err(error) => {
                errors.push(format!("{manager} failed: {error}"));
                let next = next_names[index];
                if next.is_empty() {
                    println!("{manager} installation failed");
                } else {
                    println!("{manager} installation failed, trying {next}...");
                }
            }
        }
    }
    let details = if errors.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nAttempts:\n{}",
            errors
                .iter()
                .map(|error| format!("- {error}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    Err(bisync_error(format!(
        "Could not install rclone automatically with an available package manager.\n\n\
         Install rclone manually with one of your OS package managers, for example:\n  \
         sudo apt install rclone\n  \
         sudo dnf install rclone\n  \
         sudo yum install rclone\n  \
         sudo pacman -S rclone\n  \
         sudo zypper install rclone\n  \
         sudo snap install rclone\n  \
         Or download from https://rclone.org/downloads/ and add rclone to PATH{details}"
    )))
}

/// Install rclone on Windows with winget, chocolatey or scoop.
pub fn install_rclone_windows() -> Result<(), RcloneError> {
    if which("winget") {
        println!("Installing rclone via winget...");
        match run_command(&[
            "winget",
            "install",
            "Rclone.Rclone",
            "--accept-source-agreements",
            "--accept-package-agreements",
        ]) {
            Ok(_) => {
                println!("rclone installed via winget");
                return Ok(());
            }
            Err(_) => println!("winget installation failed, trying chocolatey..."),
        }
    }
    if which("choco") {
        println!("Installing rclone via chocolatey...");
        match run_command(&["choco", "install", "rclone", "-y"]) {
            Ok(_) => {
                println!("rclone installed via chocolatey");
                return Ok(());
            }
            Err(_) => println!("chocolatey installation failed, trying scoop..."),
        }
    }
    if which("scoop") {
        println!("Installing rclone via scoop...");
        match run_command(&["scoop", "install", "rclone"]) {
            Ok(_) => {
                println!("rclone installed via scoop");
                return Ok(());
            }
            Err(_) => println!("scoop installation failed"),
        }
    }
    Err(bisync_error(
        "Could not install rclone automatically.\n\nWindows requires a package manager to \
         install rclone. Options:\n\n1. Install winget (recommended, built into Windows 11):\n   \
         - Windows 11: Already installed\n   - Windows 10: Install 'App Installer' from \
         Microsoft Store\n   - Then run: auto-memory cloud setup\n\n2. Install chocolatey:\n   \
         - Visit: https://chocolatey.org/install\n   - Then run: auto-memory cloud setup\n\n\
         3. Install scoop:\n   - Visit: https://scoop.sh\n   - Then run: auto-memory cloud setup\n\n\
         4. Manual installation:\n   - Download from: https://rclone.org/downloads/\n   \
         - Extract and add to PATH",
    ))
}

/// Install rclone for the current platform when it is not already on `PATH`.
pub fn install_rclone() -> Result<(), RcloneError> {
    if is_rclone_installed() {
        println!("rclone is already installed");
        return Ok(());
    }
    let platform = std::env::consts::OS;
    println!("Installing rclone for {platform}...");
    match platform {
        "macos" => install_rclone_macos(),
        "linux" => install_rclone_linux(),
        "windows" => install_rclone_windows(),
        other => Err(bisync_error(format!("Unsupported platform: {other}"))),
    }?;
    if !is_rclone_installed() {
        return Err(bisync_error(
            "rclone installation completed but command not found in PATH",
        ));
    }
    println!("rclone installation completed successfully");
    Ok(())
}

// --- rclone commands -------------------------------------------------------

/// Check rclone is installed with the reference's actionable error message.
pub fn check_rclone_installed() -> Result<(), RcloneError> {
    if !is_rclone_installed() {
        return Err(bisync_error(
            "rclone is not installed.\n\nInstall rclone by running: auto-memory cloud setup\n\
             Or install manually from: https://rclone.org/downloads/\n\n\
             Windows users: Ensure you have a package manager installed (winget, chocolatey, or scoop)",
        ));
    }
    Ok(())
}

fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let index = text.find('v')?;
    let rest = &text[index + 1..];
    let mut parts = rest.split(|ch: char| !ch.is_ascii_digit());
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// The installed rclone version as `(major, minor, patch)`; cached once read.
pub fn get_rclone_version() -> Option<(u32, u32, u32)> {
    static VERSION: OnceLock<Option<(u32, u32, u32)>> = OnceLock::new();
    *VERSION.get_or_init(|| {
        let output = Command::new("rclone").arg("version").output().ok()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_version(&stdout)
    })
}

/// Whether the installed rclone supports `--create-empty-src-dirs`.
pub fn supports_create_empty_src_dirs(version: Option<(u32, u32, u32)>) -> bool {
    version.is_some_and(|version| version >= MIN_RCLONE_VERSION_EMPTY_DIRS)
}

/// One project configured for rclone-based cloud sync.
#[derive(Debug, Clone)]
pub struct SyncProject {
    /// Project name.
    pub name: String,
    /// Cloud project path (normalized, e.g. `/research`).
    pub path: String,
    /// Local directory synced with the project.
    pub local_sync_path: Option<String>,
    /// Tenant-scoped rclone remote serving this project.
    pub remote_name: String,
}

impl SyncProject {
    /// Build a project with the default remote name.
    pub fn new(
        name: impl Into<String>,
        path: impl Into<String>,
        local_sync_path: Option<String>,
    ) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            local_sync_path,
            remote_name: DEFAULT_RCLONE_REMOTE.to_owned(),
        }
    }
}

/// Build an rclone remote path for a project: `<remote>:<bucket>/<cloud path>`.
pub fn get_project_remote(project: &SyncProject, bucket_name: &str) -> String {
    let cloud_path = normalize_project_path(&project.path);
    let cloud_path = cloud_path.trim_start_matches('/');
    format!("{}:{bucket_name}/{cloud_path}", project.remote_name)
}

fn transfer_endpoints(
    project: &SyncProject,
    bucket_name: &str,
) -> Result<(String, String), RcloneError> {
    let Some(local_sync_path) = &project.local_sync_path else {
        return Err(bisync_error(format!(
            "Project {} has no local_sync_path configured",
            project.name
        )));
    };
    let local_path = PathBuf::from(expand_home(local_sync_path))
        .to_string_lossy()
        .into_owned();
    let remote_path = get_project_remote(project, bucket_name);
    Ok((local_path, remote_path))
}

fn expand_home(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home)
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }
    path.to_owned()
}

fn build_transfer_cmd(
    operation: &str,
    source: &str,
    dest: &str,
    filter_path: &Path,
    dry_run: bool,
    verbose: bool,
    extra_flags: &[&str],
) -> Vec<String> {
    let mut cmd = vec![
        "rclone".to_owned(),
        operation.to_owned(),
        source.to_owned(),
        dest.to_owned(),
    ];
    cmd.extend(
        TIGRIS_CONSISTENCY_HEADERS
            .iter()
            .map(|value| (*value).to_owned()),
    );
    cmd.push("--filter-from".to_owned());
    cmd.push(filter_path.to_string_lossy().into_owned());
    cmd.push("--local-no-preallocate".to_owned());
    cmd.extend(extra_flags.iter().map(|value| (*value).to_owned()));
    if verbose {
        cmd.push("--verbose".to_owned());
    } else {
        cmd.push("--progress".to_owned());
    }
    if dry_run {
        cmd.push("--dry-run".to_owned());
    }
    cmd
}

fn run_rclone(args: &[String], stdin: Option<&str>) -> Result<std::process::Output, RcloneError> {
    let mut command = Command::new("rclone");
    command.args(args);
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| bisync_error(format!("Failed to run rclone: {error}")))?;
    if let Some(input) = stdin {
        use std::io::Write as _;
        if let Some(mut handle) = child.stdin.take() {
            let _ = handle.write_all(input.as_bytes());
        }
    }
    child
        .wait_with_output()
        .map_err(|error| bisync_error(format!("Failed to run rclone: {error}")))
}

/// One-way mirror: local → cloud (makes the cloud identical to local).
pub fn project_sync(
    project: &SyncProject,
    bucket_name: &str,
    dry_run: bool,
    verbose: bool,
) -> Result<bool, RcloneError> {
    check_rclone_installed()?;
    let Some(local_sync_path) = &project.local_sync_path else {
        return Err(bisync_error(format!(
            "Project {} has no local_sync_path configured",
            project.name
        )));
    };
    let local_path = expand_home(local_sync_path);
    let remote_path = get_project_remote(project, bucket_name);
    // Destructive: rebuild from current .bmignore even when the mtime cache looks
    // newer, and fail if the file cannot be read.
    let filter_path = get_bmignore_filter_path(true, true)?;
    let cmd = build_transfer_cmd(
        "sync",
        &local_path,
        &remote_path,
        &filter_path,
        dry_run,
        verbose,
        &["--delete-excluded"],
    );
    let output = run_rclone(&cmd, None)?;
    Ok(output.status.success())
}

/// Parse `rclone check --combined` output into a [`TransferPlan`].
pub fn parse_check_combined(output: &str) -> TransferPlan {
    let mut plan = TransferPlan::default();
    for line in output.lines() {
        let (symbol, path) = match line.split_once(' ') {
            Some((symbol, path)) => (symbol, path.trim()),
            None => (line, ""),
        };
        if path.is_empty() {
            continue;
        }
        match symbol {
            "+" => plan.new.push(path.to_owned()),
            "*" => plan.conflicts.push(path.to_owned()),
            "-" => plan.dest_only.push(path.to_owned()),
            "!" => plan.errors.push(path.to_owned()),
            _ => {}
        }
    }
    plan
}

/// Classify local vs cloud differences with `rclone check --combined`.
pub fn project_diff(
    project: &SyncProject,
    bucket_name: &str,
    direction: TransferDirection,
) -> Result<TransferPlan, RcloneError> {
    check_rclone_installed()?;
    let (local_path, remote_path) = transfer_endpoints(project, bucket_name)?;
    let filter_path = get_bmignore_filter_path(false, false)?;
    let (source, dest) = match direction {
        TransferDirection::Pull => (remote_path, local_path),
        TransferDirection::Push => (local_path, remote_path),
    };
    let mut cmd = vec!["rclone".to_owned(), "check".to_owned(), source, dest];
    cmd.extend(
        TIGRIS_CONSISTENCY_HEADERS
            .iter()
            .map(|value| (*value).to_owned()),
    );
    cmd.push("--filter-from".to_owned());
    cmd.push(filter_path.to_string_lossy().into_owned());
    cmd.push("--combined".to_owned());
    cmd.push("-".to_owned());
    let result = run_rclone(&cmd, None)?;
    let stdout = String::from_utf8_lossy(&result.stdout);
    let plan = parse_check_combined(&stdout);
    if !result.status.success()
        && plan.new.is_empty()
        && plan.conflicts.is_empty()
        && plan.dest_only.is_empty()
        && plan.errors.is_empty()
    {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let detail = if stderr.trim().is_empty() {
            let code = result
                .status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".to_owned());
            format!("rclone check exited with code {code}")
        } else {
            stderr.trim().to_owned()
        };
        return Err(bisync_error(format!(
            "Failed to compare {} with cloud: {detail}",
            project.name
        )));
    }
    Ok(plan)
}

/// Additive transfer via `rclone copy` (never deletes on the destination).
pub fn project_copy(
    project: &SyncProject,
    bucket_name: &str,
    direction: TransferDirection,
    overwrite: bool,
    dry_run: bool,
    verbose: bool,
) -> Result<bool, RcloneError> {
    check_rclone_installed()?;
    let (local_path, remote_path) = transfer_endpoints(project, bucket_name)?;
    let filter_path = get_bmignore_filter_path(false, false)?;
    let (source, dest) = match direction {
        TransferDirection::Pull => (remote_path, local_path),
        TransferDirection::Push => (local_path, remote_path),
    };
    let extra = if overwrite {
        ["--checksum"]
    } else {
        ["--ignore-existing"]
    };
    let cmd = build_transfer_cmd(
        "copy",
        &source,
        &dest,
        &filter_path,
        dry_run,
        verbose,
        &extra,
    );
    let output = run_rclone(&cmd, None)?;
    Ok(output.status.success())
}

/// Copy one file from source to destination under a (possibly renamed) path.
#[allow(clippy::too_many_arguments)]
pub fn project_copy_file(
    project: &SyncProject,
    bucket_name: &str,
    direction: TransferDirection,
    source_rel_path: &str,
    dest_rel_path: &str,
    dry_run: bool,
    verbose: bool,
) -> Result<bool, RcloneError> {
    check_rclone_installed()?;
    let (local_path, remote_path) = transfer_endpoints(project, bucket_name)?;
    let (source_root, dest_root) = match direction {
        TransferDirection::Pull => (remote_path, local_path),
        TransferDirection::Push => (local_path, remote_path),
    };
    let mut cmd = vec![
        "rclone".to_owned(),
        "copyto".to_owned(),
        format!("{source_root}/{source_rel_path}"),
        format!("{dest_root}/{dest_rel_path}"),
    ];
    cmd.extend(
        TIGRIS_CONSISTENCY_HEADERS
            .iter()
            .map(|value| (*value).to_owned()),
    );
    cmd.push("--local-no-preallocate".to_owned());
    if verbose {
        cmd.push("--verbose".to_owned());
    }
    if dry_run {
        cmd.push("--dry-run".to_owned());
    }
    let output = run_rclone(&cmd, None)?;
    Ok(output.status.success())
}

/// Execute a directional rclone transfer for the chosen conflict strategy.
#[allow(clippy::too_many_arguments)]
pub fn project_transfer(
    project: &SyncProject,
    bucket_name: &str,
    direction: TransferDirection,
    plan: &TransferPlan,
    strategy: ConflictStrategy,
    conflict_suffix: &str,
    dry_run: bool,
    verbose: bool,
) -> Result<bool, RcloneError> {
    if strategy == ConflictStrategy::KeepBoth {
        for rel_path in &plan.conflicts {
            let dest_rel = conflict_copy_name(rel_path, conflict_suffix);
            if !project_copy_file(
                project,
                bucket_name,
                direction,
                rel_path,
                &dest_rel,
                dry_run,
                verbose,
            )? {
                return Ok(false);
            }
        }
    }
    let overwrite = strategy_overwrites_dest(direction, strategy);
    project_copy(project, bucket_name, direction, overwrite, dry_run, verbose)
}

/// List remote files matching the local `.bmignore` patterns (prune preview).
pub fn project_prune_preview(
    project: &SyncProject,
    bucket_name: &str,
) -> Result<Vec<String>, RcloneError> {
    check_rclone_installed()?;
    let remote_path = get_project_remote(project, bucket_name);
    let filter_path = get_bmignore_prune_filter_path()?;
    let mut cmd = vec!["rclone".to_owned(), "lsf".to_owned(), remote_path];
    cmd.extend(
        TIGRIS_CONSISTENCY_HEADERS
            .iter()
            .map(|value| (*value).to_owned()),
    );
    cmd.push("--recursive".to_owned());
    cmd.push("--files-only".to_owned());
    cmd.push("--filter-from".to_owned());
    cmd.push(filter_path.to_string_lossy().into_owned());
    let result = run_rclone(&cmd, None)?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let detail = if stderr.trim().is_empty() {
            let code = result
                .status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".to_owned());
            format!("rclone lsf exited with code {code}")
        } else {
            stderr.trim().to_owned()
        };
        return Err(bisync_error(format!(
            "Failed to list ignored cloud files for {}: {detail}",
            project.name
        )));
    }
    let stdout = String::from_utf8_lossy(&result.stdout);
    Ok(stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect())
}

/// Delete exactly the remote files returned by the confirmed preview.
pub fn project_prune(
    project: &SyncProject,
    bucket_name: &str,
    matches: &[String],
    verbose: bool,
) -> Result<bool, RcloneError> {
    check_rclone_installed()?;
    if matches.is_empty() {
        return Ok(true);
    }
    let remote_path = get_project_remote(project, bucket_name);
    let mut cmd = vec!["rclone".to_owned(), "delete".to_owned(), remote_path];
    cmd.extend(
        TIGRIS_CONSISTENCY_HEADERS
            .iter()
            .map(|value| (*value).to_owned()),
    );
    cmd.push("--files-from-raw".to_owned());
    cmd.push("-".to_owned());
    if verbose {
        cmd.push("--verbose".to_owned());
    }
    let input: String = matches.iter().map(|path| format!("{path}\n")).collect();
    let output = run_rclone(&cmd, Some(&input))?;
    Ok(output.status.success())
}

/// Two-way sync with balanced defaults (deprecated in the reference).
#[allow(clippy::too_many_arguments)]
pub fn project_bisync(
    project: &SyncProject,
    bucket_name: &str,
    dry_run: bool,
    resync: bool,
    verbose: bool,
) -> Result<bool, RcloneError> {
    check_rclone_installed()?;
    let Some(local_sync_path) = &project.local_sync_path else {
        return Err(bisync_error(format!(
            "Project {} has no local_sync_path configured",
            project.name
        )));
    };
    let local_path = expand_home(local_sync_path);
    let remote_path = get_project_remote(project, bucket_name);
    let filter_path = get_bmignore_filter_path(false, false)?;
    let state_path = get_project_bisync_state(&project.name);
    let _ = std::fs::create_dir_all(&state_path);
    let mut cmd = vec![
        "rclone".to_owned(),
        "bisync".to_owned(),
        local_path,
        remote_path,
    ];
    cmd.extend(
        TIGRIS_CONSISTENCY_HEADERS
            .iter()
            .map(|value| (*value).to_owned()),
    );
    cmd.extend(
        [
            "--resilient",
            "--conflict-resolve=newer",
            "--max-delete=25",
            "--compare=modtime",
            "--filter-from",
        ]
        .iter()
        .map(|value| (*value).to_owned()),
    );
    cmd.push(filter_path.to_string_lossy().into_owned());
    cmd.push("--workdir".to_owned());
    cmd.push(state_path.to_string_lossy().into_owned());
    cmd.push("--local-no-preallocate".to_owned());
    if supports_create_empty_src_dirs(get_rclone_version()) {
        cmd.push("--create-empty-src-dirs".to_owned());
    }
    if verbose {
        cmd.push("--verbose".to_owned());
    } else {
        cmd.push("--progress".to_owned());
    }
    if dry_run {
        cmd.push("--dry-run".to_owned());
    }
    if resync {
        cmd.push("--resync".to_owned());
    }
    if !resync && !bisync_initialized(&project.name) && !dry_run {
        return Err(bisync_error(format!(
            "First bisync for {} requires --resync to establish baseline.\nRun: {}",
            project.name,
            shell_command(&[
                "auto-memory",
                "project",
                "bisync",
                "--name",
                &project.name,
                "--resync"
            ])
        )));
    }
    let output = run_rclone(&cmd, None)?;
    Ok(output.status.success())
}

/// Check integrity between local and cloud without transferring data.
pub fn project_check(
    project: &SyncProject,
    bucket_name: &str,
    one_way: bool,
) -> Result<bool, RcloneError> {
    check_rclone_installed()?;
    let Some(local_sync_path) = &project.local_sync_path else {
        return Err(bisync_error(format!(
            "Project {} has no local_sync_path configured",
            project.name
        )));
    };
    let local_path = expand_home(local_sync_path);
    let remote_path = get_project_remote(project, bucket_name);
    let filter_path = get_bmignore_filter_path(false, false)?;
    let mut cmd = vec![
        "rclone".to_owned(),
        "check".to_owned(),
        local_path,
        remote_path,
    ];
    cmd.extend(
        TIGRIS_CONSISTENCY_HEADERS
            .iter()
            .map(|value| (*value).to_owned()),
    );
    cmd.push("--filter-from".to_owned());
    cmd.push(filter_path.to_string_lossy().into_owned());
    if one_way {
        cmd.push("--one-way".to_owned());
    }
    let output = run_rclone(&cmd, None)?;
    Ok(output.status.success())
}

/// List files in the remote project.
pub fn project_ls(
    project: &SyncProject,
    bucket_name: &str,
    path: Option<&str>,
) -> Result<Vec<String>, RcloneError> {
    check_rclone_installed()?;
    let mut remote_path = get_project_remote(project, bucket_name);
    if let Some(path) = path
        && !path.is_empty()
    {
        remote_path = format!("{remote_path}/{path}");
    }
    let mut cmd = vec!["rclone".to_owned(), "ls".to_owned()];
    cmd.extend(
        TIGRIS_CONSISTENCY_HEADERS
            .iter()
            .map(|value| (*value).to_owned()),
    );
    cmd.push(remote_path);
    let output = run_rclone(&cmd, None)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(bisync_error(format!("rclone ls failed: {}", stderr.trim())));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.lines().map(str::to_owned).collect())
}

/// Parse a version string like `rclone v1.64.2` into a tuple.
pub fn parse_rclone_version(text: &str) -> Option<(u32, u32, u32)> {
    parse_version(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_name_for_workspace_keeps_default_and_scopes_others() {
        assert_eq!(
            remote_name_for_workspace(Some("personal"), true).unwrap(),
            "basic-memory-cloud"
        );
        assert_eq!(
            remote_name_for_workspace(None, false).unwrap(),
            "basic-memory-cloud"
        );
        assert_eq!(
            remote_name_for_workspace(Some("acme"), false).unwrap(),
            "basic-memory-cloud-acme"
        );
        for bad in ["a/b", "has space", "dot.dot", "weird:name"] {
            assert!(remote_name_for_workspace(Some(bad), false).is_err());
        }
    }

    #[test]
    fn exclude_filters_cover_direct_match_and_children() {
        assert_eq!(
            rclone_exclude_filters("node_modules"),
            vec!["- node_modules", "- node_modules/**"]
        );
        assert_eq!(
            rclone_exclude_filters("node_modules/**"),
            vec!["- node_modules", "- node_modules/**"]
        );
        assert_eq!(
            rclone_exclude_filters("cache/"),
            vec!["- cache/", "- cache/**"]
        );
    }

    #[test]
    fn include_filters_invert_and_directory_only_skips_direct_file() {
        assert_eq!(rclone_include_filters("cache/"), vec!["+ cache/**"]);
        assert_eq!(
            rclone_include_filters("*.pyc"),
            vec!["+ *.pyc", "+ *.pyc/**"]
        );
    }

    #[test]
    fn normalize_project_path_strips_mount_prefix() {
        assert_eq!(normalize_project_path("/app/data/research"), "/research");
        assert_eq!(normalize_project_path("app/data/research"), "/research");
        assert_eq!(normalize_project_path("/research"), "/research");
        assert_eq!(normalize_project_path("C:\\Users\\p"), "C:\\Users\\p");
    }

    #[test]
    fn check_combined_parses_each_marker() {
        let plan = parse_check_combined("+ new.md\n* changed.md\n- gone.md\n! bad.md\n= same.md\n");
        assert_eq!(plan.new, vec!["new.md"]);
        assert_eq!(plan.conflicts, vec!["changed.md"]);
        assert_eq!(plan.dest_only, vec!["gone.md"]);
        assert_eq!(plan.errors, vec!["bad.md"]);
    }

    #[test]
    fn rclone_version_parses_common_spellings() {
        assert_eq!(parse_version("rclone v1.64.2\n"), Some((1, 64, 2)));
        assert_eq!(parse_version("rclone v1.60.1-DEV"), Some((1, 60, 1)));
        assert_eq!(parse_version("no version here"), None);
    }
}
