//! Retire harness lifecycle envelopes into the local audit archive.
//!
//! Ported from `basic_memory.hooks.archive`. `hook flush` is an operational WAL
//! sweep, not a memory-authoring path: valid envelopes move to the owner-private
//! `processed/` archive and invalid envelopes stay pending for inspection.

use std::collections::HashSet;
use std::fs;

use super::envelope::envelope_from_json;
use super::inbox;

/// What one local trace sweep did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlushResult {
    /// Pending files examined.
    pub swept: usize,
    /// Newly archived envelopes.
    pub archived: usize,
    /// Valid envelopes whose idempotency key was already archived.
    pub duplicates: usize,
    /// Envelopes that could not be moved.
    pub pending: usize,
    /// Corrupt or future-versioned envelopes left in place.
    pub invalid: usize,
    /// Archived files removed by the retention window.
    pub pruned: usize,
    /// Another sweep held the lock.
    pub skipped: bool,
}

/// Archive the pending lifecycle trace without creating graph notes.
pub fn flush(older_than_days: u64) -> FlushResult {
    let lock = match inbox::try_flush_lock() {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            tracing::debug!("hook flush skipped: another flush holds the inbox lock");
            return FlushResult {
                skipped: true,
                ..FlushResult::default()
            };
        }
        Err(error) => {
            tracing::warn!("hook flush could not lock the inbox: {error}");
            return FlushResult {
                skipped: true,
                ..FlushResult::default()
            };
        }
    };
    let result = flush_locked(older_than_days);
    drop(lock);
    result
}

fn flush_locked(older_than_days: u64) -> FlushResult {
    let mut result = FlushResult::default();
    let mut seen_keys = processed_idempotency_keys();

    for path in inbox::list_envelopes() {
        result.swept += 1;
        let Ok(text) = fs::read_to_string(&path) else {
            // A file can vanish after listing when another process owns it. It is
            // neither corrupt nor proof of a failed archive, so skip it.
            continue;
        };
        let envelope = match envelope_from_json(&text) {
            Ok(envelope) => envelope,
            Err(error) => {
                // Unknown trace must remain observable; never delete or reinterpret it.
                tracing::warn!(
                    "hook flush skipping invalid envelope {}: {error}",
                    path.display()
                );
                result.invalid += 1;
                continue;
            }
        };
        let duplicate = seen_keys.contains(&envelope.idempotency_key);
        if let Err(error) = inbox::mark_processed(&path) {
            tracing::warn!("hook flush could not archive {}: {error}", path.display());
            result.pending += 1;
            continue;
        }
        if duplicate {
            result.duplicates += 1;
        } else {
            seen_keys.insert(envelope.idempotency_key);
            result.archived += 1;
        }
    }

    result.pruned = inbox::prune_processed(older_than_days);
    if let Err(error) = inbox::record_flush(None) {
        tracing::warn!("hook flush could not record its timestamp: {error}");
    }
    result
}

fn processed_idempotency_keys() -> HashSet<String> {
    let Ok(entries) = fs::read_dir(inbox::processed_dir()) else {
        return HashSet::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.path().is_file() && entry.path().extension().is_some_and(|ext| ext == "json")
        })
        .filter_map(|entry| fs::read_to_string(entry.path()).ok())
        .filter_map(|text| envelope_from_json(&text).ok())
        .map(|envelope| envelope.idempotency_key)
        .collect()
}
