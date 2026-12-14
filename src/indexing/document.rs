//! Shared document loading for full rebuilds, incremental indexing, and reconcile.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::domain::Frontmatter;
use crate::domain::document::{DocumentTimestamps, ParsedDocument};
use crate::domain::permalink::generate_permalink;
use crate::domain::timeframe;
use crate::error::Result;
use crate::markdown::parse_document;
use crate::storage::checksum_bytes;
use crate::storage::store::media_type_for;

/// How generated permalinks are built for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermalinkPolicy {
    /// Project permalink used as the prefix for generated permalinks.
    pub project_permalink: String,
    /// Whether generated permalinks are prefixed with the project slug.
    pub include_project: bool,
}

impl PermalinkPolicy {
    /// Reference default: generated permalinks include the project slug.
    pub fn new(project_permalink: impl Into<String>) -> Self {
        Self {
            project_permalink: project_permalink.into(),
            include_project: true,
        }
    }

    /// Build the canonical permalink for one document.
    pub fn for_document(&self, document: &ParsedDocument, relative_path: &str) -> String {
        if let Some(explicit) = &document.frontmatter.permalink {
            return explicit.as_str().to_owned();
        }
        let generated = generate_permalink(relative_path);
        if self.include_project && !self.project_permalink.is_empty() {
            format!("{}/{generated}", self.project_permalink)
        } else {
            generated
        }
    }
}

/// A parsed document ready to be written to the index.
#[derive(Debug, Clone)]
pub struct IndexedDocument {
    /// Project-relative, slash-separated path.
    pub relative_path: String,
    /// Canonical permalink (project-prefixed unless explicit in frontmatter).
    pub permalink: String,
    /// SHA-256 checksum of the raw file bytes.
    pub checksum: String,
    /// Timestamps written to the `entity` row and its search rows.
    pub timestamps: DocumentTimestamps,
    /// Parsed document.
    pub document: ParsedDocument,
}

/// Result of loading one file from disk.
#[derive(Debug, Clone)]
pub enum LoadOutcome {
    /// The file parsed and is ready to index.
    ///
    /// Boxed because `IndexedDocument` is much larger than the other variants.
    Loaded(Box<IndexedDocument>),
    /// The file exists but its frontmatter is malformed (reference indexer skips it).
    MalformedFrontmatter,
    /// The file does not exist or could not be read.
    Missing,
}

/// Read and parse one markdown file relative to `root`.
pub fn load_indexed_document(
    root: &Path,
    relative_path: &str,
    policy: &PermalinkPolicy,
) -> Result<LoadOutcome> {
    let absolute = root.join(relative_path);
    let Ok(bytes) = fs::read(&absolute) else {
        return Ok(LoadOutcome::Missing);
    };
    let file_times = file_times(&absolute);
    if !is_markdown_path(&absolute) {
        return Ok(LoadOutcome::Loaded(Box::new(indexed_file_entity(
            relative_path,
            &bytes,
            file_times.0,
            file_times.1,
        ))));
    }
    let Ok(content) = String::from_utf8(bytes.clone()) else {
        // A Markdown file with an undecodable body cannot be parsed, but it is still a
        // real file: the reference demotes the poison row to a `note_type: file` entity
        // instead of dropping it from the project.
        return Ok(LoadOutcome::Loaded(Box::new(indexed_file_entity(
            relative_path,
            &bytes,
            file_times.0,
            file_times.1,
        ))));
    };
    let document = parse_document(relative_path, &content)?;
    // Upstream 0.24.0 (#1451): a leading `---` block that is not a YAML mapping (a
    // letterhead between horizontal rules) is indexed as plain markdown. The parser
    // already treats such a block as body; the indexer used to drop the file entirely,
    // which made a vault of letterheads look empty while readiness reported idle.
    //
    // The guard that stands: the file is never rewritten. `frontmatter_error` still
    // records the condition, and the write path refuses to add a permalink to it.
    let permalink = if document.frontmatter_error {
        // No generated permalink: writing one would mean editing the malformed block,
        // which the guard refuses. An empty permalink is how the store records "none".
        String::new()
    } else {
        policy.for_document(&document, relative_path)
    };
    let timestamps = DocumentTimestamps::for_document(&document, file_times.0, file_times.1);
    Ok(LoadOutcome::Loaded(Box::new(IndexedDocument {
        relative_path: relative_path.to_owned(),
        permalink,
        checksum: checksum_bytes(&bytes),
        timestamps,
        document,
    })))
}

