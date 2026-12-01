//! `auto-memory hook` — the harness SessionStart/PreCompact front door.
//!
//! Two layers are pinned here: the library-level brief (header, fenced data,
//! recall prompt, bound) and the CLI contract (stdout carries the brief only,
//! and every failure path stays fail-open with exit 0).

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use auto_memory::hooks::envelope::envelope_from_json;
use auto_memory::hooks::settings::Settings;
use auto_memory::hooks::{Harness, build_session_brief};
use auto_memory::indexing::{RebuildOptions, rebuild_vault};
use auto_memory::storage::Store;

fn codex_settings() -> Settings {
    Settings {
        primary_project: Some("oracle".to_owned()),
        capture_folder: "codex".to_owned(),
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

fn tact_settings() -> Settings {
    Settings {
        capture_folder: "tact".to_owned(),
        ..codex_settings()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn brief_reports_project_and_stays_bounded() {
    let (_dir, store, project_id) = common::indexed_store("hook-brief");
    let profile = Harness::Codex.profile();
    let brief =
        build_session_brief(&store, project_id, profile, &codex_settings(), true, None).await;

    assert!(brief.contains("**Project:** oracle"), "{brief}");
    assert!(brief.contains("`````text"), "{brief}");
    assert!(
        brief.contains("_No active tasks, open decisions, or recent sessions in this project._"),
        "{brief}"
    );
    assert!(brief.contains("## Where to write"), "{brief}");
    assert!(brief.ends_with(profile.default_recall_prompt), "{brief}");
    assert!(brief.chars().count() <= auto_memory::hooks::profiles::MAX_BRIEF_CHARS);
}

/// A scratch vault holding one session note of `note_type`, indexed.
async fn vault_with_one_session(tag: &str, note_type: &str) -> (common::Scratch, Store, i64) {
    let scratch = common::Scratch::new(tag);
    let vault = scratch.join("vault");
    let note = vault.join("tact/demo/checkpoint.md");
    std::fs::create_dir_all(note.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &note,
        format!(
            "---\ntitle: Checkpoint probe\ntype: {note_type}\nstatus: open\n---\n\n\
             # Checkpoint probe\n\n- [fact] a session note for recall\n"
        ),
    )
    .expect("write note");

    let mut store = Store::open_in_memory().await.expect("store");
    let project_id = store
        .upsert_project("oracle", "oracle", &vault.to_string_lossy())
        .await
        .expect("project");
    rebuild_vault(
        &mut store,
        project_id,
        &vault,
        &RebuildOptions::new("oracle"),
    )
    .await
    .expect("rebuild");
    (scratch, store, project_id)
}

/// A recall window is a relative expression (`7d`), and it has to be resolved
/// before it reaches SQL. Regression: the brief passed it straight into
/// `datetime(updated_at) > datetime(?)`, which SQLite reads as `NULL`, so
/// "Recent sessions" came back empty on every default profile.
#[tokio::test(flavor = "multi_thread")]
async fn brief_recalls_a_recent_session_through_the_relative_window() {
    let (_scratch, store, project_id) =
        vault_with_one_session("hook-recall-window", "tact_session").await;
    let brief = build_session_brief(
        &store,
        project_id,
        Harness::Tact.profile(),
        &tact_settings(),
        true,
        None,
    )
    .await;
    // The reference's heading is `## Recent sessions ({count}) — where you left
    // off`: the count sits directly after the name, and the phrase after that.
    // Appending the count to the whole heading put it on the wrong side.
    assert!(
        brief.contains("## Recent sessions (1) — where you left off"),
        "{brief}"
    );
    assert!(brief.contains("Checkpoint probe"), "{brief}");
}

/// The Tact profile recalls Codex-written checkpoints too. The vault is shared,
/// and the Tact package already reads `codex_session_id` as a legacy field — so a
/// brief that hides the checkpoints the same vault already holds is worse than
/// one that shows another host's.
#[tokio::test(flavor = "multi_thread")]
async fn tact_brief_recalls_a_codex_written_checkpoint() {
    let (_scratch, store, project_id) =
        vault_with_one_session("hook-recall-cross", "codex_session").await;
    let brief = build_session_brief(
        &store,
        project_id,
        Harness::Tact.profile(),
        &tact_settings(),
        true,
        None,
    )
    .await;
    assert!(brief.contains("Checkpoint probe"), "{brief}");
}

#[tokio::test(flavor = "multi_thread")]
async fn checkpoint_prompt_prefixes_the_brief() {
    let (_dir, store, project_id) = common::indexed_store("hook-checkpoint");
    let brief = build_session_brief(
        &store,
        project_id,
        Harness::Codex.profile(),
        &codex_settings(),
        true,
        Some("CHECKPOINT NOW"),
    )
    .await;
    assert!(brief.starts_with("CHECKPOINT NOW\n\n---\n\n# Auto Memory — session context"));
}

#[tokio::test(flavor = "multi_thread")]
async fn coding_profile_without_repository_is_an_error_brief() {
    let (_dir, store, project_id) = common::indexed_store("hook-coding");
    let mut settings = codex_settings();
    settings.session_profile = Some("coding".to_owned());
    let brief = build_session_brief(
        &store,
        project_id,
        Harness::Codex.profile(),
        &settings,
        true,
        None,
    )
    .await;
    assert!(
        brief.contains("`repository` is missing from the Auto Memory hook settings"),
        "{brief}"
    );
}

/// Build a file-backed index over the fixture vault and return (scratch, index path).
fn file_index(tag: &str) -> (common::Scratch, PathBuf) {
    let scratch = common::Scratch::new(tag);
    let vault = scratch.join("vault");
    common::copy_dir(&common::fixtures_vault(), &vault);
    let index = scratch.join("memory.db");
    common::block_on(async {
        let mut store = Store::open(&index).await.expect("open index");
        let project_id = store
            .upsert_project("oracle", "oracle", &vault.to_string_lossy())
            .await
            .expect("project");
        rebuild_vault(
            &mut store,
            project_id,
            &vault,
            &RebuildOptions::new("oracle"),
        )
        .await
        .expect("rebuild");
    });
    (scratch, index)
}

/// Run `auto-memory hook …` with `HOME` pointed at an empty dir so the developer's
/// real `~/.codex/auto-memory.json` cannot leak into the test.
///
/// `XDG_CONFIG_HOME` is redirected too, so the user config file is resolved inside
/// the scratch home rather than wherever the developer's environment points.
fn run_hook(args: &[&str], stdin: &str, home: &Path) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env(
            "AUTO_MEMORY_CONFIG_DIR",
            home.join(".config").join("auto-memory"),
        )
        // `DSH_HOME` would otherwise point the DeepSeek loader at the developer's
        // real `~/.dsh`, the same leak the `HOME` redirect exists to prevent.
        .env("DSH_HOME", home.join(".dsh"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn auto-memory");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn cli_is_fail_open_when_the_index_is_missing() {
    let home = tempfile::tempdir().expect("home");
    let (code, stdout, _stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "codex",
            "--index",
            "/nonexistent/memory.db",
            "--project",
            "oracle",
        ],
        r#"{"hook_event_name":"SessionStart","cwd":"/tmp"}"#,
        home.path(),
    );
    assert_eq!(code, 0, "a hook must never fail its caller");
    assert!(
        stdout.is_empty(),
        "stdout must stay clean on failure: {stdout}"
    );
}

#[test]
fn cli_session_start_prints_a_brief_for_the_project() {
    let (scratch, index) = file_index("hook-cli");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"s1","source":"startup"}}"#,
        scratch.path().display()
    );
    let (code, stdout, _stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "codex",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0);
    assert!(stdout.contains("**Project:** oracle"), "{stdout}");
    assert!(stdout.contains("Auto Memory — session context"), "{stdout}");
}

#[test]
fn cli_pre_compact_prints_nothing_for_codex() {
    let home = tempfile::tempdir().expect("home");
    let (code, stdout, _stderr) = run_hook(
        &["hook", "pre-compact", "--harness", "codex"],
        r#"{"hook_event_name":"PreCompact","cwd":"/tmp","trigger":"auto"}"#,
        home.path(),
    );
    assert_eq!(code, 0);
    assert!(
        stdout.is_empty(),
        "Codex ignores PreCompact stdout: {stdout}"
    );
}

/// Tact's `additionalContext` is collected the same way Codex's is, so the CLI
/// contract is identical: a brief for the project, on stdout, exit 0.
#[test]
fn cli_session_start_prints_a_brief_for_a_tact_project() {
    let (scratch, index) = file_index("hook-cli-tact");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    // The real Tact payload (`build_payload` in `crates/tact/src/plugin/hooks.rs`).
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"s1","source":"startup","turn_id":"0","model":"gpt-5","permission_mode":"default","transcript_path":null}}"#,
        scratch.path().display()
    );
    let (code, stdout, _stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "tact",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0);
    assert!(stdout.contains("**Project:** oracle"), "{stdout}");
    assert!(stdout.contains("Auto Memory — session context"), "{stdout}");
    // The Tact profile's phrasing, not Codex's.
    assert!(
        stdout.contains("keep required repo rules in AGENTS.md"),
        "{stdout}"
    );
    assert!(!stdout.contains(".codex/"), "{stdout}");
}

