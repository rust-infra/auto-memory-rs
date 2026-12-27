//! The POSIX-style read tools: `cat`, `grep`, `ls`, `find`, `tail`, `man`.
//!
//! The behavior mirrors basic-memory 0.24.1 (`mcp/tools/posix_tools.py`): read tools
//! return JSON payloads, project prefixes mount and round-trip, and the `cat` slice
//! coordinates are document-absolute.

mod common;

use std::fs;

use common::{Scratch, Session, copy_dir, fixtures_vault, frame_of};
use serde_json::{Value, json};

/// The `content[0].text` of one tool call.
fn text(frame: &Value) -> String {
    frame["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text payload: {frame}"))
        .to_owned()
}

fn session(tag: &str) -> (Scratch, std::path::PathBuf, Vec<Value>) {
    let dir = Scratch::new(tag);
    let vault = dir.join("vault");
    copy_dir(&fixtures_vault(), &vault);
    let requests = vec![json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "2024-11-05", "capabilities": {}}
    })];
    (dir, vault, requests)
}

fn call_frame(tag: &str, name: &str, arguments: Value) -> Value {
    let (dir, vault, mut requests) = session(tag);
    requests.push(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}
    }));
    let output = Session::new(&vault, dir.join("memory.db")).run(&requests);
    frame_of(&output.frames, 2).clone()
}

fn call(tag: &str, name: &str, arguments: Value) -> String {
    let frame = call_frame(tag, name, arguments);
    assert!(frame.get("error").is_none(), "{name} failed: {frame}");
    text(&frame)
}

fn call_json(tag: &str, name: &str, arguments: Value) -> Value {
    let body = call(tag, name, arguments);
    serde_json::from_str(&body).unwrap_or_else(|error| panic!("not JSON: {error}\n{body}"))
}

