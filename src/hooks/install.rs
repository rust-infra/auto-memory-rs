//! Standalone hook installation and removal.
//!
//! Ported from `bm hook install|remove|status`. `install` writes the lifecycle
//! verbs into the user-level harness config and tags its entries by command
//! shape, so `remove` deletes exactly those entries and never touches
//! user-authored hooks.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Map, Value};

use super::archive;
use super::inbox;
use super::profiles::Harness;
use super::settings::{Settings, load_harness_settings};

const OWNED_VERBS: [&str; 7] = [
    "session-start",
    "pre-compact",
    "stop",
    "flush",
    "status",
    "install",
    "remove",
];

/// Install the lifecycle hooks into the user-level harness config.
pub fn install(harness: Harness) -> Result<String, String> {
    let config_path = hook_config_path(harness)?;
    let mut data = load_config(&config_path)?;
    let hooks = match data.get_mut("hooks") {
        Some(Value::Object(hooks)) => hooks,
        Some(_) => {
            return Err(format!(
                "{}: 'hooks' is not an object; fix it and retry",
                config_path.display()
            ));
        }
        None => {
            data.insert("hooks".to_owned(), Value::Object(Map::new()));
            data.get_mut("hooks")
                .and_then(Value::as_object_mut)
                .expect("just inserted")
        }
    };

    let launcher = hook_launcher();
    let desired = owned_hook_groups(harness, &launcher);
    for (event, group) in &desired {
        let existing = hooks.get(event);
        if existing.is_some_and(|value| !value.is_array()) {
            return Err(format!(
                "{}: hooks.{event} is not a list; fix it and retry",
                config_path.display()
            ));
        }
        let mut groups = existing
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        strip_owned_hooks(&mut groups);
        groups.push(group.clone());
        hooks.insert(event.clone(), Value::Array(groups));
    }

    // Older installs wrote a Stop hook; a reinstall removes only our retired
    // entry while preserving user-authored hooks in the same event.
    for (event, groups) in hooks.iter_mut() {
        if desired.contains_key(event) {
            continue;
        }
        if let Some(array) = groups.as_array_mut() {
            strip_owned_hooks(array);
        }
    }
    let empty: Vec<String> = hooks
        .iter()
        .filter(|(event, value)| {
            !desired.contains_key(*event) && value.as_array().is_some_and(Vec::is_empty)
        })
        .map(|(event, _)| event.clone())
        .collect();
    for event in empty {
        hooks.remove(&event);
    }

    write_config(&config_path, &data)?;
    Ok(format!(
        "installed {} hooks in {}",
        harness.as_str(),
        config_path.display()
    ))
}

/// Delete exactly the hook entries `install` wrote; user hooks stay.
pub fn remove(harness: Harness) -> Result<String, String> {
    let config_path = hook_config_path(harness)?;
    if !config_path.exists() {
        return Ok(format!(
            "nothing to remove: {} does not exist",
            config_path.display()
        ));
    }
    let mut data = load_config(&config_path)?;
    let Some(hooks) = data.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(format!(
            "no Auto Memory hook entries in {}",
            config_path.display()
        ));
    };

    let mut removed = false;
    let mut empty = Vec::new();
    for (event, groups) in hooks.iter_mut() {
        let Some(array) = groups.as_array_mut() else {
            continue;
        };
        let before = array.len();
        strip_owned_hooks(array);
        if array.len() != before {
            removed = true;
            if array.is_empty() {
                empty.push(event.clone());
            }
        }
    }
    for event in empty {
        hooks.remove(&event);
    }
    if !removed {
        return Ok(format!(
            "no Auto Memory hook entries in {}",
            config_path.display()
        ));
    }
    if hooks.is_empty() {
        data.remove("hooks");
    }
    write_config(&config_path, &data)?;
    Ok(format!(
        "removed {} hooks from {}",
        harness.as_str(),
        config_path.display()
    ))
}

/// Run one local trace sweep and format the reference summary.
pub fn flush(older_than_days: u64) -> String {
    let result = archive::flush(older_than_days);
    if result.skipped {
        return "flush skipped: another flush is already running".to_owned();
    }
    format!(
        "swept {} envelope(s): {} archived, {} duplicate(s), {} pending, {} invalid, {} pruned",
        result.swept,
        result.archived,
        result.duplicates,
        result.pending,
        result.invalid,
        result.pruned
    )
}