#[test]
fn cli_pre_compact_prints_nothing_for_tact() {
    let home = tempfile::tempdir().expect("home");
    let (code, stdout, _stderr) = run_hook(
        &["hook", "pre-compact", "--harness", "tact"],
        r#"{"hook_event_name":"PreCompact","cwd":"/tmp","trigger":"auto"}"#,
        home.path(),
    );
    assert_eq!(code, 0);
    assert!(
        stdout.is_empty(),
        "Tact keeps only the hook's control, not its stdout: {stdout}"
    );
}

/// The DeepSeek Harness gets the same CLI contract as the other hosts: a brief
/// on stdout for the pinned project, exit 0, and its **own** profile's phrasing.
#[test]
fn cli_session_start_prints_a_brief_for_a_deepseek_project() {
    let (scratch, index) = file_index("hook-cli-deepseek");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"d1","source":"startup","turn_id":"0","model":"deepseek-v4.1-flash"}}"#,
        scratch.path().display()
    );
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "deepseek",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("**Project:** oracle"), "{stdout}");
    assert!(stdout.contains("Auto Memory — session context"), "{stdout}");
    assert!(
        stdout.contains("keep required repo rules in AGENTS.md"),
        "{stdout}"
    );
    assert!(!stdout.contains(".codex/"), "{stdout}");
    assert!(!stdout.contains(".tact/"), "{stdout}");
}

