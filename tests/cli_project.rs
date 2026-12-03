//! `auto-memory project` and `auto-memory doctor`.
//!
//! The project lifecycle was the gap the MCP surface pointed at but the CLI did not
//! have: `create_memory_project` / `delete_project` refuse on a constrained server and
//! name a CLI command, and those commands now exist. `doctor` is the only place that
//! reports what the run-time discovery of the *optional* semantic-search pieces chose.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::{Scratch, copy_dir, fixtures_vault};
use serde_json::{Value, json};

/// A `HOME` that stays empty for the whole test binary.
///
/// These tests drive the real binary, which now reads `~/.config/auto-memory/config.json`
/// and resolves `~/.local/share/auto-memory/memory.db`. Without this, a developer's own
/// config file would change what the assertions observe — and a malformed one would fail
/// `doctor` here for a reason that has nothing to do with the code under test.
fn isolated_home() -> &'static Path {
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("am-cli-project-home-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("home");
        dir
    })
}

/// Run the binary with `args` and return the parsed stdout JSON.
fn run_json(args: &[&str]) -> (Value, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(args)
        .env("HOME", isolated_home())
        .env("XDG_CONFIG_HOME", isolated_home().join(".config"))
        .env("CLAUDE_CONFIG_DIR", isolated_home().join(".claude"))
        .output()
        .expect("run auto-memory");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(&stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON: {error}\n{stdout}"));
    (parsed, output.status.success())
}

fn run(args: &[&str]) -> (String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(args)
        .env("HOME", isolated_home())
        .env("XDG_CONFIG_HOME", isolated_home().join(".config"))
        .env("CLAUDE_CONFIG_DIR", isolated_home().join(".claude"))
        .output()
        .expect("run auto-memory");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.success(),
    )
}

/// A scratch vault copied from the fixtures, plus an index path beside it.
fn scratch() -> (Scratch, PathBuf, String) {
    let dir = Scratch::new("cli-project");
    let vault = dir.join("vault");
    copy_dir(&fixtures_vault(), &vault);
    let index = dir.join("memory.db");
    (dir, vault, index.to_string_lossy().into_owned())
}

/// `project add` must register *and* index: a registered project with nothing in it
/// reads as a bug, and it is what the MCP refusal tells the caller to run.
#[test]
fn project_add_registers_and_indexes() {
    let (_dir, vault, index) = scratch();
    let (payload, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok);
    assert_eq!(payload["action"], "added");
    assert_eq!(payload["permalink"], "oracle");
    // Upstream 0.24.0 (#1451) indexes the fixture's `malformed-frontmatter.md` as plain
    // markdown instead of dropping it, so the vault has one more entity than the 0.23.2
    // corpus recorded.
    assert_eq!(payload["indexed"]["entities"], 16);
    assert_eq!(payload["indexed"]["observations"], 16);
    assert_eq!(payload["indexed"]["relations"], 16);

    // Re-adding is an update, not a duplicate, and the counts do not drift.
    let (payload, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok);
    assert_eq!(payload["action"], "updated");
    // Upstream 0.24.0 (#1451) indexes the fixture's `malformed-frontmatter.md` as plain
    // markdown instead of dropping it, so the vault has one more entity than the 0.23.2
    // corpus recorded.
    assert_eq!(payload["indexed"]["entities"], 16);
}

/// `--no-index` is the escape hatch for registering a vault that is indexed separately.
#[test]
fn project_add_can_skip_indexing() {
    let (_dir, vault, index) = scratch();
    let (payload, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--no-index",
        "--json",
    ]);
    assert!(ok);
    assert!(payload["indexed"].is_null());

    let (payload, _) = run_json(&["project", "list", "--index", &index, "--json"]);
    assert_eq!(payload["projects"][0]["entities"], 0);
}

#[test]
fn project_ls_walks_the_registered_vault() {
    let (_dir, vault, index) = scratch();
    let (_, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok);
    let (stdout, ok) = run(&["project", "ls", "--name", "oracle", "--index", &index]);
    assert!(ok, "{stdout}");
    assert!(stdout.contains("Files in oracle (LOCAL):"), "{stdout}");
    assert!(stdout.contains("notes/simple.md"), "{stdout}");
    assert!(stdout.contains("Total:"), "{stdout}");
}