/// Build the entity projection for a non-Markdown file.
///
/// The reference stores `note_type="file"`, the filename as the title, no permalink,
/// and `{content_type, format}` metadata; no observations or relations are parsed.
fn indexed_file_entity(
    relative_path: &str,
    bytes: &[u8],
    file_created: timeframe::Instant,
    file_updated: timeframe::Instant,
) -> IndexedDocument {
    let title = relative_path
        .rsplit('/')
        .next()
        .unwrap_or(relative_path)
        .to_owned();
    let (content_type, format) = media_type_for(relative_path);
    let mut metadata = Map::new();
    metadata.insert(
        "content_type".to_owned(),
        Value::String(content_type.clone()),
    );
    if !format.is_empty() {
        metadata.insert("format".to_owned(), Value::String(format));
    }
    let document = ParsedDocument {
        file_path: relative_path.to_owned(),
        had_frontmatter: false,
        frontmatter_error: false,
        frontmatter: Frontmatter {
            title,
            note_type: "file".to_owned(),
            permalink: None,
            tags: Vec::new(),
            metadata,
        },
        created: None,
        modified: None,
        content: String::new(),
        observations: Vec::new(),
        relations: Vec::new(),
    };
    let timestamps = DocumentTimestamps::for_document(&document, file_created, file_updated);
    IndexedDocument {
        relative_path: relative_path.to_owned(),
        permalink: String::new(),
        checksum: checksum_bytes(bytes),
        timestamps,
        document,
    }
}

/// The timestamps a note gets when its frontmatter omits them.
///
/// Measured against the reference (0.23.2, fresh vault, file written 09:11:50.939,
/// index run 09:11:53.4): `entity.updated_at` is the file `st_mtime`, while
/// `entity.created_at` is the **row insert time** — not `st_ctime`. So the fallback for
/// `created` is "now", and only `modified` comes from the file.
fn file_times(path: &Path) -> (timeframe::Instant, timeframe::Instant) {
    let Ok(metadata) = fs::metadata(path) else {
        let now = timeframe::now_local();
        return (now, now);
    };
    (
        timeframe::now_local(),
        metadata_to_instant(metadata.modified()),
    )
}

fn metadata_to_instant(time: std::io::Result<SystemTime>) -> timeframe::Instant {
    let Ok(time) = time else {
        return timeframe::now_local();
    };
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        // `datetime.fromtimestamp` keeps microseconds, and the directory listing's
        // `updated_*` order depends on that precision.
        Ok(duration) => {
            timeframe::from_unix_seconds_micros(duration.as_secs() as i64, duration.subsec_micros())
        }
        Err(error) => {
            // Pre-epoch timestamps cannot be represented as unsigned durations.
            let duration = error.duration();
            timeframe::from_unix_seconds_micros(
                -(duration.as_secs() as i64),
                duration.subsec_micros(),
            )
        }
    }
}

/// Every indexable file in `root`, honouring the vault's ignore rules.
///
/// Upstream 0.24.0 (#1254): `bm prune` compares this set against the index to find entries
/// the current `.bmignore` or `.gitignore` now excludes. Indexing does not do that on its
/// own, because an upgrade that changed the ignore defaults would otherwise drop notes.
/// The set includes non-Markdown files because they are indexed as file entities.
pub fn indexable_files_honouring_ignore(root: &Path) -> Vec<(String, PathBuf)> {
    let rules = crate::indexing::watcher::IgnoreRules::load(root, &[]);
    indexable_files(root)
        .into_iter()
        .filter(|(relative, _)| !rules.should_ignore(relative))
        .collect()
}

/// Whether a path is parsed as Markdown rather than indexed as a file entity.
#[must_use]
pub fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(extension.to_ascii_lowercase().as_str(), "md" | "markdown")
        })
}

/// Whether a file name is an editor's scratch copy rather than a note.
///
/// Upstream 0.24.0 (#1537) names Emacs autosave files (`#note.md#`) specifically; the same
/// rule covers its lock files (`.#note.md`) and Vim's swap files, because indexing an
/// editor's scratch state makes a vault look like it has notes it does not have.
pub(crate) fn is_editor_scratch(file_name: &str) -> bool {
    (file_name.starts_with('#') && file_name.ends_with('#'))
        || file_name.starts_with(".#")
        || (file_name.starts_with('.') && file_name.ends_with(".swp"))
}

/// Every regular file in `root` as `(project-relative path, absolute path)`.
///
/// This is the raw walk, without the ignore rules. It skips dot-*directories* and
/// editor scratch files, but keeps every other file: H1 indexes non-Markdown files as
/// entities instead of making them disappear from the project.
fn walk_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut files: Vec<(String, PathBuf)> = WalkDir::new(root)
        // The reference walk uses `Path::is_dir`, so it descends into symlinked
        // directories; `walkdir` only does that with `follow_links` (and it breaks
        // link cycles instead of recursing forever).
        .follow_links(true)
        .into_iter()
        .filter_entry(|entry| {
            // Dot-*directories* are skipped (`./.obsidian`), dot-*files* are not.
            entry.depth() == 0
                || !(entry.file_type().is_dir()
                    && entry.file_name().to_string_lossy().starts_with('.'))
        })
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry.file_type().is_file()
                // Upstream 0.24.0 (#1537): an Emacs autosave file is `#note.md#`, which has
                // no `md` extension once the trailing hash is considered — but Emacs also
                // writes `.#note.md`, which does. Both are editor scratch state, not notes.
                && !is_editor_scratch(&entry.file_name().to_string_lossy())
        })
        .map(|entry| {
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            (relative, path.to_path_buf())
        })
        .collect();
    files.sort();
    files
}

