//! Conversation and memory.json importers.
//!
//! Ported from `basic_memory.importers.{chatgpt_importer,
//! claude_conversations_importer, memory_json_importer}` and their CLI
//! front doors. Each importer writes through [`NoteService`], so imported notes
//! are indexed in the same pass instead of requiring a follow-up reindex.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{Local, NaiveDateTime, TimeZone};
use serde::Serialize;
use serde_json::{Map, Value};
use serde_yaml_ng::Value as YamlValue;

use crate::application::note::{NoteMetadata, NoteService};
use crate::error::{Error, Result};
use crate::indexing::IndexOptions;
use crate::storage::Store;
use crate::storage::records::ProjectRow;

/// One day past the Unix epoch: the reference's deterministic "date unknown"
/// sentinel for a ChatGPT export without any timestamp.
const UNKNOWN_DATE_SENTINEL: f64 = 86_400.0;

/// What one import created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ImportSummary {
    /// Conversation notes written.
    pub conversations: usize,
    /// Messages across those conversations.
    pub messages: usize,
    /// memory.json entities written.
    pub entities: usize,
    /// memory.json relation lines written.
    pub relations: usize,
    /// memory.json entity objects skipped for lacking a name.
    pub skipped_entities: usize,
    /// Claude project documents written.
    pub documents: usize,
    /// Claude prompt templates written.
    pub prompts: usize,
}

impl ImportSummary {
    fn chat(conversations: usize, messages: usize) -> Self {
        Self {
            conversations,
            messages,
            ..Self::default()
        }
    }

    fn entities(entities: usize, relations: usize, skipped_entities: usize) -> Self {
        Self {
            entities,
            relations,
            skipped_entities,
            ..Self::default()
        }
    }

    fn projects(documents: usize, prompts: usize) -> Self {
        Self {
            documents,
            prompts,
            ..Self::default()
        }
    }
}

/// Import a ChatGPT `conversations.json` export into `folder`.
pub async fn import_chatgpt(
    store: &mut Store,
    project: &ProjectRow,
    source: &Path,
    folder: &str,
) -> Result<ImportSummary> {
    let text = std::fs::read_to_string(source)?;
    let data: Value = serde_json::from_str(&text)?;
    let conversations = data.as_array().ok_or_else(|| Error::InvalidArgument {
        message: "ChatGPT export must be a JSON array of conversations".to_owned(),
    })?;

    let mut notes = note_service(store, project);
    let mut conversations_imported = 0;
    let mut messages_imported = 0;
    let mut used_paths = HashSet::new();
    for conversation in conversations {
        let chat = conversation
            .as_object()
            .ok_or_else(|| Error::InvalidArgument {
                message: "ChatGPT conversation must be a JSON object".to_owned(),
            })?;
        let title =
            chat.get("title")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::InvalidArgument {
                    message: "ChatGPT conversation is missing a title".to_owned(),
                })?;
        let (created_at, modified_at) = chatgpt_timestamps(chat);
        let date_prefix = unix_local(created_at).format("%Y%m%d").to_string();
        let conversation_id = chat.get("id").and_then(Value::as_str).unwrap_or_default();
        let relative_path = unique_import_path(
            join_import_path(
                folder,
                &format!("{date_prefix}-{}.md", clean_filename(title)),
            ),
            conversation_id,
            &mut used_paths,
        );
        let body = with_title_frontmatter(title, &chatgpt_markdown(chat, title));
        let metadata = chat_metadata(created_at, modified_at);

        notes
            .write_note_with_type(&relative_path, &body, &metadata, Some("conversation"), true)
            .await?;
        conversations_imported += 1;
        messages_imported += chatgpt_message_count(chat);
    }
    Ok(ImportSummary::chat(
        conversations_imported,
        messages_imported,
    ))
}