#[test]
fn project_info_reports_graph_statistics() {
    let dir = Scratch::new("cli-project-info");
    let vault = dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    std::fs::write(
        vault.join("a.md"),
        "# A\n\n- [Note] fact\n- links_to [[b]]\n- links_to [[Missing]]\n",
    )
    .expect("a");
    std::fs::write(vault.join("b.md"), "# B\n").expect("b");
    std::fs::write(vault.join("c.md"), "# C\n").expect("c");
    let index = dir.join("memory.db");
    let (_, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index.to_string_lossy(),
        "--json",
    ]);
    assert!(ok);

    let (payload, ok) = run_json(&[
        "project",
        "info",
        "oracle",
        "--index",
        &index.to_string_lossy(),
        "--json",
    ]);
    assert!(ok, "{payload}");
    assert_eq!(payload["name"], "oracle");
    assert_eq!(payload["statistics"]["total_entities"], 3);
    assert_eq!(payload["statistics"]["total_observations"], 1);
    assert_eq!(payload["statistics"]["total_relations"], 2);
    assert_eq!(payload["statistics"]["total_unresolved_relations"], 1);
    assert_eq!(payload["statistics"]["isolated_entities"], 1);
}

#[test]
fn project_move_updates_the_path_without_moving_files() {
    let (dir, vault, index) = scratch();
    let (_, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok);
    let moved = dir.join("moved-project");
    let (stdout, ok) = run(&[
        "project",
        "move",
        "oracle",
        &moved.to_string_lossy(),
        "--index",
        &index,
    ]);
    assert!(ok, "{stdout}");
    assert!(
        stdout.contains("only the project configuration was updated"),
        "{stdout}"
    );

    let (payload, ok) = run_json(&["project", "list", "--index", &index, "--json"]);
    assert!(ok);
    let project = payload["projects"]
        .as_array()
        .expect("projects")
        .iter()
        .find(|project| project["name"] == "oracle")
        .expect("oracle");
    assert_eq!(
        project["path"],
        moved.to_string_lossy().replace('\\', "/"),
        "{payload}"
    );
    assert!(
        vault.join("notes/simple.md").is_file(),
        "the old vault must be untouched"
    );
}

#[test]
fn reset_clears_rows_keeps_projects_and_can_reindex() {
    let dir = Scratch::new("cli-reset");
    let vault = dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    std::fs::write(vault.join("a.md"), "# A\n\n- [Note] fact\n").expect("a");
    let index = dir.join("memory.db");
    let index = index.to_string_lossy().into_owned();
    let (_, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok);

    let (stdout, ok) = run(&["reset", "--yes", "--index", &index]);
    assert!(ok, "{stdout}");
    assert!(stdout.contains("Database reset complete"), "{stdout}");
    let (payload, ok) = run_json(&["project", "info", "oracle", "--index", &index, "--json"]);
    assert!(ok, "{payload}");
    assert_eq!(payload["statistics"]["total_entities"], 0);
    assert_eq!(payload["statistics"]["total_observations"], 0);

    let (stdout, ok) = run(&["reset", "--reindex", "--yes", "--index", &index]);
    assert!(ok, "{stdout}");
    assert!(stdout.contains("Reindex complete"), "{stdout}");
    let (payload, ok) = run_json(&["project", "info", "oracle", "--index", &index, "--json"]);
    assert!(ok, "{payload}");
    assert_eq!(payload["statistics"]["total_entities"], 1);
    assert_eq!(payload["statistics"]["total_observations"], 1);
}

/// `--permalink` decouples the generated-permalink prefix from the display name.
#[test]
fn project_add_honours_an_explicit_permalink() {
    let (_dir, vault, index) = scratch();
    let (payload, ok) = run_json(&[
        "project",
        "add",
        "My Notes",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--permalink",
        "my-notes",
        "--no-index",
        "--json",
    ]);
    assert!(ok);
    assert_eq!(payload["name"], "My Notes");
    assert_eq!(payload["permalink"], "my-notes");
}

/// A vault path that is not a directory must be refused before anything is written.
#[test]
fn project_add_refuses_a_missing_vault() {
    let (dir, _vault, index) = scratch();
    let missing = dir.join("nope");
    let (_stdout, ok) = run(&[
        "project",
        "add",
        "oracle",
        &missing.to_string_lossy(),
        "--index",
        &index,
    ]);
    assert!(!ok);
}

