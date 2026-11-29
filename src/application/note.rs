//! Note mutation: read, write, edit, move, and delete markdown notes.
//!
//! Mirrors the reference note-write flow: the file is the source of truth, so every
//! operation rewrites it atomically (frontmatter merged, body preserved) and then
//! refreshes the derived index for that path. `write_note` refuses to clobber an
//! existing file unless the caller asks for an overwrite; `move_note` renames the file
//! and keeps the entity (and, with the reference default
//! `update_permalinks_on_move=false`, its permalink).

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_yaml_ng::{Mapping, Value};

use crate::domain::permalink::generate_permalink;
use crate::error::{Error, Result};
use crate::graph::resolve_entity_path;
use crate::indexing::service::{IndexOptions, IndexService};
use crate::markdown::edit::{
    EditOperation, EditOptions, apply_edit_operation, merge_metadata_into_markdown,
};
use crate::markdown::parse_document;
use crate::markdown::path_links::climbs_out_of_project;
use crate::markdown::serialize::{dump_yaml, write_atomic};
use crate::storage::Store;

/// One note as returned by [`NoteService::read_note`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteDocument {
    /// Project-relative path.
    pub file_path: String,
    /// Resolved permalink.
    pub permalink: Option<String>,
    /// Note title.
    pub title: String,
    /// Note type.
    #[serde(rename = "type")]
    pub note_type: String,
    /// Body without frontmatter.
    pub content: String,
    /// Observation count.
    pub observation_count: usize,
    /// Relation count.
    pub relation_count: usize,
    /// SHA-256 of the file's raw bytes — the revision an `expected_checksum` compares.
    ///
    /// Upstream 0.24.0 (#1552, #1642) exposes this as `checksum` on every JSON read and
    /// write so a caller can overwrite or edit *only the revision it read*. It is the
    /// same hash the index stores in `entity.checksum`, so a value read here compares
    /// directly against what the indexer recorded.
    pub checksum: String,
    /// The file's last-modified time as a storage timestamp, when it has one.
    pub updated_at: Option<String>,
}

/// Ordered frontmatter metadata supplied to note mutations.
#[derive(Debug, Clone, Default)]
pub struct NoteMetadata {
    entries: Vec<(String, Value)>,
}

impl NoteMetadata {
    /// Wrap ordered frontmatter entries.
    pub fn from_pairs(entries: Vec<(String, Value)>) -> Self {
        Self { entries }
    }

    /// Stamp `created_by` and `updated_by` when the runtime supplies an author.
    ///
    /// Upstream 0.24.0 (#1608): the keys are server-stamped, so whatever a writer submits
    /// for them is overwritten. `created_by` is set once and carried forward — a note
    /// written before this change never gains one — while `updated_by` follows the latest
    /// write. A local runtime supplies no author, so both keys stay untouched.
    #[must_use]
    pub fn with_author(mut self, author: Option<&str>, existing: Option<&Mapping>) -> Self {
        let Some(author) = author else {
            return self;
        };
        self.entries
            .retain(|(key, _)| key != "created_by" && key != "updated_by");
        // The first author wins: a later write must not rewrite who created the note.
        let created_by = existing
            .and_then(|frontmatter| frontmatter.get(Value::String("created_by".to_owned())))
            .and_then(|value| value.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| author.to_owned());
        self.entries
            .push(("created_by".to_owned(), Value::String(created_by)));
        self.entries
            .push(("updated_by".to_owned(), Value::String(author.to_owned())));
        self
    }

    /// Append explicit tags after the base metadata.
    ///
    /// Entries retain insertion order, so an explicit `tags` value wins over the same
    /// key supplied through general metadata.
    pub fn with_tags(mut self, tags: &[String]) -> Self {
        if !tags.is_empty() {
            self.entries.push((
                "tags".to_owned(),
                Value::Sequence(tags.iter().cloned().map(Value::String).collect()),
            ));
        }
        self
    }

