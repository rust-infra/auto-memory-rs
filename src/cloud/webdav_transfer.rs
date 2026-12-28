//! Directional transfers (`cloud push` / `cloud pull`) over WebDAV.
//!
//! Mirrors the reference `basic_memory.cli.commands.cloud.webdav_transfer`:
//! additive transfers that never delete on the destination, conflicts
//! surfaced or resolved by an explicit `--on-conflict` choice, create-only
//! writes enforced at the write itself (an exclusive create on pull,
//! `If-None-Match: *` on push), and paths validated against traversal and
//! symlink escapes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cloud::ignore::{load_gitignore_patterns, should_ignore_path};
use crate::cloud::transfer::{
    ConflictStrategy, TransferDirection, TransferPlan, conflict_copy_name, strategy_overwrites_dest,
};
use crate::cloud::webdav::{
    RemoteFile, WebdavError, download_file, etag_content_hash, list_project_files, upload_file,
};
use crate::cloud::{CloudClient, control_plane_base_url};

/// How far two timestamps may drift and still be considered the same instant.
pub const MODIFY_WINDOW_SECONDS: f64 = 1.0;
/// How many files move at once.
pub const TRANSFER_CONCURRENCY: usize = 8;

/// Whether two copies of a path hold the same bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    /// Equal.
    Same,
    /// Different.
    Differ,
    /// Could not be compared.
    Unknown,
}

/// One local file addressed the way the cloud addresses it.
#[derive(Debug, Clone)]
pub struct LocalFile {
    /// Project-relative POSIX path.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Modification time.
    pub mtime: SystemTime,
}

#[derive(Debug, Clone)]
struct Transfer {
    source_rel: String,
    dest_rel: String,
    create_only: bool,
}

impl Transfer {
    fn describe(&self) -> String {
        if self.source_rel == self.dest_rel {
            self.source_rel.clone()
        } else {
            format!("{} -> {}", self.source_rel, self.dest_rel)
        }
    }
}

#[derive(Debug, Default)]
struct TransferOutcome {
    transferred: usize,
    refused: Vec<String>,
}

/// Compare local and cloud copies and classify every path into a transfer plan.
pub fn build_transfer_plan(
    local_root: &Path,
    remote_files: &[RemoteFile],
    direction: TransferDirection,
) -> Result<TransferPlan, WebdavError> {
    let ignore_patterns = load_gitignore_patterns(local_root, false);
    let local_files = scan_local_files(local_root, &ignore_patterns);

    let mut remote_by_path: BTreeMap<String, RemoteFile> = BTreeMap::new();
    for remote in remote_files {
        let local_equivalent = safe_local_path(local_root, &remote.path)?;
        if should_ignore_path(&local_equivalent, local_root, &ignore_patterns) {
            continue;
        }
        remote_by_path.insert(remote.path.clone(), remote.clone());
    }

    let (source_paths, dest_paths): (BTreeSet<String>, BTreeSet<String>) = match direction {
        TransferDirection::Pull => (
            remote_by_path.keys().cloned().collect(),
            local_files.keys().cloned().collect(),
        ),
        TransferDirection::Push => (
            local_files.keys().cloned().collect(),
            remote_by_path.keys().cloned().collect(),
        ),
    };

    let mut plan = TransferPlan {
        new: source_paths.difference(&dest_paths).cloned().collect(),
        dest_only: dest_paths.difference(&source_paths).cloned().collect(),
        ..TransferPlan::default()
    };
    for path in source_paths.intersection(&dest_paths) {
        let comparison = compare(&local_files[path], &remote_by_path[path], local_root)?;
        match comparison {
            Comparison::Differ => plan.conflicts.push(path.clone()),
            Comparison::Unknown => plan.errors.push(path.clone()),
            Comparison::Same => {}
        }
    }
    Ok(plan)
}