/// Removing a project drops its derived rows — including the FTS rows, which have no
/// foreign key to cascade them — and leaves the markdown vault alone.
#[tokio::test(flavor = "multi_thread")]
async fn project_remove_drops_the_index_and_keeps_the_vault() {
    let (_dir, vault, index) = scratch();
    let (payload, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok);
    // Upstream 0.24.0 (#1451) indexes the fixture's `malformed-frontmatter.md` as plain
    // markdown instead of dropping it, so the vault has one more entity than the 0.23.2
    // corpus recorded.
    assert_eq!(payload["indexed"]["entities"], 16);
    let markdown_before = std::fs::read_dir(vault.join("notes"))
        .expect("notes")
        .count();

    let (payload, ok) = run_json(&["project", "remove", "oracle", "--index", &index, "--json"]);
    assert!(ok);
    assert_eq!(payload["deleted"], true);

    let (payload, _) = run_json(&["project", "list", "--index", &index, "--json"]);
    assert_eq!(payload["projects"].as_array().expect("projects").len(), 0);

    // The search rows must be gone too, or a removed project would keep answering
    // searches whose target rows no longer exist.
    let store = auto_memory::storage::Store::open(Path::new(&index))
        .await
        .expect("store");
    assert_eq!(
        store.search_index_count().await.expect("search rows"),
        0,
        "FTS rows survived the project deletion"
    );
    assert_eq!(store.projects().await.expect("projects").len(), 0);

    // The vault is the source of truth and must be untouched.
    assert_eq!(
        std::fs::read_dir(vault.join("notes"))
            .expect("notes")
            .count(),
        markdown_before
    );
}

/// `project remove` on an unknown name is an error, not a silent success.
#[test]
fn project_remove_rejects_an_unknown_project() {
    let (_dir, _vault, index) = scratch();
    let (_stdout, ok) = run(&["project", "remove", "ghost", "--index", &index]);
    assert!(!ok);
}

/// `--delete-notes` removes the project directory as well as the index rows.
#[test]
fn project_remove_delete_notes_removes_the_vault() {
    let (_dir, vault, index) = scratch();
    let (_payload, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok);
    assert!(vault.is_dir());

    let (payload, ok) = run_json(&[
        "project",
        "remove",
        "oracle",
        "--delete-notes",
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok, "{payload}");
    assert_eq!(payload["deleted"], true);
    assert_eq!(payload["files_deleted"], true);
    assert!(!vault.exists(), "the project directory must be gone");
}

/// `--delete-local-files` names a cloud-only cleanup and is refused locally.
#[test]
fn project_remove_rejects_delete_local_files_for_a_local_project() {
    let (_dir, vault, index) = scratch();
    let (_payload, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok);
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args([
            "project",
            "remove",
            "oracle",
            "--delete-local-files",
            "--index",
            &index,
        ])
        .env("HOME", isolated_home())
        .env("XDG_CONFIG_HOME", isolated_home().join(".config"))
        .output()
        .expect("run auto-memory");
    assert!(!output.status.success(), "cloud-only flag must be refused");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--delete-notes"), "{stderr}");
    assert!(vault.is_dir(), "the refusal must not touch the vault");
}

/// `doctor` exits 0 on a machine where nothing named is broken, whatever the optional
/// semantic-search pieces look like.
#[test]
fn doctor_succeeds_with_an_index_and_no_named_vault() {
    let (_dir, vault, index) = scratch();
    let (_stdout, ok) = run(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--no-index",
    ]);
    assert!(ok);

    let (payload, ok) = run_json(&["doctor", "--index", &index, "--json"]);
    assert!(ok, "doctor reported a failure: {payload}");
    assert_eq!(payload["ok"], true);
    let names: Vec<&str> = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .map(|check| check["name"].as_str().expect("name"))
        .collect();
    // Every check the report promises, in order. `config` comes first because it is
    // where the values every later check uses come from.
    assert_eq!(
        names,
        [
            "config",
            "index",
            "schema",
            "projects",
            "codex_mcp",
            "codex_hooks",
            "claude_mcp",
            "claude_hooks",
            "onnx_runtime",
            "model_cache",
            "reranker_model"
        ]
    );

    // The index check reports where the path came from, not just the path: with
    // `--index` passed that is the flag (`specs/config-discovery-spec.md` §5).
    let index_detail = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "index")
        .and_then(|check| check["detail"].as_str())
        .expect("index detail");
    assert!(
        index_detail.contains("(from flag)"),
        "the origin must be reported: {index_detail}"
    );
    // Missing semantic search is a warning, never a failure: the rest of the tool does
    // not need it.
    for check in payload["checks"].as_array().expect("checks") {
        if check["name"] == "onnx_runtime" || check["name"] == "model_cache" {
            assert!(
                check["status"] == "ok" || check["status"] == "warn",
                "{check}"
            );
        }
    }
}

