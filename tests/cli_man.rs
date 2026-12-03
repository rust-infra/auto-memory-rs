//! `auto-memory man install` — generated man pages.

use std::process::Command;

#[test]
fn man_install_writes_the_main_and_tool_pages() {
    let dir = tempfile::tempdir().expect("dir");
    let man = dir.path().join("man");
    let output = Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["man", "install", "--dir"])
        .arg(&man)
        .env("HOME", dir.path())
        .output()
        .expect("man install");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("installed"), "{stdout}");
    let main = man.join("man1/auto-memory.1");
    let tool = man.join("man3/auto-memory-search-notes.3");
    assert!(main.is_file(), "missing {}", main.display());
    assert!(tool.is_file(), "missing {}", tool.display());
    let main = std::fs::read_to_string(main).expect("main");
    let tool = std::fs::read_to_string(tool).expect("tool");
    assert!(main.contains(".TH AUTO-MEMORY 1"), "{main}");
    assert!(tool.contains(".SH NAME"), "{tool}");
    assert!(tool.contains("search-notes"), "{tool}");
}
