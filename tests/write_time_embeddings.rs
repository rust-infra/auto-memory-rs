//! Write-path embeddings: an accepted note is embedded immediately when a
//! semantic runtime is attached (reference materialization behavior).

use std::process::Command;

use serde_json::json;

mod common;
use common::{Scratch, Session, copy_dir_with_mtimes, frame_of, repo_root};

#[tokio::test(flavor = "multi_thread")]
async fn a_written_note_is_embedded_when_a_runtime_is_attached() {
    let dir = Scratch::new("write-embed");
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
               "params": {"name": "write_note",
                          "arguments": {"title": "Fresh Note",
                                        "content": "# Fresh Note\n\nA brand new note.",
                                        "output_format": "json"}}}),
    ];
    let output = Session::new(&vault, &index)
        .with_args(["--embedding-fixture", &fixture.to_string_lossy()])
        .run(&requests);
    let frame = frame_of(&output.frames, 2);
    assert!(frame.get("error").is_none(), "{frame}");

    let store = auto_memory::storage::Store::open(&index)
        .await
        .expect("store");
    let project = store
        .project_by_permalink("oracle")
        .await
        .expect("project")
        .expect("registered");
    let entity = store
        .entity_by_file_path(project.id, "Fresh Note.md")
        .await
        .expect("entity")
        .expect("written");
    let vectors = store
        .entity_vector_embeddings(project.id, entity.id, auto_memory::search::REFERENCE_MODEL)
        .await
        .expect("vectors");
    assert!(
        !vectors.is_empty(),
        "the written note must have vectors without a manual reindex"
    );
}
