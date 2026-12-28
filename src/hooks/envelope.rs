//! SPEC-55 producer envelopes for harness lifecycle events.
//!
//! Ported from `basic_memory.hooks.envelope`. An envelope is trace, not memory:
//! it records stable lifecycle identity in a durable local WAL and is never
//! promoted into the graph. Parsing is strict — an unknown field, a wrong
//! scalar type, or a future `envelope_version` is an error the archive sweep
//! reports instead of silently misreading.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The envelope contract version this build writes and accepts.
pub const ENVELOPE_VERSION: u32 = 1;

/// A session began (or resumed, or finished compacting).
pub const SESSION_STARTED: &str = "session_started";
/// Compaction is imminent.
pub const COMPACTION_IMMINENT: &str = "compaction_imminent";
/// A session ended.
pub const SESSION_ENDED: &str = "session_ended";

/// The v0 event registry exposed through supported harness hooks.
pub const V0_EVENTS: [&str; 3] = [SESSION_STARTED, COMPACTION_IMMINENT, SESSION_ENDED];

/// Promotion ladder: agents propose memory; they do not silently create it.
pub const PROMOTION_RAW: &str = "raw";
/// Actor when the harness runtime itself produced the event.
pub const ACTOR_RUNTIME: &str = "runtime";

/// One normalized lifecycle record (SPEC-55 Contract 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    /// UUIDv7; doubles as the inbox filename and `caused_by` target.
    pub id: String,
    /// SPEC-55 source id (`claude-code`, `codex`, `pi`, `tact`, `deepseek`,
    /// `antigravity`, `omp`).
    pub source: String,
    /// One of [`V0_EVENTS`].
    pub event: String,
    /// Opaque, surface-defined session id.
    pub source_session_id: String,
    /// ISO 8601 capture time.
    pub ts: String,
    /// Harness working directory.
    pub cwd: String,
    /// Mapping at capture time; trace only, never an implicit write route.
    pub project_hint: String,
    /// `sha256(source:session:event:ts-to-minute)[:16]`.
    pub idempotency_key: String,
    /// Contract version.
    #[serde(default = "default_envelope_version")]
    pub envelope_version: u32,
    /// Harness turn id, when known.
    pub source_turn_id: Option<String>,
    /// `runtime`, `user`, or a routine name.
    #[serde(default = "default_actor")]
    pub actor: String,
    /// Id of the triggering event, when known.
    pub caused_by: Option<String>,
    /// `raw` until a consumer promotes it.
    #[serde(default = "default_promotion_status")]
    pub promotion_status: String,
    /// Bounded lifecycle metadata only.
    #[serde(default)]
    pub payload: Map<String, Value>,
}

fn default_envelope_version() -> u32 {
    ENVELOPE_VERSION
}

fn default_actor() -> String {
    ACTOR_RUNTIME.to_owned()
}

fn default_promotion_status() -> String {
    PROMOTION_RAW.to_owned()
}

/// Deterministic key from `(source, session, event, timestamp-minute)`.
///
/// Repeated hooks in the same minute for the same session+event dedupe without
/// persistent bookkeeping; two hooks a minute apart are distinct events.
pub fn idempotency_key(source: &str, session_id: &str, event: &str, ts: &str) -> String {
    let minute_key = ts.get(..16).unwrap_or(ts);
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hasher.update(b":");
    hasher.update(session_id.as_bytes());
    hasher.update(b":");
    hasher.update(event.as_bytes());
    hasher.update(b":");
    hasher.update(minute_key.as_bytes());
    let digest = hasher.finalize();
    hex(&digest[..8])
}

/// Normalized inputs for [`create_envelope`].
#[derive(Debug, Clone, Copy)]
pub struct NewEnvelope<'a> {
    /// SPEC-55 source id.
    pub source: &'a str,
    /// One of [`V0_EVENTS`].
    pub event: &'a str,
    /// Opaque harness session id.
    pub session_id: &'a str,
    /// Harness working directory.
    pub cwd: &'a str,
    /// Mapping at capture time.
    pub project_hint: &'a str,
    /// Harness turn id, when known.
    pub turn_id: Option<&'a str>,
    /// Capture timestamp; defaults to now.
    pub ts: Option<&'a str>,
    /// `runtime`, `user`, or a routine name.
    pub actor: &'a str,
    /// Id of the triggering event, when known.
    pub caused_by: Option<&'a str>,
}