/// The isolation contract at the CLI boundary: with a Codex mapping present but
/// no `.dsh/auto-memory.json`, a DeepSeek hook is unconfigured and must print
/// the DeepSeek first-run nudge — never Codex's project.
#[test]
fn cli_deepseek_does_not_inherit_a_codex_mapping() {
    let (scratch, index) = file_index("hook-cli-deepseek-isolation");
    let home = scratch.join("home");
    std::fs::create_dir_all(home.join(".codex")).expect("codex dir");
    std::fs::write(
        home.join(".codex/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "codex-only"}}"#,
    )
    .expect("write mapping");
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"d2","source":"startup"}}"#,
        scratch.path().display()
    );
    let (code, stdout, _stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "deepseek",
            "--index",
            index.to_str().expect("utf8"),
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0);
    assert!(
        stdout.contains(".dsh/auto-memory.json"),
        "the nudge names the DeepSeek mapping file: {stdout}"
    );
    assert!(
        !stdout.contains("codex-only"),
        "a Codex mapping must not steer a DeepSeek session: {stdout}"
    );
}

#[test]
fn cli_pre_compact_prints_nothing_for_deepseek() {
    let home = tempfile::tempdir().expect("home");
    let (code, stdout, _stderr) = run_hook(
        &["hook", "pre-compact", "--harness", "deepseek"],
        r#"{"hook_event_name":"PreCompact","cwd":"/tmp","trigger":"auto"}"#,
        home.path(),
    );
    assert_eq!(code, 0);
    assert!(
        stdout.is_empty(),
        "DeepSeek keeps only the hook's control, not its stdout: {stdout}"
    );
}

