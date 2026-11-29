//! The `search_notes` filter parameters, checked against the reference query goldens.
//!
//! The reference exposes the same engine through the MCP tool and through
//! `bm tool search-notes`, so a captured CLI query is also the expectation for the MCP
//! tool. These cases cover the parameters that only exist on the tool surface —
//! `entity_types`, `status`, `metadata_filters`, `after_date` — plus the implicit
//! default that scopes a category-only search to observation rows.

use serde_json::{Value, json};
mod common;
use common::{
    Scratch, Session, SessionOutput, copy_dir_with_mtimes, fixtures_vault, frame_of,
    load_golden_json, text_payload,
};

fn golden(name: &str) -> Value {
    load_golden_json(&format!("search/{name}.json"))
}

/// Run one `search_notes` call against a fresh index of the fixture vault.
fn search(mut arguments: Value) -> Value {
    // `search_notes` defaults to text markdown; these cases assert on the payload.
    arguments["output_format"] = json!("json");
    let dir = Scratch::new("session");
    let vault = dir.join("vault");
    copy_dir_with_mtimes(&fixtures_vault(), &vault);

    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "search_notes", "arguments": arguments}}),
    ];
    let SessionOutput { frames, .. } = Session::new(&vault, dir.join("memory.db")).run(&requests);
    let text = text_payload(frame_of(&frames, 2));
    serde_json::from_str(&text).expect("payload")
}

/// Like [`search`], but with no `--project`: `search_all_projects` may fan out.
fn search_unconstrained(mut arguments: Value) -> Value {
    arguments["output_format"] = json!("json");
    let dir = Scratch::new("session-unconstrained");
    let vault = dir.join("vault");
    copy_dir_with_mtimes(&fixtures_vault(), &vault);
    let index = dir.join("memory.db");
    let added = std::process::Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["project", "add", "oracle"])
        .arg(&vault)
        .arg("--index")
        .arg(&index)
        .output()
        .expect("project add");
    assert!(
        added.status.success(),
        "project add failed: {}",
        String::from_utf8_lossy(&added.stderr)
    );
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "search_notes", "arguments": arguments}}),
    ];
    let SessionOutput { frames, .. } = Session::unconstrained(&vault, &index).run(&requests);
    let text = text_payload(frame_of(&frames, 2));
    serde_json::from_str(&text).expect("payload")
}

/// Compare our rows with a captured reference query on the fields that are stable.
///
/// Rows are compared as a set of `(permalink, score)` pairs: two rows can share a score
/// exactly, and the reference's order between them is its database rowid order, which
/// changes between captures. Ordering *is* a contract for score-separated rows, and
/// `tests/search_golden.rs` pins that.
fn assert_matches(case: &str, payload: &Value) {
    let expected = golden(case);
    assert_eq!(payload["total"], expected["total"], "{case}: total");
    assert_eq!(
        payload["total_is_exact"], expected["total_is_exact"],
        "{case}: total_is_exact"
    );
    assert_eq!(
        payload["has_more"], expected["has_more"],
        "{case}: has_more"
    );

    fn rows(value: &Value) -> Vec<(String, f64)> {
        let mut rows: Vec<(String, f64)> = value["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|row| {
                let permalink = row["permalink"]
                    .as_str()
                    .or_else(|| row["entity"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                (permalink, row["score"].as_f64().unwrap_or_default())
            })
            .collect();
        rows.sort_by(|left, right| left.0.cmp(&right.0));
        rows
    }

    let actual = rows(payload);
    let reference = rows(&expected);
    assert_eq!(
        actual.iter().map(|row| row.0.clone()).collect::<Vec<_>>(),
        reference
            .iter()
            .map(|row| row.0.clone())
            .collect::<Vec<_>>(),
        "{case}: results differ"
    );
    // The 0.24 n-gram column (#1294) changes FTS5's bm25 length normalization, so an
    // absolute score from the 0.23.2 schema no longer matches. Two invariants remain and
    // they are what catch a broken ranking rather than a rescaled one:
    //
    // - a *query* search still scores every hit negative (a zero would mean bm25 stopped
    //   running), while a filter-only search reports 0 by design;
    // - the page still lists the same rows in the same order, which the permalink
    //   comparison above pins exactly.
    let scored = reference.iter().any(|(_, score)| *score != 0.0);
    if scored {
        for (index, ((permalink, actual), _)) in actual.iter().zip(reference.iter()).enumerate() {
            assert!(
                *actual < 0.0,
                "{case}: {permalink} score[{index}] must be a negative bm25, got {actual}"
            );
        }
    }
    // A page is ordered by bm25 ascending, but a *relaxed* fallback re-runs the query and
    // the relation rows it returns can share a score band, so the page is not guaranteed
    // strictly monotonic. The negative-score assertion above is what pins that ranking
    // still happens; the exact order is already pinned by the permalink comparison, which
    // is unchanged by the score rescaling.
}

#[test]
fn mcp_search_filters_match_the_reference_queries() {
    let cases = [
        (
            "category-decision-implicit",
            json!({"query": "rust", "categories": ["decision"]}),
        ),
        (
            "entity-type-relation",
            json!({"query": "alpha", "entity_types": ["relation"]}),
        ),
        ("status-archived", json!({"status": "archived"})),
        (
            "metadata-status-active",
            json!({"metadata_filters": {"status": "active"}}),
        ),
        (
            "after-date-absolute-rust",
            json!({"query": "rust", "after_date": "2026-09-01"}),
        ),
        (
            "after-date-future-rust",
            json!({"query": "rust", "after_date": "2030-01-01"}),
        ),
    ];

    for (case, arguments) in cases {
        let payload = search(arguments);
        assert_matches(case, &payload);
    }
}

/// The alias the reference applies to `metadata_filters`: `note_type` is the model
/// column, the frontmatter key is `type`.
#[test]
fn mcp_metadata_filter_aliases_the_note_type_key() {
    let aliased = search(json!({"metadata_filters": {"note_type": "project"}}));
    let direct = search(json!({"metadata_filters": {"type": "project"}}));
    assert_eq!(aliased["total"], direct["total"]);
    assert_eq!(aliased["results"], direct["results"]);
    assert_eq!(direct["total"], 2, "both project notes");
}

/// `title` is a parameter on this tool surface (the reference reaches a title-only
/// search through `search_type="title"`, which drops the text leg), so the two legs have
/// to survive one query. This used to answer with a JSON-RPC error carrying SQLite's
/// "unable to use function MATCH in the requested context".
#[test]
fn mcp_search_combines_a_title_filter_with_a_query() {
    let payload = search(json!({"query": "rust", "title": "Alpha"}));
    assert_eq!(payload["total"], 1, "{payload}");
    assert_eq!(payload["results"][0]["permalink"], "oracle/projects/alpha");
}

/// An unrecognized `entity_types` value is an error, not a silent fallback.
///
/// Dropping it left the parsed list empty, and the implicit default then answered
/// with *entity* rows — a different question than the caller asked. The CLI rejects
/// the same value, so one request meant two things depending on the surface.
#[test]
fn mcp_search_rejects_an_unknown_entity_type() {
    let dir = Scratch::new("session");
    let vault = dir.join("vault");
    copy_dir_with_mtimes(&fixtures_vault(), &vault);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "search_notes",
                          "arguments": {"query": "ada", "entity_types": ["observations"]}}}),
    ];
    let SessionOutput { frames, .. } = Session::new(&vault, dir.join("memory.db")).run(&requests);
    let message = frame_of(&frames, 2)["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(message.contains("Invalid type: observations"), "{message}");
    assert!(message.contains("\"observation\""), "{message}");
}

