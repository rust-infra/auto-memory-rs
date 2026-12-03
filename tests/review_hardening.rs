//! Regressions from the review: non-note paths, case-only edits, CRLF locks and the
//! checksum returned by a formatted write.

mod common;

use std::fs;

use common::{Scratch, Session, copy_dir, fixtures_vault, frame_of};
use serde_json::{Value, json};

fn payload(frame: &Value) -> &Value {
    &frame["result"]["structuredContent"]["result"]
}

fn session_requests(vault: &std::path::Path, dir: &Scratch, calls: Vec<Value>) -> Vec<Value> {
    let mut requests = vec![json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2024-11-05", "capabilities": {}}
    })];
    requests.extend(calls.into_iter().enumerate().map(|(index, arguments)| {
        json!({"jsonrpc": "2.0", "id": index + 2, "method": "tools/call",
               "params": {"name": arguments["name"], "arguments": arguments["arguments"]}})
    }));
    let _ = (vault, dir);
    requests
}

#[test]
fn note_tools_refuse_non_markdown_vault_files() {
    let dir = Scratch::new("review-dotfile");
    let vault = dir.join("vault");
    copy_dir(&fixtures_vault(), &vault);
    fs::write(vault.join(".env"), "SECRET=do-not-leak\n").expect("dotenv");
    let requests = session_requests(
        &vault,
        &dir,
        vec![
            json!({"name": "read_note", "arguments": {"identifier": ".env"}}),
            json!({"name": "edit_note",
                   "arguments": {"identifier": ".env", "operation": "append",
                                 "content": "\nINJECTED"}}),
            json!({"name": "read_content", "arguments": {"path": ".env"}}),
        ],
    );
    let output = Session::new(&vault, dir.join("memory.db")).run(&requests);

    let read = common::text_payload(frame_of(&output.frames, 2));
    assert!(
        !read.contains("SECRET"),
        "read_note leaked a dotfile: {read}"
    );
    let edit = frame_of(&output.frames, 3);
    assert!(
        edit.get("error").is_some() || edit["result"]["isError"] == json!(true),
        "edit_note must refuse a dotfile: {edit}"
    );
    assert_eq!(
        fs::read_to_string(vault.join(".env")).expect("dotenv"),
        "SECRET=do-not-leak\n",
        "the dotfile must be untouched"
    );
    // read_content is the one tool that may read an attachment by exact path.
    let content = &frame_of(&output.frames, 4)["result"]["structuredContent"];
    assert!(
        content["text"]
            .as_str()
            .unwrap_or_default()
            .contains("SECRET"),
        "read_content must still open an attachment: {content} frame={:?}",
        frame_of(&output.frames, 4)
    );
}

#[test]
fn a_case_only_edit_preserves_the_original_body() {
    let dir = Scratch::new("review-case-edit");
    let vault = dir.join("vault");
    fs::create_dir_all(vault.join("notes")).expect("notes");
    fs::write(
        vault.join("notes/My Note.md"),
        "---\ntitle: My Note\ntype: note\npermalink: custom/path\n---\n\n# Original\n",
    )
    .expect("note");
    let requests = session_requests(
        &vault,
        &dir,
        vec![json!({"name": "edit_note",
                    "arguments": {"identifier": "Notes/My Note.md",
                                  "operation": "append", "content": "\nEXTRA",
                                  "output_format": "json"}})],
    );
    let output = Session::new(&vault, dir.join("memory.db")).run(&requests);
    let frame = frame_of(&output.frames, 2);
    assert!(frame.get("error").is_none(), "{frame}");
    assert_ne!(frame["result"]["isError"], json!(true), "{frame}");
    let written = fs::read_to_string(vault.join("notes/My Note.md")).expect("note");
    assert!(
        written.contains("# Original"),
        "body was destroyed: {written}"
    );
    assert!(written.contains("EXTRA"), "{written}");
    assert!(
        fs::read_dir(&vault)
            .expect("vault")
            .flatten()
            .all(|entry| entry.file_name() != "Notes"),
        "no duplicate path"
    );
    let _ = payload(frame);
}

#[test]
fn a_crlf_frontmatter_lock_is_honored() {
    let dir = Scratch::new("review-crlf-lock");
    let vault = dir.join("vault");
    fs::create_dir_all(&vault).expect("vault");
    let sealed = "---\r\ntitle: Sealed\r\ntype: note\r\nlocked: true\r\n---\r\n\r\n# Sealed\r\n";
    fs::write(vault.join("sealed.md"), sealed).expect("note");
    let requests = session_requests(
        &vault,
        &dir,
        vec![
            json!({"name": "edit_note",
                   "arguments": {"identifier": "sealed", "operation": "append",
                                 "content": "\n- [fact] nope"}}),
            json!({"name": "delete_note", "arguments": {"identifier": "sealed"}}),
        ],
    );
    let output = Session::new(&vault, dir.join("memory.db")).run(&requests);
    for id in [2, 3] {
        let frame = frame_of(&output.frames, id);
        assert_eq!(
            frame["result"]["isError"],
            json!(true),
            "a CRLF locked note must refuse: {frame}"
        );
    }
    assert_eq!(
        fs::read_to_string(vault.join("sealed.md")).expect("note"),
        sealed,
        "the locked note must be untouched"
    );
}

#[test]
fn a_formatted_write_returns_the_formatted_checksum() {
    let dir = Scratch::new("review-format-checksum");
    let vault = dir.join("vault");
    copy_dir(&fixtures_vault(), &vault);
    let home = dir.join("home");
    fs::create_dir_all(home.join(".config/auto-memory")).expect("config dir");
    fs::write(
        home.join(".config/auto-memory/config.json"),
        json!({
            "format_on_save": true,
            "formatter_command": "printf 'formatted\\n' >> {file}",
        })
        .to_string(),
    )
    .expect("config");
    let requests = session_requests(
        &vault,
        &dir,
        vec![json!({"name": "write_note",
                    "arguments": {"title": "Formatted", "content": "# Formatted\n",
                                  "output_format": "json"}})],
    );
    let output = Session::new(&vault, dir.join("memory.db"))
        .with_home(&home)
        .run(&requests);
    let frame = frame_of(&output.frames, 2);
    assert!(frame.get("error").is_none(), "{frame}");
    let checksum = payload(frame)["checksum"]
        .as_str()
        .expect("checksum")
        .to_owned();
    let bytes = fs::read(vault.join("Formatted.md")).expect("note");
    assert!(String::from_utf8_lossy(&bytes).contains("formatted"));
    assert_eq!(
        checksum,
        auto_memory::storage::checksum_bytes(&bytes),
        "the returned revision must describe the formatted file"
    );
}
