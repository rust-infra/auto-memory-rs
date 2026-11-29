//! The harness event inbox: an append-only local WAL (SPEC-55).
//!
//! Ported from `basic_memory.hooks.inbox` and `basic_memory.hooks.archive`. One
//! JSON file per envelope, named `<uuid7>.json` so filename order is capture
//! order. The inbox lives under the Auto Memory config directory, not a plugin
//! directory, so uninstalling a harness plugin cannot delete captured trace.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::envelope::{Envelope, envelope_to_json, now_iso8601, uuid7_unix_ms};

/// Pending envelopes live here.
pub const INBOX_DIR_NAME: &str = "inbox";
/// Archived envelopes live here.
pub const PROCESSED_DIR_NAME: &str = "processed";
/// Last successful flush marker.
pub const LAST_FLUSH_FILE_NAME: &str = ".last-flush";
/// Non-blocking sweep lock.
pub const FLUSH_LOCK_FILE_NAME: &str = ".flush.lock";
/// Default retention window for archived envelopes.
pub const DEFAULT_RETENTION_DAYS: u64 = 30;

/// The per-user Auto Memory state directory.
///
/// `AUTO_MEMORY_CONFIG_DIR` wins (it *is* the Auto Memory directory, like the
/// reference's `BASIC_MEMORY_CONFIG_DIR`), then `XDG_CONFIG_HOME`, then
/// `~/.config`; the final segment is `auto-memory`.
pub fn data_dir() -> PathBuf {
    if let Some(value) = std::env::var_os("AUTO_MEMORY_CONFIG_DIR")
        && !value.is_empty()
    {
        return PathBuf::from(value);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("auto-memory")
}

/// The pending-envelope directory.
pub fn inbox_dir() -> PathBuf {
    data_dir().join(INBOX_DIR_NAME)
}

/// The archived-envelope directory.
pub fn processed_dir() -> PathBuf {
    inbox_dir().join(PROCESSED_DIR_NAME)
}

/// Append an envelope to the inbox atomically.
///
/// A tmp file plus rename means a crash mid-write leaves only `*.json.tmp`,
/// which [`list_envelopes`] never picks up.
pub fn write_envelope(envelope: &Envelope) -> io::Result<PathBuf> {
    write_envelope_in(&inbox_dir(), envelope)
}

fn write_envelope_in(directory: &Path, envelope: &Envelope) -> io::Result<PathBuf> {
    ensure_private_dir(directory)?;
    let target = directory.join(format!("{}.json", envelope.id));
    let tmp = directory.join(format!("{}.json.tmp", envelope.id));
    let text = envelope_to_json(envelope).map_err(io::Error::other)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    secure_file(&tmp)?;
    fs::rename(&tmp, &target)?;
    Ok(target)
}

/// Pending envelopes in capture order (UUIDv7 filenames sort chronologically).
pub fn list_envelopes() -> Vec<PathBuf> {
    list_envelopes_in(&inbox_dir())
}

fn list_envelopes_in(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
}

/// Retire one envelope into the local audit archive.
///
/// Tolerant of a concurrent sweep that already retired it: a missing source
/// with the destination present is a success, not a mid-sweep abort.
pub fn mark_processed(path: &Path) -> io::Result<PathBuf> {
    mark_processed_in(&processed_dir(), path)
}

fn mark_processed_in(directory: &Path, path: &Path) -> io::Result<PathBuf> {
    ensure_private_dir(directory)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "envelope has no file name"))?;
    let destination = directory.join(name);
    match fs::rename(path, &destination) {
        Ok(()) => Ok(destination),
        Err(error) if error.kind() == io::ErrorKind::NotFound && destination.exists() => {
            Ok(destination)
        }
        Err(error) => Err(error),
    }
}

/// Delete archived envelopes older than the retention window.
///
/// Age comes from the UUIDv7 timestamp in the filename, never the file mtime;
/// names that are not UUIDv7 are left alone because retention must not eat data
/// it does not understand.
pub fn prune_processed(older_than_days: u64) -> usize {
    prune_dir(&processed_dir(), older_than_days)
}

fn prune_dir(directory: &Path, older_than_days: u64) -> usize {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64);
    prune_dir_at(directory, older_than_days, now_ms)
}

/// `prune_dir` with an explicit clock, so retention tests are not tied to the
/// millisecond boundary between writing and pruning.
fn prune_dir_at(directory: &Path, older_than_days: u64, now_ms: u64) -> usize {
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    let cutoff_ms = now_ms.saturating_sub(older_than_days.saturating_mul(86_400_000));
    let mut removed = 0;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() || path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Some(captured_ms) = uuid7_unix_ms(stem) else {
            continue;
        };
        if captured_ms < cutoff_ms && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Stamp the last successful flush time for `hook status`.
pub fn record_flush(ts: Option<&str>) -> io::Result<()> {
    ensure_private_dir(&inbox_dir())?;
    let marker = inbox_dir().join(LAST_FLUSH_FILE_NAME);
    fs::write(&marker, ts.map(str::to_owned).unwrap_or_else(now_iso8601))?;
    secure_file(&marker)
}

/// Return the last recorded flush timestamp, or `None` if never flushed.
pub fn last_flush() -> Option<String> {
    fs::read_to_string(inbox_dir().join(LAST_FLUSH_FILE_NAME))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// The number of archived envelopes.
pub fn archived_count() -> usize {
    fs::read_dir(processed_dir())
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.path().is_file()
                        && entry.path().extension().is_some_and(|ext| ext == "json")
                })
                .count()
        })
        .unwrap_or(0)
}

