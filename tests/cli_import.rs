//! `auto-memory import chatgpt|claude|memory-json` — the conversation and
//! memory-log importers. Each writes markdown through `NoteService`, so the
//! imported notes are also indexed.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::Scratch;

fn setup(tag: &str) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(tag);
    let vault = scratch.join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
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

fn run(scratch: &Scratch, index: &Path, args: &[&str]) -> Output {
    command(scratch)
        .args(args)
        .arg("--index")
        .arg(index)
        .arg("--project")
        .arg("oracle")
        .output()
        .expect("import")
}

fn only_markdown(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(Result::ok)
        .map(|entry| entry.into_path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    files.sort();
    files
}

#[test]
fn chatgpt_import_writes_and_indexes_a_conversation() {
    let (scratch, index) = setup("cli-import-chatgpt");
    let source = scratch.join("chatgpt.json");
    std::fs::write(
        &source,
        r##"[{
            "title": "Test Chat",
            "create_time": 1700000000,
            "update_time": 1700000100,
            "mapping": {
                "root": {
                    "id": "msg-1",
                    "parent": null,
                    "children": [],
                    "message": {
                        "id": "msg-1",
                        "author": {"role": "user"},
                        "create_time": 1700000000,
                        "content": {"content_type": "text", "parts": ["Hello world"]},
                        "metadata": {}
                    }
                }
            }
        }]"##,
    )
    .expect("write export");

    let output = run(
        &scratch,
        &index,
        &[
            "import",
            "chatgpt",
            source.to_str().expect("utf8"),
            "--folder",
            "conversations",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "import failed: {stderr}");
    assert!(stdout.contains("Imported 1 conversations"), "{stdout}");
    assert!(stdout.contains("Containing 1 messages"), "{stdout}");

    let files = only_markdown(&scratch.join("vault/conversations"));
    assert_eq!(files.len(), 1, "{files:?}");
    let note = std::fs::read_to_string(&files[0]).expect("note");
    assert!(note.contains("type: conversation"), "{note}");
    assert!(note.contains("title: Test Chat"), "{note}");
    assert!(note.contains("### User ("), "{note}");
    assert!(note.contains("Hello world"), "{note}");
}

#[test]
fn claude_import_formats_messages_and_timestamps() {
    let (scratch, index) = setup("cli-import-claude");
    let source = scratch.join("claude.json");
    std::fs::write(
        &source,
        r#"[{
            "name": "Claude Chat",
            "uuid": "u1",
            "created_at": "2024-01-01T00:00:00Z",
            "updated_at": "2024-01-01T00:01:00Z",
            "chat_messages": [
                {"sender": "human", "created_at": "2024-01-01T00:00:00Z", "text": "Hi"},
                {"sender": "assistant", "created_at": "2024-01-01T00:00:10Z", "text": "Hello"}
            ]
        }]"#,
    )
    .expect("write export");

    let output = run(
        &scratch,
        &index,
        &[
            "import",
            "claude",
            "conversations",
            source.to_str().expect("utf8"),
            "--folder",
            "conversations",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "import failed: {stderr}");
    assert!(stdout.contains("Imported 1 conversations"), "{stdout}");
    assert!(stdout.contains("Containing 2 messages"), "{stdout}");

    let files = only_markdown(&scratch.join("vault/conversations"));
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(
        files[0].file_name().and_then(|name| name.to_str()),
        Some("20240101-Claude_Chat.md")
    );
    let note = std::fs::read_to_string(&files[0]).expect("note");
    assert!(note.contains("created: '2024-01-01T00:00:00Z'"), "{note}");
    assert!(note.contains("### Human (2024-01-01 00:00:00)"), "{note}");
    assert!(
        note.contains("### Assistant (2024-01-01 00:00:10)"),
        "{note}"
    );
    assert!(note.contains("Hello"), "{note}");
}

