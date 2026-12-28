//! WebDAV upload of local files or directories to a cloud project.
//!
//! Mirrors `basic_memory.cli.commands.cloud.upload`: walks the local path,
//! filters with the global `.bmignore` and optionally `.gitignore`, skips
//! archive files, and `PUT`s every remaining file to `/webdav/{project}/{path}`
//! carrying an `X-OC-Mtime` header. Dry runs print what would be uploaded
//! without contacting the cloud.

use std::path::{Path, PathBuf};

use crate::cloud::ignore::{load_gitignore_patterns, should_ignore_path};
use crate::cloud::webdav::webdav_path;
use crate::cloud::{CloudClient, CloudResult};

/// Archive file extensions skipped during upload.
pub const ARCHIVE_EXTENSIONS: &[&str] = &[
    ".zip", ".tar", ".gz", ".bz2", ".xz", ".7z", ".rar", ".tgz", ".tbz2",
];

/// Whether `path` has an archive extension.
pub fn is_archive_file(path: &Path) -> bool {
    path.extension()
        .map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase()))
        .is_some_and(|extension| ARCHIVE_EXTENSIONS.contains(&extension.as_str()))
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Collect the files to upload from `directory`, applying the ignore rules.
pub fn get_files_to_upload(
    directory: &Path,
    verbose: bool,
    use_gitignore: bool,
) -> Vec<(PathBuf, String)> {
    let ignore_patterns = load_gitignore_patterns(directory, use_gitignore);
    if verbose {
        let gitignore_path = directory.join(".gitignore");
        let gitignore_exists = gitignore_path.exists() && use_gitignore;
        println!("\nScanning directory: {}", directory.display());
        println!("Using .bmignore: Yes");
        println!(
            "Using .gitignore: {}",
            if gitignore_exists { "Yes" } else { "No" }
        );
        println!("Ignore patterns loaded: {}", ignore_patterns.len());
        if !ignore_patterns.is_empty() && ignore_patterns.len() <= 20 {
            let mut sorted = ignore_patterns.clone();
            sorted.sort();
            println!("Patterns: {}", sorted.join(", "));
        }
        println!();
    }

    let mut files = Vec::new();
    let mut ignored_files: Vec<String> = Vec::new();
    let mut stack = vec![directory.to_path_buf()];
    while let Some(root_path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&root_path) else {
            continue;
        };
        let mut children: Vec<(PathBuf, bool)> = entries
            .flatten()
            .map(|entry| {
                let path = entry.path();
                let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
                (path, is_dir)
            })
            .collect();
        children.sort_by(|a, b| a.0.cmp(&b.0));

        let mut filtered_dirs = Vec::new();
        for (path, is_dir) in children {
            let relative = path
                .strip_prefix(directory)
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if is_dir {
                if should_ignore_path(&path, directory, &ignore_patterns) {
                    if verbose {
                        println!("  [IGNORED DIR] {relative}/");
                    }
                } else {
                    filtered_dirs.push(path);
                }
                continue;
            }
            if should_ignore_path(&path, directory, &ignore_patterns) {
                ignored_files.push(relative.clone());
                if verbose {
                    println!("  [IGNORED] {relative}");
                }
                continue;
            }
            if verbose {
                println!("  [INCLUDE] {relative}");
            }
            files.push((path, relative));
        }
        // Reverse so the stack pops directories in ascending order.
        filtered_dirs.reverse();
        stack.extend(filtered_dirs);
    }

    if verbose {
        println!("\nSummary:");
        println!("  Files to upload: {}", files.len());
        println!("  Files ignored: {}", ignored_files.len());
    }
    files
}