    /// Borrow the entries in insertion order.
    pub fn as_pairs(&self) -> &[(String, Value)] {
        &self.entries
    }
}

/// Advisory exclusive lock over one vault's note mutations.
///
/// `expected_checksum` is read-check-write, so two concurrent guarded writers could both
/// pass the check without a lock. The guard is held across the read, the atomic write
/// and the reindex, which makes the compare-and-swap atomic between processes.
struct VaultWriteLock {
    #[cfg(unix)]
    file: std::fs::File,
}

#[cfg(unix)]
impl Drop for VaultWriteLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        // SAFETY: the descriptor is still owned by `self.file`.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(not(unix))]
impl Drop for VaultWriteLock {
    fn drop(&mut self) {}
}

#[cfg(unix)]
fn lock_vault(root: &Path) -> Result<VaultWriteLock> {
    use std::os::fd::AsRawFd;

    let directory = root.join(".auto-memory");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join("note-write.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    // SAFETY: `file` owns a valid descriptor for the duration of the call.
    let acquired = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if acquired != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(VaultWriteLock { file })
}

/// Non-Unix hosts keep the previous behavior; the supported runtime is Linux.
#[cfg(not(unix))]
fn lock_vault(_root: &Path) -> Result<VaultWriteLock> {
    Ok(VaultWriteLock {})
}

/// Note mutation service bound to one project and vault.
pub struct NoteService<'a> {
    store: &'a mut Store,
    project_id: i64,
    root: PathBuf,
    options: IndexOptions,
}

impl<'a> NoteService<'a> {
    /// Create a service for one project.
    pub fn new(
        store: &'a mut Store,
        project_id: i64,
        root: impl Into<PathBuf>,
        options: IndexOptions,
    ) -> Self {
        Self {
            store,
            project_id,
            root: root.into(),
            options,
        }
    }

    /// Vault root this service writes into.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Read one note by permalink or project-relative path.
    pub async fn read_note(&self, identifier: &str) -> Result<NoteDocument> {
        let file_path = self.resolve(identifier).await?;
        self.read_path(&file_path).await
    }

    /// Create a note, or overwrite it when `overwrite` is set.
    ///
    /// The file is written as `---\n<frontmatter>---\n\n<body>` with
    /// `title`/`type`/`permalink` plus the caller metadata, then indexed. `content`
    /// defaults to `# <title>` for an empty body, matching the reference writer.
    pub async fn write_note(
        &mut self,
        relative_path: &str,
        content: &str,
        metadata: &NoteMetadata,
        overwrite: bool,
    ) -> Result<NoteDocument> {
        self.write_note_with_type(relative_path, content, metadata, None, overwrite)
            .await
    }

    /// Create a note with an explicit default type.
    ///
    /// `note_type` is the caller's `note_type` argument: it supplies the frontmatter
    /// `type` when the content does not carry one, while content frontmatter stays
    /// authoritative — the same precedence the reference applies on its create path.
    pub async fn write_note_with_type(
        &mut self,
        relative_path: &str,
        content: &str,
        metadata: &NoteMetadata,
        note_type: Option<&str>,
        overwrite: bool,
    ) -> Result<NoteDocument> {
        self.write_note_guarded(relative_path, content, metadata, note_type, overwrite, None)
            .await
    }

