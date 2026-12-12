//! Harness settings resolution.
//!
//! Ported from the reference `load_*_settings` family in
//! `basic_memory.cli.commands.hook`. Each harness stores its project mapping in
//! a different place; this module merges user-level and project-level files and
//! reports whether *any* source was found, which drives the first-run setup
//! nudge. A malformed source **fails closed** (capture disabled) rather than
//! mixing a later route with incomplete earlier settings.
//!
//! Harnesses the reference product also serves (Codex, Pi) use this port's own
//! mapping files and `autoMemory` block; nothing outside this repository reads
//! them, so the names are ours rather than upstream's. Claude Code keeps its own
//! `settings.json` file but also uses the `autoMemory` block. Tact and DeepSeek
//! each use their own directory and `autoMemory` block; Antigravity uses
//! `~/.gemini/config/auto-memory.json` at user level and `.agents/auto-memory.json`
//! at project level, the same block under different roots. The mapping sources
//! never overlap, which is what keeps one host's settings from steering another
//! host's session.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::profiles::{Harness, HarnessProfile};

/// The resolved Auto Memory mapping for one harness evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// `primaryProject` — the project permalink checkpoints and recall target.
    pub primary_project: Option<String>,
    /// Folder checkpoints are written to.
    pub capture_folder: String,
    /// SessionStart recall window (e.g. `7d`).
    pub recall_timeframe: String,
    /// Overrides the profile's default recall guidance when set.
    pub recall_prompt: Option<String>,
    /// Short user-declared emphasis shown in the brief header.
    pub focus: Option<String>,
    /// Project placement conventions surfaced in the "where to write" section.
    pub placement_conventions: Option<String>,
    /// `general` (default) or `coding`.
    pub session_profile: Option<String>,
    /// Stable repository identifier, required when `session_profile` is coding.
    pub repository: Option<String>,
    /// Whether a post-compaction checkpoint is requested.
    pub checkpoint_on_compact: bool,
    /// Whether lifecycle events are captured (unused in this slice, kept for parity).
    pub capture_events: bool,
}

impl Settings {
    fn defaults(profile: &HarnessProfile, capture_folder: String) -> Self {
        Self {
            primary_project: None,
            capture_folder,
            recall_timeframe: profile.default_recall_timeframe.to_owned(),
            recall_prompt: None,
            focus: None,
            placement_conventions: None,
            session_profile: None,
            repository: None,
            checkpoint_on_compact: false,
            capture_events: false,
        }
    }

    /// Whether the coding session profile is selected.
    pub fn is_coding(&self) -> bool {
        self.session_profile.as_deref() == Some(super::profiles::CODING_SESSION_PROFILE)
    }
}

/// The directory used for project mapping: an explicit override, else the hook
/// payload's `cwd`, else the process working directory.
pub fn mapping_dir(override_dir: Option<&Path>, event_cwd: &str) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    if !event_cwd.is_empty() {
        return PathBuf::from(event_cwd);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Load the settings for one harness, plus whether any source was configured.
pub fn load_harness_settings(harness: Harness, directory: &Path) -> (Settings, bool) {
    let home = home_dir();
    match harness {
        Harness::Claude => {
            let user_dir = claude_config_dir(home.as_deref());
            load_claude_settings(directory, home.as_deref(), &user_dir)
        }
        Harness::Codex => load_codex_settings(directory, home.as_deref()),
        Harness::Pi => load_pi_settings(directory),
        Harness::Tact => load_tact_settings(directory, home.as_deref()),
        Harness::Deepseek => load_deepseek_settings(directory, home.as_deref()),
        Harness::Antigravity => load_antigravity_settings(directory, home.as_deref()),
    }
}

// --- The `<dir>/<mapping file>` layouts ---

/// Where one harness keeps its project mapping.
///
/// The two levels are separate names because Antigravity's user root
/// (`~/.gemini/config/`) is not the same directory name as its workspace root
/// (`.agents/`); every other harness here uses one name at both levels.
#[derive(Clone, Copy)]
struct MappingLayout<'a> {
    /// Directory under the user home (e.g. `.codex`).
    user_dir: &'a str,
    /// Directory under the nearest project root (e.g. `.agents`).
    project_dir: &'a str,
    /// Mapping file name inside both roots.
    file_name: &'a str,
    /// JSON key carrying auto-memory's settings; the whole document is read
    /// when absent.
    block_key: &'a str,
    /// Whether the supplied user root already *is* the harness directory.
    home_is_dir: bool,
}

