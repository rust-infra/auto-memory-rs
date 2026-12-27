//! `auto-memory recent` — the CLI equivalent of MCP `recent_activity`.
//!
//! It shares `application::activity` with the MCP tool, so the properties worth
//! pinning are the CLI surface: the default briefing, reference JSON rows, type
//! filtering, and argument validation.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use common::{Scratch, collect_files, copy_dir, fixtures_vault};

/// Stamp the copied fixtures with a fresh mtime so the recency assertions do not
/// depend on the wall clock.
///
/// `fs::copy` preserves the source mtimes on macOS, and the fixtures were captured
/// months ago; a fixed window would eventually expire them.
fn stamp_recent(vault: &Path) {
    let now = SystemTime::now();
    let mut files = Vec::new();
    collect_files(vault, &mut files);
    for file in files {
        if let Ok(handle) = std::fs::OpenOptions::new().write(true).open(&file) {
            let _ = handle.set_modified(now);
        }
    }
}

fn setup(tag: &str) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(tag);
    let vault = scratch.join("vault");
    copy_dir(&fixtures_vault(), &vault);
    stamp_recent(&vault);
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
        "project add failed: {}",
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
        .expect("recent")
}

#[test]
fn recent_prints_the_activity_briefing() {
    let (scratch, index) = setup("cli-recent-text");
    let output = run(&scratch, &index, &["recent", "--timeframe", "90d"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "recent failed: {stderr}");
    assert!(
        stdout.contains("## Recent Activity: oracle (90d)"),
        "{stdout}"
    );
    assert!(stdout.contains("Recent Notes & Documents"), "{stdout}");
}

#[test]
fn recent_json_returns_the_reference_rows() {
    let (scratch, index) = setup("cli-recent-json");
    let output = run(
        &scratch,
        &index,
        &["recent", "--timeframe", "90d", "--page-size", "3", "--json"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "recent --json failed: {stderr}");
    let rows: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("activity rows are JSON");
    let rows = rows.as_array().expect("an array");
    assert!(!rows.is_empty() && rows.len() <= 3, "{rows:?}");
    for row in rows {
        for key in ["type", "title", "permalink", "file_path", "created_at"] {
            assert!(row.get(key).is_some(), "missing {key}: {row}");
        }
    }
}

#[test]
fn recent_type_filter_reaches_observations() {
    let (scratch, index) = setup("cli-recent-observations");
    let output = run(
        &scratch,
        &index,
        &[
            "recent",
            "--timeframe",
            "90d",
            "--type",
            "observation",
            "--page-size",
            "5",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "recent failed: {stderr}");
    assert!(stdout.contains("Recent Observations"), "{stdout}");
}

#[test]
fn recent_rejects_an_unknown_type_and_a_bad_page_size() {
    let (scratch, index) = setup("cli-recent-invalid");
    let output = run(&scratch, &index, &["recent", "--type", "not-a-type"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("unknown type"), "{stderr}");

    let output = run(&scratch, &index, &["recent", "--page-size", "0"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("page-size"), "{stderr}");
}
