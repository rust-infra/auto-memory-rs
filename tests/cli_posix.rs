//! The POSIX-style CLI verbs: `cat`, `grep`, `ls`, `find`, `tail`, `man`.
//!
//! Upstream 0.24.0 (#1398) gives the CLI the same verbs as the MCP tools, over one shared
//! translation layer. The properties worth pinning are the shell conventions: a grep that
//! finds nothing exits non-zero so a pipeline can branch on it, `ls /` lists mounts, and
//! `man` answers every spelling of a page name.

mod common;

use std::fs;
use std::process::Command;

use common::{Scratch, copy_dir, fixtures_vault};

/// Run one CLI verb against a fresh copy of the fixture vault.
fn run(tag: &str, args: &[&str]) -> (bool, String, String) {
    let dir = Scratch::new(tag);
    let vault = dir.join("vault");
    copy_dir(&fixtures_vault(), &vault);
    let index = dir.join("memory.db");
    // Register and index first, so every verb has something to read.
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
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
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(args)
        .arg("--index")
        .arg(&index)
        .arg("--project")
        .arg("oracle")
        .output()
        .expect("verb");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn cat_prints_a_note() {
    let (ok, stdout, stderr) = run("cli-cat", &["cat", "notes/simple.md"]);
    assert!(ok, "cat failed: {stderr}");
    assert!(stdout.contains("# Simple Note"), "{stdout}");
}

#[test]
fn cat_reads_a_line_range_with_numbers() {
    let (ok, stdout, stderr) = run(
        "cli-cat-lines",
        &[
            "cat",
            "notes/simple.md",
            "--start-line",
            "1",
            "--end-line",
            "2",
        ],
    );
    assert!(ok, "cat failed: {stderr}");
    assert!(stdout.contains("   1 | # Simple Note"), "{stdout}");
}

#[test]
fn cat_fails_on_a_missing_note() {
    let (ok, _stdout, stderr) = run("cli-cat-missing", &["cat", "notes/nope.md"]);
    assert!(!ok, "a missing note must exit non-zero");
    assert!(stderr.contains("no such note"), "{stderr}");
}

#[test]
fn grep_prints_matching_lines() {
    let (ok, stdout, stderr) = run("cli-grep", &["grep", "rust"]);
    assert!(ok, "grep failed: {stderr}");
    assert!(stdout.contains("rust"), "{stdout}");
    // The shell shape: `path:line: text`.
    assert!(stdout.lines().any(|line| line.contains(":")), "{stdout}");
}

#[test]
fn grep_exits_non_zero_when_nothing_matches() {
    // A shell tool's contract: no output, non-zero status, so a pipeline can branch.
    let (ok, stdout, _stderr) = run("cli-grep-miss", &["grep", "zzzz-not-there"]);
    assert!(!ok, "a grep with no match must exit non-zero");
    assert!(stdout.is_empty(), "it must print nothing: {stdout}");
}

#[test]
fn grep_context_widens_the_match() {
    let (ok, stdout, stderr) = run("cli-grep-context", &["grep", "rust", "-C", "2"]);
    assert!(ok, "grep failed: {stderr}");
    // More than the single matching line came back.
    assert!(stdout.lines().count() > 1, "{stdout}");
}

#[test]
fn ls_of_the_root_lists_mounts() {
    let (ok, stdout, stderr) = run("cli-ls-root", &["ls"]);
    assert!(ok, "ls failed: {stderr}");
    assert!(stdout.contains("oracle"), "{stdout}");
}

#[test]
fn ls_lists_a_directory() {
    let (ok, stdout, stderr) = run("cli-ls-dir", &["ls", "notes"]);
    assert!(ok, "ls failed: {stderr}");
    assert!(stdout.lines().any(|line| line == "simple.md"), "{stdout}");
}

#[test]
fn ls_tree_is_recursive() {
    let (ok, stdout, stderr) = run("cli-ls-tree", &["ls", "notes", "--tree"]);
    assert!(ok, "ls --tree failed: {stderr}");
    // The nested note appears with its path relative to the listed directory.
    assert!(stdout.contains("nested/deep-note.md"), "{stdout}");
}

#[test]
fn find_matches_a_predicate() {
    let (ok, stdout, stderr) = run("cli-find", &["find", "status=active"]);
    assert!(ok, "find failed: {stderr}");
    assert!(stdout.contains("frontmatter.md"), "{stdout}");
}

#[test]
fn find_projects_fields() {
    let (ok, stdout, stderr) = run(
        "cli-find-fields",
        &["find", "status=active", "--fields", "status"],
    );
    assert!(ok, "find failed: {stderr}");
    assert!(stdout.contains("status=active"), "{stdout}");
}

#[test]
fn find_exits_non_zero_when_nothing_matches() {
    let (ok, _stdout, _stderr) = run("cli-find-miss", &["find", "status=nonexistent"]);
    assert!(!ok, "a find with no match must exit non-zero");
}

#[test]
fn find_refuses_a_malformed_predicate() {
    let (ok, _stdout, stderr) = run("cli-find-bad", &["find", "status"]);
    assert!(!ok);
    assert!(stderr.contains("must be key<op>value"), "{stderr}");
}

#[test]
fn tail_lists_recently_changed_notes() {
    let dir = Scratch::new("cli-tail");
    let vault = dir.join("vault");
    copy_dir(&fixtures_vault(), &vault);
    // `fs::copy` preserves source mtimes on macOS, so a fresh checkout's notes can all
    // predate `tail`'s 7-day window. Touch one note so there is a recent change to list.
    let recent = vault.join("notes/simple.md");
    fs::write(&recent, fs::read(&recent).expect("read note")).expect("touch note");
    let index = dir.join("memory.db");
    let add = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["project", "add", "oracle"])
        .arg(&vault)
        .arg("--index")
        .arg(&index)
        .output()
        .expect("project add");
    assert!(
        add.status.success(),
        "project add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["tail", "--lines", "2"])
        .arg("--index")
        .arg(&index)
        .arg("--project")
        .arg("oracle")
        .output()
        .expect("tail");
    assert!(
        output.status.success(),
        "tail failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let rows: Vec<&str> = stdout.lines().filter(|line| line.contains('\t')).collect();
    assert!(!rows.is_empty(), "expected recent rows: {stdout}");
    assert!(rows.len() <= 2, "{stdout}");
}

#[test]
fn man_lists_pages() {
    let (ok, stdout, stderr) = run("cli-man-list", &["man", "--list"]);
    assert!(ok, "man failed: {stderr}");
    assert!(stdout.contains("search-notes"), "{stdout}");
    assert!(stdout.contains("cat"), "{stdout}");
}

#[test]
fn man_prints_a_page() {
    let (ok, stdout, stderr) = run("cli-man-page", &["man", "search-notes"]);
    assert!(ok, "man failed: {stderr}");
    assert!(stdout.contains("# search-notes(3)"), "{stdout}");
    assert!(stdout.contains("## SYNOPSIS"), "{stdout}");
}

#[test]
fn man_accepts_a_section_qualified_topic() {
    let (ok, stdout, stderr) = run("cli-man-section", &["man", "3/search-notes"]);
    assert!(ok, "man failed: {stderr}");
    assert!(stdout.contains("# search-notes(3)"), "{stdout}");
}

#[test]
fn man_fails_on_an_unknown_topic() {
    let (ok, _stdout, stderr) = run("cli-man-missing", &["man", "no-such-tool"]);
    assert!(!ok);
    assert!(stderr.contains("no manual entry"), "{stderr}");
}

#[test]
fn cat_accepts_the_reference_identifier_and_budget_flags() {
    let (ok, stdout, stderr) = run(
        "cli-cat-identifier",
        &[
            "cat",
            "--identifier",
            "notes/frontmatter.md",
            "--max-tokens",
            "4",
            "--include-frontmatter=false",
        ],
    );
    assert!(ok, "cat failed: {stderr}");
    assert!(
        !stdout.contains("title:"),
        "frontmatter was not stripped: {stdout}"
    );
    // Four tokens is a 16-character body budget; the note is longer than that.
    assert!(stdout.contains("truncated"), "{stdout}");
    assert!(
        stdout.trim_start().starts_with("# Frontmatter D"),
        "{stdout}"
    );

    let (ok, stdout, stderr) = run("cli-cat-json", &["cat", "notes/simple.md", "--json"]);
    assert!(ok, "cat --json failed: {stderr}");
    let payload: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert!(
        payload["text"]
            .as_str()
            .unwrap_or_default()
            .contains("# Simple Note")
    );
    assert!(payload["total_lines"].as_u64().unwrap_or(0) > 0);
}

#[test]
fn find_accepts_meta_name_depth_paging_and_json() {
    let (ok, stdout, stderr) = run(
        "cli-find-meta-json",
        &[
            "find",
            "--meta",
            "status=active",
            "--json",
            "--page-size",
            "1",
        ],
    );
    assert!(ok, "find failed: {stderr}");
    let hits: Vec<serde_json::Value> = serde_json::from_str(&stdout).expect("json");
    assert_eq!(hits.len(), 1, "paging must bound the page: {hits:?}");

    let (ok, stdout, stderr) = run(
        "cli-find-name",
        &["find", "--name", "*.md", "--fields", "title"],
    );
    assert!(ok, "find --name failed: {stderr}");
    assert!(stdout.contains("title="), "{stdout}");

    let (ok, stdout, stderr) = run(
        "cli-find-depth",
        &["find", "--path", "notes", "--depth", "1"],
    );
    assert!(ok, "find --depth failed: {stderr}");
    assert!(
        !stdout.contains("nested/deep-note.md"),
        "depth must exclude a nested note: {stdout}"
    );
}

#[test]
fn ls_pages_its_entries() {
    let (ok, stdout, stderr) = run(
        "cli-ls-paged",
        &["ls", "notes", "--page", "1", "--page-size", "1"],
    );
    assert!(ok, "ls failed: {stderr}");
    assert_eq!(stdout.lines().count(), 1, "one entry per page: {stdout}");
}

#[test]
fn man_accepts_page_and_query_spellings() {
    let (ok, stdout, stderr) = run("cli-man-page-flag", &["man", "--page", "search-notes"]);
    assert!(ok, "man --page failed: {stderr}");
    assert!(stdout.contains("# search-notes(3)"), "{stdout}");

    let (ok, stdout, stderr) = run("cli-man-query", &["man", "--query", "grep"]);
    assert!(ok, "man --query failed: {stderr}");
    assert!(stdout.contains("grep"), "{stdout}");
}

#[test]
fn grep_page_size_bounds_the_match_list() {
    let (ok, stdout, stderr) = run(
        "cli-grep-paged",
        &["grep", "the", "--max-matches", "100", "--page-size", "1"],
    );
    assert!(ok, "grep failed: {stderr}");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
}

#[test]
fn grep_semantic_uses_the_embedding_runtime() {
    let fixture = common::repo_root().join("tests/golden/vector/embeddings-reference.json");
    let (ok, stdout, stderr) = run(
        "cli-grep-semantic",
        &[
            "grep",
            "rust",
            "--semantic",
            "--embedding-fixture",
            &fixture.to_string_lossy(),
        ],
    );
    assert!(ok, "semantic grep failed: {stderr}");
    assert!(stdout.contains(".md: "), "{stdout}");
}

#[test]
fn cat_ls_and_grep_resolve_project_mounts() {
    let dir = Scratch::new("cli-mounts");
    let index = dir.join("memory.db");
    for (name, body) in [
        ("alpha", "# Alpha\n\nalpha-only text\n"),
        ("beta", "# Beta\n\nbeta-only text\n"),
    ] {
        let vault = dir.join(format!("{name}-vault"));
        fs::create_dir_all(vault.join("notes")).expect("vault");
        fs::write(vault.join("notes/note.md"), body).expect("note");
        let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
            .args(["project", "add", name])
            .arg(&vault)
            .arg("--index")
            .arg(&index)
            .output()
            .expect("project add");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let cat = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args([
            "cat",
            "/beta/notes/note.md",
            "--project",
            "alpha",
            "--index",
        ])
        .arg(&index)
        .output()
        .expect("cat");
    assert!(
        cat.status.success(),
        "{}",
        String::from_utf8_lossy(&cat.stderr)
    );
    assert!(
        String::from_utf8_lossy(&cat.stdout).contains("beta-only text"),
        "{}",
        String::from_utf8_lossy(&cat.stdout)
    );

    let ls = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["ls", "/beta", "--project", "alpha", "--index"])
        .arg(&index)
        .output()
        .expect("ls");
    assert!(
        ls.status.success(),
        "{}",
        String::from_utf8_lossy(&ls.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ls.stdout).contains("notes"),
        "{}",
        String::from_utf8_lossy(&ls.stdout)
    );
}

#[test]
fn grep_skips_unreadable_notes_instead_of_aborting() {
    let (ok, stdout, stderr) = {
        let dir = Scratch::new("cli-unreadable");
        let vault = dir.join("vault");
        copy_dir(&fixtures_vault(), &vault);
        let index = dir.join("memory.db");
        fs::write(vault.join("notes/binary.md"), [0xff, 0xfe, 0x00]).expect("binary note");
        let add = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
            .args(["project", "add", "oracle"])
            .arg(&vault)
            .arg("--index")
            .arg(&index)
            .output()
            .expect("project add");
        assert!(
            add.status.success(),
            "{}",
            String::from_utf8_lossy(&add.stderr)
        );
        let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
            .args(["grep", "rust", "--index"])
            .arg(&index)
            .args(["--project", "oracle"])
            .output()
            .expect("grep");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    assert!(ok, "grep must not abort on one unreadable note: {stderr}");
    assert!(stdout.contains("rust"), "{stdout}");
}
