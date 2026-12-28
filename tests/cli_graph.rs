//! Graph inspection verbs: `orphans` and `inspect`.

mod common;

use std::path::PathBuf;
use std::process::{Command, Output};

use common::Scratch;

fn setup(tag: &str) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(tag);
    let vault = scratch.join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    std::fs::write(
        vault.join("a.md"),
        "# A\n\n- [Note] fact\n- links_to [[b]]\n",
    )
    .expect("a");
    std::fs::write(vault.join("b.md"), "# B\n").expect("b");
    std::fs::write(vault.join("c.md"), "# C\n").expect("c");
    let index = scratch.join("memory.db");
    let output = command(&scratch)
        .args(["project", "add", "oracle"])
        .arg(&vault)
        .arg("--index")
        .arg(&index)
        .output()
        .expect("project add");
    assert!(
        output.status.success(),
        "project add: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (scratch, index)
}

fn command(scratch: &Scratch) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_auto-memory"));
    let home = scratch.join("home");
    command
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env(
            "AUTO_MEMORY_CONFIG_DIR",
            home.join(".config").join("auto-memory"),
        );
    command
}

fn run(scratch: &Scratch, index: &PathBuf, args: &[&str]) -> Output {
    command(scratch)
        .args(args)
        .arg("--index")
        .arg(index)
        .arg("--project")
        .arg("oracle")
        .output()
        .expect("command")
}

#[test]
fn orphans_lists_entities_with_no_relations() {
    let (scratch, index) = setup("cli-orphans");
    let output = run(&scratch, &index, &["orphans", "--json"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let rows: serde_json::Value = serde_json::from_slice(&output.stdout).expect("orphan rows");
    let rows = rows.as_array().expect("array");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["title"], "c");
    assert_eq!(rows[0]["note_type"], "note");
    assert_eq!(rows[0]["file_path"], "c.md");
    assert!(rows[0]["external_id"].is_string());
}

#[test]
fn inspect_chunks_decomposes_the_note_rows() {
    let (scratch, index) = setup("cli-inspect-chunks");
    let output = run(&scratch, &index, &["inspect", "chunks", "a.md", "--json"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let payload: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("inspection JSON");
    assert_eq!(payload["title"], "a");
    assert_eq!(payload["freshness"], "not_indexed");
    assert_eq!(payload["readiness"]["total"], 0);
    let rows = payload["rows"].as_array().expect("rows");
    let types: Vec<&str> = rows.iter().filter_map(|row| row["type"].as_str()).collect();
    assert!(types.contains(&"entity"), "{types:?}");
    assert!(types.contains(&"observation"), "{types:?}");
    assert!(types.contains(&"relation"), "{types:?}");
}

#[test]
fn inspect_query_reports_the_fts_stage() {
    let (scratch, index) = setup("cli-inspect-query");
    let output = run(&scratch, &index, &["inspect", "query", "fact", "--json"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).expect("trace");
    assert_eq!(payload["query"]["text"], "fact");
    assert_eq!(payload["query"]["retrieval_mode"], "text");
    assert_eq!(payload["stages"][0]["name"], "fts");
    let results = payload["results"].as_array().expect("results");
    assert!(!results.is_empty(), "{payload}");
    assert_eq!(results[0]["rank"], 1);
    assert!(results[0]["file_path"].is_string());
}

#[test]
fn tool_list_and_call_reach_the_mcp_surface() {
    let (scratch, index) = setup("cli-tool");
    let output = command(&scratch)
        .args(["tool", "list"])
        .output()
        .expect("tool list");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("search_notes"), "{stdout}");
    assert!(stdout.contains("write_note"), "{stdout}");

    let output = run(
        &scratch,
        &index,
        &[
            "tool",
            "call",
            "search_notes",
            "--arguments",
            r#"{"query":"fact","output_format":"json"}"#,
            "--json",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).expect("tool json");
    assert!(
        payload["results"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "{payload}"
    );
}

#[test]
fn named_tool_commands_write_and_read_a_note() {
    let (scratch, index) = setup("cli-tool-named");
    let output = run(
        &scratch,
        &index,
        &[
            "tool",
            "write-note",
            "--title",
            "Named Note",
            "--folder",
            "notes",
            "--content",
            "body text",
            "--json",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(scratch.join("vault/notes/Named Note.md").is_file());
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).expect("write json");
    assert_eq!(payload["title"], "Named Note");
    assert_eq!(payload["action"], "created");

    let output = run(
        &scratch,
        &index,
        &["tool", "read-note", "notes/Named Note.md", "--json"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).expect("read json");
    assert_eq!(payload["title"], "Named Note");
}