/// Hold an exclusive advisory lock over the inbox for one sweep.
///
/// `Ok(None)` means another flush holds it: a second sweep skips rather than
/// blocks, because the holder processes the whole inbox. The kernel releases
/// the lock on process death, so a crashed flush cannot strand it.
pub fn try_flush_lock() -> io::Result<Option<FlushLock>> {
    ensure_private_dir(&inbox_dir())?;
    let path = inbox_dir().join(FLUSH_LOCK_FILE_NAME);
    lock_file(&path)
}

/// An acquired flush lock; releasing is dropping it.
pub struct FlushLock {
    #[cfg(unix)]
    file: File,
    #[cfg(not(unix))]
    path: PathBuf,
}

#[cfg(unix)]
fn lock_file(path: &Path) -> io::Result<Option<FlushLock>> {
    use std::os::fd::AsRawFd;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    secure_file(path)?;
    // SAFETY: `file` owns a valid descriptor for the duration of the call.
    let acquired = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if acquired == 0 {
        return Ok(Some(FlushLock { file }));
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => Ok(None),
        _ => Err(error),
    }
}

#[cfg(not(unix))]
fn lock_file(path: &Path) -> io::Result<Option<FlushLock>> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(_) => Ok(Some(FlushLock {
            path: path.to_path_buf(),
        })),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
impl Drop for FlushLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        // SAFETY: the descriptor is still owned by `self.file`.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(not(unix))]
impl Drop for FlushLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    secure_dir(path)
}

#[cfg(unix)]
fn secure_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn secure_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn secure_file(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn secure_file(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value};

    use super::*;
    use crate::hooks::envelope::{ACTOR_RUNTIME, NewEnvelope, SESSION_STARTED, create_envelope};

    fn envelope(ts: &str) -> Envelope {
        let mut payload = Map::new();
        payload.insert("trigger".to_owned(), Value::String("startup".to_owned()));
        create_envelope(
            NewEnvelope {
                source: "codex",
                event: SESSION_STARTED,
                session_id: "s1",
                cwd: "/tmp/x",
                project_hint: "oracle",
                turn_id: None,
                ts: Some(ts),
                actor: ACTOR_RUNTIME,
                caused_by: None,
            },
            payload,
        )
        .expect("create")
    }

    #[test]
    fn atomic_write_publishes_only_json_and_orders_by_id() {
        let root = tempfile::tempdir().expect("root");
        let first =
            write_envelope_in(root.path(), &envelope("2026-07-15T10:00:00+00:00")).expect("write");
        let second =
            write_envelope_in(root.path(), &envelope("2026-07-15T10:00:01+00:00")).expect("write");
        assert!(first.is_file() && second.is_file());
        assert!(
            fs::read_dir(root.path())
                .expect("read")
                .filter_map(Result::ok)
                .all(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        );
        let listed = list_envelopes_in(root.path());
        assert_eq!(listed.len(), 2);
        assert_eq!(listed, {
            let mut sorted = vec![first, second];
            sorted.sort();
            sorted
        });
    }

    #[test]
    fn mark_processed_is_idempotent_and_prune_uses_uuid_timestamp() {
        let root = tempfile::tempdir().expect("root");
        let inbox = root.path().join("inbox");
        let processed = inbox.join("processed");
        let fresh =
            write_envelope_in(&inbox, &envelope("2026-07-15T10:00:00+00:00")).expect("write");
        let archived = mark_processed_in(&processed, &fresh).expect("archive");
        assert!(archived.is_file() && !fresh.exists());
        assert_eq!(
            mark_processed_in(&processed, &fresh).expect("idempotent"),
            archived
        );
        // A fresh UUID names today, so a 30-day window keeps it.
        assert_eq!(prune_dir(&processed, 30), 0);
        // Zero days prunes everything older than now. Use the archived UUID's own
        // timestamp plus one millisecond so the assertion does not race the clock.
        let captured_ms = archived
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(uuid7_unix_ms)
            .expect("uuid7 timestamp");
        assert_eq!(prune_dir_at(&processed, 0, captured_ms + 1), 1);
        assert!(!archived.exists());
    }

    #[test]
    fn non_uuid_and_non_json_files_are_never_pruned_or_listed() {
        let root = tempfile::tempdir().expect("root");
        let keep = root.path().join("note.txt");
        fs::write(&keep, "keep").expect("write");
        assert_eq!(prune_dir(root.path(), 0), 0);
        assert!(keep.exists());
        assert!(list_envelopes_in(root.path()).is_empty());
    }

    #[test]
    fn flush_lock_is_exclusive_and_released_on_drop() {
        let root = tempfile::tempdir().expect("root");
        let path = root.path().join("flush.lock");
        let first = lock_file(&path).expect("lock").expect("acquired");
        assert!(lock_file(&path).expect("lock").is_none());
        drop(first);
        assert!(lock_file(&path).expect("lock").is_some());
    }
}