/// Walk the project directory, skipping ignored paths and symlinks.
pub fn scan_local_files(
    local_root: &Path,
    ignore_patterns: &[String],
) -> BTreeMap<String, LocalFile> {
    let mut files = BTreeMap::new();
    let mut stack = vec![local_root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if !should_ignore_path(&path, local_root, ignore_patterns) {
                    stack.push(path);
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if should_ignore_path(&path, local_root, ignore_patterns) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(local_root) else {
                continue;
            };
            let rel_path = relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            files.insert(
                rel_path.clone(),
                LocalFile {
                    path: rel_path,
                    size: metadata.len(),
                    mtime: metadata.modified().unwrap_or(UNIX_EPOCH),
                },
            );
        }
    }
    files
}

fn unix_secs(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64(),
        Err(error) => -error.duration().as_secs_f64(),
    }
}

/// Decide whether two copies of a path hold the same bytes.
pub fn compare(
    local: &LocalFile,
    remote: &RemoteFile,
    local_root: &Path,
) -> Result<Comparison, WebdavError> {
    if local.size != remote.size {
        return Ok(Comparison::Differ);
    }
    if let Some(content_hash) = etag_content_hash(remote.etag.as_deref()) {
        let local_hash = file_content_hash(&local_root.join(&local.path))?;
        return Ok(if local_hash == content_hash {
            Comparison::Same
        } else {
            Comparison::Differ
        });
    }
    let Some(modified) = remote.modified else {
        return Ok(Comparison::Unknown);
    };
    let drift = (unix_secs(modified) - unix_secs(local.mtime)).abs();
    Ok(if drift <= MODIFY_WINDOW_SECONDS {
        Comparison::Same
    } else {
        Comparison::Differ
    })
}

/// MD5 hex digest of a local file (the object store's single-part entity tag).
pub fn file_content_hash(path: &Path) -> Result<String, WebdavError> {
    use md5::{Digest as _, Md5};
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)
        .map_err(|error| WebdavError(format!("Failed to hash {}: {error}", path.display())))?;
    let mut hasher = Md5::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| WebdavError(format!("Failed to hash {}: {error}", path.display())))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Resolve a project-relative path, refusing anything that escapes the project.
pub fn safe_local_path(local_root: &Path, rel_path: &str) -> Result<PathBuf, WebdavError> {
    if rel_path.contains('\\') {
        return Err(WebdavError(format!(
            "Refusing to transfer a path outside the project: {rel_path:?}"
        )));
    }
    let candidate = Path::new(rel_path);
    if candidate.is_absolute()
        || candidate.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(WebdavError(format!(
            "Refusing to transfer a path outside the project: {rel_path:?}"
        )));
    }
    let target = local_root.join(candidate);
    let root = std::fs::canonicalize(local_root).unwrap_or_else(|_| local_root.to_path_buf());
    let parent = realpath_approx(
        target
            .parent()
            .ok_or_else(|| WebdavError(format!("Refusing to transfer: {rel_path:?}")))?,
    );
    if parent != root && !parent.starts_with(&root) {
        return Err(WebdavError(format!(
            "Refusing to transfer through a link out of the project: {rel_path:?}"
        )));
    }
    Ok(target)
}

/// Approximate `os.path.realpath`: canonicalize the deepest existing ancestor
/// and append the remaining components, resolving `.`/`..` lexically.
fn realpath_approx(path: &Path) -> PathBuf {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path.to_path_buf();
    loop {
        match std::fs::canonicalize(&cursor) {
            Ok(mut resolved) => {
                for component in missing.into_iter().rev() {
                    resolved.push(component);
                }
                return resolved;
            }
            Err(_) => match cursor.file_name() {
                Some(name) => {
                    missing.push(name.to_os_string());
                    if !cursor.pop() {
                        break;
                    }
                }
                None => break,
            },
        }
    }
    path.to_path_buf()
}

fn refuse_symlink(path: &Path, rel_path: &str) -> Result<(), WebdavError> {
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && metadata.file_type().is_symlink()
    {
        return Err(WebdavError(format!(
            "Refusing to transfer a symlinked path: {rel_path:?}"
        )));
    }
    Ok(())
}

