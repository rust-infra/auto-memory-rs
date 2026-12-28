//! The reference's `.bmignore` / `.gitignore` handling used by cloud upload and
//! the rclone / WebDAV transfers.
//!
//! Mirrors `basic_memory.ignore_utils`: the global `.bmignore` lives in the data
//! directory (`$AUTO_MEMORY_CONFIG_DIR` or the directory holding `config.json`),
//! defaults are the reference `DEFAULT_IGNORE_PATTERNS`, and matching is the
//! reference's fnmatch-style rule set (root-relative `/patterns`, directory
//! `pattern/`, any-part glob, and full-path glob).

use std::path::{Path, PathBuf};

use crate::cloud::auth::data_dir;

/// The reference `DEFAULT_IGNORE_PATTERNS`.
pub const DEFAULT_IGNORE_PATTERNS: &[&str] = &[
    ".*",
    "*.db",
    "*.db-shm",
    "*.db-wal",
    "config.json",
    ".git",
    ".svn",
    "__pycache__",
    "*.pyc",
    "*.pyo",
    "*.pyd",
    ".pytest_cache",
    ".coverage",
    "*.egg-info",
    ".tox",
    ".mypy_cache",
    ".ruff_cache",
    ".venv",
    "venv",
    "env",
    ".env",
    "node_modules",
    "build",
    "dist",
    ".cache",
    ".idea",
    ".vscode",
    ".DS_Store",
    "Thumbs.db",
    "desktop.ini",
    ".obsidian",
    "*.tmp",
    "*.swp",
    "*.swo",
    "*~",
];

const DEFAULT_BMIGNORE_CONTENT: &str = "\
# Basic Memory Ignore Patterns
# This file is used by 'auto-memory cloud upload', 'auto-memory cloud push'/'pull', the deprecated
# 'auto-memory cloud bisync', and file indexing
# Patterns use standard gitignore-style syntax

# Hidden files (files starting with dot)
.*

# Basic Memory internal files (includes test databases)
*.db
*.db-shm
*.db-wal
config.json

# Version control
.git
.svn

# Python
__pycache__
*.pyc
*.pyo
*.pyd
.pytest_cache
.coverage
*.egg-info
.tox
.mypy_cache
.ruff_cache

# Virtual environments
.venv
venv
env
.env

# Node.js
node_modules

# Build artifacts
build
dist
.cache

# IDE
.idea
.vscode

# OS files
.DS_Store
Thumbs.db
desktop.ini

# Obsidian
.obsidian

# Temporary files
*.tmp
*.swp
*.swo
*~
";

/// Where the user-global `.bmignore` lives.
pub fn get_bmignore_path() -> PathBuf {
    data_dir().join(".bmignore")
}

/// Create the default `.bmignore` when it does not exist.
pub fn create_default_bmignore() {
    let path = get_bmignore_path();
    if path.exists() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, DEFAULT_BMIGNORE_CONTENT);
}

/// Parse one gitignore-style line, or `None` to skip it.
///
/// Blank lines and comments (leading `#`) are skipped. A leading backslash
/// escapes a pattern starting with `#`; escaped hashes, spaces and backslashes
/// are decoded together, and unescaped trailing spaces are dropped.
pub fn parse_ignore_pattern_line(raw_line: &str) -> Option<String> {
    let line = raw_line.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    // Mirror the reference regex `\\([\\ #])| +$` without a regex crate:
    // an escaped hash/space/backslash is decoded as one literal character, and
    // a run of spaces is dropped only when it reaches the end of the line.
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' && index + 1 < chars.len() && matches!(chars[index + 1], '\\' | ' ' | '#') {
            out.push(chars[index + 1]);
            index += 2;
            continue;
        }
        if ch == ' ' {
            let mut end = index;
            while end < chars.len() && chars[end] == ' ' {
                end += 1;
            }
            if end == chars.len() {
                break;
            }
            out.extend(&chars[index..end]);
            index = end;
            continue;
        }
        out.push(ch);
        index += 1;
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Load patterns from the global `.bmignore`, creating defaults on first use.
pub fn load_bmignore_patterns() -> Vec<String> {
    let path = get_bmignore_path();
    if !path.exists() {
        create_default_bmignore();
    }
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|pattern| (*pattern).to_owned())
            .collect();
    };
    let mut patterns: Vec<String> = contents
        .lines()
        .filter_map(parse_ignore_pattern_line)
        .collect();
    if patterns.is_empty() {
        patterns = DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|pattern| (*pattern).to_owned())
            .collect();
    }
    patterns
}

/// Load ignore patterns: global `.bmignore`, then optionally `<base>/.gitignore`.
pub fn load_gitignore_patterns(base_path: &Path, use_gitignore: bool) -> Vec<String> {
    let mut patterns = load_bmignore_patterns();
    if use_gitignore {
        let gitignore = base_path.join(".gitignore");
        if let Ok(contents) = std::fs::read_to_string(gitignore) {
            for line in contents.lines() {
                if let Some(pattern) = parse_ignore_pattern_line(line)
                    && !patterns.contains(&pattern)
                {
                    patterns.push(pattern);
                }
            }
        }
    }
    patterns
}