fn call_error(tag: &str, name: &str, arguments: Value) -> String {
    let frame = call_frame(tag, name, arguments);
    frame["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("{name} should have failed: {frame}"))
        .to_owned()
}

#[test]
fn cat_prints_a_note_as_read_note_json() {
    let payload = call_json(
        "posix-cat",
        "cat",
        json!({ "identifier": "notes/simple.md" }),
    );
    assert_eq!(payload["title"], "simple");
    assert!(payload["file_path"].as_str().is_some());
    assert!(
        payload["content"].as_str().is_some_and(
            |content| content.contains("# Simple Note") && content.contains("baseline fixture")
        ),
        "{payload}"
    );
    assert!(payload["frontmatter"].is_null(), "{payload}");
    assert!(payload["checksum"].as_str().is_some(), "{payload}");
    assert!(payload.get("start_line").is_none(), "{payload}");
}

#[test]
fn cat_reads_one_section_by_heading_with_document_coordinates() {
    let payload = call_json(
        "posix-cat-section",
        "cat",
        json!({ "identifier": "notes/relations.md", "section": "Relations" }),
    );
    assert_eq!(payload["section"], "Relations");
    assert!(
        payload["content"]
            .as_str()
            .is_some_and(|content| content.contains("depends_on")),
        "{payload}"
    );
    assert!(payload["start_line"].is_u64(), "{payload}");
    assert!(payload["end_line"].is_u64(), "{payload}");
    assert!(payload["total_lines"].is_u64(), "{payload}");
    assert!(payload["frontmatter"].is_null(), "{payload}");
}

#[test]
fn cat_refuses_a_section_that_is_not_there() {
    let error = call_error(
        "posix-cat-bad-section",
        "cat",
        json!({ "identifier": "notes/relations.md", "section": "Missing" }),
    );
    assert!(error.contains("Section 'Missing' not found"), "{error}");
    assert!(error.contains("Relations"), "{error}");
}

#[test]
fn cat_reads_a_line_range() {
    let payload = call_json(
        "posix-cat-lines",
        "cat",
        json!({ "identifier": "notes/simple.md", "start_line": 1, "end_line": 2 }),
    );
    assert_eq!(payload["start_line"], 1);
    assert_eq!(payload["end_line"], 2);
    assert!(
        payload["total_lines"]
            .as_u64()
            .is_some_and(|total| total > 2)
    );
    assert_eq!(payload["content"], "# Simple Note\n");
}

#[test]
fn cat_refuses_a_missing_note() {
    let error = call_error(
        "posix-cat-missing",
        "cat",
        json!({ "identifier": "notes/nope.md" }),
    );
    assert!(error.contains("note not found"), "{error}");
}

#[test]
fn cat_refuses_a_path_that_climbs_out_of_the_project() {
    let error = call_error(
        "posix-cat-escape",
        "cat",
        json!({ "identifier": "../../etc/passwd" }),
    );
    assert!(error.contains("note not found"), "{error}");
}

#[test]
fn cat_truncates_max_tokens_at_a_boundary_and_returns_continue_line() {
    let payload = call_json(
        "posix-cat-budget",
        "cat",
        json!({
            "identifier": "notes/frontmatter.md",
            "max_tokens": 4,
            "include_frontmatter": false
        }),
    );
    assert_eq!(payload["truncated"], true, "{payload}");
    assert!(payload["continue_line"].is_u64(), "{payload}");
    assert!(payload["frontmatter"].is_null(), "{payload}");
    let content = payload["content"].as_str().expect("content");
    assert!(!content.contains("title:"), "{content}");
    assert!(content.contains("truncated at max_tokens=4"), "{content}");
    assert_eq!(payload["start_line"], 11, "{payload}");
}

#[test]
fn cat_includes_frontmatter_by_default() {
    let payload = call_json(
        "posix-cat-frontmatter",
        "cat",
        json!({ "identifier": "notes/frontmatter.md" }),
    );
    let content = payload["content"].as_str().expect("content");
    assert!(content.starts_with("---"), "{content}");
    assert_eq!(payload["frontmatter"]["title"], "Frontmatter Demo");
}

#[test]
fn cat_refuses_conflicting_slice_arguments() {
    let error = call_error(
        "posix-cat-conflict",
        "cat",
        json!({
            "identifier": "notes/simple.md",
            "section": "A",
            "start_line": 1
        }),
    );
    assert!(
        error.contains("'section' cannot be combined with start_line/end_line"),
        "{error}"
    );
    let error = call_error(
        "posix-cat-bad-budget",
        "cat",
        json!({ "identifier": "notes/simple.md", "max_tokens": 0 }),
    );
    assert!(error.contains("max_tokens must be >= 1"), "{error}");
}

#[test]
fn cat_resolves_a_title_and_a_memory_url() {
    let by_title = call_json("posix-cat-title", "cat", json!({ "identifier": "simple" }));
    assert_eq!(by_title["title"], "simple");
    let by_url = call_json(
        "posix-cat-url",
        "cat",
        json!({ "identifier": "memory://notes/simple.md" }),
    );
    assert_eq!(by_url["title"], "simple");
}

#[test]
fn posix_tool_schemas_advertise_every_accepted_argument() {
    let (dir, vault, mut requests) = session("posix-tool-schemas");
    requests.push(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/list"
    }));
    let output = Session::new(&vault, dir.join("memory.db")).run(&requests);
    let tools = frame_of(&output.frames, 2)["result"]["tools"]
        .as_array()
        .expect("tools");
    let expected: &[(&str, &[&str], &[&str])] = &[
        (
            "cat",
            &[
                "identifier",
                "start_line",
                "end_line",
                "section",
                "max_tokens",
                "include_frontmatter",
            ],
            &["identifier"],
        ),
        (
            "grep",
            &[
                "pattern",
                "semantic",
                "page",
                "page_size",
                "context_lines",
                "max_matches",
            ],
            &["pattern"],
        ),
        ("ls", &["path", "page", "page_size"], &[]),
        (
            "find",
            &[
                "path",
                "name",
                "depth",
                "page",
                "page_size",
                "meta",
                "fields",
            ],
            &[],
        ),
        ("tail", &["timeframe", "lines"], &[]),
        ("man", &["page", "query"], &[]),
    ];
    for (name, properties, required) in expected {
        let tool = tools
            .iter()
            .find(|tool| tool["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("{name} advertised"));
        let actual: std::collections::BTreeSet<&str> = tool["inputSchema"]["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{name} properties"))
            .keys()
            .map(String::as_str)
            .collect();
        let expected_properties: std::collections::BTreeSet<&str> =
            properties.iter().copied().collect();
        assert_eq!(
            actual, expected_properties,
            "{name} schema properties drifted"
        );
        let actual_required: std::collections::BTreeSet<&str> = tool["inputSchema"]["required"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} required"))
            .iter()
            .filter_map(|value| value.as_str())
            .collect();
        let expected_required: std::collections::BTreeSet<&str> =
            required.iter().copied().collect();
        assert_eq!(
            actual_required, expected_required,
            "{name} required drifted"
        );
    }
}