/// A host that asks for a harness this build does not know gets "no brief", not
/// a usage error: the documented contract is that a hook never fails its caller,
/// and `--harness` used to be the one path that exited 2.
#[test]
fn cli_unknown_harness_fails_open() {
    let home = tempfile::tempdir().expect("home");
    let (code, stdout, _stderr) = run_hook(
        &["hook", "session-start", "--harness", "vscode"],
        r#"{"hook_event_name":"SessionStart","cwd":"/tmp"}"#,
        home.path(),
    );
    assert_eq!(code, 0, "a hook must never fail its caller");
    assert!(
        stdout.is_empty(),
        "an unknown harness must not print a brief: {stdout}"
    );
}

/// The first-run nudge names the file Tact actually reads — auto-memory's own
/// `.tact/auto-memory.json`, not another host's mapping file.
#[tokio::test(flavor = "multi_thread")]
async fn tact_brief_points_at_the_tact_config_file() {
    let (_dir, store, project_id) = common::indexed_store("hook-tact-nudge");
    let brief = build_session_brief(
        &store,
        project_id,
        Harness::Tact.profile(),
        &tact_settings(),
        false,
        None,
    )
    .await;
    assert!(brief.contains(".tact/auto-memory.json"), "{brief}");
    assert!(!brief.contains(".codex/"), "{brief}");
}

/// Write the user config file under `home`, the way a user would.
fn write_user_config(home: &Path, json: &str) {
    let dir = home.join(".config").join("auto-memory");
    std::fs::create_dir_all(&dir).expect("config dir");
    std::fs::write(dir.join("config.json"), json).expect("write config");
}

/// With a user config file, a hook needs nothing but the payload: no `--index`, no
/// `--project`, no environment variable (`specs/config-discovery-spec.md` §3).
#[test]
fn cli_hook_reads_the_index_and_project_from_the_user_config() {
    let (scratch, index) = file_index("hook-user-config");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    write_user_config(
        &home,
        &format!(
            r#"{{"index": "{}", "default_project": "oracle"}}"#,
            index.display()
        ),
    );

    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","source":"startup"}}"#,
        scratch.path().display()
    );
    let (code, stdout, stderr) = run_hook(
        &["hook", "session-start", "--harness", "tact"],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("**Project:** oracle"), "{stdout}");
    assert!(stdout.contains("Auto Memory — session context"), "{stdout}");
    assert!(
        !stdout.contains("not configured"),
        "a project named by the user config is configured: {stdout}"
    );
}

/// The Claude plugin forwards its `project` and `index` options to the hook as
/// flags. That pair must produce a complete brief without any `autoMemory`
/// mapping; otherwise the install flow resolves a project and then tells the
/// user the project is not set up.
#[test]
fn cli_explicit_project_is_a_complete_claude_configuration() {
    let (scratch, index) = file_index("hook-claude-plugin-config");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"s1","source":"startup"}}"#,
        scratch.path().display()
    );
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "claude",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("**Project:** oracle"), "{stdout}");
    assert!(
        !stdout.contains("isn't set up for this project"),
        "a resolved project must not get the first-run nudge: {stdout}"
    );
    assert!(stdout.contains("## Where to write"), "{stdout}");
}
#[test]
fn cli_hook_survives_an_unusable_user_config() {
    let (scratch, index) = file_index("hook-broken-config");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    write_user_config(&home, "{ not json");

    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","source":"startup"}}"#,
        scratch.path().display()
    );
    // `--index` still wins over the broken file, so the brief is produced anyway.
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "tact",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "a hook must never fail its caller");
    assert!(stdout.contains("**Project:** oracle"), "{stdout}");
    assert!(
        stderr.contains("unusable config"),
        "the hook must say why it ignored the file: {stderr}"
    );
}

