//! Best-effort lifecycle capture into the SPEC-55 inbox.
//!
//! Capture is deliberately dumb: it records bounded lifecycle metadata before
//! the brief or checkpoint gates run, so an unmapped or transcript-less session
//! is still trace worth keeping. A capture failure must never affect the hook's
//! advisory output, so every error is only a warning.

use std::path::Path;

use serde_json::{Map, Value};

use super::envelope::{ACTOR_RUNTIME, NewEnvelope, create_envelope};
use super::event::NormalizedHookEvent;
use super::inbox;
use super::settings::Settings;

/// Capture one lifecycle event when `captureEvents` is enabled.
///
/// The setting is a strict JSON boolean: a hand-edited string like `"false"`
/// does not enable recording.
pub fn capture(
    event: &NormalizedHookEvent,
    settings: &Settings,
    mapping_dir: &Path,
    capture_folder: &str,
) {
    if !settings.capture_events {
        return;
    }

    let mut payload = Map::new();
    if let Some(trigger) = event.trigger.as_deref().filter(|value| !value.is_empty()) {
        payload.insert("trigger".to_owned(), Value::String(trigger.to_owned()));
    }
    if let Some(model) = event.model.as_deref().filter(|value| !value.is_empty()) {
        payload.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    if !capture_folder.is_empty() {
        payload.insert(
            "capture_folder".to_owned(),
            Value::String(capture_folder.to_owned()),
        );
    }

    let session_id = if event.session_id.is_empty() {
        "unknown"
    } else {
        event.session_id.as_str()
    };
    let cwd = if event.cwd.is_empty() {
        mapping_dir.to_string_lossy().into_owned()
    } else {
        event.cwd.clone()
    };
    let project_hint = settings.primary_project.as_deref().unwrap_or_default();

    let envelope = match create_envelope(
        NewEnvelope {
            source: event.source,
            event: event.event.as_str(),
            session_id,
            cwd: &cwd,
            project_hint,
            turn_id: event.turn_id.as_deref(),
            ts: None,
            actor: ACTOR_RUNTIME,
            caused_by: None,
        },
        payload,
    ) {
        Ok(envelope) => envelope,
        Err(error) => {
            tracing::warn!("hook envelope capture failed: {error}");
            return;
        }
    };

    if let Err(error) = inbox::write_envelope(&envelope) {
        tracing::warn!("hook envelope capture failed: {error}");
        eprintln!("auto-memory hook: envelope capture failed: {error}");
    }
}