    /// Write a note, optionally only while it is still `expected_checksum`.
    ///
    /// Upstream 0.24.0 (#1642): `expected_checksum` with `overwrite` replaces the note
    /// only while it is still that revision; otherwise nothing is written and the
    /// caller gets [`Error::RevisionConflict`] carrying the current checksum. A
    /// checksum for a path no note owns is also a conflict, so a note deleted since it
    /// was read is not recreated.
    pub async fn write_note_guarded(
        &mut self,
        relative_path: &str,
        content: &str,
        metadata: &NoteMetadata,
        note_type: Option<&str>,
        overwrite: bool,
        expected_checksum: Option<&str>,
    ) -> Result<NoteDocument> {
        let mut relative_path = normalize_path(relative_path)?;
        // A guarded write is read-check-write; serialize guarded writers over the
        // vault so two processes cannot both pass the check.
        let _write_lock = if expected_checksum.is_some() {
            Some(lock_vault(&self.root)?)
        } else {
            None
        };
        // Reference conflict detection compares paths case-insensitively: writing
        // `Sealed.md` when `sealed.md` exists targets that note (and its lock,
        // overwrite protection and permalink) instead of creating a look-alike.
        if let Some(existing) = self
            .store
            .entity_by_file_path_ignoring_case(self.project_id, &relative_path)
            .await?
            && existing.file_path != relative_path
        {
            relative_path = existing.file_path;
        }
        let absolute = self.root.join(&relative_path);
        if let Some(expected) = expected_checksum {
            // Read the current revision before deciding anything: the guard is about the
            // file as it is now, not as the index remembers it.
            let current = std::fs::read(&absolute)
                .ok()
                .map(|bytes| crate::storage::checksum_bytes(&bytes));
            match current {
                Some(current) if current == expected => {}
                Some(current) => {
                    return Err(Error::RevisionConflict {
                        expected: expected.to_owned(),
                        current,
                    });
                }
                None => {
                    // Nothing owns the path. Reporting a conflict (rather than creating)
                    // is what keeps a note deleted since it was read from reappearing.
                    return Err(Error::RevisionConflict {
                        expected: expected.to_owned(),
                        current: String::new(),
                    });
                }
            }
        }
        if absolute.exists() && !overwrite {
            return Err(Error::InvalidArgument {
                message: format!("File already exists: {relative_path}"),
            });
        }
        // Upstream 0.24.0 (#993): `locked: true` makes a note read-only to the API. The
        // check reads the file, not the index, so a stale index cannot defeat the lock.
        if absolute.exists()
            && let Ok(existing) = std::fs::read_to_string(&absolute)
            && crate::markdown::frontmatter::text_is_locked(&existing)
        {
            return Err(Error::Locked {
                path: relative_path.clone(),
            });
        }
        if let Some(parent) = absolute.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let document = parse_document(&relative_path, content)?;
        let title = document.frontmatter.title.clone();
        let note_type = note_type
            .map(str::to_owned)
            .unwrap_or_else(|| document.frontmatter.note_type.clone());
        // Upstream 0.24.0: an existing note keeps the permalink it already holds unless
        // the content declares one; a moved note must not regain its old path's
        // permalink on a later overwrite. A new desired permalink that another note
        // already owns is suffixed `-1`, `-2`, … (reference `_resolve_schema_permalink`).
        let desired_permalink = match &document.frontmatter.permalink {
            Some(explicit) => explicit.as_str().to_owned(),
            None => match self
                .store
                .entity_by_file_path(self.project_id, &relative_path)
                .await?
                .and_then(|entity| entity.permalink)
            {
                Some(existing) => existing,
                None => self
                    .options
                    .permalink
                    .for_document(&document, &relative_path),
            },
        };
        let permalink = self
            .resolve_permalink(&desired_permalink, &relative_path)
            .await?;

        for (key, _) in metadata.as_pairs() {
            if matches!(key.as_str(), "title" | "type" | "permalink") {
                return Err(Error::InvalidArgument {
                    message: format!("metadata cannot set {key}; it is derived from the note"),
                });
            }
        }
        // Upstream 0.24.0: a partial write merges the frontmatter already on disk;
        // only a full-document PUT replaces it. The merge order is existing file →
        // content frontmatter → explicit metadata, with title/type/permalink derived
        // last so the index and file agree.
        let mut frontmatter = Mapping::new();
        if absolute.exists()
            && let Ok(existing) = std::fs::read_to_string(&absolute)
            && let Ok(parsed) = crate::markdown::frontmatter::parse(
                &existing,
                Path::new(&relative_path)
                    .file_stem()
                    .map_or("", |stem| stem.to_str().unwrap_or("")),
            )
            && parsed.had_frontmatter
            && !parsed.frontmatter_error
        {
            for (key, value) in &parsed.frontmatter.metadata {
                frontmatter.insert(Value::String(key.clone()), serde_yaml_ng::to_value(value)?);
            }
        }
        frontmatter.insert(
            Value::String("title".to_owned()),
            Value::String(title.clone()),
        );
        frontmatter.insert(Value::String("type".to_owned()), Value::String(note_type));
        frontmatter.insert(
            Value::String("permalink".to_owned()),
            Value::String(permalink),
        );
        for (key, value) in &document.frontmatter.metadata {
            if matches!(key.as_str(), "title" | "type" | "permalink") {
                continue;
            }
            frontmatter.insert(Value::String(key.clone()), serde_yaml_ng::to_value(value)?);
        }
        let mut text = String::new();
        for (key, value) in metadata.as_pairs() {
            frontmatter.insert(Value::String(key.clone()), value.clone());
        }
        // The reference's create path writes a plain body verbatim, but content that
        // arrived with its own frontmatter is parsed: the block is folded into the written
        // frontmatter and the body is what followed it (trimmed). The difference is
        // observable in the trailing newline.
        let content_had_frontmatter = crate::markdown::serialize::split_frontmatter(content)
            .ok()
            .flatten()
            .is_some();
        let body = if content_had_frontmatter {
            document.content.trim()
        } else {
            content
        };
        let body = if body.is_empty() {
            format!("# {title}")
        } else {
            body.to_owned()
        };
        text.push_str(&crate::markdown::serialize::render(&frontmatter, &body));

        write_atomic(&absolute, &text)?;
        self.format_saved(&absolute);
        self.reindex(&relative_path).await?;
        self.read_path(&relative_path).await
    }