/// The `hook status` report.
pub fn status(harness: Harness, mapping_dir: &Path) -> String {
    let (settings, configured) = load_harness_settings(harness, mapping_dir);
    let profile = harness.profile();
    let mut lines = vec![
        format!("inbox: {}", inbox::inbox_dir().display()),
        format!("pending envelopes: {}", inbox::list_envelopes().len()),
        format!("archived envelopes: {}", inbox::archived_count()),
        format!(
            "last flush: {}",
            inbox::last_flush().unwrap_or_else(|| "never".to_owned())
        ),
        format!(
            "settings ({}, {}): {}",
            harness.as_str(),
            mapping_dir.display(),
            if configured { "found" } else { "not found" }
        ),
        format!(
            "primary project: {}",
            settings.primary_project.as_deref().unwrap_or("(not set)")
        ),
        format!(
            "session profile: {}",
            settings
                .session_profile
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or("general")
        ),
        format!(
            "repository: {}",
            settings.repository.as_deref().unwrap_or("(not set)")
        ),
        format!(
            "checkpoint on compact: {}",
            on_off(settings.checkpoint_on_compact)
        ),
        format!("capture events: {}", on_off(settings.capture_events)),
        format!(
            "capture folder: {}",
            if settings.capture_folder.is_empty() {
                profile.default_capture_folder
            } else {
                &settings.capture_folder
            }
        ),
        format!("auto-memory version: {}", env!("CARGO_PKG_VERSION")),
        format!(
            "uv: {}",
            uv_version().unwrap_or_else(|| "(not found)".to_owned())
        ),
    ];
    if settings.is_coding() && settings.repository.is_none() {
        lines.push(
            "warning: coding profile requires repository in Auto Memory hook settings".to_owned(),
        );
    }
    lines.join("\n")
}

/// The installed hooks' command prefix.
fn hook_launcher() -> String {
    for binary in ["auto-memory"] {
        if which(binary).is_some() && supports_hook(binary) {
            return binary.to_owned();
        }
    }
    std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "auto-memory".to_owned())
}

fn supports_hook(binary: &str) -> bool {
    Command::new(binary)
        .args(["hook", "--help"])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success())
}

fn which(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(binary))
        .find(|candidate| candidate.is_file())
}

fn hook_config_path(harness: Harness) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "cannot locate the user home directory".to_owned())?;
    match harness {
        Harness::Claude => Ok(home.join(".claude").join("settings.json")),
        Harness::Codex => Ok(home.join(".codex").join("hooks.json")),
        other => Err(format!(
            "hook install/remove supports claude and codex, not {}",
            other.as_str()
        )),
    }
}

fn owned_hook_groups(harness: Harness, launcher: &str) -> Map<String, Value> {
    let mut groups = Map::new();
    match harness {
        Harness::Claude => {
            groups.insert(
                "SessionStart".to_owned(),
                group(
                    &format!("{launcher} hook session-start --harness claude"),
                    20,
                    None,
                ),
            );
            groups.insert(
                "PreCompact".to_owned(),
                group(
                    &format!("{launcher} hook pre-compact --harness claude"),
                    120,
                    None,
                ),
            );
        }
        Harness::Codex => {
            groups.insert(
                "SessionStart".to_owned(),
                group(
                    &format!("{launcher} hook session-start --harness codex"),
                    30,
                    Some("startup|resume|compact"),
                ),
            );
            groups.insert(
                "PreCompact".to_owned(),
                group(
                    &format!("{launcher} hook pre-compact --harness codex"),
                    60,
                    Some("manual|auto"),
                ),
            );
        }
        _ => {}
    }
    groups
}

fn group(command: &str, timeout: u64, matcher: Option<&str>) -> Value {
    let mut entry = Map::new();
    entry.insert("type".to_owned(), Value::String("command".to_owned()));
    entry.insert("command".to_owned(), Value::String(command.to_owned()));
    entry.insert("timeout".to_owned(), Value::from(timeout));
    let mut group = Map::new();
    group.insert("hooks".to_owned(), Value::Array(vec![Value::Object(entry)]));
    if let Some(matcher) = matcher {
        group.insert("matcher".to_owned(), Value::String(matcher.to_owned()));
    }
    Value::Object(group)
}