/// Import a Claude.ai `conversations.json` export into `folder`.
pub async fn import_claude(
    store: &mut Store,
    project: &ProjectRow,
    source: &Path,
    folder: &str,
) -> Result<ImportSummary> {
    let text = std::fs::read_to_string(source)?;
    let data: Value = serde_json::from_str(&text)?;
    let conversations = data.as_array().ok_or_else(|| Error::InvalidArgument {
        message: "Claude export must be a JSON array of conversations".to_owned(),
    })?;

    let mut notes = note_service(store, project);
    let mut conversations_imported = 0;
    let mut messages_imported = 0;
    let mut used_paths = HashSet::new();
    for conversation in conversations {
        let chat = conversation
            .as_object()
            .ok_or_else(|| Error::InvalidArgument {
                message: "Claude conversation must be a JSON object".to_owned(),
            })?;
        let name = chat
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                chat.get("uuid")
                    .and_then(Value::as_str)
                    .map(|uuid| format!("Conversation {uuid}"))
            })
            .unwrap_or_else(|| "Conversation untitled".to_owned());
        let created_at = chat
            .get("created_at")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::InvalidArgument {
                message: "Claude conversation is missing created_at".to_owned(),
            })?;
        let modified_at = chat
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or(created_at);
        let date_prefix = iso_date_prefix(created_at)?;
        let conversation_id = chat
            .get("uuid")
            .and_then(Value::as_str)
            .or_else(|| chat.get("id").and_then(Value::as_str))
            .unwrap_or_default();
        let relative_path = unique_import_path(
            join_import_path(
                folder,
                &format!("{date_prefix}-{}.md", clean_filename(&name)),
            ),
            conversation_id,
            &mut used_paths,
        );
        let messages = chat
            .get("chat_messages")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let body = with_title_frontmatter(&name, &claude_markdown(&name, messages));
        let metadata = NoteMetadata::from_pairs(vec![
            (
                "created".to_owned(),
                YamlValue::String(created_at.to_owned()),
            ),
            (
                "modified".to_owned(),
                YamlValue::String(modified_at.to_owned()),
            ),
        ]);

        notes
            .write_note_with_type(&relative_path, &body, &metadata, Some("conversation"), true)
            .await?;
        conversations_imported += 1;
        messages_imported += messages.len();
    }
    Ok(ImportSummary::chat(
        conversations_imported,
        messages_imported,
    ))
}

/// Import a line-delimited `memory.json` log into an optional folder.
pub async fn import_memory_json(
    store: &mut Store,
    project: &ProjectRow,
    source: &Path,
    destination_folder: &str,
) -> Result<ImportSummary> {
    let text = std::fs::read_to_string(source)?;
    let mut entities: Vec<(String, Map<String, Value>)> = Vec::new();
    let mut relations: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut skipped_entities = 0;

    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let record: Value = serde_json::from_str(line)?;
        let record = record.as_object().ok_or_else(|| Error::InvalidArgument {
            message: "memory.json line must be an object".to_owned(),
        })?;
        match record.get("type").and_then(Value::as_str) {
            Some("entity") => {
                let name = ["name", "entityName", "id"]
                    .iter()
                    .find_map(|key| record.get(*key).and_then(Value::as_str))
                    .filter(|name| !name.is_empty());
                let Some(name) = name else {
                    skipped_entities += 1;
                    continue;
                };
                if let Some(existing) = entities.iter_mut().find(|(existing, _)| existing == name) {
                    existing.1 = record.clone();
                } else {
                    entities.push((name.to_owned(), record.clone()));
                }
            }
            Some("relation") => {
                let source = ["from", "from_id"]
                    .iter()
                    .find_map(|key| record.get(*key).and_then(Value::as_str))
                    .unwrap_or_default();
                let relation_type = ["relationType", "relation_type"]
                    .iter()
                    .find_map(|key| record.get(*key).and_then(Value::as_str))
                    .unwrap_or_default();
                let target = ["to", "to_id"]
                    .iter()
                    .find_map(|key| record.get(*key).and_then(Value::as_str))
                    .unwrap_or_default();
                relations
                    .entry(source.to_owned())
                    .or_default()
                    .push((relation_type.to_owned(), target.to_owned()));
            }
            _ => {
                return Err(Error::InvalidArgument {
                    message: "memory.json record must have type entity or relation".to_owned(),
                });
            }
        }
    }

    let mut notes = note_service(store, project);
    let mut entities_created = 0;
    for (name, entity) in &entities {
        let entity_type = entity
            .get("entityType")
            .or_else(|| entity.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("entity");
        let relative_path =
            join_import_path(destination_folder, &format!("{entity_type}/{name}.md"));
        let body = memory_json_markdown(
            name,
            entity.get("observations"),
            relations.get(name).map(Vec::as_slice).unwrap_or_default(),
        );
        notes
            .write_note_with_type(
                &relative_path,
                &body,
                &NoteMetadata::default(),
                Some(entity_type),
                true,
            )
            .await?;
        entities_created += 1;
    }
    let relation_count = relations.values().map(Vec::len).sum();
    Ok(ImportSummary::entities(
        entities_created,
        relation_count,
        skipped_entities,
    ))
}