fn load_codex_settings(directory: &Path, home: Option<&Path>) -> (Settings, bool) {
    // Auto Memory's Codex package uses its own mapping file and block key, so a
    // reference Basic Memory mapping cannot silently steer this port's session.
    load_agent_dir_settings(
        Harness::Codex.profile(),
        MappingLayout {
            user_dir: ".codex",
            project_dir: ".codex",
            file_name: "auto-memory.json",
            block_key: "autoMemory",
            home_is_dir: false,
        },
        directory,
        home,
    )
}

/// Tact keeps its configuration in `.tact/` (the same directory as `tact.db`
/// and `hooks.json`), and the file is `auto-memory.json`, matching Codex's
/// package but under its own directory.
///
/// Tact is this port's own harness: the reference product never reads anything
/// under `.tact/` (grep `.tact` across the 0.23.2 install: no hits), so nothing
/// outside this repository has to agree with the name.
fn load_tact_settings(directory: &Path, home: Option<&Path>) -> (Settings, bool) {
    load_agent_dir_settings(
        Harness::Tact.profile(),
        MappingLayout {
            user_dir: ".tact",
            project_dir: ".tact",
            file_name: "auto-memory.json",
            block_key: "autoMemory",
            home_is_dir: false,
        },
        directory,
        home,
    )
}