/// Match one path component or string with fnmatch semantics (`*`, `?`, `[...]`).
pub fn fnmatch(pattern: &str, value: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let value: Vec<char> = value.chars().collect();
    fnmatch_at(&pattern, &value, 0, 0)
}

fn fnmatch_at(pattern: &[char], value: &[char], mut p: usize, mut v: usize) -> bool {
    while p < pattern.len() {
        match pattern[p] {
            '*' => {
                while p + 1 < pattern.len() && pattern[p + 1] == '*' {
                    p += 1;
                }
                if p + 1 == pattern.len() {
                    return true;
                }
                for start in v..=value.len() {
                    if fnmatch_at(pattern, value, p + 1, start) {
                        return true;
                    }
                }
                return false;
            }
            '?' => {
                if v >= value.len() {
                    return false;
                }
                p += 1;
                v += 1;
            }
            '[' => {
                let Some(end) = pattern[p + 1..].iter().position(|c| *c == ']') else {
                    return false;
                };
                let set = &pattern[p + 1..p + 1 + end];
                let negated = set.first() == Some(&'!') || set.first() == Some(&'^');
                let set = if negated { &set[1..] } else { set };
                let Some(candidate) = value.get(v) else {
                    return false;
                };
                if set.contains(candidate) == negated {
                    return false;
                }
                p += end + 2;
                v += 1;
            }
            literal => {
                if value.get(v) != Some(&literal) {
                    return false;
                }
                p += 1;
                v += 1;
            }
        }
    }
    v == value.len()
}

/// Whether `file_path` (under `base_path`) matches one of `ignore_patterns`.
///
/// Mirrors `basic_memory.ignore_utils.should_ignore_path` exactly.
pub fn should_ignore_path(file_path: &Path, base_path: &Path, ignore_patterns: &[String]) -> bool {
    let Ok(relative) = file_path.strip_prefix(base_path) else {
        return false;
    };
    let relative_posix = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    let parts: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();

    for pattern in ignore_patterns {
        if let Some(root_pattern) = pattern.strip_prefix('/') {
            if let Some(dir_name) = root_pattern.strip_suffix('/') {
                if parts.first().is_some_and(|first| first == dir_name) {
                    return true;
                }
            } else if fnmatch(root_pattern, &relative_posix) {
                return true;
            }
            continue;
        }
        if let Some(dir_name) = pattern.strip_suffix('/') {
            if parts.iter().any(|part| part == dir_name) {
                return true;
            }
            continue;
        }
        if parts.iter().any(|part| part == pattern) {
            return true;
        }
        if parts.iter().any(|part| fnmatch(pattern, part)) {
            return true;
        }
        if fnmatch(pattern, &relative_posix) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_lines_parse_like_the_reference() {
        assert_eq!(
            parse_ignore_pattern_line("node_modules"),
            Some("node_modules".to_owned())
        );
        assert_eq!(parse_ignore_pattern_line("# comment"), None);
        assert_eq!(parse_ignore_pattern_line(""), None);
        assert_eq!(parse_ignore_pattern_line("\\#*#"), Some("#*#".to_owned()));
        assert_eq!(
            parse_ignore_pattern_line("trailing   "),
            Some("trailing".to_owned())
        );
        assert_eq!(
            parse_ignore_pattern_line("escaped\\ "),
            Some("escaped ".to_owned())
        );
        assert_eq!(parse_ignore_pattern_line("a  b"), Some("a  b".to_owned()));
    }

    #[test]
    fn ignore_matching_follows_root_directory_and_glob_rules() {
        let base = Path::new("/vault");
        let patterns: Vec<String> = ["drafts/", "/top.md", "*.bak", "secret"]
            .iter()
            .map(|pattern| (*pattern).to_owned())
            .collect();
        assert!(should_ignore_path(
            Path::new("/vault/a/drafts/x.md"),
            base,
            &patterns
        ));
        assert!(should_ignore_path(
            Path::new("/vault/top.md"),
            base,
            &patterns
        ));
        assert!(!should_ignore_path(
            Path::new("/vault/sub/top.md"),
            base,
            &patterns
        ));
        assert!(should_ignore_path(
            Path::new("/vault/notes/a.bak"),
            base,
            &patterns
        ));
        assert!(should_ignore_path(
            Path::new("/vault/notes/secret/a.md"),
            base,
            &patterns
        ));
        assert!(!should_ignore_path(
            Path::new("/vault/notes/keep.md"),
            base,
            &patterns
        ));
    }

    #[test]
    fn fnmatch_handles_star_question_and_classes() {
        assert!(fnmatch("*.md", "note.md"));
        assert!(!fnmatch("*.md", "note.txt"));
        assert!(fnmatch("note?.md", "note1.md"));
        assert!(fnmatch("[ab].md", "a.md"));
        assert!(fnmatch("[!a].md", "b.md"));
        assert!(!fnmatch("[!a].md", "a.md"));
    }
}