/// Import a Claude.ai `projects.json` export below `base_folder`.
pub async fn import_claude_projects(
    store: &mut Store,
    project: &ProjectRow,
    source: &Path,
    base_folder: &str,
) -> Result<ImportSummary> {
    let text = std::fs::read_to_string(source)?;
    let data: Value = serde_json::from_str(&text)?;
    let projects = data.as_array().ok_or_else(|| Error::InvalidArgument {
        message: "Claude projects export must be a JSON array".to_owned(),
    })?;

    let mut notes = note_service(store, project);
    let mut documents = 0;
    let mut prompts = 0;
    for exported in projects {
        let exported = exported.as_object().ok_or_else(|| Error::InvalidArgument {
            message: "Claude project must be a JSON object".to_owned(),
        })?;
        let name = required_str(exported, "name")?;
        let project_uuid = exported
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let project_dir = clean_filename(name);
        let project_root = join_import_path(base_folder, &project_dir);
        let created_at = exported
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let updated_at = exported
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if let Some(prompt) = exported
            .get("prompt_template")
            .and_then(Value::as_str)
            .filter(|prompt| !prompt.is_empty())
        {
            let title = format!("Prompt Template: {name}");
            let body = with_title_frontmatter(&title, &format!("# {title}\n\n{prompt}"));
            let mut pairs = vec![
                ("project_name".to_owned(), name.to_owned()),
                ("project_uuid".to_owned(), project_uuid.to_owned()),
            ];
            // An export without a timestamp must not write `created: ''`: the index
            // parser rejects that and poisons every later reindex of the project.
            if !created_at.is_empty() {
                pairs.push(("created".to_owned(), created_at.to_owned()));
            }
            if !updated_at.is_empty() {
                pairs.push(("modified".to_owned(), updated_at.to_owned()));
            }
            let metadata = NoteMetadata::from_pairs(
                pairs
                    .into_iter()
                    .map(|(key, value)| (key, YamlValue::String(value)))
                    .collect(),
            );
            notes
                .write_note_with_type(
                    &format!("{project_root}/prompt-template.md"),
                    &body,
                    &metadata,
                    Some("prompt_template"),
                    true,
                )
                .await?;
            prompts += 1;
        }

        for doc in exported
            .get("docs")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let doc = doc.as_object().ok_or_else(|| Error::InvalidArgument {
                message: "Claude project document must be a JSON object".to_owned(),
            })?;
            let filename = required_str(doc, "filename")?;
            let content = doc
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let doc_uuid = doc.get("uuid").and_then(Value::as_str).unwrap_or_default();
            let doc_created = doc
                .get("created_at")
                .and_then(Value::as_str)
                .unwrap_or(created_at);
            let body = with_title_frontmatter(filename, content);
            let mut pairs = vec![
                ("project_name".to_owned(), name.to_owned()),
                ("project_uuid".to_owned(), project_uuid.to_owned()),
                ("doc_uuid".to_owned(), doc_uuid.to_owned()),
            ];
            if !doc_created.is_empty() {
                pairs.push(("created".to_owned(), doc_created.to_owned()));
            }
            if !updated_at.is_empty() {
                pairs.push(("modified".to_owned(), updated_at.to_owned()));
            }
            let metadata = NoteMetadata::from_pairs(
                pairs
                    .into_iter()
                    .map(|(key, value)| (key, YamlValue::String(value)))
                    .collect(),
            );
            notes
                .write_note_with_type(
                    &format!("{project_root}/docs/{}.md", clean_filename(filename)),
                    &body,
                    &metadata,
                    Some("project_doc"),
                    true,
                )
                .await?;
            documents += 1;
        }
    }
    Ok(ImportSummary::projects(documents, prompts))
}

fn note_service<'a>(store: &'a mut Store, project: &ProjectRow) -> NoteService<'a> {
    NoteService::new(
        store,
        project.id,
        &project.path,
        IndexOptions::new(&project.permalink),
    )
}

fn chat_metadata(created_at: f64, modified_at: f64) -> NoteMetadata {
    NoteMetadata::from_pairs(vec![
        (
            "created".to_owned(),
            YamlValue::String(format_timestamp_unix(created_at)),
        ),
        (
            "modified".to_owned(),
            YamlValue::String(format_timestamp_unix(modified_at)),
        ),
    ])
}