/// Every file eligible for indexing in `root`, Markdown or not.
#[must_use]
pub fn indexable_files(root: &Path) -> Vec<(String, PathBuf)> {
    walk_files(root)
}

/// Every Markdown file in `root`.
///
/// This is the Markdown-only view used by content readers and bundle export. The index
/// itself uses [`indexable_files`].
#[must_use]
pub fn markdown_files(root: &Path) -> Vec<(String, PathBuf)> {
    walk_files(root)
        .into_iter()
        .filter(|(relative, _)| is_markdown_path(Path::new(relative)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// The reference walk skips dot-*directories*, keeps dot-*files*, indexes only
    /// `.md`, descends into symlinked directories, and returns sorted relative paths.
    #[test]
    fn markdown_files_skips_dot_directories_and_follows_links() {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = std::env::temp_dir().join(format!("auto-memory-rs-markdown-files-{nanos}"));
        let write = |relative: &str| {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
            fs::write(&path, "body").expect("write");
        };
        write("notes/a.md");
        write("notes/b.markdown");
        write("notes/b.txt");
        write("notes/nested/deep.md");
        write(".hidden/skipped.md");
        write(".dot.md");
        write("target/linked.md");
        symlink(root.join("target"), root.join("link")).expect("symlink");

        let files: Vec<String> = markdown_files(&root)
            .into_iter()
            .map(|(relative, _)| relative)
            .collect();
        assert_eq!(
            files,
            [
                ".dot.md",
                "link/linked.md",
                "notes/a.md",
                "notes/b.markdown",
                "notes/nested/deep.md",
                "target/linked.md"
            ]
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn non_markdown_files_load_as_file_entities() {
        let root = tempfile::tempdir().expect("temp dir");
        let path = root.path().join("docs/report.pdf");
        fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        fs::write(&path, b"%PDF-1.4\nbinary").expect("pdf");

        let indexed = match load_indexed_document(
            root.path(),
            "docs/report.pdf",
            &PermalinkPolicy::new("oracle"),
        )
        .expect("load")
        {
            LoadOutcome::Loaded(indexed) => indexed,
            other => panic!("expected a file entity, got {other:?}"),
        };
        assert_eq!(indexed.permalink, "");
        assert_eq!(indexed.document.frontmatter.note_type, "file");
        assert_eq!(indexed.document.frontmatter.title, "report.pdf");
        assert!(indexed.document.content.is_empty());
        assert_eq!(
            indexed
                .document
                .frontmatter
                .metadata
                .get("content_type")
                .and_then(Value::as_str),
            Some("application/pdf")
        );
        assert_eq!(
            indexed
                .document
                .frontmatter
                .metadata
                .get("format")
                .and_then(Value::as_str),
            Some("pdf")
        );
        assert_eq!(indexed.checksum, checksum_bytes(b"%PDF-1.4\nbinary"));
    }

    #[test]
    fn indexable_files_include_non_markdown_and_skip_editor_scratch() {
        let root = tempfile::tempdir().expect("temp dir");
        for relative in [
            "notes/a.md",
            "notes/b.txt",
            "docs/report.pdf",
            "img/pic.png",
            ".hidden/skip.md",
            "notes/.#scratch.md",
        ] {
            let path = root.path().join(relative);
            fs::create_dir_all(path.parent().expect("parent")).expect("parent");
            fs::write(&path, "body").expect("write");
        }
        let files: Vec<String> = indexable_files(root.path())
            .into_iter()
            .map(|(relative, _)| relative)
            .collect();
        assert_eq!(
            files,
            [
                "docs/report.pdf",
                "img/pic.png",
                "notes/a.md",
                "notes/b.txt"
            ]
        );
    }

    #[test]
    fn undecodable_markdown_demotes_to_a_file_entity() {
        let root = tempfile::tempdir().expect("temp dir");
        fs::write(root.path().join("bad.md"), b"\xff\xfe\x00").expect("write");
        let indexed =
            match load_indexed_document(root.path(), "bad.md", &PermalinkPolicy::new("oracle"))
                .expect("load")
            {
                LoadOutcome::Loaded(indexed) => indexed,
                other => panic!("expected a file entity, got {other:?}"),
            };
        assert_eq!(indexed.document.frontmatter.note_type, "file");
        assert_eq!(indexed.permalink, "");
        assert_eq!(
            indexed
                .document
                .frontmatter
                .metadata
                .get("content_type")
                .and_then(Value::as_str),
            Some("text/markdown")
        );
    }
}
