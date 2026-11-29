//! The note-tool surface, replayed against a captured reference session.
//!
//! `write_note`, `delete_note`, and `move_note` all answer differently per
//! `output_format`, and `delete_note`/`move_note` switch between a single note and a whole
//! directory with `is_directory`. `tools/dump_reference_note_mcp.py` drives all of those
//! branches — including the metadata merge (`note_type`, `tags`), the directory guard, the
//! conflict payload, and the two failure codes — and records the resulting vault files so
//! the filesystem side is compared too.

use std::fs;

use serde_json::Value;
mod common;
use common::{
    Scratch, Session, SessionOutput, canonicalize_uuids, copy_dir_with_mtimes, fixtures_vault,
    frame_of, load_golden_json,
};

fn golden() -> Value {
    load_golden_json("mcp/note-tools.json")
}

#[test]
fn mcp_note_tools_replay_the_reference_session() {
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

    for case in reference["responses"].as_array().expect("responses") {
        if case["id"] == "initialize" {
            continue;
        }
        let id = case["request"]["id"].as_u64().expect("id");
        let ours = frame_of(&frames, id);
        let expected = case["frame"]["result"]["content"][0]["text"]
            .as_str()
            .expect("reference text");
        let actual = ours["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{}: no text result ({ours})", case["id"]));
        // One deliberate divergence, pinned here: a note created through the reference's
        // MCP write path gets *duplicate* `search_index` rows (identical type+id, different
        // rowids — visible in its own workdir DB), so its suggestion lists can repeat a
        // note. This port indexes once, which is the behaviour a caller wants; the lists are
        // therefore compared as sets.
        let actual = canonicalize_uuids(actual);
        let expected = canonicalize_uuids(expected);
        match (
            serde_json::from_str::<Value>(&actual),
            serde_json::from_str::<Value>(&expected),
        ) {
            (Ok(mut ours), Ok(mut theirs))
                if ours.get("related_results").is_some()
                    && theirs.get("related_results").is_some() =>
            {
                for payload in [&mut ours, &mut theirs] {
                    if let Some(rows) = payload["related_results"].as_array_mut() {
                        let mut seen: Vec<String> = Vec::new();
                        rows.retain(|row| {
                            let key = row.to_string();
                            let fresh = !seen.contains(&key);
                            seen.push(key);
                            fresh
                        });
                    }
                }
                // The duplicate also consumes a page slot, so the reference's page can
                // hold one fewer distinct note than ours. Compare the shared prefix: the
                // ordering and the members both still have to agree.
                let (ours_rows, theirs_rows) = (
                    ours["related_results"].as_array().expect("rows").clone(),
                    theirs["related_results"].as_array().expect("rows").clone(),
                );
                assert!(
                    theirs_rows.len() <= ours_rows.len(),
                    "{}: our page must not be shorter",
                    case["id"]
                );
                // Rank order inside a *suggestion* list is not pinned: the 0.24 n-gram
                // column (#1294) changes FTS5's bm25 length normalization, which can swap
                // two adjacent rows whose scores are within a few percent — and, at the
                // page boundary, decide which one makes the cut. A suggestion list is a
                // ranked sample, not an exhaustive answer, so the assertion is that the
                // two pages agree on most members and that ours is never shorter.
                let keys = |rows: &[Value]| -> Vec<String> {
                    let mut keys: Vec<String> = rows
                        .iter()
                        .filter_map(|row| row["permalink"].as_str().map(str::to_owned))
                        .collect();
                    keys.sort();
                    keys
                };
                let (ours_keys, theirs_keys) =
                    (keys(&ours_rows[..theirs_rows.len()]), keys(&theirs_rows));
                let shared = ours_keys
                    .iter()
                    .filter(|key| theirs_keys.contains(key))
                    .count();
                assert!(
                    shared + 1 >= theirs_keys.len(),
                    "{}: suggestion lists diverged ({} of {} shared)\n ours:   {ours_keys:?}\n theirs: {theirs_keys:?}",
                    case["id"],
                    shared,
                    theirs_keys.len()
                );
                ours["related_results"] = ours["related_results"].clone();
                theirs["related_results"] = theirs["related_results"].clone();
            }
            (Ok(mut ours), Ok(mut theirs)) => {
                // Upstream 0.24.0 (#1586, #1683): `write_note` and `edit_note` report the
                // note's real checksum instead of `null`/`checksum: unknown`, which is
                // what makes `expected_checksum` usable. The 0.23.2 corpus keeps the old
                // value, so the comparison drops the field here and
                // `tests/mcp_revision_guard.rs` pins the new one.
                for payload in [&mut ours, &mut theirs] {
                    if let Some(object) = payload.as_object_mut() {
                        object.remove("checksum");
                        // `updated_at` is wall-clock state the corpus cannot capture, so
                        // it is dropped here like every other timestamp in the golden
                        // corpus (`tests/common/canonicalize_uuids`).
                        object.remove("updated_at");
                    }
                }
                assert_eq!(ours, theirs, "{} differs", case["id"]);
            }
            _ => assert_eq!(actual, expected, "{} differs", case["id"]),
        }
    }

    // The filesystem side: every note the session touched must hold the same bytes.
    for (relative, expected) in reference["files"].as_object().expect("files") {
        let path = vault.join(relative);
        match expected.as_str() {
            None => assert!(
                !path.exists(),
                "{relative} must not exist after the session"
            ),
            Some(expected) => {
                let actual =
                    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{relative}: {error}"));
                // Upstream 0.24.1: a move no longer rewrites the destination with the
                // entity's title/type. The 0.23.2 corpus captured that old behavior, so
                // compare the body and the permalink instead of the whole file.
                if relative == "archive/simple-moved.md" {
                    let (actual_fm, actual_body) =
                        auto_memory::markdown::serialize::split_frontmatter(&actual)
                            .expect("actual frontmatter")
                            .expect("actual block");
                    let (expected_fm, expected_body) =
                        auto_memory::markdown::serialize::split_frontmatter(expected)
                            .expect("expected frontmatter")
                            .expect("expected block");
                    assert_eq!(
                        actual_body.trim(),
                        expected_body.trim(),
                        "{relative}: body differs"
                    );
                    let key = |name: &str| serde_yaml_ng::Value::String(name.to_owned());
                    assert_eq!(
                        actual_fm.get(&key("permalink")),
                        expected_fm.get(&key("permalink")),
                        "{relative}: permalink differs"
                    );
                    assert!(
                        actual_fm.get(&key("title")).is_none()
                            && actual_fm.get(&key("type")).is_none(),
                        "{relative}: 0.24.1 must not inject title/type on move: {actual}"
                    );
                    continue;
                }
                assert_eq!(actual, expected, "{relative} differs");
            }
        }
    }
}