#[test]
fn doctor_reports_codex_mcp_registration_and_binary_name() {
    let home = tempfile::tempdir().expect("home");
    let codex = home.path().join(".codex");
    std::fs::create_dir_all(&codex).expect("codex dir");
    std::fs::write(
        codex.join("config.toml"),
        "[mcp_servers.auto-memory-rs]\ncommand = \"auto-memory-rs\"\n",
    )
    .expect("config");

    let (_dir, _vault, index) = scratch();
    let (payload, ok) = run_json_with_home(&["doctor", "--index", &index, "--json"], home.path());
    assert!(ok, "doctor reported a failure: {payload}");
    let check = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "codex_mcp")
        .expect("codex mcp check");
    assert_eq!(check["status"], "warn");
    assert!(
        check["detail"]
            .as_str()
            .expect("detail")
            .contains("auto-memory")
    );
}

#[test]
fn doctor_gives_a_copyable_codex_mcp_command_when_unregistered() {
    let home = tempfile::tempdir().expect("home");
    let codex = home.path().join(".codex");
    std::fs::create_dir_all(&codex).expect("codex dir");
    std::fs::write(codex.join("config.toml"), "").expect("config");

    let (_dir, vault, index) = scratch();
    let (stdout, added) = run(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--no-index",
    ]);
    assert!(added, "{stdout}");

    let (payload, ok) = run_json_with_home(&["doctor", "--index", &index, "--json"], home.path());
    assert!(ok, "doctor reported a failure: {payload}");
    let detail = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "codex_mcp")
        .and_then(|check| check["detail"].as_str())
        .expect("codex mcp detail");
    assert!(detail.contains("codex mcp add auto-memory-rs -- auto-memory mcp"));
    assert!(detail.contains(&format!("--index {index}")));
    assert!(detail.contains("--project oracle"));
}

/// Write a user-scope Claude Code plugin install into `home`, including the
/// cached manifest, hooks, enablement record, and plugin options.
fn install_claude_plugin(home: &Path) -> PathBuf {
    let claude = home.join(".claude");
    let install = claude.join("plugins/cache/auto-memory/auto-memory-rs/0.1.0");
    std::fs::create_dir_all(install.join(".claude-plugin")).expect("manifest dir");
    std::fs::create_dir_all(install.join("hooks")).expect("hooks dir");
    std::fs::write(
        install.join(".claude-plugin/plugin.json"),
        serde_json::to_string_pretty(&json!({
            "name": "auto-memory-rs",
            "mcpServers": {
                "auto-memory": {
                    "command": "${user_config.binary}",
                    "args": ["mcp", "--project", "${user_config.project}"]
                }
            }
        }))
        .expect("manifest"),
    )
    .expect("write manifest");
    std::fs::write(
        install.join("hooks/hooks.json"),
        serde_json::to_string_pretty(&json!({
            "hooks": {
                "SessionStart": [{"hooks": [{"type": "command", "command": "sh"}]}],
                "PreCompact": [{"hooks": [{"type": "command", "command": "sh"}]}]
            }
        }))
        .expect("hooks"),
    )
    .expect("write hooks");
    std::fs::write(
        claude.join("settings.json"),
        serde_json::to_string_pretty(&json!({
            "enabledPlugins": {"auto-memory-rs@auto-memory": true},
            "pluginConfigs": {
                "auto-memory-rs@auto-memory": {
                    "options": {
                        "binary": env!("CARGO_BIN_EXE_auto-memory"),
                        "vault": "/tmp/auto-memory-vault",
                        "index": "/tmp/auto-memory-index.db",
                        "project": "oracle"
                    }
                }
            }
        }))
        .expect("settings"),
    )
    .expect("write settings");
    std::fs::write(
        claude.join("plugins/installed_plugins.json"),
        serde_json::to_string_pretty(&json!({
            "version": 2,
            "plugins": {
                "auto-memory-rs@auto-memory": [{
                    "scope": "user",
                    "installPath": install.to_string_lossy(),
                    "version": "0.1.0"
                }]
            }
        }))
        .expect("installed"),
    )
    .expect("write installed");
    install
}