/// DeepSeek Harness keeps its configuration in a `.dsh/` directory — per project
/// under the checkout, and at user level in `$DSH_HOME` (default `~/.dsh`). The
/// file is `auto-memory.json` under an `autoMemory` block — the same shape Tact
/// uses, but a different directory, so the two never read each other's mapping.
///
/// `$DSH_HOME` is honoured when it is set, because that is where the harness
/// itself resolves its home (`@deepseek-ai/dsh-home-paths`); a user who moved it
/// would otherwise get a brief from settings this hook could not find.
///
/// Note the asymmetry the two roots need: `$DSH_HOME` **is** the `.dsh`
/// directory (it already ends in `.dsh`), while the project root is the
/// checkout and the `.dsh` segment has to be appended. Handing `$DSH_HOME` to
/// the shared loader would look for `~/.dsh/.dsh/auto-memory.json`.
fn load_deepseek_settings(directory: &Path, home: Option<&Path>) -> (Settings, bool) {
    let dsh_home = std::env::var_os("DSH_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    load_deepseek_settings_at(directory, dsh_home.as_deref().or(home), dsh_home.is_some())
}

/// [`load_deepseek_settings`] with the user-level root supplied instead of
/// resolved from `$DSH_HOME`, plus whether that root already *is* the `.dsh`
/// directory.
///
/// The split exists so a test can name the root it means: `$DSH_HOME` is process
/// state, and a test that mutated it would race every other test in the binary.
fn load_deepseek_settings_at(
    directory: &Path,
    home: Option<&Path>,
    home_is_dsh: bool,
) -> (Settings, bool) {
    load_agent_dir_settings(
        Harness::Deepseek.profile(),
        MappingLayout {
            user_dir: ".dsh",
            project_dir: ".dsh",
            file_name: "auto-memory.json",
            block_key: "autoMemory",
            home_is_dir: home_is_dsh,
        },
        directory,
        home,
    )
}

/// Antigravity keeps its user-level customizations under `~/.gemini/config/`
/// and discovers workspace customizations under `<root>/.agents/`, so the two
/// roots are different directories — unlike every other harness here, whose
/// user and project levels share one directory name.
///
/// The file is `auto-memory.json` under an `autoMemory` block — auto-memory's
/// own file, since Antigravity's own configuration lives in `config.json`,
/// `hooks.json`, `mcp_config.json`, `plugins.json`, and `plugins/`.
fn load_antigravity_settings(directory: &Path, home: Option<&Path>) -> (Settings, bool) {
    load_agent_dir_settings(
        Harness::Antigravity.profile(),
        MappingLayout {
            user_dir: ".gemini/config",
            project_dir: ".agents",
            file_name: "auto-memory.json",
            block_key: "autoMemory",
            home_is_dir: false,
        },
        directory,
        home,
    )
}

/// Load settings from a user-level and a nearest-ancestor project file.
///
/// Codex (`.codex/auto-memory.json`), Claude Code (`.claude/settings.json`),
/// Tact (`.tact/auto-memory.json`), DeepSeek (`.dsh/auto-memory.json`), and
/// Antigravity (`.agents/auto-memory.json` + `~/.gemini/config/auto-memory.json`)
/// share the user/project precedence layout, but use host-specific block keys
/// and file shapes. [`MappingLayout`] carries the names; the loaders remain
/// separate where those shapes differ.
fn load_agent_dir_settings(
    profile: &HarnessProfile,
    layout: MappingLayout<'_>,
    directory: &Path,
    home: Option<&Path>,
) -> (Settings, bool) {
    let mut settings = Settings::defaults(profile, repo_scoped_capture_folder(profile, directory));
    // Lifecycle capture and checkpoint prompting are enabled when omitted.
    settings.checkpoint_on_compact = true;
    settings.capture_events = true;

    // `home_is_dir` distinguishes a home that *contains* the harness directory
    // (`~` → `~/.codex/…`) from one that already *is* it (`$DSH_HOME` →
    // `$DSH_HOME/auto-memory.json`). It applies to the **user level only**: a
    // project root is always a checkout, so the harness directory is appended
    // there regardless of where the user level lives.
    let user_file = |root: &Path| {
        if layout.home_is_dir {
            root.join(layout.file_name)
        } else {
            root.join(layout.user_dir).join(layout.file_name)
        }
    };
    let project_file = |root: &Path| root.join(layout.project_dir).join(layout.file_name);
    let mut sources: Vec<PathBuf> = Vec::new();
    if let Some(home) = home {
        sources.push(user_file(home));
    }
    let project = project_dir(directory, |dir| project_file(dir).is_file());
    let project_path = project_file(&project);
    if sources.first() != Some(&project_path) {
        sources.push(project_path);
    }

    let mut found = false;
    for path in sources {
        match read_json_object(&path) {
            None => continue,
            Some(None) => {
                // Malformed configured source: fail closed for the whole evaluation.
                settings.checkpoint_on_compact = false;
                settings.capture_events = false;
                return (settings, true);
            }
            Some(Some(data)) => {
                found = true;
                if let Some(block) = settings_block(&data, layout.block_key) {
                    apply_block(&mut settings, block);
                }
            }
        }
    }
    (settings, found)
}

/// Reads the harness's block key when present, else the whole document; a
/// non-object block is malformed and disables recall.
///
/// The key is per-harness (`autoMemory` for every harness in this port) so a file
/// never has to carry another product's vocabulary. A block written under the
/// wrong key is not an error: it reads as an unknown setting, which lands on the
/// same "configured, but no project pinned" path as any other typo.
fn settings_block<'a>(
    data: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Option<&'a serde_json::Map<String, Value>> {
    match data.get(key) {
        Some(Value::Object(block)) => Some(block),
        Some(_) => None,
        None => Some(data),
    }
}

/// Namespace the capture folder by the current repository directory, so one
/// user-level config serves many checkouts.
fn repo_scoped_capture_folder(profile: &HarnessProfile, directory: &Path) -> String {
    let repo_root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(directory)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|value| !value.is_empty());
    let Some(root) = repo_root else {
        return profile.default_capture_folder.to_owned();
    };
    match Path::new(&root)
        .file_name()
        .map(|name| name.to_string_lossy())
    {
        Some(name) if !name.is_empty() => format!("{}/{name}", profile.default_capture_folder),
        _ => profile.default_capture_folder.to_owned(),
    }
}

// --- Claude ---