    /// Return `desired`, or the first `desired-N` no other note owns.
    ///
    /// Reference `_resolve_schema_permalink`; a note writing its own permalink is not a
    /// collision, which is what keeps same-path overwrites stable.
    async fn resolve_permalink(&self, desired: &str, file_path: &str) -> Result<String> {
        self.store
            .resolve_permalink(self.project_id, desired, file_path)
            .await
    }

    /// Apply one edit operation to an existing note.
    ///
    /// `metadata` is merged into the frontmatter (`title`/`type`/`permalink` are
    /// derived and rejected); the body edit follows the reference semantics.
    pub async fn edit_note(
        &mut self,
        identifier: &str,
        operation: EditOperation,
        content: &str,
        options: &EditOptions,
        metadata: &NoteMetadata,
    ) -> Result<NoteDocument> {
        self.edit_note_with_status(identifier, operation, content, options, metadata)
            .await
            .map(|(document, _)| document)
    }

    /// Edit a note, creating it when the identifier names one that does not exist yet.
    ///
    /// The reference's `edit_note` is upsert-shaped: a missing note is created at the path
    /// the identifier names (title from the filename), the operation is applied to the
    /// empty document, and the result reports `file_created`.
    pub async fn edit_note_with_status(
        &mut self,
        identifier: &str,
        operation: EditOperation,
        content: &str,
        options: &EditOptions,
        metadata: &NoteMetadata,
    ) -> Result<(NoteDocument, bool)> {
        self.edit_note_guarded(identifier, operation, content, options, metadata, None)
            .await
    }