fn strip_owned_hooks(groups: &mut Vec<Value>) {
    for group in groups.iter_mut() {
        let Some(object) = group.as_object_mut() else {
            continue;
        };
        let Some(hooks) = object.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        hooks.retain(|hook| !is_owned_hook(hook));
    }
    groups.retain(|group| {
        group
            .get("hooks")
            .and_then(Value::as_array)
            .is_none_or(|hooks| !hooks.is_empty())
    });
}

fn is_owned_hook(value: &Value) -> bool {
    let Some(command) = value.get("command").and_then(Value::as_str) else {
        return false;
    };
    let tokens: Vec<&str> = command.split_whitespace().collect();
    tokens.windows(4).any(|window| {
        window[0] == "hook"
            && OWNED_VERBS.contains(&window[1])
            && window[2] == "--harness"
            && Harness::parse(window[3]).is_some()
    })
}

fn load_config(path: &Path) -> Result<Map<String, Value>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    match serde_json::from_str(&text) {
        Ok(Value::Object(data)) => Ok(data),
        Ok(_) => Err(format!(
            "{} is not a JSON object; fix it and retry",
            path.display()
        )),
        Err(error) => Err(format!(
            "{} is not valid JSON ({error}); fix it and retry",
            path.display()
        )),
    }
}

fn write_config(path: &Path, data: &Map<String, Value>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(data.clone()))
            .map_err(|error| error.to_string())?
    );
    let tmp = path.with_file_name(format!(
        "{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("hooks.json")
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|error| format!("cannot write {}: {error}", tmp.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|error| format!("cannot write {}: {error}", tmp.display()))?;
    file.sync_all()
        .map_err(|error| format!("cannot sync {}: {error}", tmp.display()))?;
    #[cfg(unix)]
    if let Ok(metadata) = fs::metadata(path) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(
            &tmp,
            fs::Permissions::from_mode(metadata.permissions().mode()),
        );
    }
    fs::rename(&tmp, path).map_err(|error| format!("cannot replace {}: {error}", path.display()))
}

fn uv_version() -> Option<String> {
    let output = Command::new("uv").arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

/// A settings summary used by `hook status` tests without reading a real home.
pub fn summary(settings: &Settings) -> String {
    format!(
        "primary project: {}\nsession profile: {}\nrepository: {}\ncheckpoint on compact: {}\n\
         capture events: {}\ncapture folder: {}",
        settings.primary_project.as_deref().unwrap_or("(not set)"),
        settings
            .session_profile
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("general"),
        settings.repository.as_deref().unwrap_or("(not set)"),
        on_off(settings.checkpoint_on_compact),
        on_off(settings.capture_events),
        settings.capture_folder
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn ownership_matches_every_written_launcher_form() {
        for command in [
            "auto-memory hook session-start --harness claude",
            "/usr/local/bin/auto-memory hook pre-compact --harness codex",
            "uvx \"auto-memory-rs>=1\" hook stop --harness codex",
        ] {
            assert!(
                is_owned_hook(&json!({"command": command})),
                "not owned: {command}"
            );
        }
        for command in [
            "auto-memory search notes",
            "auto-memory hook session-start --project oracle",
            "auto-memory hook unknown-verb --harness claude",
        ] {
            assert!(
                !is_owned_hook(&json!({"command": command})),
                "owned: {command}"
            );
        }
    }

    #[test]
    fn strip_keeps_user_hooks_and_drops_only_ours() {
        let mut groups = vec![
            json!({"hooks": [
                {"command": "auto-memory hook session-start --harness claude"},
                {"command": "user-hook"}
            ]}),
            json!({"matcher": "x", "hooks": [
                {"command": "auto-memory hook pre-compact --harness codex"}
            ]}),
            json!({"not": "a group"}),
        ];
        strip_owned_hooks(&mut groups);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["hooks"].as_array().unwrap().len(), 1);
        assert_eq!(groups[0]["hooks"][0]["command"], "user-hook");
        assert_eq!(groups[1]["not"], "a group");
    }
}