/// Build a producer envelope from normalized hook inputs.
pub fn create_envelope(
    input: NewEnvelope<'_>,
    payload: Map<String, Value>,
) -> Result<Envelope, String> {
    if !V0_EVENTS.contains(&input.event) {
        return Err(format!(
            "unknown event {:?}; v0 supports {V0_EVENTS:?}",
            input.event
        ));
    }
    let resolved_ts = input.ts.map(str::to_owned).unwrap_or_else(now_iso8601);
    Ok(Envelope {
        id: uuid7(),
        source: input.source.to_owned(),
        event: input.event.to_owned(),
        source_session_id: input.session_id.to_owned(),
        idempotency_key: idempotency_key(input.source, input.session_id, input.event, &resolved_ts),
        ts: resolved_ts,
        cwd: input.cwd.to_owned(),
        project_hint: input.project_hint.to_owned(),
        envelope_version: ENVELOPE_VERSION,
        source_turn_id: input.turn_id.map(str::to_owned),
        actor: input.actor.to_owned(),
        caused_by: input.caused_by.map(str::to_owned),
        promotion_status: PROMOTION_RAW.to_owned(),
        payload,
    })
}

/// Serialize an envelope to compact JSON for inbox storage.
pub fn envelope_to_json(envelope: &Envelope) -> Result<String, String> {
    serde_json::to_string(envelope).map_err(|error| error.to_string())
}

/// Parse an inbox file, failing fast on junk or a future contract version.
pub fn envelope_from_json(text: &str) -> Result<Envelope, String> {
    let envelope: Envelope = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if envelope.envelope_version != ENVELOPE_VERSION {
        return Err(format!(
            "unsupported envelope_version {:?}",
            envelope.envelope_version
        ));
    }
    if !V0_EVENTS.contains(&envelope.event.as_str()) {
        return Err(format!("unknown event {:?}", envelope.event));
    }
    if envelope.id.is_empty() || uuid7_unix_ms(&envelope.id).is_none() {
        return Err(format!("invalid envelope id {:?}", envelope.id));
    }
    Ok(envelope)
}

/// The UTC capture time in the reference's `isoformat(timespec="seconds")` shape.
pub fn now_iso8601() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn uuid7() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Extract the millisecond capture timestamp from a UUIDv7 string.
///
/// Only version 7 carries a timestamp in those bits; another version is not an
/// age, so callers treat `None` as "not a UUIDv7 filename" and never prune it.
pub fn uuid7_unix_ms(value: &str) -> Option<u64> {
    let uuid = uuid::Uuid::parse_str(value).ok()?;
    // RFC 9562: the top 48 bits of a v7 UUID are the Unix millisecond timestamp.
    (uuid.get_version_num() == 7).then_some((uuid.as_u128() >> 80) as u64)
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> Map<String, Value> {
        let mut payload = Map::new();
        payload.insert("trigger".to_owned(), Value::String("compact".to_owned()));
        payload
    }

    #[test]
    fn idempotency_uses_the_minute_and_sixteen_hex_characters() {
        let first = idempotency_key("codex", "s1", SESSION_STARTED, "2026-07-15T10:00:01+00:00");
        let same = idempotency_key("codex", "s1", SESSION_STARTED, "2026-07-15T10:00:59+00:00");
        let next = idempotency_key("codex", "s1", SESSION_STARTED, "2026-07-15T10:01:00+00:00");
        assert_eq!(first, same);
        assert_ne!(first, next);
        assert_eq!(first.len(), 16);
    }

    #[test]
    fn envelope_round_trips_and_rejects_unknown_fields_or_versions() {
        let envelope = create_envelope(
            NewEnvelope {
                source: "codex",
                event: SESSION_STARTED,
                session_id: "s1",
                cwd: "/tmp/x",
                project_hint: "oracle",
                turn_id: Some("t1"),
                ts: Some("2026-07-15T10:00:00+00:00"),
                actor: ACTOR_RUNTIME,
                caused_by: None,
            },
            payload(),
        )
        .expect("create");
        let json = envelope_to_json(&envelope).expect("serialize");
        assert!(!json.contains('\n'));
        let parsed = envelope_from_json(&json).expect("parse");
        assert_eq!(parsed, envelope);
        assert!(uuid7_unix_ms(&envelope.id).is_some());

        let mut value: Value = serde_json::from_str(&json).expect("value");
        value["envelope_version"] = Value::from(2);
        let error = envelope_from_json(&value.to_string()).expect_err("future version");
        assert!(error.contains("unsupported envelope_version"), "{error}");

        let mut value: Value = serde_json::from_str(&json).expect("value");
        value["extra"] = Value::Bool(true);
        assert!(envelope_from_json(&value.to_string()).is_err());
    }

    #[test]
    fn uuid7_unix_ms_rejects_non_v7_and_bad_shapes() {
        assert_eq!(uuid7_unix_ms("not-a-uuid"), None);
        assert_eq!(uuid7_unix_ms("00000000-0000-4000-8000-000000000000"), None);
        let envelope = create_envelope(
            NewEnvelope {
                source: "codex",
                event: SESSION_STARTED,
                session_id: "s1",
                cwd: "/tmp/x",
                project_hint: "oracle",
                turn_id: None,
                ts: None,
                actor: ACTOR_RUNTIME,
                caused_by: None,
            },
            Map::new(),
        )
        .expect("create");
        assert_eq!(envelope.id.len(), 36);
    }
}
