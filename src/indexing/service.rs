//! Incremental indexing: single-file index/remove/move plus vault reconciliation.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;

use crate::error::Result;
use crate::indexing::document::{
    IndexedDocument, LoadOutcome, PermalinkPolicy, indexable_files_honouring_ignore,
    load_indexed_document,
};
use crate::indexing::rebuild::{RebuildOptions, RebuildReport, rebuild_vault};
use crate::search::chunking::{build_chunk_records, entity_fingerprint};
use crate::search::embedding::EmbeddingProvider;
use crate::storage::checksum_bytes;
use crate::storage::{Store, VectorRow};

/// Options for incremental indexing.
#[derive(Debug, Clone)]
pub struct IndexOptions {
    /// Permalink policy for newly seen or moved documents.
    pub permalink: PermalinkPolicy,
    /// Whether a move recomputes the permalink (reference default: `false`).
    pub update_permalinks_on_move: bool,
    /// Run the configured formatter after a note write, before it is reindexed.
    pub format_on_save: bool,
    /// Default formatter command.
    pub formatter_command: Option<String>,
    /// Per-extension formatter commands.
    pub formatters: std::collections::BTreeMap<String, String>,
}

impl IndexOptions {
    /// Options mirroring the reference defaults for `project`.
    pub fn new(project_permalink: impl Into<String>) -> Self {
        Self {
            permalink: PermalinkPolicy::new(project_permalink),
            update_permalinks_on_move: false,
            format_on_save: false,
            formatter_command: None,
            formatters: std::collections::BTreeMap::new(),
        }
    }

    /// Override the move-permalink behavior.
    pub fn with_update_permalinks_on_move(mut self, value: bool) -> Self {
        self.update_permalinks_on_move = value;
        self
    }

    /// Apply the user's behavior configuration.
    ///
    /// Reference `permalinks_include_project` changes generated permalinks and
    /// `update_permalinks_on_move` changes what a move rewrites; both are read at the
    /// command boundary so library callers keep the documented defaults.
    #[must_use]
    pub fn with_config(mut self, config: &crate::config::Config) -> Self {
        self.permalink.include_project = config.permalinks_include_project;
        self.update_permalinks_on_move = config.update_permalinks_on_move;
        self.format_on_save = config.format_on_save;
        self.formatter_command = config.formatter_command.clone();
        self.formatters = config.formatters.clone();
        self
    }
}

/// Result of indexing one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IndexOutcome {
    /// The document was parsed and written to the index.
    Indexed,
    /// The stored checksum already matches; no write was needed.
    Unchanged,
    /// Frontmatter is malformed; the reference indexer skips the file.
    SkippedMalformed,
    /// The file is not readable or does not exist.
    Missing,
}

/// Summary of one reconciliation pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ReconcileReport {
    /// Files present on disk but missing from the index.
    pub added: usize,
    /// Files whose checksum changed.
    pub updated: usize,
    /// Files whose checksum was already current.
    pub unchanged: usize,
    /// Files skipped because they are malformed or unreadable.
    pub skipped: usize,
    /// Index rows removed because the file disappeared.
    pub removed: usize,
    /// Relation targets resolved during this pass.
    pub relations_resolved: usize,
}

/// Summary of one embedding reindex pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct EmbeddingReport {
    /// Chunks in the current index.
    pub chunks: usize,
    /// Chunks whose stored vector was reused (unchanged `source_hash`).
    pub reused: usize,
    /// Chunks embedded during this pass.
    pub embedded: usize,
}

/// Incremental indexer bound to one project and vault root.
///
/// A thin, short-lived handle: it owns nothing but a `&mut Store` borrow and a snapshot of
/// the vault root, so callers construct one per operation. Holding `&mut Store` is also what
/// serializes index operations: there is no way to have two services writing the same store.
pub struct IndexService<'a> {
    store: &'a mut Store,
    project_id: i64,
    root: PathBuf,
    options: IndexOptions,
    /// When attached, every accepted index pass refreshes that entity's vectors, so a
    /// watched or CLI-indexed edit reaches semantic search without a separate reindex.
    provider: Option<Arc<dyn EmbeddingProvider>>,
}