fn load_claude_settings(
    directory: &Path,
    home: Option<&Path>,
    user_dir: &Path,
) -> (Settings, bool) {
    let profile = Harness::Claude.profile();
    let mut settings = Settings::defaults(profile, profile.default_capture_folder.to_owned());
    settings.capture_events = true;

    let mut sources: Vec<PathBuf> = vec![user_dir.join("settings.json")];
    let project = claude_project_dir(directory);
    // `~/.claude` is user-level config, not a project mapping: never re-enter it
    // as a higher-precedence project source.
    if home != Some(project.as_path()) {
        let seen: Vec<PathBuf> = sources
            .iter()
            .filter_map(|path| path.canonicalize().ok())
            .collect();
        for name in ["settings.json", "settings.local.json"] {
            let path = project.join(".claude").join(name);
            if path
                .canonicalize()
                .ok()
                .is_some_and(|canonical| seen.contains(&canonical))
            {
                continue;
            }
            sources.push(path);
        }
    }

    let mut found = false;
    for path in sources {
        match read_claude_block(&path) {
            ClaudeBlock::Absent => continue,
            ClaudeBlock::Malformed => return (settings, true),
            ClaudeBlock::Block(block) => {
                found = true;
                apply_block(&mut settings, &block);
            }
        }
    }
    (settings, found)
}

enum ClaudeBlock {
    /// File missing, or present without an `autoMemory` key.
    Absent,
    /// File present but unreadable, or `autoMemory` is not an object.
    Malformed,
    /// A usable `autoMemory` object.
    Block(serde_json::Map<String, Value>),
}

fn read_claude_block(path: &Path) -> ClaudeBlock {
    match read_json_object(path) {
        None => ClaudeBlock::Absent,
        Some(None) => ClaudeBlock::Malformed,
        Some(Some(data)) => match data.get("autoMemory") {
            None => ClaudeBlock::Absent,
            Some(Value::Object(block)) => ClaudeBlock::Block(block.clone()),
            Some(_) => ClaudeBlock::Malformed,
        },
    }
}

/// Claude Code treats `CLAUDE_CONFIG_DIR` as a literal replacement for
/// `~/.claude`, including relative and whitespace values.
fn claude_config_dir(home: Option<&Path>) -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(value) => PathBuf::from(value),
        None => home.map_or_else(|| PathBuf::from(".claude"), |home| home.join(".claude")),
    }
}

// --- Pi ---

fn load_pi_settings(directory: &Path) -> (Settings, bool) {
    let profile = Harness::Pi.profile();
    // Pi package automation defaults off for privacy.
    let mut settings = Settings::defaults(profile, profile.default_capture_folder.to_owned());
    settings.recall_timeframe = profile.default_recall_timeframe.to_owned();

    let project = project_dir(directory, |dir| {
        dir.join(".pi").join("auto-memory.json").is_file()
    });
    let path = project.join(".pi").join("auto-memory.json");
    let Some(data) = read_json_object(&path) else {
        return (settings, false);
    };
    let Some(data) = data else {
        return (settings, true);
    };
    // The Pi config names routes `project` / `projectId`; the engine keeps the
    // `primaryProject` shape internally.
    for key in ["projectId", "project_id", "project"] {
        if let Some(value) = data.get(key).and_then(Value::as_str)
            && !value.is_empty()
        {
            settings.primary_project = Some(value.to_owned());
            break;
        }
    }
    if let Some(value) = data.get("captureFolder").and_then(Value::as_str) {
        settings.capture_folder = value.to_owned();
    }
    if let Some(value) = data.get("recallTimeframe").and_then(Value::as_str) {
        settings.recall_timeframe = value.to_owned();
    }
    if let Some(value) = data.get("captureEvents").and_then(Value::as_bool) {
        settings.capture_events = value;
    }
    (settings, true)
}

// --- Shared ---

