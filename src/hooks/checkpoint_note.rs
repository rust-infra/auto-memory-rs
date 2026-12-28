//! Extractive pre-compaction checkpoints and transcript parsing.
//!
//! Ported from `basic_memory.cli.commands.hook._checkpoint_note` and
//! `_transcript_turns`. Claude Code, Pi, and omp deliver `PreCompact` stdout to
//! the model, so a session with a mapped project gets an extractive note before
//! the transcript is summarized. No model call is made: the opening request and
//! the last few user turns (or the host-supplied turn list) are lifted verbatim.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use chrono::{SecondsFormat, Utc};
use serde_json::{Map, Value};
use serde_yaml_ng::Value as YamlValue;
use sha2::{Digest, Sha256};

use crate::application::note::{NoteMetadata, NoteService};
use crate::indexing::IndexOptions;
use crate::storage::Store;
use crate::storage::records::ProjectRow;

use super::event::NormalizedHookEvent;
use super::profiles::{CODING_SESSION_PROFILE, Harness, HarnessProfile};
use super::settings::Settings;

/// One real human or assistant turn from a JSONL transcript.
pub type TranscriptTurn = (String, String);

/// Extract the Pi extension's normalized turns from the hook payload.
///
/// Pi's packaged extension sends `turns: [{role, text}, …]` directly instead
/// of relying on a stable transcript JSONL layout. Empty or malformed entries
/// are skipped, matching the fail-open hook contract.
pub fn payload_turns(payload: &Value) -> Vec<TranscriptTurn> {
    let Some(turns) = payload.get("turns").and_then(Value::as_array) else {
        return Vec::new();
    };
    turns
        .iter()
        .filter_map(|turn| {
            let object = turn.as_object()?;
            let role = object.get("role").and_then(Value::as_str)?;
            if !matches!(role, "user" | "assistant") {
                return None;
            }
            let text = object.get("text").and_then(Value::as_str)?.trim();
            if text.is_empty() {
                return None;
            }
            Some((role.to_owned(), text.to_owned()))
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Extract `(role, text)` turns from a harness JSONL transcript.
///
/// Injected/meta frames and tool results are skipped. Claude stores a top-level
/// `message`; Codex stores messages under `response_item.payload` with
/// `input_text`/`output_text` blocks. Codex transcripts are not a stable public
/// API, so that branch is deliberately narrow and fixture-backed.
pub fn transcript_turns(path: &str, harness: Harness) -> Vec<TranscriptTurn> {
    if path.is_empty() {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut collected = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };
        let message = if harness == Harness::Codex {
            let Some(payload) = object.get("payload").and_then(Value::as_object) else {
                continue;
            };
            if object.get("type").and_then(Value::as_str) != Some("response_item")
                || payload.get("type").and_then(Value::as_str) != Some("message")
            {
                continue;
            }
            payload
        } else {
            if object
                .get("isMeta")
                .is_some_and(|value| !matches!(value, Value::Null | Value::Bool(false)))
                || object.contains_key("toolUseResult")
            {
                continue;
            }
            object
                .get("message")
                .and_then(Value::as_object)
                .unwrap_or(object)
        };
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .or_else(|| object.get("type").and_then(Value::as_str));
        if !matches!(role, Some("user" | "assistant")) {
            continue;
        }
        let text = text_of(message.get("content")).trim().to_owned();
        if !text.is_empty() {
            collected.push((role.expect("checked").to_owned(), text));
        }
    }
    collected
}

fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| {
                let block = block.as_object()?;
                let kind = block.get("type").and_then(Value::as_str)?;
                if !matches!(kind, "text" | "input_text" | "output_text") {
                    return None;
                }
                block.get("text").and_then(Value::as_str)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The minimal Git context a coding checkpoint records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodingContext {
    /// Stable repository configured in the mapping.
    pub repository: String,
    /// Git top-level directory, POSIX form.
    pub repo_root: String,
    /// Current branch.
    pub branch: String,
    /// Current commit.
    pub git_sha: String,
    /// Current branch's pull request, when `gh` resolves one.
    pub pull_request: Option<PullRequestContext>,
}

/// The subset of `gh pr view` a checkpoint records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestContext {
    /// PR number.
    pub number: u64,
    /// PR title.
    pub title: String,
    /// PR URL.
    pub url: String,
    /// PR state, lowercased.
    pub state: String,
    /// Base branch.
    pub base_branch: String,
    /// Head branch.
    pub head_branch: String,
}

/// A checkpoint note ready for [`NoteService`].
#[derive(Debug, Clone)]
pub struct CheckpointDraft {
    /// Note title, also the filename stem.
    pub title: String,
    /// Markdown body.
    pub body: String,
    /// Frontmatter metadata.
    pub metadata: NoteMetadata,
    /// Frontmatter `type`.
    pub note_type: String,
    /// Frontmatter tags.
    pub tags: Vec<String>,
    /// Folder below the project root.
    pub directory: String,
}

/// Build the extractive checkpoint note.
pub fn build_checkpoint(
    profile: &HarnessProfile,
    event: &NormalizedHookEvent,
    conversation: &[TranscriptTurn],
    primary: &str,
    working_directory: &str,
    settings: &Settings,
) -> Result<CheckpointDraft, String> {
    let user_messages: Vec<&str> = conversation
        .iter()
        .filter(|(role, _)| role == "user")
        .map(|(_, text)| text.as_str())
        .collect();
    let opening = user_messages
        .first()
        .ok_or_else(|| "transcript has no user turn".to_owned())?;
    let is_turn_payload = matches!(profile.source, "pi" | "omp");
    let recent_thread: Vec<String> = if is_turn_payload {
        conversation
            .iter()
            .map(|(role, message)| format!("**{role}:** {message}"))
            .collect()
    } else {
        user_messages
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|message| clip(message, 200))
            .collect()
    };

    let now = Utc::now();
    let iso = now.to_rfc3339_opts(SecondsFormat::Secs, false);
    let title = if is_turn_payload {
        // Pi and omp reuse one stable title per session branch and overwrite it
        // on each settled/compaction checkpoint, so the same thread never leaves
        // a trail of near-identical extractive notes.
        let label = if profile.source == "omp" { "OMP" } else { "Pi" };
        let identity_error = format!("{label} checkpoints require session and branch identity");
        let branch_id = event
            .turn_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| identity_error.clone())?;
        if event.session_id.is_empty() {
            return Err(identity_error);
        }
        let identity = serde_json::to_string(&[event.session_id.as_str(), branch_id])
            .expect("a pair of strings always serializes");
        format!(
            "{} {}",
            profile.checkpoint_title_prefix,
            sha256_hex(identity.as_bytes())
        )
    } else {
        format!(
            "{} {} — {}",
            profile.checkpoint_title_prefix,
            now.format("%Y-%m-%d %H:%M:%S"),
            clip(opening, 40)
        )
    };

    let coding = if settings.is_coding() {
        Some(coding_context(settings, working_directory)?)
    } else {
        None
    };

    let mut metadata = vec![
        ("status".to_owned(), Value::String("open".to_owned())),
        ("started".to_owned(), Value::String(iso.clone())),
        ("ended".to_owned(), Value::String(iso)),
        ("project".to_owned(), Value::String(primary.to_owned())),
    ];
    let cwd = if coding.is_some() {
        Path::new(working_directory)
            .to_string_lossy()
            .replace('\\', "/")
    } else {
        working_directory.to_owned()
    };
    metadata.push(("cwd".to_owned(), Value::String(cwd)));
    metadata.push(("agent".to_owned(), Value::String(profile.source.to_owned())));
    if !event.session_id.is_empty() {
        metadata.push((
            "session_id".to_owned(),
            Value::String(event.session_id.clone()),
        ));
    }
    if let (Some(turn_id), Some(key)) = (
        event.turn_id.as_deref().filter(|value| !value.is_empty()),
        profile.turn_id_key,
    ) {
        metadata.push((key.to_owned(), Value::String(turn_id.to_owned())));
    }
    if let Some(trigger) = event.trigger.as_deref().filter(|value| !value.is_empty()) {
        metadata.push(("trigger".to_owned(), Value::String(trigger.to_owned())));
    }
    if let Some(model) = event.model.as_deref().filter(|value| !value.is_empty()) {
        metadata.push(("model".to_owned(), Value::String(model.to_owned())));
    }
    metadata.push(("capture".to_owned(), Value::String("extractive".to_owned())));

    if let Some(coding) = &coding {
        metadata.push((
            "repository".to_owned(),
            Value::String(coding.repository.clone()),
        ));
        metadata.push((
            "repo_root".to_owned(),
            Value::String(coding.repo_root.clone()),
        ));
        metadata.push(("branch".to_owned(), Value::String(coding.branch.clone())));
        metadata.push(("git_sha".to_owned(), Value::String(coding.git_sha.clone())));
        if let Some(pull_request) = &coding.pull_request {
            metadata.push((
                "pull_request_number".to_owned(),
                Value::String(pull_request.number.to_string()),
            ));
            metadata.push((
                "pull_request_title".to_owned(),
                Value::String(pull_request.title.clone()),
            ));
            metadata.push((
                "pull_request_url".to_owned(),
                Value::String(pull_request.url.clone()),
            ));
            metadata.push((
                "pull_request_state".to_owned(),
                Value::String(pull_request.state.clone()),
            ));
            metadata.push((
                "pull_request_base".to_owned(),
                Value::String(pull_request.base_branch.clone()),
            ));
            metadata.push((
                "pull_request_head".to_owned(),
                Value::String(pull_request.head_branch.clone()),
            ));
        }
    }

    let mut body = vec![
        String::new(),
        format!("# {title}"),
        String::new(),
        "_Automatic pre-compaction checkpoint (extractive). Full detail lives in the session \
         transcript; this note captures the thread so the next session can resume._"
            .to_owned(),
        String::new(),
        "## Summary".to_owned(),
        format!("Working in `{working_directory}`."),
        format!("- Opening request: {}", clip(opening, 300)),
        String::new(),
        "## Recent thread".to_owned(),
    ];
    for message in recent_thread {
        body.push(format!("- {message}"));
    }
    if let Some(coding) = &coding {
        body.extend([
            String::new(),
            "## Repository".to_owned(),
            format!("- Repository: `{}`", coding.repository),
            format!("- Branch: `{}`", coding.branch),
            format!("- Git SHA: `{}`", coding.git_sha),
        ]);
        if let Some(pull_request) = &coding.pull_request {
            body.push(format!(
                "- Pull request: #{} — {}",
                pull_request.number, pull_request.url
            ));
        }
    }
    body.extend([
        String::new(),
        "## Observations".to_owned(),
        format!("- [context] Session opened with: {}", clip(opening, 200)),
        "- [next_step] Review this checkpoint and continue where the thread left off".to_owned(),
    ]);

    let note_type = if settings.session_profile.as_deref() == Some(CODING_SESSION_PROFILE) {
        profile.coding_session_note_type
    } else {
        profile.session_note_type
    };
    Ok(CheckpointDraft {
        title,
        body: body.join("\n"),
        metadata: NoteMetadata::from_pairs(
            metadata
                .into_iter()
                .map(|(key, value)| {
                    (
                        key,
                        YamlValue::String(value.as_str().unwrap_or_default().to_owned()),
                    )
                })
                .collect(),
        ),
        note_type: note_type.to_owned(),
        tags: profile
            .checkpoint_tags
            .iter()
            .map(|tag| (*tag).to_owned())
            .collect(),
        directory: settings.capture_folder.clone(),
    })
}