/// Classify how local and cloud differ for a team workspace transfer.
pub async fn webdav_project_diff(
    config: &crate::config::Config,
    project: &str,
    local_root: &Path,
    direction: TransferDirection,
    workspace_id: &str,
) -> Result<TransferPlan, WebdavError> {
    let client = CloudClient::new(config, &control_plane_base_url(config), Some(workspace_id))
        .await
        .map_err(|error| WebdavError(error.to_string()))?;
    let remote_files = list_project_files(&client, project).await?;
    build_transfer_plan(local_root, &remote_files, direction)
}

/// Execute a directional WebDAV transfer for the chosen conflict strategy.
#[allow(clippy::too_many_arguments)]
pub async fn webdav_project_transfer(
    config: &crate::config::Config,
    project: &str,
    local_root: &Path,
    direction: TransferDirection,
    plan: &TransferPlan,
    workspace_id: &str,
    strategy: ConflictStrategy,
    conflict_suffix: &str,
    dry_run: bool,
    verbose: bool,
) -> Result<(), WebdavError> {
    let mut renames: Vec<Transfer> = Vec::new();
    if strategy == ConflictStrategy::KeepBoth {
        for rel_path in &plan.conflicts {
            renames.push(Transfer {
                source_rel: rel_path.clone(),
                dest_rel: conflict_copy_name(rel_path, conflict_suffix),
                create_only: true,
            });
        }
    }

    let overwrite = strategy_overwrites_dest(direction, strategy);
    let mut copies: Vec<Transfer> = plan
        .new
        .iter()
        .map(|rel_path| Transfer {
            source_rel: rel_path.clone(),
            dest_rel: rel_path.clone(),
            create_only: true,
        })
        .collect();
    if overwrite {
        copies.extend(plan.conflicts.iter().map(|rel_path| Transfer {
            source_rel: rel_path.clone(),
            dest_rel: rel_path.clone(),
            create_only: false,
        }));
    }

    let mut transfers: Vec<Transfer> = renames;
    transfers.extend(copies);
    if transfers.is_empty() {
        println!("Nothing to transfer.");
        return Ok(());
    }
    if dry_run {
        println!("Dry run: {} file(s) would be transferred.", transfers.len());
        for transfer in &transfers {
            println!("  {}", transfer.describe());
        }
        return Ok(());
    }

    let client = CloudClient::new(config, &control_plane_base_url(config), Some(workspace_id))
        .await
        .map_err(|error| WebdavError(error.to_string()))?;
    let (transfers, appeared) = if direction == TransferDirection::Push {
        drop_appeared_on_cloud(&client, project, transfers).await?
    } else {
        (transfers, Vec::new())
    };

    let outcome =
        run_transfers(&client, project, local_root, direction, transfers, verbose).await?;

    println!("Transferred {} file(s).", outcome.transferred);
    let mut appeared = appeared;
    appeared.extend(outcome.refused);
    report_appeared(&appeared);
    Ok(())
}

async fn drop_appeared_on_cloud(
    client: &CloudClient,
    project: &str,
    transfers: Vec<Transfer>,
) -> Result<(Vec<Transfer>, Vec<String>), WebdavError> {
    let create_only: BTreeSet<&str> = transfers
        .iter()
        .filter(|transfer| transfer.create_only)
        .map(|transfer| transfer.dest_rel.as_str())
        .collect();
    if create_only.is_empty() {
        return Ok((transfers, Vec::new()));
    }
    let existing: BTreeSet<String> = list_project_files(client, project)
        .await?
        .into_iter()
        .map(|remote| remote.path)
        .collect();
    let mut appeared: Vec<String> = create_only
        .iter()
        .filter(|path| existing.contains(**path))
        .map(|path| (*path).to_owned())
        .collect();
    appeared.sort();
    if appeared.is_empty() {
        return Ok((transfers, Vec::new()));
    }
    let kept: Vec<Transfer> = transfers
        .into_iter()
        .filter(|transfer| !(transfer.create_only && existing.contains(&transfer.dest_rel)))
        .collect();
    Ok((kept, appeared))
}

fn report_appeared(appeared: &[String]) {
    if appeared.is_empty() {
        return;
    }
    println!(
        "{} file(s) appeared on the destination after this transfer was planned and were left untouched:",
        appeared.len()
    );
    for path in appeared {
        println!("  * {path}");
    }
    println!("Re-run to compare them and resolve with --on-conflict.");
}