#[test]
fn memory_json_import_writes_entities_observations_and_relations() {
    let (scratch, index) = setup("cli-import-memory-json");
    let source = scratch.join("memory.json");
    std::fs::write(
        &source,
        [
            r#"{"type":"entity","name":"Alice","entityType":"person","observations":["Knows Rust","Likes tea"]}"#,
            r#"{"type":"entity","name":"Bob","entityType":"person","observations":[]}"#,
            r#"{"type":"entity","entityType":"person"}"#,
            r#"{"type":"relation","from":"Alice","to":"Bob","relationType":"knows"}"#,
        ]
        .join("\n"),
    )
    .expect("write memory.json");

    let output = run(
        &scratch,
        &index,
        &[
            "import",
            "memory-json",
            source.to_str().expect("utf8"),
            "--destination-folder",
            "people",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "import failed: {stderr}");
    assert!(stdout.contains("Created 2 entities"), "{stdout}");
    assert!(stdout.contains("Added 1 relations"), "{stdout}");
    assert!(stdout.contains("Skipped 1 entities"), "{stdout}");

    let alice = scratch.join("vault/people/person/Alice.md");
    assert!(alice.is_file(), "missing {}", alice.display());
    let note = std::fs::read_to_string(&alice).expect("note");
    assert!(note.contains("type: person"), "{note}");
    assert!(note.contains("- [Note] Knows Rust"), "{note}");
    assert!(note.contains("- [Note] Likes tea"), "{note}");
    assert!(note.contains("- knows [[Bob]]"), "{note}");
    assert!(scratch.join("vault/people/person/Bob.md").is_file());
}

#[test]
fn claude_projects_import_writes_docs_and_prompt_template() {
    let (scratch, index) = setup("cli-import-claude-projects");
    let source = scratch.join("projects.json");
    std::fs::write(
        &source,
        r##"[{
            "name": "Test Project",
            "uuid": "p1",
            "created_at": "2024-01-01T00:00:00Z",
            "updated_at": "2024-01-02T00:00:00Z",
            "prompt_template": "Be helpful",
            "docs": [{
                "uuid": "d1",
                "filename": "Design Doc.md",
                "content": "# Design\n\nBody text",
                "created_at": "2024-01-01T01:00:00Z"
            }]
        }]"##,
    )
    .expect("write projects.json");

    let output = run(
        &scratch,
        &index,
        &[
            "import",
            "claude",
            "projects",
            source.to_str().expect("utf8"),
            "--base-folder",
            "projects",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "import failed: {stderr}");
    assert!(stdout.contains("Imported 1 project documents"), "{stdout}");
    assert!(stdout.contains("Imported 1 prompt templates"), "{stdout}");

    let prompt = scratch.join("vault/projects/Test_Project/prompt-template.md");
    let doc = scratch.join("vault/projects/Test_Project/docs/Design_Doc_md.md");
    assert!(prompt.is_file(), "missing {}", prompt.display());
    assert!(doc.is_file(), "missing {}", doc.display());
    let prompt = std::fs::read_to_string(&prompt).expect("prompt");
    assert!(prompt.contains("type: prompt_template"), "{prompt}");
    assert!(
        prompt.contains("title: 'Prompt Template: Test Project'"),
        "{prompt}"
    );
    assert!(prompt.contains("project_uuid: p1"), "{prompt}");
    assert!(prompt.contains("Be helpful"), "{prompt}");
    let doc = std::fs::read_to_string(&doc).expect("doc");
    assert!(doc.contains("type: project_doc"), "{doc}");
    assert!(doc.contains("title: Design Doc.md"), "{doc}");
    assert!(doc.contains("doc_uuid: d1"), "{doc}");
    assert!(doc.contains("Body text"), "{doc}");
}

#[test]
fn import_reports_a_missing_file() {
    let (scratch, index) = setup("cli-import-missing");
    let output = run(
        &scratch,
        &index,
        &["import", "chatgpt", "/definitely/missing.json"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("File not found"), "{stderr}");
}