/// Write a checkpoint through the same note path the MCP `write_note` tool uses.
pub async fn write_checkpoint(
    store: &mut Store,
    project: &ProjectRow,
    draft: &CheckpointDraft,
    overwrite: bool,
) -> Result<(), String> {
    let mut notes = NoteService::new(
        store,
        project.id,
        &project.path,
        IndexOptions::new(&project.permalink),
    );
    let directory = draft.directory.trim_matches('/');
    let file_path = if directory.is_empty() {
        format!("{}.md", draft.title)
    } else {
        format!("{directory}/{}.md", draft.title)
    };
    let metadata = draft.metadata.clone().with_tags(&draft.tags);
    notes
        .write_note_with_type(
            &file_path,
            &draft.body,
            &metadata,
            Some(&draft.note_type),
            overwrite,
        )
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn coding_context(settings: &Settings, directory: &str) -> Result<CodingContext, String> {
    let repository = settings
        .repository
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "coding session profile requires repository in Auto Memory hook settings; rerun am-setup"
                .to_owned()
        })?;
    Ok(CodingContext {
        repository: repository.to_owned(),
        repo_root: git_value(directory, &["rev-parse", "--show-toplevel"])?.replace('\\', "/"),
        branch: git_value(directory, &["rev-parse", "--abbrev-ref", "HEAD"])?,
        git_sha: git_value(directory, &["rev-parse", "HEAD"])?,
        pull_request: pull_request_context(directory),
    })
}

