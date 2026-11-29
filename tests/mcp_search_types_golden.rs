//! `search_notes` across every `search_type`, replayed against the reference capture.
//!
//! This port used to answer a `search_type="vector"` request with a text search — a wrong
//! answer rather than a missing feature. `tools/dump_reference_search_mcp.py` captures
//! the reference with semantic search disabled, which pins all four branches: the JSON
//! payload for `text`/`title`/`permalink`, the "Semantic Search Disabled" guidance for
//! `vector`/`hybrid`/`semantic`, the generic "Search Failed" guidance for an unknown
//! type, and the no-results markdown for a miss.

use std::fs;
use std::process::Command;

use serde_json::{Value, json};
mod common;
use common::{
    Scratch, Session, SessionOutput, canonicalize_renames, canonicalize_uuids,
    copy_dir_with_mtimes, fixtures_vault, frame_of, load_golden_json, repo_root, text_payload,
};

fn golden() -> Value {
    load_golden_json("mcp/search-types.json")
}

/// Replay the captured session and return the frames.
fn replay() -> Vec<Value> {
    let reference = golden();
    let requests = reference["responses"]
        .as_array()
        .expect("responses")
        .iter()
        .map(|case| case["request"].clone())
        .collect::<Vec<_>>();

    let dir = Scratch::new("session");
    let vault = dir.join("vault");
    copy_dir_with_mtimes(&fixtures_vault(), &vault);
    let SessionOutput { frames, .. } = Session::new(&vault, dir.join("memory.db")).run(&requests);
    frames
}