impl<'a> IndexService<'a> {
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
            provider: None,
        }
    }

    /// Attach an embedding runtime so indexed, moved and deleted notes keep their
    /// vectors current without a separate `reindex --embeddings`.
    #[must_use]
    pub fn with_provider(mut self, provider: Arc<dyn EmbeddingProvider>) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Refresh one entity's vectors when a runtime is attached; a no-op otherwise.
    async fn embed_entity_if_attached(&mut self, entity_id: i64) -> Result<()> {
        let Some(provider) = self.provider.clone() else {
            return Ok(());
        };
        self.reindex_entity_embeddings(provider.as_ref(), entity_id)
            .await?;
        Ok(())
    }

    /// Index one file, skipping the write when its checksum is unchanged.
    ///
    /// The comparison is against the *stored* `entity.checksum` (a content hash), not file
    /// mtime, so touch-only edits report `Unchanged`. Use [`Self::force_index_file`] when the
    /// write must happen regardless.
    pub async fn index_file(&mut self, relative_path: &str) -> Result<IndexOutcome> {
        self.index_file_inner(relative_path, true).await
    }

    /// Checksum currently stored for one indexed path, or `None` when it is not indexed.
    ///
    /// Paired with [`Self::file_checksum`]: the watcher compares the two sets to tell a
    /// rename (a delete plus a create with equal content) from an edit.
    pub async fn entity_checksum(&self, relative_path: &str) -> Result<Option<String>> {
        Ok(self
            .store
            .entity_by_file_path(self.project_id, relative_path)
            .await?
            .and_then(|entity| entity.checksum))
    }

    /// Checksum of one file on disk, or `None` when it does not exist.
    ///
    /// Works on paths that are not indexed yet, which is the point: a freshly renamed file
    /// has no entity row under its new path. See [`Self::entity_checksum`].
    pub fn file_checksum(&self, relative_path: &str) -> Result<Option<String>> {
        match std::fs::read(self.root.join(relative_path)) {
            Ok(bytes) => Ok(Some(checksum_bytes(&bytes))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Index one file; relation resolution is deferred when `resolve` is false so
    /// a reconciliation pass can resolve every target once at the end.
    async fn index_file_inner(
        &mut self,
        relative_path: &str,
        resolve: bool,
    ) -> Result<IndexOutcome> {
        let policy = self.options.permalink.clone();
        let outcome = load_indexed_document(&self.root, relative_path, &policy);
        let indexed = match outcome? {
            LoadOutcome::Loaded(indexed) => indexed,
            LoadOutcome::MalformedFrontmatter => return Ok(IndexOutcome::SkippedMalformed),
            LoadOutcome::Missing => return Ok(IndexOutcome::Missing),
        };

        let existing = self
            .store
            .entity_by_file_path(self.project_id, relative_path)
            .await?;
        if existing
            .as_ref()
            .and_then(|entity| entity.checksum.as_deref())
            == Some(indexed.checksum.as_str())
        {
            return Ok(IndexOutcome::Unchanged);
        }
        let kind = if existing.is_some() {
            "update"
        } else {
            "create"
        };
        self.write(&indexed, resolve).await?;
        // Upstream 0.24.0 (#1422, #1636): the accepted-change journal is what the Wiki
        // projector's log reads. An index pass records the same create/update kinds a tool
        // write does, so a `project add` or a watcher pass produces a usable log too.
        let entity_id = match existing {
            Some(entity) => Some(entity.id),
            None => self
                .store
                .entity_by_file_path(self.project_id, relative_path)
                .await?
                .map(|entity| entity.id),
        };
        if let Some(entity_id) = entity_id {
            self.store
                .record_change(self.project_id, entity_id, kind, relative_path, None, None)
                .await?;
            self.embed_entity_if_attached(entity_id).await?;
        }
        Ok(IndexOutcome::Indexed)
    }

    /// Index one file even when the stored checksum matches.
    pub async fn force_index_file(&mut self, relative_path: &str) -> Result<IndexOutcome> {
        let policy = self.options.permalink.clone();
        match load_indexed_document(&self.root, relative_path, &policy)? {
            LoadOutcome::Loaded(indexed) => {
                self.write(&indexed, true).await?;
                if let Some(entity) = self
                    .store
                    .entity_by_file_path(self.project_id, relative_path)
                    .await?
                {
                    self.embed_entity_if_attached(entity.id).await?;
                }
                Ok(IndexOutcome::Indexed)
            }
            LoadOutcome::MalformedFrontmatter => Ok(IndexOutcome::SkippedMalformed),
            LoadOutcome::Missing => Ok(IndexOutcome::Missing),
        }
    }

    /// Remove one document from the index. Returns whether a row was removed.
    ///
    /// The delete cascades: the entity's observations go with it, and so does every relation
    /// that pointed *at* it (the schema's `to_id ... ON DELETE CASCADE`), so incoming links
    /// disappear from the index rather than turning unresolved. A later full rebuild
    /// re-parses the surviving source notes and brings those links back as unresolved
    /// (`to_id IS NULL`).
    pub async fn remove_file(&mut self, relative_path: &str) -> Result<bool> {
        let entity = self
            .store
            .entity_by_file_path(self.project_id, relative_path)
            .await?;
        let Some(entity) = entity else {
            return Ok(false);
        };
        self.store
            .remove_document(self.project_id, relative_path)
            .await?;
        // The chunk rows point at an entity that no longer exists; clear them now
        // rather than waiting for the next project-wide vector rebuild.
        self.store
            .delete_entity_vectors(self.project_id, entity.id)
            .await?;
        Ok(true)
    }

    /// Rebuild relation-level search rows for the project.
    ///
    /// A delete leaves inbound relations in the relation table unresolved, because
    /// `relation.to_id` is `ON DELETE SET NULL`. `search_index` is a denormalized FTS
    /// table with no foreign key, so its relation rows keep the deleted target's id and
    /// title until they are rebuilt. Call this after a batch that removed entities.
    pub async fn refresh_relation_search_rows(&mut self) -> Result<()> {
        self.store
            .refresh_relation_search_rows(self.project_id)
            .await
    }

    /// Re-key an indexed document from `from` to `to` and re-index its contents.
    ///
    /// Assumes the file has already been renamed on disk; this only fixes up the index.
    /// Callers do the `std::fs::rename` first — see `NoteService::move_note` and
    /// `VaultWatcher`'s rename pairing.
    ///
    /// With `update_permalinks_on_move = false` (reference default) the existing
    /// permalink is preserved **and the file is left byte-for-byte alone**. Only when
    /// the policy asks for a new permalink (or a legacy entity has none) is the
    /// destination's frontmatter updated, and then only the `permalink` key changes.
    pub async fn move_file(&mut self, from: &str, to: &str) -> Result<IndexOutcome> {
        let policy = self.options.permalink.clone();
        let indexed = match load_indexed_document(&self.root, to, &policy)? {
            LoadOutcome::Loaded(indexed) => indexed,
            LoadOutcome::MalformedFrontmatter => return Ok(IndexOutcome::SkippedMalformed),
            LoadOutcome::Missing => return Ok(IndexOutcome::Missing),
        };

        let existing = self
            .store
            .entity_by_file_path(self.project_id, from)
            .await?;
        let is_file_entity = indexed.document.frontmatter.note_type == "file";
        let update_permalink = !is_file_entity
            && (self.options.update_permalinks_on_move
                || existing
                    .as_ref()
                    .is_some_and(|entity| entity.permalink.is_none()));
        let permalink = if is_file_entity {
            None
        } else {
            match &existing {
                Some(entity) if !update_permalink => entity.permalink.clone(),
                Some(_) => Some(
                    self.store
                        .resolve_permalink(self.project_id, &indexed.permalink, to)
                        .await?,
                ),
                None => Some(indexed.permalink.clone()),
            }
        };

        let mut rewrite_permalink = false;
        if let Some(_entity) = &existing {
            // Upstream 0.24.1: a move preserves the body and the other frontmatter.
            // The destination only gains the permalink it should hold — the stored one
            // when the policy keeps it, a freshly resolved one when it does not. A
            // malformed leading fence is body content and is never rewritten.
            if !is_file_entity
                && !indexed.document.frontmatter_error
                && let Some(permalink) = &permalink
                && indexed
                    .document
                    .frontmatter
                    .permalink
                    .as_ref()
                    .map(|p| p.as_str())
                    != Some(permalink.as_str())
            {
                let absolute = self.root.join(to);
                let content = std::fs::read_to_string(&absolute)?;
                let merged = crate::markdown::serialize::merge_frontmatter(
                    &content,
                    &[(
                        "permalink".to_owned(),
                        serde_yaml_ng::Value::String(permalink.clone()),
                    )],
                )?;
                crate::markdown::serialize::write_atomic(&absolute, &merged)?;
                rewrite_permalink = true;
            }
            self.store
                .move_document(self.project_id, from, to, permalink.as_deref())
                .await?;
        }

        // Re-read only when we rewrote the permalink; otherwise the initial parse is still
        // current, avoiding a second disk read, checksum, and Markdown parse on the common move.
        let indexed = if rewrite_permalink {
            match load_indexed_document(&self.root, to, &policy)? {
                LoadOutcome::Loaded(indexed) => indexed,
                LoadOutcome::MalformedFrontmatter => return Ok(IndexOutcome::SkippedMalformed),
                LoadOutcome::Missing => return Ok(IndexOutcome::Missing),
            }
        } else {
            indexed
        };
        self.write_with_permalink(&indexed, permalink.as_deref(), true)
            .await?;
        if let Some(entity) = &existing
            && !is_file_entity
        {
            // The reindex above derived a title/type from the destination filename when
            // the file does not declare them. A move keeps the entity's identity, so put
            // it back (and refresh relation rows that embed the title).
            self.store
                .restore_entity_identity(self.project_id, to, &entity.title, &entity.note_type)
                .await?;
            self.store
                .refresh_relation_search_rows(self.project_id)
                .await?;
        }
        if let Some(entity_id) = self
            .store
            .entity_by_file_path(self.project_id, to)
            .await?
            .map(|entity| entity.id)
        {
            self.embed_entity_if_attached(entity_id).await?;
        }
        Ok(IndexOutcome::Indexed)
    }

    /// Scan the vault and apply the difference to the index.
    ///
    /// Three passes, in this order: index every indexable file found on disk (checksum-gated,
    /// relations *deferred*), drop index rows whose file no longer exists, then resolve
    /// relation targets once for the whole project — deferring is what makes the pass O(files)
    /// instead of O(files x unresolved links).
    ///
    /// Malformed frontmatter, an unreadable file, and non-UTF-8 bytes all come back as
    /// `skipped` rather than as an error, so one bad note cannot abort the pass. Such a path
    /// still counts as *seen*, so an existing row for it survives instead of being pruned.
    /// Vector rows are not touched here; that is [`Self::reindex_embeddings`].
    pub async fn reconcile(&mut self) -> Result<ReconcileReport> {
        let files = indexable_files_honouring_ignore(&self.root);
        let mut report = ReconcileReport::default();
        let mut seen = HashSet::with_capacity(files.len());

        for (relative_path, _absolute) in files {
            seen.insert(relative_path.clone());
            let existed = self
                .store
                .entity_by_file_path(self.project_id, &relative_path)
                .await?
                .is_some();
            match self.index_file_inner(&relative_path, false).await? {
                IndexOutcome::Indexed if existed => report.updated += 1,
                IndexOutcome::Indexed => report.added += 1,
                IndexOutcome::Unchanged => report.unchanged += 1,
                IndexOutcome::SkippedMalformed | IndexOutcome::Missing => report.skipped += 1,
            }
        }

        // Second pass: anything the index still knows about that the scan did not see was
        // deleted (or renamed away) on disk.
        for path in self.store.file_paths(self.project_id).await? {
            if !seen.contains(&path) && self.remove_file(&path).await? {
                report.removed += 1;
            }
        }

        // Third pass: one project-wide link resolution covering every file written above. A
        // note indexed early in the loop may target one indexed later, so this cannot run
        // per file without redoing the same scan.
        report.relations_resolved = self.store.resolve_relations(self.project_id).await?;
        if report.removed > 0 {
            self.store
                .refresh_relation_search_rows(self.project_id)
                .await?;
        }
        Ok(report)
    }

    /// Full rebuild through the shared rebuild pipeline.
    ///
    /// Unlike [`Self::reconcile`] this ignores the checksum gate: `rebuild_vault` re-parses
    /// every Markdown file and re-projects every non-Markdown file entity, prunes rows whose
    /// file disappeared, resolves
    /// relation targets once, and stamps `parser_version`. Re-parsing unconditionally is what
    /// makes it the recovery path when the *index* (not the vault) is suspect, and it is also
    /// what re-derives anything the incremental paths deliberately leave alone. Only the two
    /// permalink-policy fields are carried over from `IndexOptions`.
    pub async fn full_rebuild(&mut self) -> Result<RebuildReport> {
        let options = RebuildOptions {
            project_permalink: self.options.permalink.project_permalink.clone(),
            include_project_in_permalink: self.options.permalink.include_project,
        };
        let report = rebuild_vault(self.store, self.project_id, &self.root, &options).await?;
        // Reference `reindex` refreshes text and vectors; when a runtime is attached a
        // full rebuild also refreshes the vector index so the two never drift apart.
        if let Some(provider) = self.provider.clone() {
            self.reindex_embeddings(provider.as_ref()).await?;
        }
        Ok(report)
    }

    /// Recompute the vector index with `provider` (reference `reindex --embeddings`).
    ///
    /// Chunks whose `source_hash` is unchanged keep their stored vector, matching the
    /// reference upsert (`SQLiteVecIndex.upsert` matches on
    /// `(entity_id, chunk_key, source_hash)`); everything else is embedded and the
    /// project's vector rows are replaced transactionally.
    pub async fn reindex_embeddings(
        &mut self,
        provider: &dyn EmbeddingProvider,
    ) -> Result<EmbeddingReport> {
        let rows = self.store.semantic_rows(self.project_id).await?;
        // Upstream 0.24.1: a note may opt out with `embed: false`; its chunks are
        // excluded here and the project-wide replace below clears any vectors it had.
        let opted_out = self
            .store
            .embedding_opted_out_entities(self.project_id)
            .await?;
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|row| row.entity_id.is_none_or(|id| !opted_out.contains(&id)))
            .collect();
        let existing = self
            .store
            .vector_embeddings(self.project_id, provider.model_name())
            .await?;
        let (vector_rows, report) = build_embedding_rows(&rows, &existing, provider)?;
        self.store
            .replace_vector_index(self.project_id, provider.model_name(), &vector_rows)
            .await?;
        Ok(report)
    }

    /// Recompute one entity's vectors after an accepted write, edit, move or delete.
    ///
    /// Reference accepted-note materialization embeds the note after indexing; a
    /// project-wide rebuild here would pay for every note on every write. An opted-out
    /// entity (or a deleted one, whose search rows are gone) is cleared instead.
    pub async fn reindex_entity_embeddings(
        &mut self,
        provider: &dyn EmbeddingProvider,
        entity_id: i64,
    ) -> Result<EmbeddingReport> {
        let opted_out = self
            .store
            .entity_by_id(entity_id)
            .await?
            .is_some_and(|entity| {
                !crate::search::entity_embeddings_enabled(Some(&entity.metadata))
            });
        let rows = if opted_out {
            Vec::new()
        } else {
            self.store
                .semantic_rows_for_entity(self.project_id, entity_id)
                .await?
        };
        let existing = if rows.is_empty() {
            std::collections::HashMap::new()
        } else {
            self.store
                .entity_vector_embeddings(self.project_id, entity_id, provider.model_name())
                .await?
        };
        let (vector_rows, report) = build_embedding_rows(&rows, &existing, provider)?;
        self.store
            .replace_entity_vector_index(
                self.project_id,
                entity_id,
                provider.model_name(),
                &vector_rows,
            )
            .await?;
        Ok(report)
    }

    /// Write with the permalink the loader generated; see [`Self::write_with_permalink`] for
    /// the permalink and `resolve` contracts.
    async fn write(&mut self, indexed: &IndexedDocument, resolve: bool) -> Result<()> {
        // Upstream 0.24.0 (#1451): a file whose leading `---` block is not a YAML mapping
        // is indexed as plain markdown but never rewritten, so it gets no permalink. An
        // empty permalink must be stored as NULL: `entity` has a unique index on
        // `(permalink, project_id)`, and several such files would otherwise collide on the
        // empty string.
        let permalink = (!indexed.permalink.is_empty()).then_some(indexed.permalink.as_str());
        self.write_with_permalink(indexed, permalink, resolve).await
    }

    /// Write one parsed document to the index, optionally resolving relation targets.
    ///
    /// The single mutation path behind `index_file` / `force_index_file` and `move_file`:
    /// `replace_document` updates an existing entity row in place (keeping its id and
    /// `created_at`, and leaving `file_path` alone — moves go through `move_document`) or
    /// inserts a new one, then swaps out that entity's observations, relations, and search
    /// rows in one transaction.
    ///
    /// `permalink` is stored verbatim, so `None` writes SQL `NULL` (used by `move_file` to
    /// keep a source entity that had no permalink from gaining one); `write` always passes
    /// the document's generated permalink.
    ///
    /// `resolve` decides whether to run `Store::resolve_relations` immediately after the
    /// write. That call is project-wide — it fills in `to_id` for every still-unresolved
    /// link in the project, because the document just written may be the target another
    /// note has been waiting for. Single-file callers pass `true`; batch callers
    /// (`reconcile`) pass `false` and resolve once at the end of the pass instead of paying
    /// a full scan per file (see `index_file_inner`).
    async fn write_with_permalink(
        &mut self,
        indexed: &IndexedDocument,
        permalink: Option<&str>,
        resolve: bool,
    ) -> Result<()> {
        // Upstream 0.24.0: a note without a frontmatter permalink keeps the one its
        // entity row already holds (a move may have retained it), and a desired
        // permalink another note owns is suffixed rather than allowed to hit the
        // unique index.
        let permalink = match permalink {
            Some(desired) => {
                let desired = if indexed.document.frontmatter.permalink.is_some() {
                    desired.to_owned()
                } else {
                    self.store
                        .entity_by_file_path(self.project_id, &indexed.relative_path)
                        .await?
                        .and_then(|entity| entity.permalink)
                        .unwrap_or_else(|| desired.to_owned())
                };
                Some(
                    self.store
                        .resolve_permalink(self.project_id, &desired, &indexed.relative_path)
                        .await?,
                )
            }
            None => None,
        };
        // This writes to the index database, not to the Markdown file on disk.
        self.store
            .replace_document(
                self.project_id,
                &self.options.permalink.project_permalink,
                permalink.as_deref(),
                &indexed.checksum,
                &indexed.document,
                &indexed.timestamps,
            )
            .await?;
        if resolve {
            self.store.resolve_relations(self.project_id).await?;
        }
        Ok(())
    }
}

/// Build the vector rows for `rows`, reusing any unchanged stored vectors.
///
/// Shared by the project-wide rebuild and the per-entity write sync: chunk keys are
/// content-addressed, so an unchanged `(chunk_key, source_hash)` keeps its vector and
/// only new or edited text reaches the provider.
fn build_embedding_rows(
    rows: &[crate::search::SemanticRow],
    existing: &std::collections::HashMap<String, (String, Vec<f32>)>,
    provider: &dyn EmbeddingProvider,
) -> Result<(Vec<VectorRow>, EmbeddingReport)> {
    let records = build_chunk_records(rows);

    // Group once so fingerprints do not clone each row's records or rescan the full
    // chunk list for every search row.
    let mut by_row: std::collections::HashMap<&str, Vec<&crate::search::chunking::ChunkRecord>> =
        std::collections::HashMap::new();
    let mut owners = std::collections::HashMap::new();
    for row in rows {
        let row_key = format!("{}:{}", row.item_type, row.id);
        if let Some(entity_id) = row.entity_id {
            owners.insert(row_key.clone(), entity_id);
        }
    }
    for record in &records {
        by_row
            .entry(record.row_key.as_str())
            .or_default()
            .push(record);
    }
    let fingerprints: std::collections::HashMap<&str, String> = by_row
        .iter()
        .map(|(row_key, owned)| (*row_key, entity_fingerprint(owned.iter().copied())))
        .collect();

    let mut report = EmbeddingReport {
        chunks: records.len(),
        reused: 0,
        embedded: 0,
    };
    let mut pending: Vec<&crate::search::chunking::ChunkRecord> = Vec::new();
    for record in &records {
        match existing.get(&record.chunk_key) {
            Some((source_hash, _)) if *source_hash == record.source_hash => {
                report.reused += 1;
            }
            _ => {
                report.embedded += 1;
                pending.push(record);
            }
        }
    }
    let pending_texts: Vec<String> = pending
        .iter()
        .map(|record| record.chunk_text.clone())
        .collect();
    let embedded = provider.embed_documents(&pending_texts)?;
    if embedded.len() != pending_texts.len() {
        return Err(crate::error::Error::Embedding {
            message: format!(
                "provider returned {} vectors for {} chunks",
                embedded.len(),
                pending_texts.len()
            ),
        });
    }
    // Keyed by chunk key: several chunks can share one text, and the lookup
    // below is per chunk.
    let mut fresh: std::collections::HashMap<&str, Vec<f32>> = std::collections::HashMap::new();
    for (record, vector) in pending.iter().zip(embedded) {
        fresh.insert(record.chunk_key.as_str(), vector);
    }

    // Missing owners are skipped rather than writing a vector detached from its entity.
    let mut vector_rows = Vec::with_capacity(records.len());
    for record in &records {
        let Some(entity_id) = owners.get(record.row_key.as_str()).copied() else {
            continue;
        };
        let vector = match existing.get(&record.chunk_key) {
            Some((source_hash, vector)) if *source_hash == record.source_hash => vector.clone(),
            _ => fresh
                .get(record.chunk_key.as_str())
                .cloned()
                .unwrap_or_default(),
        };
        if vector.is_empty() {
            continue;
        }
        vector_rows.push(VectorRow {
            entity_id,
            chunk_key: record.chunk_key.clone(),
            row_key: record.row_key.clone(),
            chunk_text: record.chunk_text.clone(),
            source_hash: record.source_hash.clone(),
            // Keyed by `type:id`; the chunk key is content-addressed, so the row is read
            // from the field that names it.
            entity_fingerprint: fingerprints
                .get(record.row_key.as_str())
                .cloned()
                .unwrap_or_default(),
            embedding: vector,
        });
    }
    Ok((vector_rows, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_default_to_reference_move_policy() {
        let options = IndexOptions::new("oracle");
        assert!(!options.update_permalinks_on_move);
        assert!(options.permalink.include_project);
    }
}