async fn run_transfers(
    client: &CloudClient,
    project: &str,
    local_root: &Path,
    direction: TransferDirection,
    transfers: Vec<Transfer>,
    verbose: bool,
) -> Result<TransferOutcome, WebdavError> {
    // Transfers sharing a destination run in plan order on one worker; distinct
    // destinations run concurrently up to TRANSFER_CONCURRENCY.
    let mut by_destination: Vec<(String, Vec<Transfer>)> = Vec::new();
    for transfer in transfers {
        match by_destination
            .iter_mut()
            .find(|(dest, _)| *dest == transfer.dest_rel)
        {
            Some((_, group)) => group.push(transfer),
            None => by_destination.push((transfer.dest_rel.clone(), vec![transfer])),
        }
    }
    let groups: Vec<Vec<Transfer>> = by_destination.into_iter().map(|(_, group)| group).collect();
    let queue = std::sync::Arc::new(tokio::sync::Mutex::new(groups.into_iter()));
    let outcome = std::sync::Arc::new(tokio::sync::Mutex::new(TransferOutcome::default()));
    let workers = TRANSFER_CONCURRENCY;

    let mut join_set = tokio::task::JoinSet::new();
    let client = client.clone();
    let project = project.to_owned();
    let local_root = local_root.to_path_buf();
    for _ in 0..workers {
        let queue = queue.clone();
        let outcome = outcome.clone();
        let client = client.clone();
        let project = project.clone();
        let local_root = local_root.clone();
        join_set.spawn(async move {
            loop {
                let group = {
                    let mut guard = queue.lock().await;
                    guard.next()
                };
                let Some(group) = group else {
                    break;
                };
                for transfer in group {
                    if verbose {
                        println!("  {}", transfer.describe());
                    }
                    let written = if direction == TransferDirection::Pull {
                        pull_file(&client, &project, &local_root, &transfer).await?
                    } else {
                        push_file(&client, &project, &local_root, &transfer).await?
                    };
                    let mut guard = outcome.lock().await;
                    if written {
                        guard.transferred += 1;
                    } else {
                        guard.refused.push(transfer.dest_rel.clone());
                    }
                }
            }
            Ok::<(), WebdavError>(())
        });
    }

    let mut failures: Vec<WebdavError> = Vec::new();
    while let Some(result) = join_set.join_next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                failures.push(error);
                join_set.abort_all();
                break;
            }
            Err(error) if error.is_cancelled() => break,
            Err(error) => {
                failures.push(WebdavError(format!("Transfer worker failed: {error}")));
                join_set.abort_all();
                break;
            }
        }
    }
    if !failures.is_empty() {
        let mut outcome = outcome.lock().await;
        outcome.refused.sort();
        let reasons = failures
            .iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(WebdavError(format!(
            "Transfer stopped after {} file(s): {reasons}",
            outcome.transferred
        )));
    }
    let mut outcome = outcome.lock().await;
    outcome.refused.sort();
    Ok(TransferOutcome {
        transferred: outcome.transferred,
        refused: outcome.refused.clone(),
    })
}

async fn pull_file(
    client: &CloudClient,
    project: &str,
    local_root: &Path,
    transfer: &Transfer,
) -> Result<bool, WebdavError> {
    let target = safe_local_path(local_root, &transfer.dest_rel)?;
    if !transfer.create_only {
        refuse_symlink(&target, &transfer.dest_rel)?;
    }
    if let Some(parent) = target.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let temp_path = download_to_temp_file(client, project, &transfer.source_rel, &target).await?;
    let result = if transfer.create_only {
        publish_new(&temp_path, &target)
    } else {
        std::fs::rename(&temp_path, &target)
            .map(|_| true)
            .map_err(|error| WebdavError(format!("Failed to write {}: {error}", transfer.dest_rel)))
    };
    let _ = std::fs::remove_file(&temp_path);
    result
}