/// Upload a local file or directory to `project_name` through WebDAV.
///
/// Returns `true` on success. When `dry_run` is set no client is required and
/// nothing is sent.
pub async fn upload_path(
    local_path: &Path,
    project_name: &str,
    verbose: bool,
    use_gitignore: bool,
    dry_run: bool,
    client: Option<&CloudClient>,
) -> bool {
    let resolved = std::fs::canonicalize(local_path).unwrap_or_else(|_| local_path.to_path_buf());
    if !resolved.exists() {
        println!("Error: Path does not exist: {}", resolved.display());
        return false;
    }
    let is_file = resolved.is_file();
    let files_to_upload: Vec<(PathBuf, String)> = if is_file {
        let name = resolved
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if verbose {
            println!("Uploading single file: {name}");
        }
        vec![(resolved.clone(), name)]
    } else {
        get_files_to_upload(&resolved, verbose, use_gitignore)
    };

    if files_to_upload.is_empty() {
        println!("No files found to upload");
        if verbose {
            println!(
                "\nTip: Use --verbose to see which files are being filtered, \
                 or --no-gitignore to skip .gitignore patterns"
            );
        }
        return true;
    }

    println!("Found {} file(s) to upload", files_to_upload.len());
    let total_bytes: u64 = files_to_upload
        .iter()
        .filter_map(|(path, _)| std::fs::metadata(path).ok().map(|meta| meta.len()))
        .sum();
    let mut skipped_count = 0usize;

    if dry_run {
        println!("\nFiles that would be uploaded:");
        for (file_path, relative_path) in &files_to_upload {
            if is_archive_file(file_path) {
                println!("  [SKIP] {relative_path} (archive file)");
                skipped_count += 1;
                continue;
            }
            let size = std::fs::metadata(file_path)
                .map(|meta| meta.len())
                .unwrap_or(0);
            println!("  {relative_path} ({})", format_size(size));
        }
    } else {
        let Some(client) = client else {
            println!("Upload failed: no cloud client configured");
            return false;
        };
        for (index, (file_path, relative_path)) in files_to_upload.iter().enumerate() {
            let position = index + 1;
            if is_archive_file(file_path) {
                println!(
                    "Skipping archive file: {relative_path} ({position}/{})",
                    files_to_upload.len()
                );
                skipped_count += 1;
                continue;
            }
            let remote_path = webdav_path(project_name, relative_path);
            println!(
                "Uploading {relative_path} ({position}/{})",
                files_to_upload.len()
            );
            let mtime = std::fs::metadata(file_path)
                .ok()
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            let content = match std::fs::read(file_path) {
                Ok(content) => content,
                Err(error) => {
                    println!("Upload failed: {error}");
                    return false;
                }
            };
            let result = upload_bytes(
                client,
                &remote_path,
                content,
                &[("X-OC-Mtime".to_owned(), mtime.to_string())],
            )
            .await;
            if let Err(error) = result {
                println!("Upload failed: {error}");
                return false;
            }
        }
    }

    let uploaded_count = files_to_upload.len() - skipped_count;
    if dry_run {
        println!(
            "\nTotal: {uploaded_count} file(s) ({})",
            format_size(total_bytes)
        );
        if skipped_count > 0 {
            println!("  Would skip {skipped_count} archive file(s)");
        }
    } else {
        println!(
            "✓ Upload complete: {uploaded_count} file(s) ({})",
            format_size(total_bytes)
        );
        if skipped_count > 0 {
            println!("  Skipped {skipped_count} archive file(s)");
        }
    }
    true
}

/// `PUT` raw bytes to a WebDAV path with the given extra headers.
pub async fn upload_bytes(
    client: &CloudClient,
    remote_path: &str,
    content: Vec<u8>,
    headers: &[(String, String)],
) -> CloudResult<()> {
    let mut request = client.request(reqwest::Method::PUT, remote_path);
    for (key, value) in headers {
        request = request.header(key.as_str(), value.as_str());
    }
    let response =
        request
            .body(content)
            .send()
            .await
            .map_err(|error| crate::cloud::CloudApiError::Api {
                message: format!("Upload failed: {error}"),
                status_code: None,
                detail: None,
            })?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let text = response.text().await.unwrap_or_default();
    Err(crate::cloud::CloudApiError::Api {
        message: format!("Upload failed: HTTP {} - {}", status.as_u16(), text),
        status_code: Some(status.as_u16()),
        detail: None,
    })
}