/// `session-start` captures a SPEC-55 envelope by default, before it resolves a
/// project. The file is named by a UUIDv7 and carries the bounded lifecycle
/// metadata, not the brief.
#[test]
fn cli_session_start_captures_a_lifecycle_envelope() {
    let (scratch, index) = file_index("hook-wal-capture");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"s-wal","source":"compact","model":"gpt-5"}}"#,
        scratch.path().display()
    );
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "codex",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("**Project:** oracle"), "{stdout}");

    let inbox = home.join(".config/auto-memory/inbox");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&inbox)
        .expect("inbox")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    assert_eq!(files.len(), 1, "{files:?}");
    let text = std::fs::read_to_string(&files[0]).expect("read envelope");
    let envelope = envelope_from_json(&text).expect("parse envelope");
    assert_eq!(envelope.source, "codex");
    assert_eq!(envelope.event, "session_started");
    assert_eq!(envelope.source_session_id, "s-wal");
    assert_eq!(envelope.project_hint, "oracle");
    assert_eq!(envelope.payload["trigger"], "compact");
    assert_eq!(envelope.payload["model"], "gpt-5");
}

/// Claude's `PreCompact` output is delivered to the model, so it writes an
/// extractive checkpoint note as well as capturing the event.
#[test]
fn cli_pre_compact_claude_writes_an_extractive_checkpoint() {
    let (scratch, index) = file_index("hook-claude-checkpoint");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let transcript = scratch.join("transcript.jsonl");
    std::fs::write(
        &transcript,
        [
            r#"{"type":"user","message":{"role":"user","content":"Implement the hook WAL"}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"working on it"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":"also add status"}}"#,
        ]
        .join("\n"),
    )
    .expect("transcript");
    let stdin = format!(
        r#"{{"hook_event_name":"PreCompact","cwd":"{}","session_id":"claude-wal","trigger":"manual","transcript_path":"{}"}}"#,
        scratch.path().display(),
        transcript.display()
    );
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "pre-compact",
            "--harness",
            "claude",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.is_empty(), "PreCompact prints nothing: {stdout}");

    let mut notes: Vec<PathBuf> = walkdir::WalkDir::new(scratch.join("vault/sessions"))
        .into_iter()
        .filter_map(Result::ok)
        .map(|entry| entry.into_path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    notes.sort();
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = std::fs::read_to_string(&notes[0]).expect("read note");
    assert!(note.contains("type: session"), "{note}");
    assert!(note.contains("agent: claude-code"), "{note}");
    assert!(note.contains("session_id: claude-wal"), "{note}");
    assert!(!note.contains("claude_session_id:"), "{note}");
    assert!(note.contains("capture: extractive"), "{note}");
    assert!(
        note.contains("Opening request: Implement the hook WAL"),
        "{note}"
    );
    assert!(
        note.contains("session") && note.contains("auto-capture"),
        "{note}"
    );
}

/// Codex ignores `PreCompact` stdout, but the hook still runs before the
/// transcript is summarized. Writing the extractive note as a side effect gives
/// every compaction a durable checkpoint even if the resumed agent never acts
/// on the post-compaction request.
#[test]
fn cli_pre_compact_codex_writes_an_extractive_checkpoint() {
    let (scratch, index) = file_index("hook-codex-checkpoint");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let transcript = scratch.join("transcript.jsonl");
    std::fs::write(
        &transcript,
        [
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Implement the hook WAL"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"working on it"}]}}"#,
        ]
        .join("\n"),
    )
    .expect("transcript");
    let stdin = format!(
        r#"{{"hook_event_name":"PreCompact","cwd":"{}","session_id":"codex-wal","trigger":"auto","transcript_path":"{}"}}"#,
        scratch.path().display(),
        transcript.display()
    );
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "pre-compact",
            "--harness",
            "codex",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.is_empty(), "PreCompact prints nothing: {stdout}");

    let notes: Vec<PathBuf> = walkdir::WalkDir::new(scratch.join("vault/codex"))
        .into_iter()
        .filter_map(Result::ok)
        .map(|entry| entry.into_path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = std::fs::read_to_string(&notes[0]).expect("read note");
    assert!(note.contains("type: codex_session"), "{note}");
    assert!(note.contains("agent: codex"), "{note}");
    assert!(note.contains("session_id: codex-wal"), "{note}");
    assert!(note.contains("capture: extractive"), "{note}");
    assert!(
        note.contains("Opening request: Implement the hook WAL"),
        "{note}"
    );
}