fn join_import_path(folder: &str, file: &str) -> String {
    let folder = folder.trim_matches('/');
    if folder.is_empty() {
        file.to_owned()
    } else {
        format!("{folder}/{file}")
    }
}

/// Keep same-day, same-title conversations from overwriting each other.
///
/// The first conversation keeps the reference filename; a later collision gets the
/// conversation's stable id (first eight characters), plus a counter if two ids share
/// that prefix.
fn unique_import_path(
    mut path: String,
    conversation_id: &str,
    used: &mut HashSet<String>,
) -> String {
    if used.insert(path.clone()) {
        return path;
    }
    let suffix: String = clean_filename(conversation_id).chars().take(8).collect();
    let (stem, extension) = path
        .rsplit_once('.')
        .map_or((path.as_str(), "md"), |(stem, extension)| (stem, extension));
    let stem = stem.to_owned();
    let extension = extension.to_owned();
    let mut attempt = 0usize;
    loop {
        let candidate = if attempt == 0 {
            format!("{stem}-{suffix}.{extension}")
        } else {
            format!("{stem}-{suffix}-{attempt}.{extension}")
        };
        if used.insert(candidate.clone()) {
            path = candidate;
            return path;
        }
        attempt += 1;
    }
}

fn required_str<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::InvalidArgument {
            message: format!("Claude export is missing {key}"),
        })
}

/// Carry the source title explicitly.
///
/// The chat file name is `YYYYMMDD-<title>`; the note parser derives a missing
/// frontmatter title from that stem, so the reference sets it in frontmatter and
/// this importer has to do the same.
fn with_title_frontmatter(title: &str, body: &str) -> String {
    let mut mapping = serde_yaml_ng::Mapping::new();
    mapping.insert(
        YamlValue::String("title".to_owned()),
        YamlValue::String(title.to_owned()),
    );
    let yaml = serde_yaml_ng::to_string(&mapping).expect("string map serializes");
    format!("---\n{yaml}---\n\n{body}")
}

/// The reference's `clean_filename`: separator runs become `_`, other
/// punctuation is dropped, `\w` (letters/digits/underscore) survives.
fn clean_filename(name: &str) -> String {
    let mut result = String::new();
    let mut separator = false;
    for character in name.chars() {
        if character.is_whitespace()
            || matches!(
                character,
                '-' | ',' | '.' | ':' | '/' | '\\' | '[' | ']' | '(' | ')'
            )
        {
            if !separator {
                result.push('_');
                separator = true;
            }
        } else if character.is_alphanumeric() || character == '_' {
            result.push(character);
            separator = false;
        }
    }
    if result.is_empty() {
        return "untitled".to_owned();
    }
    result.chars().take(100).collect()
}

fn chatgpt_timestamps(chat: &Map<String, Value>) -> (f64, f64) {
    let created = chat.get("create_time").and_then(Value::as_f64);
    let modified = chat.get("update_time").and_then(Value::as_f64);
    let created = created.or_else(|| {
        chat.get("mapping")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(Map::values)
            .filter_map(|node| node.get("message"))
            .filter_map(|message| message.get("create_time"))
            .filter_map(Value::as_f64)
            .reduce(f64::min)
    });
    let created = created.or(modified).unwrap_or(UNKNOWN_DATE_SENTINEL);
    let modified = modified.unwrap_or(created);
    (created, modified)
}

fn chatgpt_message_count(chat: &Map<String, Value>) -> usize {
    chat.get("mapping")
        .and_then(Value::as_object)
        .map(|mapping| {
            mapping
                .values()
                .filter(|node| node.get("message").and_then(Value::as_object).is_some())
                .filter(|node| !is_hidden_message(node.get("message").and_then(Value::as_object)))
                .count()
        })
        .unwrap_or(0)
}