    /// Edit a note, optionally only while it is still `expected_checksum`.
    ///
    /// Upstream 0.24.0 (#1552): a guarded `append` or `prepend` on a missing note is a
    /// conflict, not an auto-create. A refusal comes only from a write that rolled
    /// back, so a refused append is never in the note.
    pub async fn edit_note_guarded(
        &mut self,
        identifier: &str,
        operation: EditOperation,
        content: &str,
        options: &EditOptions,
        metadata: &NoteMetadata,
        expected_checksum: Option<&str>,
    ) -> Result<(NoteDocument, bool)> {
        // Hold the vault lock across resolve, read, check and write.
        let _write_lock = if expected_checksum.is_some() {
            Some(lock_vault(&self.root)?)
        } else {
            None
        };
        let existing = self.resolve(identifier).await;
        let relative_path = match existing {
            Ok(relative_path) => relative_path,
            Err(error) => {
                if !matches!(error, Error::InvalidArgument { .. }) {
                    return Err(error);
                }
                let candidate = create_path_for(identifier)?;
                // Reference path conflict detection is case-insensitive. A case-only
                // spelling must edit the existing note, not auto-create a second path and
                // then overwrite the original body through the write path's remap.
                if let Some(row) = self
                    .store
                    .entity_by_file_path_ignoring_case(self.project_id, &candidate)
                    .await?
                {
                    row.file_path
                } else {
                    // A guarded edit of a note that does not exist is a conflict, not an
                    // auto-create: the caller read a revision that is now gone.
                    if let Some(expected) = expected_checksum {
                        return Err(Error::RevisionConflict {
                            expected: expected.to_owned(),
                            current: String::new(),
                        });
                    }
                    let edited = apply_edit_operation("", operation, content, options)?;
                    let document = self
                        .write_note_with_type(&candidate, &edited, metadata, None, true)
                        .await?;
                    return Ok((document, true));
                }
            }
        };
        let absolute = self.root.join(&relative_path);
        let current = std::fs::read_to_string(&absolute)?;
        if crate::markdown::frontmatter::text_is_locked(&current) {
            return Err(Error::Locked {
                path: relative_path.clone(),
            });
        }
        if let Some(expected) = expected_checksum {
            let actual = crate::storage::checksum_bytes(current.as_bytes());
            if actual != expected {
                return Err(Error::RevisionConflict {
                    expected: expected.to_owned(),
                    current: actual,
                });
            }
        }
        let edited = apply_edit_operation(&current, operation, content, options)?;
        let merged = merge_metadata_into_markdown(&edited, metadata.as_pairs())?;
        write_atomic(&absolute, &merged)?;
        self.format_saved(&absolute);
        self.reindex(&relative_path).await?;
        Ok((self.read_path(&relative_path).await?, false))
    }

    /// Move one note to a new project-relative path.
    pub async fn move_note(&mut self, from: &str, to: &str) -> Result<NoteDocument> {
        let from = self.resolve(from).await?;
        let to = normalize_path(to)?;
        let source = self.root.join(&from);
        if let Ok(existing) = std::fs::read_to_string(&source)
            && crate::markdown::frontmatter::text_is_locked(&existing)
        {
            return Err(Error::Locked { path: from.clone() });
        }
        let target = self.root.join(&to);
        if target.exists() {
            return Err(Error::InvalidArgument {
                message: format!("File already exists: {to}"),
            });
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&source, &target)?;
        self.format_saved(&target);

        let index_options = self.options.clone();
        let mut service = IndexService::new(self.store, self.project_id, &self.root, index_options);
        service.move_file(&from, &to).await?;
        let mut document = self.read_path(&to).await?;
        // Upstream 0.24.1: a move preserves the entity's title/type even when the
        // destination file declares none; the stored identity is the authoritative one.
        if let Some(entity) = self.store.entity_by_file_path(self.project_id, &to).await? {
            document.title = entity.title;
            document.note_type = entity.note_type;
        }
        Ok(document)
    }