fn git_value(directory: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .output()
        .map_err(|error| {
            format!(
                "could not read Git context: git {}: {error}",
                args.join(" ")
            )
        })?;
    let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || value.is_empty() {
        return Err(format!(
            "could not read Git context: git {}",
            args.join(" ")
        ));
    }
    Ok(value)
}

fn pull_request_context(directory: &str) -> Option<PullRequestContext> {
    let output = Command::new("gh")
        .args([
            "pr",
            "view",
            "--json",
            "number,title,url,state,baseRefName,headRefName",
        ])
        .current_dir(directory)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let payload: Value = serde_json::from_slice(&output.stdout).ok()?;
    let object: &Map<String, Value> = payload.as_object()?;
    Some(PullRequestContext {
        number: object.get("number")?.as_u64()?,
        title: object.get("title")?.as_str()?.to_owned(),
        url: object.get("url")?.as_str()?.to_owned(),
        state: object.get("state")?.as_str()?.to_lowercase(),
        base_branch: object.get("baseRefName")?.as_str()?.to_owned(),
        head_branch: object.get("headRefName")?.as_str()?.to_owned(),
    })
}

fn clip(value: &str, limit: usize) -> String {
    let compact = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= limit {
        return compact;
    }
    let mut clipped: String = compact.chars().take(limit.saturating_sub(1)).collect();
    clipped.truncate(clipped.trim_end().len());
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::hooks::event::{HookEvent, normalize};
    use crate::hooks::profiles::*;

    fn settings() -> Settings {
        Settings {
            primary_project: Some("oracle".to_owned()),
            capture_folder: "sessions/oracle".to_owned(),
            recall_timeframe: "7d".to_owned(),
            recall_prompt: None,
            focus: None,
            placement_conventions: None,
            session_profile: None,
            repository: None,
            checkpoint_on_compact: true,
            capture_events: true,
        }
    }

    fn event() -> NormalizedHookEvent {
        normalize(
            Harness::Claude,
            HookEvent::CompactionImminent,
            &json!({"session_id": "s1", "cwd": "/tmp/repo", "trigger": "auto"}),
        )
    }

    #[test]
    fn claude_transcript_skips_meta_and_tool_results() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            [
                json!({"isMeta": true, "message": {"role": "user", "content": "meta"}}),
                json!({"type": "user", "message": {"role": "user", "content": "hello"}}),
                json!({"toolUseResult": {"ok": true}, "message": {"role": "user", "content": "tool"}}),
                json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "hi there"}]}}),
                json!({"type": "summary", "content": "ignored"}),
            ]
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
        )
        .expect("write");
        let turns = transcript_turns(&path.to_string_lossy(), Harness::Claude);
        assert_eq!(
            turns,
            vec![
                ("user".to_owned(), "hello".to_owned()),
                ("assistant".to_owned(), "hi there".to_owned())
            ]
        );
    }

    #[test]
    fn codex_transcript_reads_response_item_message_blocks() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            [
                json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "build it"}]}}),
                json!({"type": "response_item", "payload": {"type": "function_call", "name": "tool"}}),
                json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "done"}]}}),
            ]
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
        )
        .expect("write");
        let turns = transcript_turns(&path.to_string_lossy(), Harness::Codex);
        assert_eq!(
            turns,
            vec![
                ("user".to_owned(), "build it".to_owned()),
                ("assistant".to_owned(), "done".to_owned())
            ]
        );
    }

    #[test]
    fn checkpoint_is_extractive_and_carries_session_identity() {
        let draft = build_checkpoint(
            Harness::Claude.profile(),
            &event(),
            &[
                ("user".to_owned(), "Implement the hook WAL".to_owned()),
                ("assistant".to_owned(), "working on it".to_owned()),
                ("user".to_owned(), "also add status".to_owned()),
            ],
            "oracle",
            "/tmp/repo",
            &settings(),
        )
        .expect("draft");
        assert!(draft.title.starts_with("Session "), "{}", draft.title);
        assert!(
            draft
                .body
                .contains("Opening request: Implement the hook WAL")
        );
        assert!(draft.body.contains("- also add status"));
        assert_eq!(draft.note_type, "session");
        assert_eq!(draft.tags, vec!["session", "auto-capture"]);
        let metadata = draft
            .metadata
            .as_pairs()
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone()))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(metadata["session_id"], YamlValue::String("s1".to_owned()));
        assert_eq!(
            metadata["agent"],
            YamlValue::String("claude-code".to_owned())
        );
        assert!(!metadata.contains_key("claude_session_id"));
        assert_eq!(
            metadata["capture"],
            YamlValue::String("extractive".to_owned())
        );
        assert_eq!(metadata["project"], YamlValue::String("oracle".to_owned()));
    }

    #[test]
    fn pi_payload_turns_keep_human_and_assistant_text() {
        let payload = json!({
            "turns": [
                {"role": "user", "text": "  Implement Pi support  "},
                {"role": "tool", "text": "ignored"},
                {"role": "assistant", "text": "Added the extension"},
                {"role": "user", "text": "   "},
            ]
        });
        assert_eq!(
            payload_turns(&payload),
            vec![
                ("user".to_owned(), "Implement Pi support".to_owned()),
                ("assistant".to_owned(), "Added the extension".to_owned()),
            ]
        );
        assert!(payload_turns(&json!({})).is_empty());
    }

    #[test]
    fn pi_checkpoint_uses_stable_branch_identity_and_full_thread() {
        let event = normalize(
            Harness::Pi,
            HookEvent::CompactionImminent,
            &json!({"session_id": "p1", "branch_id": "b7", "cwd": "/tmp/repo"}),
        );
        let draft = build_checkpoint(
            Harness::Pi.profile(),
            &event,
            &[
                ("user".to_owned(), "Implement Pi support".to_owned()),
                ("assistant".to_owned(), "Added the extension".to_owned()),
            ],
            "oracle",
            "/tmp/repo",
            &settings(),
        )
        .expect("draft");
        let identity = serde_json::to_string(&["p1", "b7"]).expect("json");
        assert_eq!(
            draft.title,
            format!("Pi session {}", sha256_hex(identity.as_bytes()))
        );
        assert!(draft.body.contains("- **assistant:** Added the extension"));
        assert_eq!(draft.tags, vec!["pi", "session", "checkpoint"]);
        assert_eq!(draft.note_type, "pi_session");
    }

    #[test]
    fn pi_checkpoint_requires_session_and_branch_identity() {
        let event = normalize(
            Harness::Pi,
            HookEvent::CompactionImminent,
            &json!({"session_id": "p1", "cwd": "/tmp/repo"}),
        );
        let error = build_checkpoint(
            Harness::Pi.profile(),
            &event,
            &[("user".to_owned(), "Implement Pi support".to_owned())],
            "oracle",
            "/tmp/repo",
            &settings(),
        )
        .expect_err("missing branch identity must not invent a title");
        assert!(
            error.contains("Pi checkpoints require session and branch identity"),
            "{error}"
        );
    }

    #[test]
    fn omp_checkpoint_uses_its_own_stable_identity_and_tags() {
        let event = normalize(
            Harness::Omp,
            HookEvent::CompactionImminent,
            &json!({"session_id": "o1", "branch_id": "ob7", "cwd": "/tmp/repo"}),
        );
        let draft = build_checkpoint(
            Harness::Omp.profile(),
            &event,
            &[
                ("user".to_owned(), "Implement omp support".to_owned()),
                ("assistant".to_owned(), "Added the package".to_owned()),
            ],
            "oracle",
            "/tmp/repo",
            &settings(),
        )
        .expect("draft");
        let identity = serde_json::to_string(&["o1", "ob7"]).expect("json");
        assert_eq!(
            draft.title,
            format!("OMP session {}", sha256_hex(identity.as_bytes()))
        );
        assert_eq!(draft.note_type, "omp_session");
        assert_eq!(draft.tags, vec!["omp", "session", "checkpoint"]);
        let metadata = draft
            .metadata
            .as_pairs()
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone()))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(metadata["agent"], YamlValue::String("omp".to_owned()));
        assert_eq!(
            metadata["omp_branch_id"],
            YamlValue::String("ob7".to_owned())
        );
        assert!(draft.body.contains("- **assistant:** Added the package"));
    }

    #[test]
    fn omp_checkpoint_requires_session_and_branch_identity() {
        let event = normalize(
            Harness::Omp,
            HookEvent::CompactionImminent,
            &json!({"session_id": "o1", "cwd": "/tmp/repo"}),
        );
        let error = build_checkpoint(
            Harness::Omp.profile(),
            &event,
            &[("user".to_owned(), "Implement omp support".to_owned())],
            "oracle",
            "/tmp/repo",
            &settings(),
        )
        .expect_err("missing branch identity must not invent a title");
        assert!(
            error.contains("OMP checkpoints require session and branch identity"),
            "{error}"
        );
    }

    #[test]
    fn extractive_checkpoint_uses_the_harness_turn_key() {
        let event = normalize(
            Harness::Pi,
            HookEvent::CompactionImminent,
            &json!({"session_id": "p1", "cwd": "/tmp/repo", "turn_id": "b7"}),
        );
        let draft = build_checkpoint(
            Harness::Pi.profile(),
            &event,
            &[("user".to_owned(), "Implement the hook WAL".to_owned())],
            "oracle",
            "/tmp/repo",
            &settings(),
        )
        .expect("draft");
        let metadata = draft
            .metadata
            .as_pairs()
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone()))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(metadata["agent"], YamlValue::String("pi".to_owned()));
        assert_eq!(metadata["session_id"], YamlValue::String("p1".to_owned()));
        assert_eq!(metadata["pi_branch_id"], YamlValue::String("b7".to_owned()));
        assert!(!metadata.contains_key("turn_id"));
    }

    #[test]
    fn codex_prompt_is_not_an_auto_capture_profile() {
        // Guard the split: only harnesses with `checkpoint_after_compaction`
        // false write notes here; Codex keeps the prompt path.
        assert!(CODEX_CHECKPOINT_PROMPT.starts_with("Auto Memory checkpoint required"));
        assert!(Harness::Codex.profile().checkpoint_after_compaction);
        assert!(!Harness::Claude.profile().checkpoint_after_compaction);
        assert!(!Harness::Pi.profile().checkpoint_after_compaction);
        assert!(!Harness::Omp.profile().checkpoint_after_compaction);
    }
}
