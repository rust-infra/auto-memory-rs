//! Pure helpers for the reference-aligned POSIX MCP tools (basic-memory 0.24.1).

use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::markdown::sections::document_lines;

/// One merged context window over matching lines.
#[derive(Debug, Clone)]
pub struct MatchWindow {
    /// First line in the window, 1-based.
    pub start_line: usize,
    /// Last line in the window, 1-based inclusive.
    pub end_line: usize,
    /// Matching lines inside the window.
    pub match_lines: Vec<usize>,
    /// Window content.
    pub content: String,
}

/// A bounded literal line scan.
#[derive(Debug, Clone)]
pub struct LiteralLineScan {
    /// Lines in the searched document.
    pub total_lines: usize,
    /// All matching lines, not just the returned windows.
    pub match_count: usize,
    /// Merged context windows for the first `max_matches`.
    pub windows: Vec<MatchWindow>,
    /// First matching line omitted from the windows.
    pub next_match_line: Option<usize>,
}

/// Find case-insensitive literal substrings and merge overlapping context windows.
#[must_use]
pub fn scan_literal_lines(
    content: &str,
    pattern: &str,
    context_lines: usize,
    max_matches: usize,
) -> LiteralLineScan {
    let lines = document_lines(content);
    let needle = pattern.to_lowercase();
    let matches: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.to_lowercase().contains(&needle))
        .map(|(index, _)| index + 1)
        .collect();
    let mut merged: Vec<(usize, usize, Vec<usize>)> = Vec::new();
    for &number in matches.iter().take(max_matches) {
        let first = number.saturating_sub(context_lines).max(1);
        let last = (number + context_lines).min(lines.len());
        if let Some((_, previous_last, previous_matches)) = merged.last_mut()
            && first <= *previous_last + 1
        {
            *previous_last = (*previous_last).max(last);
            previous_matches.push(number);
        } else {
            merged.push((first, last, vec![number]));
        }
    }
    let windows = merged
        .into_iter()
        .map(|(first, last, match_lines)| MatchWindow {
            start_line: first,
            end_line: last,
            match_lines,
            content: lines[first - 1..last].join("\n"),
        })
        .collect();
    LiteralLineScan {
        total_lines: lines.len(),
        match_count: matches.len(),
        windows,
        next_match_line: matches.get(max_matches).copied(),
    }
}

fn opens_unterminated_quote(text: &str) -> bool {
    let mut in_quotes = false;
    let mut escaped = false;
    for character in text.chars() {
        if escaped {
            escaped = false;
        } else if in_quotes && character == '\\' {
            escaped = true;
        } else if character == '"' {
            in_quotes = !in_quotes;
        }
    }
    in_quotes
}

fn split_predicate_items(raw_value: &str, predicate: &str) -> Result<Vec<String>> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for character in raw_value.chars() {
        if escaped {
            current.push(character);
            escaped = false;
        } else if in_quotes && character == '\\' {
            current.push(character);
            escaped = true;
        } else if character == '"' {
            current.push(character);
            in_quotes = !in_quotes;
        } else if character == ',' && !in_quotes {
            items.push(std::mem::take(&mut current));
        } else {
            current.push(character);
        }
    }
    items.push(current);
    let stripped: Vec<String> = items
        .into_iter()
        .map(|item| item.trim().to_owned())
        .collect();
    if stripped.iter().any(String::is_empty) {
        return Err(Error::InvalidArgument {
            message: format!("find: predicate '{predicate}' has an empty list element"),
        });
    }
    Ok(stripped)
}

fn predicate_scalar(token: &str, predicate: &str) -> Result<Value> {
    let text = token.trim();
    if text.starts_with(['=', '<', '>']) {
        return Err(Error::InvalidArgument {
            message: format!(
                "find: unsupported predicate operator in '{predicate}'; supported: \
                 = > >= < <= in has between; quote the value as \"{text}\" to match text \
                 that starts with that character"
            ),
        });
    }
    if opens_unterminated_quote(text) {
        return Err(Error::InvalidArgument {
            message: format!(
                "find: predicate '{predicate}' has an unterminated quoted value; close the \
                 quote — 'status=\"active\"' forces a literal string, and \
                 'label in \"a,b\",c' protects a comma inside a list element"
            ),
        });
    }
    match serde_json::from_str::<Value>(text) {
        Ok(value) => {
            if let Value::Number(number) = &value
                && let Some(float) = number.as_f64()
                && !float.is_finite()
            {
                return Err(Error::InvalidArgument {
                    message: format!(
                        "find: predicate '{predicate}' has a non-finite number '{text}'; \
                         predicate values must be finite numbers; quote the value as \
                         \"{text}\" to match that literal text"
                    ),
                });
            }
            if value.is_null() || value.is_boolean() || value.is_number() || value.is_string() {
                Ok(value)
            } else {
                Ok(Value::String(text.to_owned()))
            }
        }
        Err(_) => Ok(Value::String(text.to_owned())),
    }
}