fn doctor_check<'a>(payload: &'a Value, name: &str) -> &'a Value {
    payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == name)
        .unwrap_or_else(|| panic!("missing {name} check: {payload}"))
}

#[test]
fn doctor_reports_an_installed_claude_plugin() {
    let home = tempfile::tempdir().expect("home");
    let install = install_claude_plugin(home.path());

    let (_dir, _vault, index) = scratch();
    let (payload, ok) = run_json_with_home(&["doctor", "--index", &index, "--json"], home.path());
    assert!(ok, "doctor reported a failure: {payload}");

    let mcp = doctor_check(&payload, "claude_mcp");
    assert_eq!(mcp["status"], "ok", "{mcp}");
    let detail = mcp["detail"].as_str().expect("detail");
    assert!(detail.contains("mcpServers.auto-memory"), "{mcp}");
    assert!(detail.contains("auto-memory-rs@auto-memory"), "{mcp}");
    assert!(detail.contains("project `oracle`"), "{mcp}");

    let hooks = doctor_check(&payload, "claude_hooks");
    assert_eq!(hooks["status"], "ok", "{hooks}");
    assert!(
        hooks["detail"]
            .as_str()
            .expect("detail")
            .contains(&install.display().to_string()),
        "{hooks}"
    );
}

#[test]
fn doctor_warns_when_the_claude_plugin_is_absent() {
    let home = tempfile::tempdir().expect("home");
    let (_dir, _vault, index) = scratch();
    let (payload, ok) = run_json_with_home(&["doctor", "--index", &index, "--json"], home.path());
    assert!(ok, "doctor reported a failure: {payload}");

    let mcp = doctor_check(&payload, "claude_mcp");
    assert_eq!(mcp["status"], "warn", "{mcp}");
    assert!(
        mcp["detail"]
            .as_str()
            .expect("detail")
            .contains("claude plugin install auto-memory-rs@auto-memory"),
        "{mcp}"
    );

    let hooks = doctor_check(&payload, "claude_hooks");
    assert_eq!(hooks["status"], "warn", "{hooks}");
    assert!(
        hooks["detail"]
            .as_str()
            .expect("detail")
            .contains("plugins/claude/README.md"),
        "{hooks}"
    );
}

#[test]
fn doctor_reports_a_disabled_claude_plugin() {
    let home = tempfile::tempdir().expect("home");
    let install = install_claude_plugin(home.path());
    let settings = home.path().join(".claude/settings.json");
    std::fs::write(
        &settings,
        serde_json::to_string_pretty(&json!({
            "enabledPlugins": {"auto-memory-rs@auto-memory": false}
        }))
        .expect("settings"),
    )
    .expect("rewrite settings");

    let (_dir, _vault, index) = scratch();
    let (payload, ok) = run_json_with_home(&["doctor", "--index", &index, "--json"], home.path());
    assert!(ok, "doctor reported a failure: {payload}");
    let mcp = doctor_check(&payload, "claude_mcp");
    assert_eq!(mcp["status"], "warn", "{mcp}");
    assert!(
        mcp["detail"]
            .as_str()
            .expect("detail")
            .contains("installed but disabled"),
        "{mcp}"
    );
    let hooks = doctor_check(&payload, "claude_hooks");
    assert_eq!(hooks["status"], "warn", "{hooks}");
    assert!(
        hooks["detail"]
            .as_str()
            .expect("detail")
            .contains(&install.display().to_string()),
        "the report should name the disabled install: {hooks}"
    );
}