/// The post-compaction request is a fallback: when `PreCompact` already wrote
/// the extractive note, the resumed agent is not asked to write a second one.
#[test]
fn cli_session_start_skips_the_prompt_after_a_codex_checkpoint() {
    let (scratch, index) = file_index("hook-codex-no-duplicate");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let transcript = scratch.join("transcript.jsonl");
    std::fs::write(
        &transcript,
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Implement the hook WAL"}]}}"#,
    )
    .expect("transcript");
    let pre_compact = format!(
        r#"{{"hook_event_name":"PreCompact","cwd":"{}","session_id":"codex-wal","trigger":"auto","transcript_path":"{}"}}"#,
        scratch.path().display(),
        transcript.display()
    );
    let (code, _stdout, stderr) = run_hook(
        &[
            "hook",
            "pre-compact",
            "--harness",
            "codex",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &pre_compact,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");

    let session_start = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"codex-wal","source":"compact"}}"#,
        scratch.path().display()
    );
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "codex",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &session_start,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(
        !stdout.contains("checkpoint required"),
        "an existing extractive checkpoint must not trigger a second one: {stdout}"
    );
    assert!(stdout.contains("**Project:** oracle"), "{stdout}");
}

/// Without a usable transcript, `PreCompact` writes nothing, so the
/// post-compaction `SessionStart` still asks for the authored checkpoint.
#[test]
fn cli_session_start_prompts_when_no_codex_checkpoint_was_written() {
    let (scratch, index) = file_index("hook-codex-fallback");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let session_start = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"codex-wal","source":"compact"}}"#,
        scratch.path().display()
    );
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "codex",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &session_start,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("Auto Memory checkpoint required after compaction"),
        "a missing extractive checkpoint must keep the fallback request: {stdout}"
    );
}

/// Flush archives valid envelopes once, leaves corrupt trace visible, and
/// records the last flush time.
#[test]
fn cli_flush_archives_once_and_keeps_invalid_trace() {
    let (scratch, index) = file_index("hook-flush");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","session_id":"s-flush","source":"startup"}}"#,
        scratch.path().display()
    );
    let (code, _stdout, stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "codex",
            "--index",
            index.to_str().expect("utf8"),
            "--project",
            "oracle",
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");

    let inbox = home.join(".config/auto-memory/inbox");
    std::fs::write(inbox.join("broken.json"), "{not json").expect("broken envelope");

    let (code, stdout, stderr) = run_hook(&["hook", "flush"], "", &home);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains(
            "swept 2 envelope(s): 1 archived, 0 duplicate(s), 0 pending, 1 invalid, 0 pruned"
        ),
        "{stdout}"
    );
    assert!(
        std::fs::read_to_string(inbox.join(".last-flush"))
            .expect("last flush")
            .contains('T')
    );
    assert!(inbox.join("broken.json").exists(), "corrupt trace stays");
    assert_eq!(
        std::fs::read_dir(inbox.join("processed"))
            .expect("processed")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .count(),
        1
    );

    let (code, stdout, _stderr) = run_hook(&["hook", "flush"], "", &home);
    assert_eq!(code, 0);
    assert!(
        stdout.contains(
            "swept 1 envelope(s): 0 archived, 0 duplicate(s), 0 pending, 1 invalid, 0 pruned"
        ),
        "{stdout}"
    );
}

#[test]
fn cli_stop_is_a_json_noop() {
    let home = tempfile::tempdir().expect("home");
    let (code, stdout, _stderr) =
        run_hook(&["hook", "stop", "--harness", "codex"], "", home.path());
    assert_eq!(code, 0);
    assert_eq!(stdout.trim(), r#"{"continue":true}"#);
}

#[test]
fn cli_status_reports_inbox_and_mapping() {
    let (scratch, index) = file_index("hook-status");
    let home = scratch.join("home");
    std::fs::create_dir_all(home.join(".codex")).expect("codex dir");
    std::fs::write(
        home.join(".codex/auto-memory.json"),
        r#"{"autoMemory":{"primaryProject":"oracle","captureEvents":false}}"#,
    )
    .expect("mapping");
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "status",
            "--harness",
            "codex",
            "--index",
            index.to_str().expect("utf8"),
            "--project-dir",
            scratch.path().to_str().expect("utf8"),
        ],
        "",
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("pending envelopes: 0"), "{stdout}");
    assert!(stdout.contains("settings (codex,"), "{stdout}");
    assert!(stdout.contains("primary project: oracle"), "{stdout}");
    assert!(stdout.contains("capture events: off"), "{stdout}");
    assert!(stdout.contains("auto-memory version:"), "{stdout}");
}

