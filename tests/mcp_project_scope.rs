//! Cross-project scoping: `projects`, and the attribution every merged row carries.
//!
//! Upstream 0.24.0 (#1558) lets `search_notes` search a chosen subset of projects by name
//! or external id, and stamps each row on a multi-project page with the project it came
//! from — so the next call can be routed to the right one. An unknown name is an **error**
//! rather than a silently narrower search, because a typo would otherwise read as "that
//! project has nothing".
//!
//! The vault here holds two projects over two directories, registered in one index.

mod common;

use std::fs;

use common::{Scratch, Session, frame_of};
use serde_json::{Value, json};

fn payload(frame: &Value) -> &Value {
    &frame["result"]["structuredContent"]["result"]
}

/// Two projects over two vaults, registered in one index.
fn two_projects(tag: &str) -> (Scratch, std::path::PathBuf, std::path::PathBuf) {
    let dir = Scratch::new(tag);
    let alpha = dir.join("alpha-vault");
    let beta = dir.join("beta-vault");
    for (vault, title, body) in [
        (
            &alpha,
            "Alpha Note",
            "- [fact] Alpha mentions shared keyword.\n",
        ),
        (
            &beta,
            "Beta Note",
            "- [fact] Beta mentions shared keyword.\n",
        ),
    ] {
        fs::create_dir_all(vault).expect("vault");
        fs::write(
            vault.join("note.md"),
            format!("---\ntitle: {title}\ntype: note\n---\n\n# {title}\n\n{body}"),
        )
        .expect("note");
    }
    (dir, alpha, beta)
}

/// Register both projects through the CLI, then run one MCP session.
fn run(
    dir: &Scratch,
    alpha: &std::path::PathBuf,
    beta: &std::path::PathBuf,
    requests: Vec<Value>,
) -> Vec<Value> {
    let index = dir.join("memory.db");
    for (name, vault) in [("oracle", alpha), ("beta", beta)] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_auto-memory"))
            .args(["project", "add", name])
            .arg(vault)
            .arg("--index")
            .arg(&index)
            .output()
            .expect("project add");
        assert!(
            output.status.success(),
            "project add {name} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // Cross-project search needs an unconstrained session; the default scope still comes
    // from the registered alpha vault.
    Session::unconstrained(alpha, &index).run(&requests).frames
}

#[test]
fn a_projects_subset_returns_only_that_project() {
    let (dir, alpha, beta) = two_projects("projects-subset");
    let frames = run(
        &dir,
        &alpha,
        &beta,
        vec![
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "search_notes",
                              "arguments": {"query": "shared", "projects": ["oracle"],
                                            "output_format": "json", "page_size": 50}}}),
        ],
    );
    let page = payload(frame_of(&frames, 2));
    let rows = page["results"].as_array().expect("results");
    assert!(!rows.is_empty(), "{page}");
    for row in rows {
        assert_eq!(
            row["project"],
            json!("oracle"),
            "every row must come from the requested project: {row}"
        );
    }
}

#[test]
fn a_project_can_be_named_by_its_external_id() {
    let (dir, alpha, beta) = two_projects("projects-external-id");
    let frames = run(
        &dir,
        &alpha,
        &beta,
        vec![
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "list_memory_projects",
                              "arguments": {"output_format": "json"}}}),
        ],
    );
    let projects = payload(frame_of(&frames, 2));
    let beta_id = projects["projects"]
        .as_array()
        .expect("projects")
        .iter()
        .find(|project| project["name"] == json!("beta"))
        .and_then(|project| project["external_id"].as_str())
        .expect("beta external id")
        .to_owned();

    let frames = run(
        &dir,
        &alpha,
        &beta,
        vec![
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "search_notes",
                              "arguments": {"query": "shared", "projects": [beta_id],
                                            "output_format": "json", "page_size": 50}}}),
        ],
    );
    let page = payload(frame_of(&frames, 2));
    for row in page["results"].as_array().expect("results") {
        assert_eq!(row["project"], json!("beta"), "{row}");
    }
}