#[test]
fn grep_returns_a_search_response() {
    let payload = call_json("posix-grep", "grep", json!({ "pattern": "rust" }));
    let results = payload["results"].as_array().expect("results");
    assert!(!results.is_empty(), "{payload}");
    assert!(payload["total"].as_u64().is_some(), "{payload}");
    assert!(payload["current_page"].is_u64(), "{payload}");
    assert!(
        results.iter().any(|row| row["file_path"]
            .as_str()
            .is_some_and(|path| path.contains("simple.md"))),
        "{payload}"
    );
}

#[test]
fn grep_upper_case_query_still_matches() {
    let payload = call_json("posix-grep-upper", "grep", json!({ "pattern": "RUST" }));
    assert!(
        payload["results"]
            .as_array()
            .is_some_and(|results| !results.is_empty()),
        "{payload}"
    );
}

#[test]
fn grep_with_no_match_returns_an_empty_search_page() {
    let payload = call_json(
        "posix-grep-miss",
        "grep",
        json!({ "pattern": "zzzz-not-in-any-note" }),
    );
    assert_eq!(payload["results"], json!([]));
    assert_eq!(payload["total"], 0);
}

#[test]
fn grep_context_lines_returns_literal_windows() {
    let payload = call_json(
        "posix-grep-context",
        "grep",
        json!({ "pattern": "rust", "context_lines": 3 }),
    );
    assert_eq!(payload["pagination_scope"], "search_candidates");
    let results = payload["results"].as_array().expect("results");
    assert!(!results.is_empty(), "{payload}");
    let row = &results[0];
    assert!(row["external_id"].is_string(), "{row}");
    assert!(row["total_lines"].is_u64(), "{row}");
    assert!(
        row["match_count"].as_u64().is_some_and(|count| count > 0),
        "{row}"
    );
    assert!(
        row["windows"]
            .as_array()
            .is_some_and(|windows| !windows.is_empty()),
        "{row}"
    );
}

#[test]
fn grep_validates_its_arguments() {
    let error = call_error("posix-grep-empty", "grep", json!({ "pattern": " " }));
    assert!(error.contains("pattern must not be empty"), "{error}");
    let error = call_error(
        "posix-grep-mtc",
        "grep",
        json!({ "pattern": "rust", "max_matches": 20 }),
    );
    assert!(
        error.contains("max_matches requires context_lines"),
        "{error}"
    );
    let error = call_error(
        "posix-grep-semantic-mix",
        "grep",
        json!({ "pattern": "rust", "semantic": true, "context_lines": 1 }),
    );
    assert!(
        error.contains("context_lines cannot be combined with semantic=True"),
        "{error}"
    );
}

#[test]
fn grep_paginates() {
    let first = call_json(
        "posix-grep-page",
        "grep",
        json!({ "pattern": "e", "page": 1, "page_size": 1 }),
    );
    assert_eq!(
        first["results"].as_array().map(Vec::len),
        Some(1),
        "{first}"
    );
    assert_eq!(first["page_size"], 1, "{first}");
}

#[test]
fn ls_of_the_root_lists_project_mounts() {
    let (dir, vault, mut requests) = session("posix-ls-root");
    requests.push(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "ls", "arguments": {}}
    }));
    let output = Session::unconstrained(&vault, dir.join("memory.db")).run(&requests);
    let frame = frame_of(&output.frames, 2);
    assert!(frame.get("error").is_none(), "ls failed: {frame}");
    let payload: Value = serde_json::from_str(&text(frame)).expect("listing JSON");
    let nodes = payload["nodes"].as_array().expect("nodes");
    assert!(
        nodes.iter().any(|node| node["type"] == "directory"
            && node["directory_path"]
                .as_str()
                .is_some_and(|path| path.starts_with('/'))),
        "{payload}"
    );
}