#[test]
fn mcp_search_types_replay_the_reference() {
    let reference = golden();
    let frames = replay();

    for case in reference["responses"].as_array().expect("responses") {
        if case["id"] == "initialize" {
            continue;
        }
        let id = case["request"]["id"].as_u64().expect("id");
        let arguments = &case["request"]["params"]["arguments"];
        let search_type = arguments["search_type"].as_str().unwrap_or("text");
        // The capture predates the 0.24.1 all-projects merge, which ranks by score
        // magnitude (`_result_score` in the reference `search_notes`). Membership is
        // still exact; only the cross-project order moved.
        let all_projects = arguments["search_all_projects"].as_bool().unwrap_or(false);
        let ours = frame_of(&frames, id);
        let expected = text_payload(&case["frame"]);
        let ours_text = canonicalize_renames(&canonicalize_uuids(&text_payload(ours)));
        let expected_text = canonicalize_renames(&canonicalize_uuids(&expected));

        if matches!(search_type, "vector" | "hybrid" | "semantic" | "nonsense") {
            // Guidance is a plain string, whatever `output_format` asked for.
            assert_eq!(ours_text, expected_text, "{}: guidance differs", case["id"]);
            continue;
        }

        // `output_format` defaults to text: a miss renders guidance, not JSON.
        if expected.starts_with('#') || expected.starts_with("No results found") {
            // A results page is compared with its `- score:` lines blanked out: the 0.24
            // n-gram column (#1294) changes FTS5's bm25 length normalization, so the
            // numbers move while every title, permalink and rank stays put. Guidance text
            // has no scores and is compared verbatim.
            let strip_scores = |text: &str| -> String {
                text.lines()
                    .map(|line| {
                        if line.starts_with("- score: ") {
                            "- score: <rescaled>"
                        } else {
                            line
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let (ours_text, expected_text) =
                (strip_scores(&ours_text), strip_scores(&expected_text));
            if all_projects {
                // The pre-0.24.1 capture orders the merged rows by raw bm25; 0.24.1
                // orders by magnitude. Every line must still be present.
                let sort_lines = |text: &str| -> Vec<String> {
                    let mut lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
                    lines.sort();
                    lines
                };
                assert_eq!(
                    sort_lines(&ours_text),
                    sort_lines(&expected_text),
                    "{}: all-projects text surface differs",
                    case["id"]
                );
            } else {
                assert_eq!(
                    ours_text, expected_text,
                    "{}: text surface differs",
                    case["id"]
                );
            }
            continue;
        }

        let payload: Value = serde_json::from_str(&text_payload(ours)).expect("payload");
        let reference_payload: Value = serde_json::from_str(&expected).expect("reference payload");
        assert_eq!(
            payload["total"], reference_payload["total"],
            "{}: total",
            case["id"]
        );
        assert_eq!(
            payload["total_is_exact"], reference_payload["total_is_exact"],
            "{}: total_is_exact",
            case["id"]
        );
        let permalinks = |value: &Value| -> Vec<String> {
            let mut rows = value["results"]
                .as_array()
                .expect("results")
                .iter()
                .map(|row| row["permalink"].as_str().unwrap_or_default().to_owned())
                .collect::<Vec<_>>();
            if all_projects {
                rows.sort();
            }
            rows
        };
        assert_eq!(
            permalinks(&payload),
            permalinks(&reference_payload),
            "{}: results",
            case["id"]
        );
    }
}

/// The branch this port got wrong: a semantic request must not become a text search.
#[test]
fn semantic_search_types_without_a_runtime_are_refused() {
    let reference = golden();
    let frames = replay();

    for (search_type, id) in [("vector", 6u64), ("hybrid", 7), ("semantic", 8)] {
        let text = text_payload(frame_of(&frames, id));
        assert!(
            text.starts_with("# Search Failed - Semantic Search Disabled"),
            "{search_type}: {text}"
        );
        assert!(
            text.contains(&format!(
                "You requested `{search_type}` search for query 'rust'"
            )),
            "{search_type}: {text}"
        );
        // The reference's wording, captured verbatim (this port's renamed surface is
        // mapped back before comparing, see [`common::canonicalize_renames`]).
        let expected = reference["responses"]
            .as_array()
            .expect("responses")
            .iter()
            .find(|case| case["request"]["id"] == serde_json::json!(id))
            .map(|case| case["frame"]["result"]["content"][0]["text"].clone())
            .expect("reference guidance");
        assert_eq!(
            serde_json::json!(canonicalize_renames(&text)),
            expected,
            "{search_type}"
        );
    }
}

/// A `title` search matches on the title field, a `permalink` search on permalinks.
#[test]
fn title_and_permalink_search_types_use_their_own_field() {
    let frames = replay();

    let title: Value =
        serde_json::from_str(&text_payload(frame_of(&frames, 3))).expect("title payload");
    assert_eq!(title["total"], 1);
    assert_eq!(title["results"][0]["permalink"], "oracle/projects/alpha");

    // The stored permalinks carry the project prefix, so a bare `projects/*` pattern
    // finds nothing — exactly what the reference returned.
    let permalink: Value =
        serde_json::from_str(&text_payload(frame_of(&frames, 4))).expect("permalink payload");
    assert_eq!(permalink["total"], 0);
    let exact: Value =
        serde_json::from_str(&text_payload(frame_of(&frames, 5))).expect("permalink payload");
    assert_eq!(exact["total"], 0);

    // A `title` search for a word that is not a title renders the no-results guidance.
    let miss = text_payload(frame_of(&frames, 10));
    assert!(
        miss.starts_with("No results found for 'rust' in project 'oracle'."),
        "{miss}"
    );
}

/// With an embedding runtime attached, the semantic types run for real.
///
/// The vectors come from the captured reference embeddings (an offline stand-in for the
/// ONNX runtime), so the result must match the reference's own vector search.
#[test]
fn semantic_search_types_run_when_a_runtime_is_configured() {
    let dir = Scratch::new("semantic");
    let vault = dir.join("vault");
    copy_dir_with_mtimes(&repo_root().join("tests/fixtures/vault"), &vault);
    let index = dir.join("memory.db");
    // The 0.24 capture: upstream 0.24.0 (#1335) moved the entity-body chunk texts, so the
    // 0.23.2 capture holds no vector for them and every entity row would score zero.
    let fixture = repo_root().join("tests/golden/vector/embeddings-0.24.json");

    // The vector index has to exist before the server can rank against it.
    let reindex = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["reindex", "--vault"])
        .arg(&vault)
        .args(["--index"])
        .arg(&index)
        .args(["--project", "oracle", "--embeddings", "--embedding-fixture"])
        .arg(&fixture)
        .output()
        .expect("reindex");
    assert!(reindex.status.success(), "reindex failed");

    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "search_notes",
                          "arguments": {"query": "local index", "search_type": "vector",
                                        "output_format": "json"}}}),
    ];
    let SessionOutput { frames, .. } = Session::new(&vault, &index)
        .with_args(["--embedding-fixture", &fixture.to_string_lossy()])
        .run(&requests);

    let payload: Value =
        serde_json::from_str(&text_payload(frame_of(&frames, 2))).expect("payload");

    let reference: Value = serde_json::from_str(
        &fs::read_to_string(repo_root().join("tests/golden/search/vector-local-index.json"))
            .expect("golden"),
    )
    .expect("golden json");
    let permalinks = |value: &Value| -> Vec<String> {
        value["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|row| row["permalink"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    // Upstream 0.24.0 (#1335) moved the entity-body chunk texts, so the reference's
    // recorded ranking names documents this port no longer produces and cannot be
    // replayed. The page shape is still a contract, and the ranking property that does not
    // depend on the chunk shape is that a semantic page comes back full and ordered.
    assert_eq!(
        permalinks(&payload).len(),
        permalinks(&reference).len(),
        "vector page length"
    );
    let ours = payload["results"].as_array().expect("results");
    for pair in ours.windows(2) {
        let left = pair[0]["score"].as_f64().expect("score");
        let right = pair[1]["score"].as_f64().expect("score");
        assert!(
            left >= right,
            "vector ranking must be ordered by score: {left} then {right}"
        );
    }
    assert_eq!(payload["total"], 0, "semantic totals stay inexact");
    assert_eq!(payload["total_is_exact"], false);
    // Per-rank score drift is not compared: the recorded ranks named different documents,
    // so a pairwise difference would measure the chunk-shape change, not runtime drift.
    // Every score still has to be a similarity in [0, 1].
    for row in ours {
        let score = row["score"].as_f64().expect("score");
        assert!(
            (0.0..=1.0).contains(&score),
            "a similarity left the unit interval: {score}"
        );
    }
}

/// Upstream 0.24.1: an un-typed search uses `hybrid` when a semantic runtime is
/// attached. The payload must be the same one an explicit `search_type="hybrid"`
/// returns.
#[test]
fn an_untyped_search_defaults_to_hybrid_with_a_runtime() {
    let dir = Scratch::new("default-hybrid");
    let vault = dir.join("vault");
    copy_dir_with_mtimes(&repo_root().join("tests/fixtures/vault"), &vault);
    let index = dir.join("memory.db");
    let fixture = repo_root().join("tests/golden/vector/embeddings-0.24.json");
    let reindex = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["reindex", "--vault"])
        .arg(&vault)
        .args(["--index"])
        .arg(&index)
        .args(["--project", "oracle", "--embeddings", "--embedding-fixture"])
        .arg(&fixture)
        .output()
        .expect("reindex");
    assert!(reindex.status.success(), "reindex failed");

    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "search_notes",
                          "arguments": {"query": "local index", "output_format": "json"}}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "search_notes",
                          "arguments": {"query": "local index", "search_type": "hybrid",
                                        "output_format": "json"}}}),
    ];
    let SessionOutput { frames, .. } = Session::new(&vault, &index)
        .with_args(["--embedding-fixture", &fixture.to_string_lossy()])
        .run(&requests);

    let default_payload: Value =
        serde_json::from_str(&text_payload(frame_of(&frames, 2))).expect("payload");
    let hybrid_payload: Value =
        serde_json::from_str(&text_payload(frame_of(&frames, 3))).expect("payload");
    assert_eq!(default_payload, hybrid_payload);
}