    /// Delete one note and drop it from the index.
    pub async fn delete_note(&mut self, identifier: &str) -> Result<String> {
        let relative_path = self.resolve(identifier).await?;
        let absolute = self.root.join(&relative_path);
        if let Ok(existing) = std::fs::read_to_string(&absolute)
            && crate::markdown::frontmatter::text_is_locked(&existing)
        {
            return Err(Error::Locked {
                path: relative_path.clone(),
            });
        }
        if absolute.exists() {
            std::fs::remove_file(&absolute)?;
        }
        self.store
            .remove_document(self.project_id, &relative_path)
            .await?;
        Ok(relative_path)
    }

    /// Resolve a permalink or relative note path into a project-relative path.
    ///
    /// Note operations only accept markdown files: a caller must not be able to read or
    /// rewrite `.git/config`, `.env`, or another non-note file through `read_note`,
    /// `edit_note`, `move_note` or `delete_note`. `read_content` uses [`Self::resolve_any`]
    /// when it genuinely wants an attachment.
    pub async fn resolve(&self, identifier: &str) -> Result<String> {
        let path = self.resolve_any(identifier).await?;
        if !path.to_ascii_lowercase().ends_with(".md") {
            return Err(Error::InvalidArgument {
                message: format!("note not found: {identifier}"),
            });
        }
        Ok(path)
    }

    /// Resolve any project file (notes and attachments) by exact path or permalink.
    ///
    /// The exact-file fast path is what lets `read_content` open a non-Markdown
    /// attachment; the note-level API narrows it with [`Self::resolve`].
    pub async fn resolve_any(&self, identifier: &str) -> Result<String> {
        let trimmed = identifier
            .trim()
            .trim_start_matches("memory://")
            .trim_matches('/');
        if trimmed.is_empty() {
            return Err(Error::InvalidArgument {
                message: "identifier must not be empty".to_owned(),
            });
        }
        // A path-shaped identifier is only usable while it stays inside the vault: a
        // `..` segment would otherwise let a caller read, edit, or move files outside
        // the project root. Anything else falls through to the index, whose paths were
        // produced by walking the vault.
        let normalized = trimmed.replace('\\', "/");
        // Upstream 0.24.0 (#1629): an identifier with a non-Markdown extension matches its
        // exact file path *before* the extension-less permalink candidates. Without this,
        // `notes/foo.txt` fell through to the index and resolved to the same-stem
        // `notes/foo.md` — the caller asked for one file and got another.
        if is_safe_relative_path(&normalized) && self.root.join(&normalized).is_file() {
            return Ok(normalized);
        }
        if let Some(entity) = resolve_entity_path(self.store, self.project_id, trimmed).await? {
            return Ok(entity.file_path);
        }
        let generated = generate_permalink(trimmed);
        if let Some(entity) = resolve_entity_path(self.store, self.project_id, &generated).await? {
            return Ok(entity.file_path);
        }
        Err(Error::InvalidArgument {
            message: format!("note not found: {identifier}"),
        })
    }

    async fn read_path(&self, relative_path: &str) -> Result<NoteDocument> {
        let absolute = self.root.join(relative_path);
        let text = std::fs::read_to_string(&absolute).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Error::InvalidArgument {
                    message: format!("note not found: {relative_path}"),
                }
            } else {
                Error::Io(error)
            }
        })?;
        let document = parse_document(relative_path, &text)?;
        let entity = self
            .store
            .entity_by_file_path(self.project_id, relative_path)
            .await?;
        let permalink = entity.as_ref().and_then(|entity| entity.permalink.clone());
        // The index's own timestamp is the reference's `updated_at`; a file that has
        // never been indexed still reports a checksum, which is what a guarded write
        // needs to detect a concurrent edit.
        let updated_at = self
            .store
            .entity_updated_at_by_path(self.project_id, relative_path)
            .await?;
        Ok(NoteDocument {
            file_path: relative_path.to_owned(),
            permalink,
            title: document.frontmatter.title.clone(),
            note_type: document.frontmatter.note_type.clone(),
            content: document.content.clone(),
            observation_count: document.observations.len(),
            relation_count: document
                .relations
                .iter()
                .filter(|relation| !climbs_out_of_project(&relation.target, &document.file_path))
                .count(),
            checksum: crate::storage::checksum_bytes(text.as_bytes()),
            updated_at,
        })
    }

    /// Reference `format_on_save`, run before the write is reindexed so the index and the
    /// returned checksum describe the file the caller will actually see.
    fn format_saved(&self, absolute: &Path) {
        if let Err(error) = crate::application::format::format_file(
            absolute,
            self.options.format_on_save,
            self.options.formatter_command.as_deref(),
            &self.options.formatters,
        ) {
            tracing::warn!(%error, path = %absolute.display(), "format_on_save failed");
        }
    }

    async fn reindex(&mut self, relative_path: &str) -> Result<()> {
        let options = self.options.clone();
        let mut service = IndexService::new(self.store, self.project_id, &self.root, options);
        service.force_index_file(relative_path).await?;
        self.store.resolve_relations(self.project_id).await?;
        Ok(())
    }
}