#[test]
fn an_unknown_project_name_is_an_error_that_lists_the_known_ones() {
    let (dir, alpha, beta) = two_projects("projects-unknown");
    let frames = run(
        &dir,
        &alpha,
        &beta,
        vec![
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "search_notes",
                              "arguments": {"query": "shared", "projects": ["gamma"],
                                            "output_format": "json"}}}),
        ],
    );
    let error = frame_of(&frames, 2)["error"]["message"]
        .as_str()
        .expect("an unknown project must fail the call");
    assert!(error.contains("unknown project 'gamma'"), "{error}");
    // The message names what does exist, so the caller can correct the typo.
    assert!(error.contains("oracle"), "{error}");
    assert!(error.contains("beta"), "{error}");
}

#[test]
fn a_multi_project_page_stamps_every_row_with_its_project() {
    let (dir, alpha, beta) = two_projects("projects-attribution");
    let frames = run(
        &dir,
        &alpha,
        &beta,
        vec![
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "search_notes",
                              "arguments": {"query": "shared", "search_all_projects": true,
                                            "output_format": "json", "page_size": 50}}}),
        ],
    );
    let page = payload(frame_of(&frames, 2));
    let rows = page["results"].as_array().expect("results");
    assert!(!rows.is_empty(), "{page}");
    for row in rows {
        assert!(
            row["project"].is_string(),
            "a merged row must name its project: {row}"
        );
        assert!(
            row["project_id"].is_i64(),
            "a merged row must carry the integer project id: {row}"
        );
        assert!(
            row["project_external_id"].is_string(),
            "a merged row must carry the project external id: {row}"
        );
    }
    // Both projects contributed, which is what makes the attribution meaningful.
    let names: Vec<&str> = rows
        .iter()
        .filter_map(|row| row["project"].as_str())
        .collect();
    assert!(names.contains(&"oracle"), "{names:?}");
    assert!(names.contains(&"beta"), "{names:?}");
}

#[test]
fn a_single_project_page_stamps_the_project_ids_without_a_name() {
    // Reference 0.24.1 stamps `project_id`/`project_external_id` on every row; only a
    // merged page adds the project name, because only there is the route ambiguous.
    let (dir, alpha, beta) = two_projects("projects-single");
    let frames = run(
        &dir,
        &alpha,
        &beta,
        vec![
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "search_notes",
                              "arguments": {"query": "shared", "output_format": "json"}}}),
        ],
    );
    let page = payload(frame_of(&frames, 2));
    for row in page["results"].as_array().expect("results") {
        assert!(
            row.get("project").is_none(),
            "a single-project row must not carry `project`: {row}"
        );
        assert!(
            row["project_id"].is_i64(),
            "a single-project row carries its integer id: {row}"
        );
        assert!(
            row["project_external_id"].is_string(),
            "a single-project row carries its external id: {row}"
        );
    }
}

/// Register both projects (idempotently) and return the index path.
fn register(
    dir: &Scratch,
    alpha: &std::path::PathBuf,
    beta: &std::path::PathBuf,
) -> std::path::PathBuf {
    let index = dir.join("memory.db");
    for (name, vault) in [("oracle", alpha), ("beta", beta)] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_auto-memory"))
            .args(["project", "add", name])
            .arg(vault)
            .arg("--index")
            .arg(&index)
            .output()
            .expect("project add");
        assert!(output.status.success(), "project add {name} failed");
    }
    index
}

#[test]
fn an_unconstrained_session_routes_reads_and_writes_per_call() {
    let (dir, alpha, beta) = two_projects("projects-routing");
    let index = register(&dir, &alpha, &beta);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "read_note",
                          "arguments": {"identifier": "note.md", "project": "beta"}}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "write_note",
                          "arguments": {"title": "Routed", "project": "beta",
                                        "content": "# Routed\n\n- [fact] written through beta\n"}}}),
    ];
    let output = Session::unconstrained(&alpha, &index).run(&requests);
    let read = common::text_payload(frame_of(&output.frames, 2));
    assert!(
        read.contains("Beta Note"),
        "the read must route to beta: {read}"
    );
    let write = frame_of(&output.frames, 3);
    assert!(write.get("error").is_none(), "{write}");
    assert!(
        beta.join("Routed.md").is_file(),
        "the write must land in the beta vault"
    );
    assert!(
        !alpha.join("Routed.md").exists(),
        "the write must not touch the default vault"
    );
}