/// Apply one `autoMemory` block over the current settings. Unknown keys are
/// ignored; a key of the wrong type leaves the default in place.
fn apply_block(settings: &mut Settings, block: &serde_json::Map<String, Value>) {
    if let Some(value) = block.get("primaryProject").and_then(Value::as_str)
        && !value.is_empty()
    {
        settings.primary_project = Some(value.to_owned());
    }
    if let Some(value) = block.get("captureFolder").and_then(Value::as_str)
        && !value.trim().is_empty()
    {
        settings.capture_folder = value.to_owned();
    }
    if let Some(value) = block.get("recallTimeframe").and_then(Value::as_str)
        && !value.is_empty()
    {
        settings.recall_timeframe = value.to_owned();
    }
    if let Some(value) = block.get("recallPrompt").and_then(Value::as_str) {
        settings.recall_prompt = Some(value.to_owned());
    }
    if let Some(value) = block.get("focus").and_then(Value::as_str) {
        settings.focus = Some(value.to_owned());
    }
    if let Some(value) = block.get("placementConventions").and_then(Value::as_str) {
        settings.placement_conventions = Some(value.to_owned());
    }
    if let Some(value) = block.get("sessionProfile").and_then(Value::as_str) {
        settings.session_profile = Some(value.to_owned());
    }
    if let Some(value) = block.get("repository").and_then(Value::as_str) {
        settings.repository = Some(value.to_owned());
    }
    if let Some(value) = block.get("checkpointOnCompact").and_then(Value::as_bool) {
        settings.checkpoint_on_compact = value;
    }
    if let Some(value) = block.get("captureEvents").and_then(Value::as_bool) {
        settings.capture_events = value;
    }
}

/// Nearest ancestor (including `directory`) satisfying `predicate`; falls back to
/// `directory` itself when none does.
fn project_dir(directory: &Path, predicate: impl Fn(&Path) -> bool) -> PathBuf {
    let start = directory
        .canonicalize()
        .unwrap_or_else(|_| directory.to_path_buf());
    let mut current = start.clone();
    loop {
        if predicate(&current) {
            return current;
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => return start,
        }
    }
}

fn claude_project_dir(directory: &Path) -> PathBuf {
    project_dir(directory, |dir| {
        dir.join(".claude").join("settings.json").is_file()
            || dir.join(".claude").join("settings.local.json").is_file()
    })
}

