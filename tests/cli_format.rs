//! `auto-memory format` — external formatter wiring and file selection.

mod common;

use std::path::PathBuf;
use std::process::{Command, Output};

use common::Scratch;

fn setup(tag: &str) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(tag);
    let vault = scratch.join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    std::fs::write(vault.join("a.md"), "# A\n").expect("md");
    std::fs::write(vault.join("data.json"), "{}\n").expect("json");
    std::fs::write(vault.join("board.canvas"), "{}\n").expect("canvas");
    std::fs::write(vault.join("note.txt"), "untouched\n").expect("txt");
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
        "project add: {}",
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

fn write_formatter_config(scratch: &Scratch, formatter: &str) {
    let path = scratch.join("home/.config/auto-memory/config.json");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("config dir");
    std::fs::write(
        &path,
        serde_json::json!({ "formatter_command": formatter }).to_string(),
    )
    .expect("config");
}

fn run(scratch: &Scratch, index: &PathBuf, args: &[&str]) -> Output {
    command(scratch)
        .args(args)
        .arg("--index")
        .arg(index)
        .arg("--project")
        .arg("oracle")
        .output()
        .expect("format")
}

#[test]
fn format_runs_the_configured_formatter_for_markdown_json_and_canvas() {
    let (scratch, index) = setup("cli-format");
    write_formatter_config(&scratch, "printf '\\nformatted\\n' >> {file}");
    let output = run(&scratch, &index, &["format"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("Formatted: 3 file(s)"), "{stdout}");
    for file in ["a.md", "data.json", "board.canvas"] {
        let text = std::fs::read_to_string(scratch.join("vault").join(file)).expect(file);
        assert!(text.contains("formatted"), "{file}: {text}");
    }
    assert_eq!(
        std::fs::read_to_string(scratch.join("vault/note.txt")).expect("txt"),
        "untouched\n"
    );
}

#[test]
fn format_dry_run_lists_files_without_running_the_formatter() {
    let (scratch, index) = setup("cli-format-dry");
    write_formatter_config(&scratch, "printf '\\nformatted\\n' >> {file}");
    let output = run(&scratch, &index, &["format", "--dry-run"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("would format:"), "{stdout}");
    assert!(stdout.contains("a.md"), "{stdout}");
    let text = std::fs::read_to_string(scratch.join("vault/a.md")).expect("md");
    assert!(!text.contains("formatted"), "{text}");
}

#[test]
fn format_requires_a_formatter_command() {
    let (scratch, index) = setup("cli-format-missing");
    let output = run(&scratch, &index, &["format"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("No formatter configured"), "{stderr}");
}
