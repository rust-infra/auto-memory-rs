//! Full rebuild: scan a vault, parse every markdown note, and replace the index.

use std::path::Path;

use serde::Serialize;

use crate::error::Result;
use crate::indexing::document::{
    LoadOutcome, PermalinkPolicy, indexable_files_honouring_ignore, load_indexed_document,
};
use crate::markdown::path_links::climbs_out_of_project;
use crate::storage::Store;

/// Options that change how permalinks are generated during a rebuild.
#[derive(Debug, Clone)]
pub struct RebuildOptions {
    /// Project permalink used as the generated-permalink prefix.
    pub project_permalink: String,
    /// Whether generated permalinks are prefixed with the project slug
    /// (reference default: `true`).
    pub include_project_in_permalink: bool,
}

impl RebuildOptions {
    /// Options mirroring the reference defaults for `project`
    /// (`permalinks_include_project = true`).
    pub fn new(project_permalink: impl Into<String>) -> Self {
        Self {
            project_permalink: project_permalink.into(),
            include_project_in_permalink: true,
        }
    }

    /// The permalink policy implied by these options.
    pub fn policy(&self) -> PermalinkPolicy {
        PermalinkPolicy {
            project_permalink: self.project_permalink.clone(),
            include_project: self.include_project_in_permalink,
        }
    }
}

/// Summary of one full rebuild pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RebuildReport {
    /// Markdown files discovered in the vault.
    pub files_seen: usize,
    /// Files indexed into the store.
    pub documents_indexed: usize,
    /// Files skipped (unreadable or malformed frontmatter).
    pub documents_skipped: usize,
    /// Stale index rows removed because their file no longer exists.
    pub documents_removed: usize,
    /// Observation rows written.
    pub observations: usize,
    /// Relation rows written.
    pub relations: usize,
    /// Relation targets resolved to existing entities.
    pub relations_resolved: usize,
}

/// Rebuild the index for `root`.
///
/// Existing rows for the same `file_path` are updated in place; rows whose file
/// disappeared from disk are pruned, so a full rebuild always converges on the
/// current vault contents.
pub async fn rebuild_vault(
    store: &mut Store,
    project_id: i64,
    root: &Path,
    options: &RebuildOptions,
) -> Result<RebuildReport> {
    let policy = options.policy();
    let files = indexable_files_honouring_ignore(root);
    let mut report = RebuildReport {
        files_seen: files.len(),
        documents_indexed: 0,
        documents_skipped: 0,
        documents_removed: 0,
        observations: 0,
        relations: 0,
        relations_resolved: 0,
    };
    let mut seen_paths = Vec::with_capacity(files.len());

    for (relative_path, _absolute) in &files {
        seen_paths.push(relative_path.clone());
        match load_indexed_document(root, relative_path, &policy)? {
            LoadOutcome::Loaded(indexed) => {
                report.observations += indexed.document.observations.len();
                report.relations += indexed
                    .document
                    .relations
                    .iter()
                    .filter(|relation| {
                        !climbs_out_of_project(&relation.target, &indexed.document.file_path)
                    })
                    .count();
                // A malformed leading fence is body content: the file was indexed as
                // plain markdown and has no permalink. Resolving the empty string here
                // used to mint `-1` or another suffix.
                let is_file_entity = indexed.document.frontmatter.note_type == "file";
                let permalink = if is_file_entity || indexed.document.frontmatter_error {
                    None
                } else {
                    let desired = if indexed.document.frontmatter.permalink.is_some() {
                        indexed.permalink.clone()
                    } else {
                        store
                            .entity_by_file_path(project_id, relative_path)
                            .await?
                            .and_then(|entity| entity.permalink)
                            .unwrap_or_else(|| indexed.permalink.clone())
                    };
                    Some(
                        store
                            .resolve_permalink(project_id, &desired, relative_path)
                            .await?,
                    )
                };
                store
                    .replace_document(
                        project_id,
                        &options.project_permalink,
                        permalink.as_deref(),
                        &indexed.checksum,
                        &indexed.document,
                        &indexed.timestamps,
                    )
                    .await?;
                report.documents_indexed += 1;
            }
            // Reference behavior: malformed YAML files are dropped by the indexer.
            LoadOutcome::MalformedFrontmatter | LoadOutcome::Missing => {
                report.documents_skipped += 1;
            }
        }
    }

    for stale in store.file_paths(project_id).await? {
        if !seen_paths.contains(&stale) {
            store.remove_document(project_id, &stale).await?;
            report.documents_removed += 1;
        }
    }

    report.relations_resolved = store.resolve_relations(project_id).await?;
    if report.documents_removed > 0 {
        // A deleted target leaves surviving relation search rows naming it; rebuild
        // them even when no new target resolved.
        store.refresh_relation_search_rows(project_id).await?;
    }
    store
        .set_metadata("parser_version", env!("CARGO_PKG_VERSION"))
        .await?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_default_to_project_prefixed_permalinks() {
        let options = RebuildOptions::new("oracle");
        assert!(options.include_project_in_permalink);
        assert_eq!(options.policy().project_permalink, "oracle");
    }
}
