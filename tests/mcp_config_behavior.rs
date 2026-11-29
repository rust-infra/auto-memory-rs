//! User config keys that change the MCP surface and note writes.

mod common;

use std::fs;

use common::{Scratch, Session, frame_of};
use serde_json::{Value, json};

fn config(home: &std::path::Path, settings: Value) {
    let directory = home.join(".config/auto-memory");
    fs::create_dir_all(&directory).expect("config dir");
    fs::write(
        directory.join("config.json"),
        serde_json::to_string_pretty(&settings).expect("json"),
    )
    .expect("config");
}

#[test]
fn posix_visibility_overwrite_default_and_kebab_filenames_follow_config() {
    let dir = Scratch::new("config-behavior");
    let vault = dir.join("vault");
    fs::create_dir_all(&vault).expect("vault");
    let index = dir.join("memory.db");
    let home = dir.join("home");
    fs::create_dir_all(&home).expect("home");
    config(
        &home,
        json!({
            "enable_posix_tools": false,
            "write_note_overwrite_default": true,
            "kebab_filenames": true,
            "format_on_save": true,
            "formatter_command": "printf 'formatted\\n' >> {file}",
        }),
    );

    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2024-11-05", "capabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "cat", "arguments": {"path": "anything.md"}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
               "params": {"name": "write_note",
                          "arguments": {"title": "Fresh Note", "content": "# One\n"}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call",
               "params": {"name": "write_note",
                          "arguments": {"title": "Fresh Note", "content": "# Two\n"}}}),
    ];
    let output = Session::new(&vault, &index).with_home(&home).run(&requests);

    let tools = frame_of(&output.frames, 2)["result"]["tools"]
        .as_array()
        .expect("tools");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for hidden in ["cat", "grep", "ls", "find", "tail", "man"] {
        assert!(
            !names.contains(&hidden),
            "{hidden} must be hidden: {names:?}"
        );
    }
    let refused = frame_of(&output.frames, 3);
    assert!(
        refused.get("error").is_some(),
        "a hidden POSIX tool must be refused: {refused}"
    );

    assert!(
        vault.join("fresh-note.md").is_file(),
        "kebab_filenames must shape the generated path"
    );
    let written = fs::read_to_string(vault.join("fresh-note.md")).expect("note");
    assert!(
        written.contains("# Two"),
        "write_note_overwrite_default must allow the second write: {written}"
    );
    assert!(
        written.contains("formatted"),
        "format_on_save must run the configured formatter: {written}"
    );
}