/// Run the binary against a `HOME` of the caller's choosing, so a test can place a user
/// config file without touching the shared one.
fn run_json_with_home(args: &[&str], home: &Path) -> (Value, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .output()
        .expect("run auto-memory");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(&stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON: {error}\n{stdout}"));
    (parsed, output.status.success())
}

/// After registration the index already knows the vault, so `reindex` does not need to be
/// told again (`specs/config-discovery-spec.md` §3.3) — and re-deriving it is what keeps a
/// typo from pointing reconcile at a different directory.
#[test]
fn reindex_derives_the_vault_from_the_registered_project() {
    let (_dir, vault, index) = scratch();
    let (payload, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok, "{payload}");

    let (payload, ok) = run_json(&["reindex", "--index", &index, "--project", "oracle"]);
    assert!(ok, "reindex without --vault: {payload}");
    assert_eq!(payload["added"], 0, "{payload}");
    assert_eq!(payload["removed"], 0, "{payload}");
    assert!(payload["unchanged"].as_u64().unwrap_or(0) > 0, "{payload}");
}

/// With neither a project nor a vault there is nothing to scan, and guessing would be
/// worse than refusing: the error names both ways out.
#[test]
fn reindex_without_a_project_or_vault_refuses() {
    let (_dir, _vault, index) = scratch();
    let (stdout, ok) = run(&["reindex", "--index", &index]);
    assert!(!ok, "an unresolvable vault must not silently index nothing");
    assert!(stdout.is_empty(), "the refusal goes to stderr: {stdout}");
}

/// A `--vault` that is not a directory is refused before any scan: a missing vault used
/// to look exactly like an empty one.
#[test]
fn reindex_refuses_a_vault_that_is_not_a_directory() {
    let (_dir, _vault, index) = scratch();
    let (stdout, ok) = run(&[
        "reindex",
        "--index",
        &index,
        "--vault",
        "/nonexistent/vault",
    ]);
    assert!(!ok);
    assert!(stdout.is_empty(), "{stdout}");
}

/// The config file's `index` key now applies to the read commands too, not only to
/// `hook` / `doctor` / `project`.
#[test]
fn search_takes_its_index_from_the_user_config() {
    let (dir, vault, index) = scratch();
    let (payload, ok) = run_json(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--json",
    ]);
    assert!(ok, "{payload}");

    // A private home, so the shared one stays free of a config file.
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".config/auto-memory")).expect("config dir");
    std::fs::write(
        home.join(".config/auto-memory/config.json"),
        format!(r#"{{"index": "{index}"}}"#),
    )
    .expect("write config");

    let (payload, ok) = run_json_with_home(&["search", "--project", "oracle", "programmer"], &home);
    assert!(ok, "search without --index: {payload}");
    assert!(
        payload["total"].as_u64().unwrap_or(0) > 0,
        "the query must reach the index the config named: {payload}"
    );
}

/// A diagnostic must not create what it is diagnosing: `Store::open` would create an
/// empty index, so `doctor` has to check for the file instead of opening it.
#[test]
fn doctor_does_not_create_the_index_it_reports_on() {
    let (dir, _vault, _unused) = scratch();
    let index = dir.join("absent.db");
    assert!(!index.exists());

    let (payload, ok) = run_json(&["doctor", "--index", &index.to_string_lossy(), "--json"]);
    assert!(ok, "a missing index is a warning, not a failure: {payload}");
    assert_eq!(payload["ok"], true);
    assert!(
        !index.exists(),
        "doctor created the index file it was asked to inspect"
    );
    let index_check = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "index")
        .expect("an index check");
    assert_eq!(index_check["status"], "warn");
    // Nothing to report about a database that is not there.
    let names: Vec<&str> = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .map(|check| check["name"].as_str().expect("name"))
        .collect();
    assert!(!names.contains(&"schema"), "{names:?}");
    assert!(!names.contains(&"projects"), "{names:?}");
}

/// A named vault or project that does not exist *is* a failure, and it must be visible
/// in the exit code so a script can act on it.
#[test]
fn doctor_fails_when_something_named_is_missing() {
    let (_dir, vault, index) = scratch();
    let missing = vault.parent().expect("parent").join("nope");
    let (payload, ok) = run_json(&[
        "doctor",
        "--index",
        &index,
        "--vault",
        &missing.to_string_lossy(),
        "--json",
    ]);
    assert!(!ok);
    assert_eq!(payload["ok"], false);
    let vault_check = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "vault")
        .expect("a vault check");
    assert_eq!(vault_check["status"], "fail");

    // A project can only be judged against an index that exists, so create one first —
    // otherwise the project check is skipped along with the missing index.
    let (_stdout, ok) = run(&[
        "project",
        "add",
        "oracle",
        &vault.to_string_lossy(),
        "--index",
        &index,
        "--no-index",
    ]);
    assert!(ok);
    let (payload, ok) = run_json(&["doctor", "--index", &index, "--project", "ghost", "--json"]);
    assert!(!ok);
    assert_eq!(payload["ok"], false);
    let project_check = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "project")
        .expect("a project check");
    assert_eq!(project_check["status"], "fail");
}

