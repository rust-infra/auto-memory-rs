//! `auto-memory mcp --project-dir` follows the same `.codex/auto-memory.json`
//! mapping the Codex hook reads. Without `--project`, the nearest ancestor's
//! `primaryProject` pins the server; an explicit `--project` still wins.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{Scratch, Session, frame_of, text_payload};
use serde_json::{Value, json};

fn register(index: &Path, home: &Path, name: &str, vault: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["project", "add", name])
        .arg(vault)
        .arg("--index")
        .arg(index)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env(
            "AUTO_MEMORY_CONFIG_DIR",
            home.join(".config").join("auto-memory"),
        )
        .output()
        .expect("project add");
    assert!(
        output.status.success(),
        "project add {name} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_mapping(repo: &Path, project: &str) {
    let codex = repo.join(".codex");
    fs::create_dir_all(&codex).expect("mapping dir");
    fs::write(
        codex.join("auto-memory.json"),
        json!({"autoMemory": {"primaryProject": project}}).to_string(),
    )
    .expect("mapping file");
}

fn diagnostics(frames: &[Value]) -> String {
    text_payload(frame_of(frames, 2))
}

#[test]
fn mcp_uses_the_nearest_codex_mapping_when_project_is_omitted() {
    let dir = Scratch::new("mcp-project-mapping");
    let index = dir.join("memory.db");
    let home = dir.join("home");
    let mapped_vault = dir.join("mapped-vault");
    let repo = dir.join("repo");
    let nested = repo.join("crates").join("app");
    fs::create_dir_all(&mapped_vault).expect("vault");
    fs::create_dir_all(&nested).expect("nested");
    register(&index, &home, "mapped", &mapped_vault);
    write_mapping(&repo, "mapped");

    let project_dir: PathBuf = nested;
    let frames = Session::unconstrained(&mapped_vault, &index)
        .with_home(&home)
        .with_args(["--project-dir", project_dir.to_str().expect("utf-8 path")])
        .run(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "auto_memory_diagnostics", "arguments": {}}}),
        ])
        .frames;

    let report = diagnostics(&frames);
    assert!(
        report.contains("Project: mapped (mapped)"),
        "the nearest mapping must pin the MCP project:\n{report}"
    );
}

#[test]
fn an_explicit_project_still_overrides_the_codex_mapping() {
    let dir = Scratch::new("mcp-project-mapping-override");
    let index = dir.join("memory.db");
    let home = dir.join("home");
    let mapped_vault = dir.join("mapped-vault");
    let oracle_vault = dir.join("oracle-vault");
    let repo = dir.join("repo");
    fs::create_dir_all(&mapped_vault).expect("vault");
    fs::create_dir_all(&oracle_vault).expect("vault");
    register(&index, &home, "mapped", &mapped_vault);
    register(&index, &home, "oracle", &oracle_vault);
    write_mapping(&repo, "mapped");

    let frames = Session::new(&oracle_vault, &index)
        .with_home(&home)
        .with_args(["--project-dir", repo.to_str().expect("utf-8 path")])
        .run(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "auto_memory_diagnostics", "arguments": {}}}),
        ])
        .frames;

    let report = diagnostics(&frames);
    assert!(
        report.contains("Project: oracle (oracle)"),
        "an explicit --project must win over the mapping:\n{report}"
    );
}