async fn download_to_temp_file(
    client: &CloudClient,
    project: &str,
    source_rel: &str,
    target: &Path,
) -> Result<PathBuf, WebdavError> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let mut random = [0u8; 8];
    let _ = getrandom::fill(&mut random);
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let temp_path = parent.join(format!(
        ".{name}.{}.part",
        random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ));
    let result: Result<(), WebdavError> = async {
        let mut file = std::fs::File::create(&temp_path)
            .map_err(|error| WebdavError(format!("Failed to stage {source_rel}: {error}")))?;
        let modified = download_file(client, project, source_rel, &mut file).await?;
        file.flush()
            .map_err(|error| WebdavError(format!("Failed to stage {source_rel}: {error}")))?;
        if let Some(modified) = modified {
            let _ = file.set_modified(modified);
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(temp_path)
}

fn publish_new(temp_path: &Path, target: &Path) -> Result<bool, WebdavError> {
    match std::fs::hard_link(temp_path, target) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => publish_new_without_link(temp_path, target),
    }
}

fn publish_new_without_link(temp_path: &Path, target: &Path) -> Result<bool, WebdavError> {
    let mut target_file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => {
            return Err(WebdavError(format!(
                "Failed to write {}: {error}",
                target.display()
            )));
        }
    };
    let outcome = (|| -> std::io::Result<()> {
        let mut staged = std::fs::File::open(temp_path)?;
        std::io::copy(&mut staged, &mut target_file)?;
        if let Ok(metadata) = staged.metadata()
            && let Ok(modified) = metadata.modified()
        {
            let _ = target_file.set_modified(modified);
        }
        Ok(())
    })();
    match outcome {
        Ok(()) => Ok(true),
        Err(error) => {
            let _ = std::fs::remove_file(target);
            Err(WebdavError(format!(
                "Failed to publish {}: {error}",
                target.display()
            )))
        }
    }
}

async fn push_file(
    client: &CloudClient,
    project: &str,
    local_root: &Path,
    transfer: &Transfer,
) -> Result<bool, WebdavError> {
    let source = safe_local_path(local_root, &transfer.source_rel)?;
    refuse_symlink(&source, &transfer.source_rel)?;
    upload_file(
        client,
        project,
        &transfer.dest_rel,
        &source,
        transfer.create_only,
    )
    .await
}

/// Apply a downloaded file's modification time to a local path.
pub fn apply_modified(path: &Path, modified: Option<SystemTime>) {
    let Some(modified) = modified else {
        return;
    };
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(modified);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn plan_classifies_new_conflicts_dest_only_and_ignored() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        std::fs::write(root.join("new.md"), "hello").expect("write");
        std::fs::write(root.join("same.md"), "same").expect("write");
        std::fs::write(root.join("diff.md"), "local").expect("write");

        let now = SystemTime::now();
        let remote = vec![
            RemoteFile {
                path: "same.md".to_owned(),
                size: 4,
                etag: Some(file_content_hash(&root.join("same.md")).expect("hash")),
                modified: None,
            },
            RemoteFile {
                path: "diff.md".to_owned(),
                size: 5,
                etag: None,
                modified: Some(now - Duration::from_secs(3600)),
            },
            RemoteFile {
                path: "cloud-only.md".to_owned(),
                size: 1,
                etag: None,
                modified: Some(now),
            },
        ];
        let plan = build_transfer_plan(root, &remote, TransferDirection::Pull).expect("plan");
        assert_eq!(plan.new, vec!["cloud-only.md"]);
        assert_eq!(plan.conflicts, vec!["diff.md"]);
        assert_eq!(plan.dest_only, vec!["new.md"]);
        assert!(plan.errors.is_empty(), "{:?}", plan.errors);
    }

    #[test]
    fn safe_local_path_refuses_escape_and_backslashes() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(safe_local_path(dir.path(), "../outside.md").is_err());
        assert!(safe_local_path(dir.path(), "notes\\x.md").is_err());
        assert!(safe_local_path(dir.path(), "/etc/passwd").is_err());
        assert!(safe_local_path(dir.path(), "notes/day.md").is_ok());
    }

    #[test]
    fn file_content_hash_matches_md5() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.md");
        std::fs::write(&path, b"").expect("write");
        assert_eq!(
            file_content_hash(&path).expect("hash"),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
    }
}