fn refuse_null_outside_equality(values: &[Value], op: &str, predicate: &str) -> Result<()> {
    if values.iter().any(Value::is_null) {
        return Err(Error::InvalidArgument {
            message: format!(
                "find: predicate '{predicate}' uses null with '{op}'; null matches only as \
                 equality ('owner=null' finds notes carrying no owner); quote the value as \
                 \"null\" to match that literal text"
            ),
        });
    }
    Ok(())
}

/// Validate one dot-path metadata key.
fn valid_metadata_path(key: &str) -> bool {
    !key.is_empty()
        && key.split('.').all(|segment| {
            !segment.is_empty()
                && segment.chars().all(|character| {
                    character.is_ascii_alphanumeric() || character == '_' || character == '-'
                })
        })
}

fn symbol_operator(op: &str) -> Option<&'static str> {
    match op {
        ">" => Some("$gt"),
        ">=" => Some("$gte"),
        "<" => Some("$lt"),
        "<=" => Some("$lte"),
        _ => None,
    }
}

fn split_word_predicate(predicate: &str) -> Option<(&str, &str, &str)> {
    let trimmed = predicate.trim();
    let key_end = trimmed.find(|character: char| {
        !(character.is_ascii_alphanumeric() || "._-".contains(character))
    })?;
    let key = &trimmed[..key_end];
    let rest = trimmed[key_end..].trim_start();
    let op_end = rest.find(char::is_whitespace)?;
    let op = &rest[..op_end];
    if !matches!(op, "in" | "has" | "between") {
        return None;
    }
    let value = rest[op_end..].trim();
    (!value.is_empty()).then_some((key, op, value))
}

fn split_symbol_predicate(predicate: &str) -> Option<(&str, &str, &str)> {
    let trimmed = predicate.trim();
    let key_end = trimmed.find(|character: char| {
        !(character.is_ascii_alphanumeric() || "._-".contains(character))
    })?;
    let key = &trimmed[..key_end];
    let rest = trimmed[key_end..].trim_start();
    for symbol in [">=", "<=", "=", ">", "<"] {
        if let Some(value) = rest.strip_prefix(symbol) {
            return Some((key, symbol, value.trim()));
        }
    }
    None
}

/// Translate POSIX metadata predicates into a search `metadata_filters` object.
pub fn parse_metadata_predicates(predicates: &[String]) -> Result<Map<String, Value>> {
    let mut filters = Map::new();
    for predicate in predicates {
        let (raw_key, op, raw_value) = split_word_predicate(predicate)
            .or_else(|| split_symbol_predicate(predicate))
            .ok_or_else(|| Error::InvalidArgument {
                message: format!(
                    "find: unsupported predicate operator in '{predicate}'; supported: \
                     = > >= < <= in has between"
                ),
            })?;
        let mut key = raw_key.to_owned();
        if key == "note_type" {
            key = "type".to_owned();
        }
        if !valid_metadata_path(&key) {
            return Err(Error::InvalidArgument {
                message: format!(
                    "find: malformed predicate key '{key}' in '{predicate}'; keys are \
                     dot-separated names of letters, digits, '_' or '-' (e.g. 'status' or \
                     'review.approved')"
                ),
            });
        }
        if filters.contains_key(&key) {
            return Err(Error::InvalidArgument {
                message: format!(
                    "find: duplicate predicate key '{key}' in '{predicate}'; use 'between' \
                     for ranges (e.g. 'score between 0.3,0.8')"
                ),
            });
        }
        if matches!(op, "in" | "has" | "between") {
            let items = split_predicate_items(raw_value, predicate)?
                .into_iter()
                .map(|item| predicate_scalar(&item, predicate))
                .collect::<Result<Vec<_>>>()?;
            refuse_null_outside_equality(&items, op, predicate)?;
            let value = match op {
                "in" => {
                    let mut object = Map::new();
                    object.insert("$in".to_owned(), Value::Array(items));
                    Value::Object(object)
                }
                "has" => Value::Array(items),
                "between" => {
                    if items.len() != 2 {
                        return Err(Error::InvalidArgument {
                            message: format!(
                                "find: 'between' needs exactly min,max in '{predicate}'"
                            ),
                        });
                    }
                    let mut object = Map::new();
                    object.insert("$between".to_owned(), Value::Array(items));
                    Value::Object(object)
                }
                _ => unreachable!(),
            };
            filters.insert(key, value);
        } else {
            if raw_value.trim().is_empty() {
                return Err(Error::InvalidArgument {
                    message: format!("find: predicate '{predicate}' has no value"),
                });
            }
            let value = predicate_scalar(raw_value, predicate)?;
            if op != "=" {
                refuse_null_outside_equality(std::slice::from_ref(&value), op, predicate)?;
            }
            let value = if op == "=" {
                value
            } else {
                let mut object = Map::new();
                object.insert(
                    symbol_operator(op)
                        .expect("validated symbol operator")
                        .to_owned(),
                    value,
                );
                Value::Object(object)
            };
            filters.insert(key, value);
        }
    }
    Ok(filters)
}