#[test]
fn ls_of_the_root_in_a_constrained_session_lists_project_dirs() {
    let payload = call_json("posix-ls-root-constrained", "ls", json!({}));
    let nodes = payload["nodes"].as_array().expect("nodes");
    assert!(
        nodes
            .iter()
            .any(|node| node["name"] == "notes" && node["directory_path"] == "/notes"),
        "{payload}"
    );
}

#[test]
fn ls_of_a_directory_returns_listing_nodes() {
    let payload = call_json("posix-ls-dir", "ls", json!({ "path": "notes" }));
    let nodes = payload["nodes"].as_array().expect("nodes");
    assert!(
        nodes.iter().any(|node| node["name"] == "simple.md"
            && node["type"] == "file"
            && node["directory_path"] == "/notes/simple.md"),
        "{payload}"
    );
    assert!(
        nodes.iter().any(|node| node["type"] == "directory"),
        "{payload}"
    );
}

#[test]
fn ls_paginates_its_entries() {
    let all = call_json(
        "posix-ls-all",
        "ls",
        json!({ "path": "notes", "page_size": 100 }),
    );
    let first = call_json(
        "posix-ls-page",
        "ls",
        json!({ "path": "notes", "page": 1, "page_size": 1 }),
    );
    assert_eq!(first["nodes"].as_array().map(Vec::len), Some(1), "{first}");
    assert!(
        all["nodes"]
            .as_array()
            .is_some_and(|nodes| !nodes.is_empty()),
        "{all}"
    );
    assert_eq!(all["total"], first["total"], "{all} {first}");
}

#[test]
fn find_without_meta_is_a_recursive_directory_listing() {
    let payload = call_json(
        "posix-find-listing",
        "find",
        json!({ "path": "notes", "name": "*.md", "depth": 2 }),
    );
    assert!(payload["nodes"].is_array(), "{payload}");
    assert!(payload["total"].as_u64().is_some(), "{payload}");
}

#[test]
fn find_with_meta_returns_a_search_response() {
    let payload = call_json(
        "posix-find-meta",
        "find",
        json!({ "meta": ["status=active"] }),
    );
    assert!(
        payload["results"]
            .as_array()
            .is_some_and(|results| results.iter().any(|row| row["file_path"]
                .as_str()
                .is_some_and(|path| path.contains("frontmatter.md")))),
        "{payload}"
    );
}

#[test]
fn find_projects_requested_fields() {
    let payload = call_json(
        "posix-find-fields",
        "find",
        json!({ "meta": ["status=active"], "fields": ["status"] }),
    );
    let row = payload["results"]
        .as_array()
        .and_then(|results| {
            results.iter().find(|row| {
                row["file_path"]
                    .as_str()
                    .is_some_and(|path| path.contains("frontmatter.md"))
            })
        })
        .unwrap_or_else(|| panic!("no frontmatter hit: {payload}"));
    assert_eq!(row["fields"]["status"], "active", "{row}");
    assert!(row.get("content").is_none(), "{row}");
}

#[test]
fn find_compares_numbers_numerically_and_supports_operators() {
    let hit = call_json(
        "posix-find-numeric-hit",
        "find",
        json!({ "meta": ["priority>2"] }),
    );
    assert!(
        hit["results"]
            .as_array()
            .is_some_and(|results| !results.is_empty()),
        "{hit}"
    );
    let miss = call_json(
        "posix-find-numeric-miss",
        "find",
        json!({ "meta": ["priority>5"] }),
    );
    assert_eq!(miss["total"], 0, "{miss}");
    let between = call_json(
        "posix-find-between",
        "find",
        json!({ "meta": ["priority between 2,5"] }),
    );
    assert!(
        between["results"]
            .as_array()
            .is_some_and(|results| !results.is_empty()),
        "{between}"
    );
}