#[test]
fn a_constrained_session_ignores_a_per_call_project() {
    let (dir, alpha, beta) = two_projects("projects-constrained-ignore");
    let index = register(&dir, &alpha, &beta);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "read_note",
                          "arguments": {"identifier": "note.md", "project": "beta"}}}),
    ];
    let output = Session::new(&alpha, &index).run(&requests);
    let read = common::text_payload(frame_of(&output.frames, 2));
    assert!(
        read.contains("Alpha Note"),
        "single-project mode pins the default project: {read}"
    );
}

#[test]
fn an_unconstrained_session_lists_creates_and_deletes_projects() {
    let (dir, alpha, beta) = two_projects("projects-admin");
    let index = register(&dir, &alpha, &beta);
    let gamma = dir.join("gamma-vault");
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "list_memory_projects",
                          "arguments": {"output_format": "json"}}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "create_memory_project",
                          "arguments": {"project_name": "gamma",
                                        "project_path": gamma.to_string_lossy(),
                                        "output_format": "json"}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
               "params": {"name": "delete_project",
                          "arguments": {"project_name": "gamma"}}}),
    ];
    let output = Session::unconstrained(&alpha, &index).run(&requests);
    let listed = payload(frame_of(&output.frames, 2));
    assert!(listed["constrained_project"].is_null(), "{listed}");
    assert_eq!(
        listed["projects"].as_array().expect("projects").len(),
        2,
        "{listed}"
    );
    let created = payload(frame_of(&output.frames, 3));
    assert_eq!(created["created"], true, "{created}");
    assert!(gamma.is_dir(), "the project directory must exist");
    let deleted = common::text_payload(frame_of(&output.frames, 4));
    assert!(deleted.contains("removed successfully"), "{deleted}");
    assert!(deleted.contains("Note files remain on disk"), "{deleted}");
    assert!(gamma.is_dir(), "delete_project leaves note files on disk");
}

#[test]
fn create_memory_project_can_set_the_default_project() {
    let (dir, alpha, beta) = two_projects("projects-set-default");
    let index = register(&dir, &alpha, &beta);
    let gamma = dir.join("gamma-vault");
    let home = dir.join("home");
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "create_memory_project",
                          "arguments": {"project_name": "gamma",
                                        "project_path": gamma.to_string_lossy(),
                                        "set_default": true,
                                        "output_format": "json"}}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "list_memory_projects",
                          "arguments": {"output_format": "json"}}}),
    ];
    let output = Session::unconstrained(&alpha, &index)
        .with_home(&home)
        .run(&requests);
    let created = payload(frame_of(&output.frames, 2));
    assert_eq!(created["is_default"], true, "{created}");
    let config_path = home.join(".config/auto-memory/config.json");
    let config: Value = serde_json::from_str(
        &std::fs::read_to_string(&config_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", config_path.display())),
    )
    .expect("config json");
    assert_eq!(config["default_project"], "gamma", "{config}");

    let listed = payload(frame_of(&output.frames, 3));
    assert_eq!(listed["default_project"], "gamma", "{listed}");
    let projects = listed["projects"].as_array().expect("projects");
    let gamma_row = projects
        .iter()
        .find(|project| project["name"] == "gamma")
        .expect("gamma listed");
    assert_eq!(gamma_row["is_default"], true, "{gamma_row}");
    let alpha_row = projects
        .iter()
        .find(|project| project["name"] == "oracle")
        .expect("oracle listed");
    assert_eq!(alpha_row["is_default"], false, "{alpha_row}");
}