#[test]
fn cli_install_and_remove_preserve_user_hooks() {
    let home = tempfile::tempdir().expect("home");
    let settings = home.path().join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().expect("parent")).expect("claude dir");
    std::fs::write(
        &settings,
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"user-hook"}]}]},"permissions":{}}"#,
    )
    .expect("settings");

    let (code, stdout, stderr) =
        run_hook(&["hook", "install", "--harness", "claude"], "", home.path());
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("installed claude hooks"), "{stdout}");
    let text = std::fs::read_to_string(&settings).expect("read settings");
    let data: serde_json::Value = serde_json::from_str(&text).expect("json");
    let session_start = data["hooks"]["SessionStart"].as_array().expect("groups");
    assert_eq!(session_start.len(), 2, "{text}");
    assert_eq!(session_start[0]["hooks"][0]["command"], "user-hook");
    assert!(
        session_start[1]["hooks"][0]["command"]
            .as_str()
            .is_some_and(|command| command.contains("hook session-start --harness claude")),
        "{text}"
    );
    assert!(text.contains("\"PreCompact\""), "{text}");
    assert!(
        text.contains("\"permissions\""),
        "user config survives: {text}"
    );

    let (code, stdout, stderr) =
        run_hook(&["hook", "remove", "--harness", "claude"], "", home.path());
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("removed claude hooks"), "{stdout}");
    let text = std::fs::read_to_string(&settings).expect("read settings");
    let data: serde_json::Value = serde_json::from_str(&text).expect("json");
    let session_start = data["hooks"]["SessionStart"].as_array().expect("groups");
    assert_eq!(session_start.len(), 1, "{text}");
    assert_eq!(session_start[0]["hooks"][0]["command"], "user-hook");
    assert!(data["hooks"].get("PreCompact").is_none(), "{text}");
    assert!(text.contains("\"permissions\""), "{text}");
}

/// The first-run nudge names the projects the index actually has, so the user learns the
/// exact value to put in the mapping file without running another command.
#[test]
fn cli_hook_nudge_lists_the_registered_projects() {
    let (scratch, index) = file_index("hook-nudge");
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");

    // No mapping file, no `--project`: nothing resolves, which is the nudge's case.
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","source":"startup"}}"#,
        scratch.path().display()
    );
    let (code, stdout, stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "tact",
            "--index",
            index.to_str().expect("utf8"),
        ],
        &stdin,
        &home,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("not configured"), "{stdout}");
    assert!(
        stdout.contains("Registered projects in this index: oracle"),
        "the nudge must name what could be used: {stdout}"
    );
}

/// With no index to read, the nudge keeps its generic wording — and the hook does not
/// create the index just to look for candidates.
#[test]
fn cli_hook_nudge_stays_generic_without_an_index() {
    let home = tempfile::tempdir().expect("home");
    let index = home.path().join("memory.db");
    let stdin = format!(
        r#"{{"hook_event_name":"SessionStart","cwd":"{}","source":"startup"}}"#,
        home.path().display()
    );
    let (code, stdout, _stderr) = run_hook(
        &[
            "hook",
            "session-start",
            "--harness",
            "tact",
            "--index",
            index.to_str().expect("utf8"),
        ],
        &stdin,
        home.path(),
    );
    assert_eq!(code, 0);
    assert!(stdout.contains("not configured"), "{stdout}");
    assert!(!stdout.contains("Registered projects"), "{stdout}");
    assert!(
        !index.exists(),
        "a nudge must not create the index it looked for"
    );
}