/// Validate `fields` projection paths for `find(meta=...)`.
pub fn parse_metadata_fields(fields: &[String]) -> Result<Vec<String>> {
    let mut parsed = Vec::new();
    for field in fields {
        let field = field.trim();
        if field.is_empty() {
            return Err(Error::InvalidArgument {
                message: "find: 'fields' entries must be non-empty frontmatter field names"
                    .to_owned(),
            });
        }
        if !valid_metadata_path(field) {
            return Err(Error::InvalidArgument {
                message: format!(
                    "find: malformed field path '{field}'; field paths are dot-separated \
                     names of letters, digits, '_' or '-' (e.g. 'title' or 'review.approved')"
                ),
            });
        }
        parsed.push(field.to_owned());
    }
    Ok(parsed)
}

/// Project requested frontmatter fields out of a metadata object.
#[must_use]
pub fn project_metadata_fields(metadata: &Value, fields: &[String]) -> Map<String, Value> {
    let mut projected = Map::new();
    for field in fields {
        let mut value = metadata;
        for part in field.split('.') {
            let Some(next) = value.as_object().and_then(|object| object.get(part)) else {
                value = &Value::Null;
                break;
            };
            value = next;
        }
        projected.insert(field.clone(), value.clone());
    }
    projected
}

/// Re-attach a stripped project prefix to a returned path, preserving slash shape.
#[must_use]
pub fn requalified_path(value: &str, prefix: &str) -> String {
    if value.starts_with('/') {
        if value == "/" {
            format!("/{prefix}")
        } else {
            format!("/{prefix}{value}")
        }
    } else if value.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}/{value}")
    }
}

/// Re-qualify one directory node's addressing fields in place.
pub fn qualify_directory_node(node: &mut Value, prefix: &str) {
    if let Some(object) = node.as_object_mut() {
        for key in ["directory_path", "file_path"] {
            if let Some(value) = object.get(key).and_then(Value::as_str) {
                let qualified = requalified_path(value, prefix);
                object.insert(key.to_owned(), Value::String(qualified));
            }
        }
        if let Some(children) = object.get_mut("children").and_then(Value::as_array_mut) {
            for child in children {
                qualify_directory_node(child, prefix);
            }
        }
    }
}

/// Re-qualify a directory listing's node paths in place.
pub fn qualify_listing_paths(payload: &mut Value, prefix: &str) {
    if let Some(nodes) = payload.get_mut("nodes").and_then(Value::as_array_mut) {
        for node in nodes {
            qualify_directory_node(node, prefix);
        }
    }
}

/// Re-qualify a search response's row paths in place.
pub fn qualify_search_paths(payload: &mut Value, prefix: &str) {
    if let Some(results) = payload.get_mut("results").and_then(Value::as_array_mut) {
        for row in results {
            if let Some(object) = row.as_object_mut()
                && let Some(value) = object.get("file_path").and_then(Value::as_str)
            {
                let qualified = requalified_path(value, prefix);
                object.insert("file_path".to_owned(), Value::String(qualified));
            }
        }
    }
}

/// Parse a stored naive-local timestamp into the reference's ISO string.
#[must_use]
pub fn iso_timestamp(stored: &str) -> String {
    if let Ok(instant) = crate::domain::timeframe::parse_frontmatter_timestamp(stored) {
        instant.to_rfc3339()
    } else {
        stored.to_owned()
    }
}