/// `--vault` alone must not mint a second project for an already-registered vault.
///
/// It used to: with no `--project` and no `default_project`, the name came from the
/// directory, so `reindex --vault <registered dir>` added a second row and indexed
/// the same notes under a second project id — exactly the naming split that
/// `--permalink` exists to avoid.
#[test]
fn a_vault_alone_reuses_the_project_that_registered_it() {
    let (_dir, vault, index) = scratch();
    let vault_arg = vault.to_string_lossy().into_owned();
    let (_, ok) = run(&[
        "project",
        "add",
        "1m",
        &vault_arg,
        "--index",
        &index,
        "--permalink",
        "1m",
    ]);
    assert!(ok);

    // Only `--vault`: the registry already knows this directory.
    let (_, ok) = run(&["reindex", "--vault", &vault_arg, "--index", &index]);
    assert!(ok);

    let (payload, ok) = run_json(&["project", "list", "--index", &index, "--json"]);
    assert!(ok);
    let permalinks: Vec<&str> = payload["projects"]
        .as_array()
        .expect("projects")
        .iter()
        .filter_map(|row| row["permalink"].as_str())
        .collect();
    assert_eq!(permalinks, ["1m"], "a second project was minted");
}

/// A relative vault path is stored absolute, so `remove --delete-notes` cannot resolve
/// it against a different working directory.
#[test]
fn project_remove_delete_notes_uses_the_registered_absolute_path() {
    let root = tempfile::tempdir().expect("root");
    let home = isolated_home();
    let index = root.path().join("memory.db");
    let first_cwd = root.path().join("first");
    let second_cwd = root.path().join("second");
    std::fs::create_dir_all(first_cwd.join("relvault")).expect("real vault");
    std::fs::create_dir_all(second_cwd.join("relvault")).expect("decoy vault");
    std::fs::write(first_cwd.join("relvault/real.md"), "# Real\n").expect("real");
    std::fs::write(second_cwd.join("relvault/decoy.md"), "# Decoy\n").expect("decoy");

    let add = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args([
            "project",
            "add",
            "oracle",
            "relvault",
            "--no-index",
            "--index",
        ])
        .arg(&index)
        .current_dir(&first_cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .output()
        .expect("project add");
    assert!(
        add.status.success(),
        "project add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let remove = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["project", "remove", "oracle", "--delete-notes", "--index"])
        .arg(&index)
        .current_dir(&second_cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .output()
        .expect("project remove");
    assert!(
        remove.status.success(),
        "project remove failed: {}",
        String::from_utf8_lossy(&remove.stderr)
    );
    assert!(
        !first_cwd.join("relvault").exists(),
        "the registered vault must be the one deleted"
    );
    assert!(
        second_cwd.join("relvault/decoy.md").is_file(),
        "an unrelated cwd directory must survive"
    );
}

/// `--project`/`default_project` are permalinks, so POSIX verbs must match permalinks.
#[test]
fn posix_verbs_accept_a_project_permalink() {
    let dir = Scratch::new("cli-project-permalink");
    let vault = dir.join("vault");
    copy_dir(&fixtures_vault(), &vault);
    let index = dir.join("memory.db");
    let home = dir.join("home");
    let add = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["project", "add", "My Notes"])
        .arg(&vault)
        .args(["--permalink", "my-notes", "--index"])
        .arg(&index)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .output()
        .expect("project add");
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let config = home.join(".config/auto-memory");
    std::fs::create_dir_all(&config).expect("config dir");
    std::fs::write(
        config.join("config.json"),
        r#"{"default_project":"my-notes"}"#,
    )
    .expect("config");

    let ls = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["ls", "notes", "--index"])
        .arg(&index)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .output()
        .expect("ls");
    assert!(
        ls.status.success(),
        "ls failed: {}",
        String::from_utf8_lossy(&ls.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ls.stdout).contains("simple.md"),
        "{}",
        String::from_utf8_lossy(&ls.stdout)
    );

    let ls_named = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["ls", "notes", "--project", "my-notes", "--index"])
        .arg(&index)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .output()
        .expect("ls --project");
    assert!(
        ls_named.status.success(),
        "ls --project failed: {}",
        String::from_utf8_lossy(&ls_named.stderr)
    );
}