/// Read a JSON object from `path`.
///
/// `None` = the file is absent. `Some(None)` = present but unusable (read error,
/// invalid JSON, or not an object). `Some(Some(value))` = a parsed object.
fn read_json_object(path: &Path) -> Option<Option<serde_json::Map<String, Value>>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(None),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(object)) => Some(Some(object)),
        _ => Some(None),
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    #[test]
    fn codex_defaults_enable_capture_and_checkpointing() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        let (settings, found) = load_codex_settings(project.path(), Some(home.path()));
        assert!(!found);
        assert!(settings.checkpoint_on_compact);
        assert!(settings.capture_events);
        assert_eq!(settings.capture_folder, "codex");
        assert_eq!(settings.recall_timeframe, "7d");
        assert_eq!(settings.primary_project, None);
    }

    #[test]
    fn codex_project_file_overrides_user_file() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &home.path().join(".codex/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "user", "checkpointOnCompact": false}}"#,
        );
        write(
            &project.path().join(".codex/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "project"}}"#,
        );
        let (settings, found) = load_codex_settings(project.path(), Some(home.path()));
        assert!(found);
        assert_eq!(settings.primary_project.as_deref(), Some("project"));
        // The project file did not mention it, so the user value survives.
        assert!(!settings.checkpoint_on_compact);
    }

    #[test]
    fn codex_malformed_source_fails_closed() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".codex/auto-memory.json"),
            "{ not json",
        );
        let (settings, found) = load_codex_settings(project.path(), Some(home.path()));
        assert!(found);
        assert!(!settings.capture_events);
        assert!(!settings.checkpoint_on_compact);
    }

    #[test]
    fn tact_defaults_enable_capture_and_checkpointing() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
        assert!(!found);
        assert!(settings.checkpoint_on_compact);
        assert!(settings.capture_events);
        assert_eq!(settings.capture_folder, "tact");
        assert_eq!(settings.recall_timeframe, "7d");
        assert_eq!(settings.primary_project, None);
    }

    #[test]
    fn tact_project_file_overrides_user_file() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &home.path().join(".tact/auto-memory.json"),
            r#"{"primaryProject": "user", "checkpointOnCompact": false}"#,
        );
        write(
            &project.path().join(".tact/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "project", "captureFolder": "notes"}}"#,
        );
        let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
        assert!(found);
        assert_eq!(settings.primary_project.as_deref(), Some("project"));
        assert_eq!(settings.capture_folder, "notes");
        // The project file did not mention it, so the user value survives.
        assert!(!settings.checkpoint_on_compact);
    }

    /// Tact's file is `auto-memory.json`; a differently named mapping file in
    /// `.tact/` must not be picked up, or a foreign mapping could silently steer
    /// an auto-memory session.
    #[test]
    fn tact_ignores_a_foreign_mapping_file() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".tact/foreign-memory.json"),
            r#"{"autoMemory": {"primaryProject": "foreign-project"}}"#,
        );
        let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
        assert!(!found);
        assert_eq!(settings.primary_project, None);
    }

    /// The block key is per-harness too: an unrelated block inside auto-memory's
    /// own file is an unknown setting, not a fallback spelling.
    #[test]
    fn tact_does_not_read_a_foreign_block_key() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".tact/auto-memory.json"),
            r#"{"foreignMemory": {"primaryProject": "wrong-key"}}"#,
        );
        let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
        assert!(found);
        assert_eq!(settings.primary_project, None);
    }

    #[test]
    fn tact_malformed_source_fails_closed() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(&project.path().join(".tact/auto-memory.json"), "{ not json");
        let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
        assert!(found);
        assert!(!settings.capture_events);
        assert!(!settings.checkpoint_on_compact);
    }

    /// `.tact/` also holds `tact.db` and `hooks.json`; a mapping file is what
    /// makes a directory the project root, so a bare `.tact/tact.db` must not.
    #[test]
    fn tact_ignores_a_tact_directory_without_a_mapping_file() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        std::fs::create_dir_all(project.path().join(".tact")).expect("mkdir");
        std::fs::write(project.path().join(".tact/tact.db"), b"not a mapping").expect("write");
        let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
        assert!(!found);
        assert_eq!(settings.primary_project, None);
    }

    #[test]
    fn claude_reads_auto_memory_block_and_ignores_missing_it() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".claude/settings.json"),
            r#"{"autoMemory": {"primaryProject": "demo", "recallTimeframe": "3d"}}"#,
        );
        let user_dir = home.path().join(".claude");
        let (settings, found) = load_claude_settings(project.path(), Some(home.path()), &user_dir);
        assert!(found);
        assert_eq!(settings.primary_project.as_deref(), Some("demo"));
        assert_eq!(settings.capture_folder, "sessions");
        assert_eq!(settings.recall_timeframe, "3d");

        // A settings file without an autoMemory block is "absent", not malformed.
        let other = tempfile::tempdir().expect("other");
        write(
            &other.path().join(".claude/settings.json"),
            r#"{"permissions": {}}"#,
        );
        let (settings, found) = load_claude_settings(other.path(), Some(home.path()), &user_dir);
        assert!(!found);
        assert_eq!(settings.primary_project, None);
    }

    #[test]
    fn deepseek_defaults_enable_capture_and_checkpointing() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
        assert!(!found);
        assert!(settings.checkpoint_on_compact);
        assert!(settings.capture_events);
        assert_eq!(settings.capture_folder, "deepseek");
        assert_eq!(settings.recall_timeframe, "7d");
        assert_eq!(settings.primary_project, None);
    }

    #[test]
    fn deepseek_project_file_overrides_user_file() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &home.path().join(".dsh/auto-memory.json"),
            r#"{"primaryProject": "user", "checkpointOnCompact": false}"#,
        );
        write(
            &project.path().join(".dsh/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "project", "captureFolder": "handoffs"}}"#,
        );
        let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
        assert!(found);
        assert_eq!(settings.primary_project.as_deref(), Some("project"));
        assert_eq!(settings.capture_folder, "handoffs");
        // The project file did not mention it, so the user value survives.
        assert!(!settings.checkpoint_on_compact);
    }

    #[test]
    fn deepseek_malformed_source_fails_closed() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(&project.path().join(".dsh/auto-memory.json"), "{ not json");
        let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
        assert!(found);
        assert!(!settings.capture_events);
        assert!(!settings.checkpoint_on_compact);
    }

    /// The isolation contract, from the DeepSeek side: a repo that carries a
    /// Codex or Tact mapping but no `.dsh/auto-memory.json` is **unconfigured**
    /// for this harness. Installing the DeepSeek package must not make a session
    /// inherit a neighbouring host's project, capture folder, or phrasing.
    #[test]
    fn deepseek_ignores_the_codex_and_tact_mapping_files() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".codex/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "codex-project"}}"#,
        );
        write(
            &project.path().join(".tact/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "tact-project"}}"#,
        );
        let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
        assert!(
            !found,
            "a foreign mapping file must not count as configured"
        );
        assert_eq!(settings.primary_project, None);
        assert_eq!(settings.capture_folder, "deepseek");
    }

    /// The same contract from the other side: a `.dsh/auto-memory.json` is
    /// invisible to the Codex and Tact loaders, so adding the DeepSeek package
    /// cannot change what those hosts recall.
    #[test]
    fn codex_and_tact_ignore_the_deepseek_mapping_file() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".dsh/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "deepseek-project"}}"#,
        );
        for (label, (settings, found)) in [
            (
                "codex",
                load_codex_settings(project.path(), Some(home.path())),
            ),
            (
                "tact",
                load_tact_settings(project.path(), Some(home.path())),
            ),
        ] {
            assert!(!found, "{label} treated .dsh/ as configured");
            assert_eq!(settings.primary_project, None, "{label} read .dsh/");
        }
    }

    /// `$DSH_HOME` replaces the user-level root, matching where the harness
    /// itself looks. `HOME` is the fallback when it is unset or empty.
    ///
    /// The two roots are not the same shape: `$DSH_HOME` already **is** the
    /// `.dsh` directory (`~/.dsh`), while `HOME` contains it. Regression: the
    /// first cut appended `.dsh` to both, so a real `$DSH_HOME` was looked up as
    /// `~/.dsh/.dsh/auto-memory.json` and silently found nothing.
    #[test]
    fn deepseek_user_root_prefers_dsh_home() {
        let home = tempfile::tempdir().expect("home");
        let dsh_home = tempfile::tempdir().expect("dsh home");
        let project = tempfile::tempdir().expect("project");
        write(
            &home.path().join(".dsh/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "from-home"}}"#,
        );
        write(
            &dsh_home.path().join("auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "from-dsh-home"}}"#,
        );
        // `$DSH_HOME` set: it is the `.dsh` directory itself.
        let (settings, _) = load_deepseek_settings_at(project.path(), Some(dsh_home.path()), true);
        assert_eq!(
            settings.primary_project.as_deref(),
            Some("from-dsh-home"),
            "the DSH home wins over HOME, without a second `.dsh` segment"
        );
        // `$DSH_HOME` unset: fall back to HOME, which does contain `.dsh`.
        let (settings, _) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
        assert_eq!(settings.primary_project.as_deref(), Some("from-home"));
    }

    /// The project-level file is `.dsh/auto-memory.json` under the checkout, for
    /// both root shapes — only the user level differs.
    #[test]
    fn deepseek_project_file_is_found_under_either_root_shape() {
        for dsh_home_set in [false, true] {
            let home = tempfile::tempdir().expect("home");
            let project = tempfile::tempdir().expect("project");
            write(
                &project.path().join(".dsh/auto-memory.json"),
                r#"{"autoMemory": {"primaryProject": "from-project"}}"#,
            );
            let (settings, found) =
                load_deepseek_settings_at(project.path(), Some(home.path()), dsh_home_set);
            assert!(found, "dsh_home_set={dsh_home_set}");
            assert_eq!(
                settings.primary_project.as_deref(),
                Some("from-project"),
                "dsh_home_set={dsh_home_set}"
            );
        }
    }

    /// A `.dsh/` directory without a mapping file is not a project root. The
    /// harness writes sessions, logs, and storages under `~/.dsh`, so a project
    /// `.dsh/` holding anything else must not re-anchor the search.
    #[test]
    fn deepseek_ignores_a_dsh_directory_without_a_mapping_file() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        std::fs::create_dir_all(project.path().join(".dsh")).expect("mkdir");
        std::fs::write(project.path().join(".dsh/sessions.json"), b"{}").expect("write");
        let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
        assert!(!found);
        assert_eq!(settings.primary_project, None);
    }

    #[test]
    fn antigravity_defaults_read_the_expected_profile() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
        assert!(!found);
        assert!(settings.checkpoint_on_compact);
        assert!(settings.capture_events);
        assert_eq!(settings.capture_folder, "antigravity");
        assert_eq!(settings.recall_timeframe, "7d");
        assert_eq!(settings.primary_project, None);
    }

    /// The two roots are deliberately different directories: Antigravity's user
    /// customizations live under `~/.gemini/config/`, while a workspace's live
    /// under `.agents/`.
    #[test]
    fn antigravity_project_file_overrides_the_user_file_under_the_gemini_root() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &home.path().join(".gemini/config/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "user", "checkpointOnCompact": false}}"#,
        );
        write(
            &project.path().join(".agents/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "project", "captureFolder": "handoffs"}}"#,
        );
        let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
        assert!(found);
        assert_eq!(settings.primary_project.as_deref(), Some("project"));
        assert_eq!(settings.capture_folder, "handoffs");
        // The project file did not mention it, so the user value survives.
        assert!(!settings.checkpoint_on_compact);
    }

    #[test]
    fn antigravity_malformed_source_fails_closed() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".agents/auto-memory.json"),
            "{ not json",
        );
        let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
        assert!(found);
        assert!(!settings.capture_events);
        assert!(!settings.checkpoint_on_compact);
    }

    /// `.agents/` is a shared customization root (this repo keeps a Tact
    /// marketplace under it), so only auto-memory's own mapping file may count
    /// as configuration.
    #[test]
    fn antigravity_ignores_an_agents_directory_without_a_mapping_file() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".agents/plugins/marketplace.json"),
            r#"{"name": "auto-memory", "plugins": []}"#,
        );
        let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
        assert!(!found);
        assert_eq!(settings.primary_project, None);
    }

    /// The isolation contract in both directions: a neighbouring host's mapping
    /// must not configure an Antigravity session, and `.agents/auto-memory.json`
    /// must not leak into Codex, Tact, or DeepSeek.
    #[test]
    fn antigravity_and_the_other_harnesses_keep_their_mappings_apart() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        for path in [
            ".codex/auto-memory.json",
            ".tact/auto-memory.json",
            ".dsh/auto-memory.json",
        ] {
            write(
                &project.path().join(path),
                r#"{"autoMemory": {"primaryProject": "foreign"}}"#,
            );
        }
        let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
        assert!(
            !found,
            "a foreign mapping file must not configure Antigravity"
        );
        assert_eq!(settings.primary_project, None);

        let isolated = tempfile::tempdir().expect("isolated");
        write(
            &isolated.path().join(".agents/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "antigravity-only"}}"#,
        );
        for (label, (settings, found)) in [
            (
                "codex",
                load_codex_settings(isolated.path(), Some(home.path())),
            ),
            (
                "tact",
                load_tact_settings(isolated.path(), Some(home.path())),
            ),
            (
                "deepseek",
                load_deepseek_settings_at(isolated.path(), Some(home.path()), false),
            ),
        ] {
            assert!(!found, "{label} treated .agents/ as configured");
            assert_eq!(settings.primary_project, None, "{label} read .agents/");
        }
    }

    #[test]
    fn mapping_dir_prefers_override_then_event_cwd() {
        let override_dir = PathBuf::from("/override");
        assert_eq!(
            mapping_dir(Some(&override_dir), "/event"),
            PathBuf::from("/override")
        );
        assert_eq!(mapping_dir(None, "/event"), PathBuf::from("/event"));
        assert!(!mapping_dir(None, "").as_os_str().is_empty());
    }
}