/// Normalize a caller path into the project-relative form.
fn normalize_path(path: &str) -> Result<String> {
    let normalized = path
        .trim()
        .trim_start_matches("memory://")
        .trim_matches('/')
        .replace('\\', "/");
    if normalized.is_empty() {
        return Err(Error::InvalidArgument {
            message: "path must not be empty".to_owned(),
        });
    }
    if !is_safe_relative_path(&normalized) {
        return Err(Error::InvalidArgument {
            message: format!("invalid path: {path}"),
        });
    }
    Ok(normalized)
}

/// The project-relative path an `edit_note` identifier names when the note is absent.
///
/// The reference creates the note the identifier points at: `memory://` is stripped, a
/// missing `.md` is appended, and the title comes from the filename on the create path.
fn create_path_for(identifier: &str) -> Result<String> {
    let trimmed = identifier
        .trim()
        .trim_start_matches("memory://")
        .trim_matches('/');
    if trimmed.is_empty() {
        return Err(Error::InvalidArgument {
            message: "identifier must not be empty".to_owned(),
        });
    }
    let path = if trimmed.to_ascii_lowercase().ends_with(".md") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.md")
    };
    // Auto-create must not invent notes inside dot-directories (`.git/config` →
    // `.git/config.md`) or from dotfile identifiers.
    if path.split('/').any(|segment| segment.starts_with('.')) {
        return Err(Error::InvalidArgument {
            message: format!("invalid note path: {identifier}"),
        });
    }
    normalize_path(&path)
}

/// Whether a project-relative path can only ever name something inside the vault.
///
/// Rejects absolute paths and any `.`/`..`/empty segment, so a caller cannot walk out
/// of the project root by spelling a path it controls.
pub fn is_safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
}