#[test]
fn delete_project_can_remove_the_note_files() {
    let (dir, alpha, beta) = two_projects("projects-delete-notes");
    let index = register(&dir, &alpha, &beta);
    let gamma = dir.join("gamma-vault");
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "create_memory_project",
                          "arguments": {"project_name": "gamma",
                                        "project_path": gamma.to_string_lossy()}}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "delete_project",
                          "arguments": {"project_name": "gamma",
                                        "delete_notes": true}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
               "params": {"name": "list_memory_projects",
                          "arguments": {"output_format": "json"}}}),
    ];
    let output = Session::unconstrained(&alpha, &index).run(&requests);
    let deleted = common::text_payload(frame_of(&output.frames, 3));
    assert!(deleted.contains("removed successfully"), "{deleted}");
    assert!(
        deleted.contains("Note files on disk were deleted along with the project"),
        "{deleted}"
    );
    assert!(
        !gamma.exists(),
        "delete_notes removes the project directory: {}",
        gamma.display()
    );
    let listed = payload(frame_of(&output.frames, 4));
    assert!(
        !listed["projects"]
            .as_array()
            .expect("projects")
            .iter()
            .any(|project| project["name"] == "gamma"),
        "the project is unregistered: {listed}"
    );
}

#[test]
fn a_per_call_project_wins_over_the_all_projects_flag() {
    let (dir, alpha, beta) = two_projects("projects-route-search");
    let index = register(&dir, &alpha, &beta);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "search_notes",
                          "arguments": {"query": "shared", "project": "beta",
                                        "search_all_projects": true,
                                        "output_format": "json", "page_size": 50}}}),
    ];
    let output = Session::unconstrained(&alpha, &index).run(&requests);
    let page = payload(frame_of(&output.frames, 2));
    assert_eq!(page["total"], 1, "{page}");
    assert_eq!(page["results"][0]["title"], "Beta Note", "{page}");
}

#[test]
fn an_unknown_per_call_project_is_an_error() {
    let (dir, alpha, beta) = two_projects("projects-route-unknown");
    let index = register(&dir, &alpha, &beta);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "read_note",
                          "arguments": {"identifier": "note.md", "project": "gamma"}}}),
    ];
    let output = Session::unconstrained(&alpha, &index).run(&requests);
    let error = frame_of(&output.frames, 2)["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(error.contains("unknown project 'gamma'"), "{error}");
    assert!(error.contains("beta"), "{error}");
}

#[test]
fn a_constrained_session_does_not_fan_out_for_search_all_projects() {
    let (dir, alpha, beta) = two_projects("projects-constrained-search");
    let index = register(&dir, &alpha, &beta);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "search_notes",
                          "arguments": {"query": "shared", "search_all_projects": true,
                                        "output_format": "json", "page_size": 50}}}),
    ];
    let output = Session::new(&alpha, &index).run(&requests);
    let page = payload(frame_of(&output.frames, 2));
    assert_eq!(page["total"], 1, "{page}");
    assert_eq!(page["results"][0]["title"], "Alpha Note", "{page}");
}

#[test]
fn mcp_cat_resolves_a_mount_qualified_path() {
    let (dir, alpha, beta) = two_projects("projects-mount-cat");
    let index = register(&dir, &alpha, &beta);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "cat",
                          "arguments": {"identifier": "/beta/note.md"}}}),
    ];
    let output = Session::unconstrained(&alpha, &index).run(&requests);
    let text = common::text_payload(frame_of(&output.frames, 2));
    assert!(
        text.contains("Beta Note"),
        "cat must read the beta mount: {text}"
    );
    let payload: Value = serde_json::from_str(&text).expect("cat JSON");
    assert_eq!(
        payload["file_path"], "beta/note.md",
        "a routed read re-qualifies file_path: {payload}"
    );
}

#[test]
fn mcp_grep_and_find_honor_a_project_mount() {
    let (dir, alpha, beta) = two_projects("projects-mount-read");
    let index = register(&dir, &alpha, &beta);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "grep",
                          "arguments": {"pattern": "shared", "project": "beta"}}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "find",
                          "arguments": {"path": "/beta", "name": "*.md"}}}),
    ];
    let output = Session::unconstrained(&alpha, &index).run(&requests);
    let grep = common::text_payload(frame_of(&output.frames, 2));
    assert!(grep.contains("Beta mentions shared"), "{grep}");
    assert!(!grep.contains("Alpha mentions"), "{grep}");
    let find = common::text_payload(frame_of(&output.frames, 3));
    assert!(find.contains("Beta Note"), "{find}");
    assert!(!find.contains("Alpha Note"), "{find}");
}