fn is_hidden_message(message: Option<&Map<String, Value>>) -> bool {
    message
        .and_then(|message| message.get("metadata"))
        .and_then(|metadata| metadata.get("is_visually_hidden_from_conversation"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn chatgpt_markdown(chat: &Map<String, Value>, title: &str) -> String {
    let Some(mapping) = chat.get("mapping").and_then(Value::as_object) else {
        return format!("# {title}");
    };
    let root = mapping
        .iter()
        .find(|(_, node)| node.get("parent").is_some_and(Value::is_null))
        .map(|(id, _)| id.as_str());
    let messages = traverse_chatgpt(mapping, root);

    let mut body = format!("# {title}\n");
    for message in messages {
        if is_hidden_message(Some(message)) {
            continue;
        }
        let author = message
            .get("author")
            .and_then(|author| author.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let timestamp = message
            .get("create_time")
            .and_then(Value::as_f64)
            .map(format_timestamp_unix)
            .unwrap_or_default();
        body.push_str(&format!("\n### {} ({timestamp})\n", title_case(author)));
        body.push_str(&chatgpt_message_content(message));
        body.push('\n');
    }
    body.trim_end().to_owned()
}

fn traverse_chatgpt<'a>(
    mapping: &'a Map<String, Value>,
    root: Option<&str>,
) -> Vec<&'a Map<String, Value>> {
    let Some(root) = root else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut stack = vec![root.to_owned()];
    let mut messages = Vec::new();
    while let Some(node_id) = stack.pop() {
        let Some(node) = mapping.get(&node_id).and_then(Value::as_object) else {
            continue;
        };
        let id = node
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(node_id.as_str());
        if seen.insert(id.to_owned())
            && let Some(message) = node.get("message").and_then(Value::as_object)
        {
            messages.push(message);
        }
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children.iter().rev() {
                if let Some(child) = child.as_str() {
                    stack.push(child.to_owned());
                }
            }
        }
    }
    messages
}

fn chatgpt_message_content(message: &Map<String, Value>) -> String {
    let Some(content) = message.get("content").and_then(Value::as_object) else {
        return String::new();
    };
    match content.get("content_type").and_then(Value::as_str) {
        Some("text") => content
            .get("parts")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
        Some("code") => format!(
            "```{}\n{}\n```",
            content
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or(""),
            content.get("text").and_then(Value::as_str).unwrap_or("")
        ),
        _ => String::new(),
    }
}

fn claude_markdown(name: &str, messages: &[Value]) -> String {
    let mut body = format!("# {name}\n");
    for message in messages {
        let sender = message
            .get("sender")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let timestamp = message
            .get("created_at")
            .map(format_timestamp_value)
            .unwrap_or_default();
        body.push_str(&format!("\n### {} ({timestamp})\n", title_case(sender)));

        let content = match message.get("content").and_then(Value::as_array) {
            Some(blocks) if !blocks.is_empty() => blocks
                .iter()
                .filter_map(|block| block.as_object())
                .filter_map(|block| block.get("text"))
                .filter(|text| !text.is_null())
                .map(|text| text.as_str().unwrap_or_default())
                .collect::<Vec<_>>()
                .join(" "),
            _ => message
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        };
        body.push_str(&content);
        body.push('\n');

        if let Some(attachments) = message.get("attachments").and_then(Value::as_array) {
            for attachment in attachments {
                let Some(file_name) = attachment
                    .get("file_name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                else {
                    continue;
                };
                body.push_str(&format!("\n**Attachment: {file_name}**\n"));
                if let Some(extracted) = attachment.get("extracted_content").and_then(Value::as_str)
                {
                    body.push_str("```\n");
                    body.push_str(extracted);
                    body.push_str("\n```\n");
                }
            }
        }
    }
    body.trim_end().to_owned()
}

fn memory_json_markdown(
    name: &str,
    observations: Option<&Value>,
    relations: &[(String, String)],
) -> String {
    let mut body = format!("# {name}");
    let observations: Vec<&str> = observations
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !observations.is_empty() || !relations.is_empty() {
        body.push('\n');
    }
    for observation in observations {
        body.push_str(&format!("- [Note] {observation}\n"));
    }
    for (relation_type, target) in relations {
        body.push_str(&format!("- {relation_type} [[{target}]]\n"));
    }
    body.trim_end().to_owned()
}

fn iso_date_prefix(created_at: &str) -> Result<String> {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .map(|instant| instant.format("%Y%m%d").to_string())
        .map_err(|error| Error::InvalidArgument {
            message: format!("invalid Claude timestamp {created_at:?}: {error}"),
        })
}

fn format_timestamp_value(value: &Value) -> String {
    match value {
        Value::String(text) => {
            if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(text) {
                parsed.format("%Y-%m-%d %H:%M:%S").to_string()
            } else if let Ok(seconds) = text.parse::<f64>() {
                format_timestamp_unix(seconds)
            } else if let Ok(naive) = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S") {
                naive.format("%Y-%m-%d %H:%M:%S").to_string()
            } else {
                text.clone()
            }
        }
        Value::Number(number) => number
            .as_f64()
            .map(format_timestamp_unix)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn format_timestamp_unix(seconds: f64) -> String {
    unix_local(seconds).format("%Y-%m-%d %H:%M:%S").to_string()
}

fn unix_local(seconds: f64) -> chrono::DateTime<Local> {
    Local
        .timestamp_opt(seconds as i64, 0)
        .single()
        .unwrap_or_else(|| Local.timestamp_opt(0, 0).single().expect("epoch in range"))
}

/// Python's `str.title()` for the role/sender labels these importers use.
fn title_case(value: &str) -> String {
    let mut characters = value.chars();
    match characters.next() {
        Some(first) => {
            let mut output = String::new();
            output.extend(first.to_uppercase());
            output.push_str(&characters.as_str().to_lowercase());
            output
        }
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn filename_cleaning_matches_the_reference_rules() {
        // The reference's separator-class rewrite leaves the closing `)` as `_`.
        assert_eq!(clean_filename("Hello world! (draft)"), "Hello_world_draft_");
        assert_eq!(clean_filename("a---b"), "a_b");
        assert_eq!(clean_filename(""), "untitled");
        assert_eq!(clean_filename("你好 世界"), "你好_世界");
        assert!(clean_filename(&"a".repeat(120)).chars().count() <= 100);
    }

    #[test]
    fn chatgpt_falls_back_to_the_earliest_message_time_then_the_sentinel() {
        let with_messages = json!({
            "mapping": {
                "a": {"message": {"create_time": 200.0}},
                "b": {"message": {"create_time": 100.0}}
            },
            "update_time": 300.0
        });
        assert_eq!(
            chatgpt_timestamps(with_messages.as_object().unwrap()),
            (100.0, 300.0)
        );

        let empty = json!({});
        assert_eq!(
            chatgpt_timestamps(empty.as_object().unwrap()),
            (UNKNOWN_DATE_SENTINEL, UNKNOWN_DATE_SENTINEL)
        );
    }

    #[test]
    fn chatgpt_markdown_walks_the_tree_and_skips_hidden_messages() {
        let chat = json!({
            "mapping": {
                "root": {"id": "root", "parent": null, "children": ["m2", "m1"], "message": null},
                "m1": {"id": "m1", "parent": "root", "children": [], "message": {
                    "author": {"role": "user"},
                    "create_time": 0.0,
                    "content": {"content_type": "text", "parts": ["hello"]}
                }},
                "m2": {"id": "m2", "parent": "root", "children": [], "message": {
                    "author": {"role": "assistant"},
                    "create_time": 0.0,
                    "content": {"content_type": "text", "parts": ["hidden"]},
                    "metadata": {"is_visually_hidden_from_conversation": true}
                }}
            }
        });
        let markdown = chatgpt_markdown(chat.as_object().unwrap(), "Chat");
        assert!(markdown.starts_with("# Chat\n\n### User ("), "{markdown}");
        assert!(markdown.contains("hello"), "{markdown}");
        assert!(!markdown.contains("hidden"), "{markdown}");
    }

    #[test]
    fn claude_markdown_prefers_content_blocks_and_renders_attachments() {
        let body = claude_markdown(
            "Chat",
            &[json!({
                "sender": "human",
                "created_at": "2024-01-01T00:00:00Z",
                "text": "fallback",
                "content": [{"text": "block one"}, {"text": "block two"}],
                "attachments": [{"file_name": "a.txt", "extracted_content": "attached"}]
            })],
        );
        assert!(body.contains("### Human (2024-01-01 00:00:00)"), "{body}");
        assert!(body.contains("block one block two"), "{body}");
        assert!(!body.contains("fallback"), "{body}");
        assert!(body.contains("**Attachment: a.txt**"), "{body}");
        assert!(body.contains("attached"), "{body}");
    }

    #[test]
    fn memory_json_body_carries_observations_then_relations() {
        let body = memory_json_markdown(
            "Alice",
            Some(&json!(["knows rust", "likes tea"])),
            &[("knows".to_owned(), "Bob".to_owned())],
        );
        assert_eq!(
            body,
            "# Alice\n- [Note] knows rust\n- [Note] likes tea\n- knows [[Bob]]"
        );
    }
}