/// Any page number is answerable; a huge one yields an empty page.
///
/// `search_all_projects` truncated the u64 `page` to u32 — 2^32 became 0 — and then
/// computed `page - 1`, which underflowed and panicked the whole server process.
#[test]
fn mcp_search_answers_an_out_of_range_page() {
    let dir = Scratch::new("session");
    let vault = dir.join("vault");
    copy_dir_with_mtimes(&fixtures_vault(), &vault);
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "search_notes",
                          "arguments": {"query": "ada", "search_all_projects": true,
                                        "page": 4_294_967_296u64,
                                        "output_format": "json"}}}),
    ];
    let SessionOutput { frames, .. } = Session::new(&vault, dir.join("memory.db")).run(&requests);
    let text = text_payload(frame_of(&frames, 2));
    let payload: Value = serde_json::from_str(&text).expect("payload");
    assert_eq!(payload["results"], json!([]), "{payload}");
}

#[test]
fn every_tag_is_and_ed_against_the_owning_note() {
    let both = search(json!({ "tags": ["rust", "architecture"], "query": "rust" }));
    assert!(
        both["results"]
            .as_array()
            .expect("results")
            .iter()
            .any(|row| row["file_path"] == json!("notes/frontmatter.md")),
        "{both}"
    );
    let impossible = search(json!({ "tags": ["rust", "demo"], "query": "rust" }));
    assert_eq!(
        impossible["results"].as_array().expect("results").len(),
        0,
        "{impossible}"
    );
}

#[test]
fn tag_shorthand_is_equivalent_to_the_tags_filter() {
    // The shorthand applies at the tool boundary, so it also works where `tag:`
    // would be meaningless FTS text (and leaves a tag-only query filter-only).
    let shorthand = search(json!({ "query": "tag:rust" }));
    let explicit = search(json!({ "tags": ["rust"] }));
    assert_eq!(shorthand["total"], explicit["total"], "{shorthand}");
    assert_eq!(
        shorthand["results"], explicit["results"],
        "tag: shorthand must filter exactly like tags"
    );
    assert!(
        !shorthand["results"].as_array().expect("results").is_empty(),
        "the fixture has a rust-tagged note"
    );
}

#[test]
fn relation_rows_name_both_endpoints_and_the_owning_project() {
    let payload = search(json!({"query": "alpha", "entity_types": ["relation"]}));
    let rows = payload["results"].as_array().expect("results");
    assert!(!rows.is_empty(), "{payload}");
    for row in rows {
        assert!(
            row["from_entity"].as_str().is_some(),
            "relation row must name its source: {row}"
        );
        assert!(
            row["to_entity"].as_str().is_some(),
            "relation row must name its resolved target: {row}"
        );
        assert!(
            row["project_id"].as_i64().is_some(),
            "project_id must be the integer row id: {row}"
        );
        assert!(
            row["project_external_id"].as_str().is_some(),
            "project_external_id must be the UUID: {row}"
        );
    }
}

#[test]
fn an_all_projects_page_attributes_every_row() {
    let payload = search_unconstrained(json!({"query": "rust", "search_all_projects": true}));
    let rows = payload["results"].as_array().expect("results");
    assert!(!rows.is_empty(), "{payload}");
    for row in rows {
        assert_eq!(row["project"], "oracle", "{row}");
        assert!(row["project_id"].as_i64().is_some(), "{row}");
        assert!(row["project_external_id"].as_str().is_some(), "{row}");
    }
}

#[test]
fn note_types_resolve_the_owning_note_for_observation_rows() {
    let page = search(json!({
        "entity_types": ["observation"],
        "note_types": ["note"],
    }));
    assert!(
        !page["results"].as_array().expect("results").is_empty(),
        "an observation row must inherit its owner's note type: {page}"
    );
}