/// Render the frontmatter block for a note (helper for callers building files).
pub fn frontmatter_block(mapping: &Mapping) -> String {
    format!("---\n{}---\n", dump_yaml(mapping))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::storage::Store;

    async fn test_service<'a>(store: &'a mut Store, vault: &Path) -> NoteService<'a> {
        let project_id = store
            .upsert_project("oracle", "oracle", &vault.to_string_lossy())
            .await
            .expect("project");
        NoteService::new(
            store,
            project_id,
            vault,
            crate::indexing::service::IndexOptions::new("oracle"),
        )
    }

    #[tokio::test]
    async fn overwrite_keeps_frontmatter_the_write_did_not_mention() {
        let dir = tempfile::tempdir().expect("dir");
        let vault = dir.path();
        fs::create_dir_all(vault.join("notes")).expect("mkdir");
        fs::write(
            vault.join("notes/plan.md"),
            "---\ntitle: Plan\ntype: note\nstatus: active\ncreated: 2026-01-01\n---\n\nOld body\n",
        )
        .expect("seed");
        let mut store = Store::open_in_memory().await.expect("store");
        {
            let mut service = test_service(&mut store, vault).await;
            service
                .write_note("notes/plan.md", "New body", &NoteMetadata::default(), true)
                .await
                .expect("write");
        }
        let written = fs::read_to_string(vault.join("notes/plan.md")).expect("read");
        let parsed = parse_document("notes/plan.md", &written).expect("parse");
        assert_eq!(
            parsed.frontmatter.metadata.get("status"),
            Some(&serde_json::Value::String("active".to_owned())),
            "{written}"
        );
        assert_eq!(
            parsed.frontmatter.metadata.get("created"),
            Some(&serde_json::Value::String("2026-01-01".to_owned())),
            "{written}"
        );
    }

    #[tokio::test]
    async fn create_keeps_frontmatter_carried_by_the_content() {
        let dir = tempfile::tempdir().expect("dir");
        let vault = dir.path();
        let mut store = Store::open_in_memory().await.expect("store");
        {
            let mut service = test_service(&mut store, vault).await;
            service
                .write_note(
                    "notes/kept.md",
                    "---\nstatus: draft\ncustom: kept\n---\n\nBody\n",
                    &NoteMetadata::default(),
                    false,
                )
                .await
                .expect("write");
        }
        let written = fs::read_to_string(vault.join("notes/kept.md")).expect("read");
        let parsed = parse_document("notes/kept.md", &written).expect("parse");
        assert_eq!(
            parsed.frontmatter.metadata.get("status"),
            Some(&serde_json::Value::String("draft".to_owned())),
            "{written}"
        );
        assert_eq!(
            parsed.frontmatter.metadata.get("custom"),
            Some(&serde_json::Value::String("kept".to_owned())),
            "{written}"
        );
    }

    #[tokio::test]
    async fn a_colliding_permalink_gets_a_suffix() {
        let dir = tempfile::tempdir().expect("dir");
        let vault = dir.path();
        let mut store = Store::open_in_memory().await.expect("store");
        {
            let mut service = test_service(&mut store, vault).await;
            service
                .write_note(
                    "notes/a.md",
                    "---\npermalink: shared\n---\n\nA\n",
                    &NoteMetadata::default(),
                    false,
                )
                .await
                .expect("first");
            service
                .write_note(
                    "notes/b.md",
                    "---\npermalink: shared\n---\n\nB\n",
                    &NoteMetadata::default(),
                    false,
                )
                .await
                .expect("second");
        }
        let written = fs::read_to_string(vault.join("notes/b.md")).expect("read");
        assert!(written.contains("permalink: shared-1"), "{written}");
    }

    #[tokio::test]
    async fn overwrite_keeps_the_stored_permalink() {
        let dir = tempfile::tempdir().expect("dir");
        let vault = dir.path();
        let mut store = Store::open_in_memory().await.expect("store");
        {
            let mut service = test_service(&mut store, vault).await;
            service
                .write_note(
                    "notes/moved.md",
                    "---\npermalink: keep/me\n---\n\nA\n",
                    &NoteMetadata::default(),
                    false,
                )
                .await
                .expect("first");
            service
                .write_note("notes/moved.md", "New body", &NoteMetadata::default(), true)
                .await
                .expect("overwrite");
        }
        let written = fs::read_to_string(vault.join("notes/moved.md")).expect("read");
        assert!(written.contains("permalink: keep/me"), "{written}");
    }

    #[cfg(unix)]
    #[test]
    fn the_vault_write_lock_serializes_guarded_writers() {
        let dir = tempfile::tempdir().expect("dir");
        let first = lock_vault(dir.path()).expect("first lock");
        let (sender, receiver) = std::sync::mpsc::channel();
        let root = dir.path().to_path_buf();
        let handle = std::thread::spawn(move || {
            let _second = lock_vault(&root).expect("second lock");
            sender.send(()).expect("send");
        });
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the second writer must wait for the first"
        );
        drop(first);
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the second writer acquires after release");
        handle.join().expect("thread");
    }
}