#[test]
fn find_refuses_a_malformed_predicate() {
    let error = call_error("posix-find-bad", "find", json!({ "meta": ["status"] }));
    assert!(error.contains("unsupported predicate operator"), "{error}");
    let error = call_error("posix-find-empty-meta", "find", json!({ "meta": [] }));
    assert!(
        error.contains("must carry at least one predicate"),
        "{error}"
    );
    let error = call_error(
        "posix-find-meta-name",
        "find",
        json!({ "meta": ["status=active"], "name": "*.md" }),
    );
    assert!(
        error.contains("'name' cannot combine with 'meta'"),
        "{error}"
    );
    let error = call_error(
        "posix-find-fields-meta",
        "find",
        json!({ "fields": ["status"] }),
    );
    assert!(error.contains("'fields' requires 'meta'"), "{error}");
}

#[test]
fn tail_returns_recently_changed_note_rows() {
    let (dir, vault, mut requests) = session("posix-tail");
    let recent = vault.join("notes/simple.md");
    fs::write(&recent, fs::read(&recent).expect("read note")).expect("touch note");
    requests.push(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "tail", "arguments": {"timeframe": "7d", "lines": 2}}
    }));
    let output = Session::new(&vault, dir.join("memory.db")).run(&requests);
    let frame = frame_of(&output.frames, 2);
    assert!(frame.get("error").is_none(), "tail failed: {frame}");
    let rows: Value = serde_json::from_str(&text(frame)).expect("rows JSON");
    let rows = rows.as_array().expect("rows");
    assert!(!rows.is_empty(), "{rows:?}");
    assert!(rows.len() <= 2, "{rows:?}");
    for row in rows {
        for key in [
            "type",
            "title",
            "permalink",
            "file_path",
            "created_at",
            "updated_at",
        ] {
            assert!(row.get(key).is_some(), "missing {key}: {row}");
        }
    }
}

#[test]
fn tail_validates_lines() {
    let error = call_error("posix-tail-zero", "tail", json!({ "lines": 0 }));
    assert!(error.contains("lines must be >= 1"), "{error}");
    let error = call_error("posix-tail-high", "tail", json!({ "lines": 101 }));
    assert!(error.contains("lines must be <= 100"), "{error}");
}

#[test]
fn man_lists_every_page() {
    let out = call("posix-man-index", "man", json!({}));
    for page in [
        "search-notes",
        "read-note",
        "cat",
        "grep",
        "ls",
        "find",
        "tail",
        "man",
    ] {
        assert!(out.contains(page), "{page} missing from the index: {out}");
    }
}

#[test]
fn man_prints_a_page_by_any_spelling() {
    for spelling in [
        "search-notes",
        "search-notes(3)",
        "3/search-notes",
        "search_notes",
    ] {
        let out = call("posix-man-page", "man", json!({ "page": spelling }));
        assert!(
            out.contains("# search-notes(3)"),
            "spelling {spelling:?} failed: {out}"
        );
        assert!(out.contains("## SYNOPSIS"), "{out}");
    }
}

#[test]
fn man_of_an_unknown_page_says_so() {
    let error = call_error(
        "posix-man-missing",
        "man",
        json!({ "page": "no-such-tool" }),
    );
    assert!(
        error.contains("No manual entry for no-such-tool"),
        "{error}"
    );
}

#[test]
fn man_refuses_page_and_query_together() {
    let error = call_error(
        "posix-man-both",
        "man",
        json!({ "page": "search-notes(3)", "query": "search" }),
    );
    assert!(error.contains("pass either 'page' or 'query'"), "{error}");
}

#[test]
fn man_query_without_a_manual_project_says_so() {
    let error = call_error("posix-man-query", "man", json!({ "query": "search" }));
    assert!(
        error.contains("query mode searches the 'manual' project"),
        "{error}"
    );
}

#[test]
fn every_posix_tool_is_advertised() {
    let (dir, vault, mut requests) = session("posix-advertised");
    requests.push(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let output = Session::new(&vault, dir.join("memory.db")).run(&requests);
    let tools: Vec<&str> = frame_of(&output.frames, 2)["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for name in ["cat", "grep", "ls", "find", "tail", "man"] {
        assert!(
            tools.contains(&name),
            "{name} must be advertised: {tools:?}"
        );
    }
}
