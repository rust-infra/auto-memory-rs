//! Vector ranking and hybrid fusion.
//!
//! Fusion is pinned to the reference formula and constants:
//! `max(vector, fts) + FUSION_BONUS * min(vector, fts)` with `FUSION_BONUS = 0.3`
//! (`FUSION_FORMULA_VERSION = "max+0.3*min/v1"`). FTS scores are normalized to
//! `[0, 1]` by absolute value over the page maximum; vector similarities are
//! already calibrated (`1 - L2² / 2`).

use std::collections::{BTreeMap, HashMap};

use crate::domain::search::{SearchItemType, SearchResult};
use crate::error::Result;
use crate::runtime::rerank::RerankRequest;
use crate::search::chunking::ChunkRecord;
use crate::search::embedding::cosine_similarity;
use crate::search::rerank::{rerank_and_paginate, rerank_candidate_limit};
use crate::search::text::{
    CONTENT_DISPLAY_LIMIT, SearchPage, TextSearchOptions, truncate_content_with_length,
};
use crate::storage::{SearchRowView, Store, VectorChunkRow, VectorMatchRow};

/// Default minimum cosine similarity (reference `semantic_min_similarity`).
pub const DEFAULT_MIN_SIMILARITY: f32 = 0.55;
/// Default vector candidate count (reference `semantic_vector_k`).
pub const DEFAULT_VECTOR_K: usize = 100;
/// Reference fusion bonus.
pub const FUSION_BONUS: f32 = 0.3;
/// Reference fusion formula version.
pub const FUSION_FORMULA_VERSION: &str = "max+0.3*min/v1";
/// Reference FTS gate threshold (scores below this are zeroed).
pub const FTS_GATE_THRESHOLD: f32 = 0.0;
/// Reference `SMALL_NOTE_CONTENT_LIMIT`: short notes return their whole body.
pub const SMALL_NOTE_CONTENT_LIMIT: usize = 2000;
/// Reference `TOP_CHUNKS_PER_RESULT`: large notes return this many best chunks.
pub const TOP_CHUNKS_PER_RESULT: usize = 5;
/// Reference `semantic_vector_k` default: candidate chunks per retrieval.
pub const DEFAULT_VECTOR_CANDIDATES: usize = 100;
/// Reference `SQLITE_VEC_MAX_K`: hard cap on candidate chunks.
pub const MAX_VECTOR_K: usize = 4096;

/// Reference `matched_chunk_text` for one vector hit.
///
/// Small notes (`content_snippet` at most [`SMALL_NOTE_CONTENT_LIMIT`] characters)
/// report their full body, because that is what the caller wants to read; larger
/// notes report the best [`TOP_CHUNKS_PER_RESULT`] chunk texts joined with `---`.
/// `ranked_chunk_texts` must already be ordered by descending similarity.
pub fn matched_chunk_text(
    content_snippet: Option<&str>,
    ranked_chunk_texts: &[String],
) -> Option<String> {
    let content = content_snippet.unwrap_or_default();
    if !content.is_empty() && content.chars().count() <= SMALL_NOTE_CONTENT_LIMIT {
        return Some(content.to_owned());
    }
    let top: Vec<&str> = ranked_chunk_texts
        .iter()
        .take(TOP_CHUNKS_PER_RESULT)
        .map(String::as_str)
        .collect();
    if top.is_empty() {
        None
    } else {
        Some(top.join("\n---\n"))
    }
}

/// Hybrid/vector key: `(type, id)` — ids collide across row types.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SearchKey {
    /// `entity`, `observation`, or `relation`.
    pub item_type: String,
    /// Row id.
    pub id: i64,
}

/// One scored chunk before mapping back to a search row.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredChunk {
    /// Winning chunk key.
    pub chunk_key: String,
    /// Owning search row key.
    pub key: SearchKey,
    /// Cosine similarity.
    pub score: f32,
}

/// Extract the `(type, id)` search-row key from a `type:id:index` chunk key.
pub fn row_key_from_chunk_key(row_key: &str) -> Option<SearchKey> {
    // `row_key` is `type:id`. A chunk key is content-addressed
    // (`type:source_hash:index`), so its second segment is a hash, not an id — the row is
    // read from the field that carries it (upstream 0.24.0 #1691).
    let mut parts = row_key.split(':');
    let item_type = parts.next()?;
    let id = parts.next()?.parse::<i64>().ok()?;
    Some(SearchKey {
        item_type: item_type.to_owned(),
        id,
    })
}

/// Rank chunks by cosine similarity, keeping the best chunk per search row.
pub fn rank_chunks(
    chunks: &[ChunkRecord],
    vectors: &HashMap<String, Vec<f32>>,
    query_vector: &[f32],
    min_similarity: f32,
    limit: usize,
) -> Vec<ScoredChunk> {
    let mut best: BTreeMap<SearchKey, ScoredChunk> = BTreeMap::new();
    for chunk in chunks {
        let Some(vector) = vectors.get(&chunk.chunk_key) else {
            continue;
        };
        let score = cosine_similarity(query_vector, vector);
        if score < min_similarity {
            continue;
        }
        let Some(key) = row_key_from_chunk_key(&chunk.row_key) else {
            continue;
        };
        let candidate = ScoredChunk {
            chunk_key: chunk.chunk_key.clone(),
            key: key.clone(),
            score,
        };
        match best.get(&key) {
            Some(existing) if existing.score >= score => {}
            _ => {
                best.insert(key, candidate);
            }
        }
    }
    let mut ranked: Vec<ScoredChunk> = best.into_values().collect();
    ranked.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.chunk_key.cmp(&right.chunk_key))
    });
    ranked.truncate(limit);
    ranked
}

/// Normalize FTS scores to `[0, 1]` by absolute value over the maximum.
///
/// Handles the SQLite sign convention (bm25 is negative) and the Postgres one by
/// using absolute values, then applies the reference gate: scores below
/// [`FTS_GATE_THRESHOLD`] contribute nothing to fusion.
pub fn normalize_fts_scores(scores: &[f32]) -> Vec<f32> {
    let maximum = scores
        .iter()
        .map(|score| score.abs())
        .fold(0.0_f32, f32::max);
    scores
        .iter()
        .map(|score| {
            let normalized = if maximum > 0.0 {
                score.abs() / maximum
            } else {
                0.0
            };
            if normalized < FTS_GATE_THRESHOLD {
                0.0
            } else {
                normalized
            }
        })
        .collect()
}

/// Fuse FTS and vector results with the reference formula.
///
/// Rows are keyed on `(type, id)` — bare ids collide across row types — and scored
/// with `max(vector, fts) + FUSION_BONUS * min(vector, fts)`. Rows present in only
/// one leg keep that leg's score (the missing leg counts as `0.0`). The result is
/// ordered by descending fused score, with ties following the FTS order first and
/// then the vector-only order.
pub fn fuse_hybrid(fts: &[(SearchKey, f32)], vector: &[(SearchKey, f32)]) -> Vec<(SearchKey, f32)> {
    let mut order: Vec<SearchKey> = Vec::with_capacity(fts.len() + vector.len());
    let mut fts_scores: HashMap<SearchKey, f32> = HashMap::new();
    for (key, score) in fts {
        if fts_scores.insert(key.clone(), *score).is_none() {
            order.push(key.clone());
        }
    }
    let mut vector_scores: HashMap<SearchKey, f32> = HashMap::new();
    for (key, score) in vector {
        if vector_scores.insert(key.clone(), *score).is_none() && !fts_scores.contains_key(key) {
            order.push(key.clone());
        }
    }

    let mut fused: Vec<(SearchKey, f32)> = order
        .into_iter()
        .map(|key| {
            let fts_score = fts_scores.get(&key).copied().unwrap_or(0.0);
            let vector_score = vector_scores.get(&key).copied().unwrap_or(0.0);
            let fts_score = if fts_score < FTS_GATE_THRESHOLD {
                0.0
            } else {
                fts_score
            };
            let score = fts_score.max(vector_score) + FUSION_BONUS * fts_score.min(vector_score);
            (key, score)
        })
        .collect();
    fused.sort_by(|left, right| right.1.total_cmp(&left.1));
    fused
}

/// Options for one vector or hybrid page.
#[derive(Debug, Clone)]
pub struct VectorSearchOptions {
    /// Minimum cosine similarity (reference default `0.55`; `0.0` disables).
    pub min_similarity: f32,
    /// One-based page number.
    pub page: u32,
    /// Page size.
    pub page_size: u32,
    /// Indexed row types to return (reference default: entity rows).
    pub entity_types: Vec<SearchItemType>,
    /// Exact permalink filter.
    pub permalink: Option<String>,
    /// Glob permalink filter.
    pub permalink_match: Option<String>,
    /// Title filter.
    pub title: Option<String>,
    /// Note-type filter (frontmatter `type`).
    pub note_types: Vec<String>,
    /// Observation-category filter.
    pub categories: Vec<String>,
    /// Tag filter.
    pub tags: Vec<String>,
    /// Frontmatter `status` filter.
    pub status: Option<String>,
    /// Additional frontmatter key/value filters.
    pub metadata_filters: Vec<crate::search::filters::FieldFilter>,
    /// Restrict to a file-path subtree.
    pub file_path_prefix: Option<String>,
    /// Only rows updated after this timestamp.
    pub after_date: Option<String>,
    /// Valid-time filters travel with the semantic legs too: the reference intersects
    /// them through the filter-only scan (upstream 0.24.0 #1426).
    pub valid_at: Option<String>,
    /// Observation valid-time overlap interval.
    pub valid_overlaps: Option<(String, String)>,
    /// Observation time kind.
    pub time_kind: Option<crate::domain::valid_time::TimeKind>,
}

impl From<&TextSearchOptions> for VectorSearchOptions {
    /// Carry the structured text filters onto the vector legs.
    ///
    /// The translation lives on the type boundary so a new filter added to
    /// [`TextSearchOptions`] has one obvious place to land; the defaults stay
    /// [`VectorSearchOptions::default`]'s (notably `min_similarity`).
    fn from(options: &TextSearchOptions) -> Self {
        Self {
            page: options.page,
            page_size: options.page_size,
            entity_types: options.entity_types.clone(),
            permalink: options.permalink.clone(),
            permalink_match: options.permalink_match.clone(),
            title: options.title.clone(),
            note_types: options.note_types.clone(),
            categories: options.categories.clone(),
            tags: options.tags.clone(),
            status: options.status.clone(),
            metadata_filters: options.metadata_filters.clone(),
            file_path_prefix: options.file_path_prefix.clone(),
            after_date: options.after_date.clone(),
            valid_at: options.valid_at.clone(),
            valid_overlaps: options.valid_overlaps.clone(),
            time_kind: options.time_kind,
            ..Self::default()
        }
    }
}

impl VectorSearchOptions {
    /// Whether any structured filter narrows the result set.
    ///
    /// Used to decide whether the candidate window needs over-fetching (upstream 0.24.0
    /// #1558): an unfiltered search reads its window once, because every row the vector
    /// index returns is admissible.
    #[must_use]
    pub fn has_structured_filters(&self) -> bool {
        // A row-type restriction is a filter too: the reference restricts the source
        // type inside the vector index and widens the window until enough admitted
        // rows accumulate. Without this, a default entity-only search can lose every
        // entity row to observation/relation chunks crowding the first window.
        !self.entity_types.is_empty() || self.filter_requested()
    }
}

impl Default for VectorSearchOptions {
    fn default() -> Self {
        Self {
            min_similarity: DEFAULT_MIN_SIMILARITY,
            page: 1,
            page_size: 10,
            entity_types: vec![SearchItemType::Entity],
            permalink: None,
            permalink_match: None,
            title: None,
            note_types: Vec::new(),
            categories: Vec::new(),
            tags: Vec::new(),
            status: None,
            metadata_filters: Vec::new(),
            file_path_prefix: None,
            after_date: None,
            valid_at: None,
            valid_overlaps: None,
            time_kind: None,
        }
    }
}

impl VectorSearchOptions {
    /// Whether any row filter was requested.
    ///
    /// Mirrors the reference's `filter_requested` check, which decides whether the
    /// vector candidates get intersected with a filter-only FTS scan. `entity_types`
    /// is handled by the type filter on the ranked rows instead, which is equivalent:
    /// the scan's rows and the candidates share the same `(type, id)` space.
    pub fn filter_requested(&self) -> bool {
        self.permalink.is_some()
            || self.permalink_match.is_some()
            || self.title.is_some()
            || !self.note_types.is_empty()
            || !self.categories.is_empty()
            || !self.tags.is_empty()
            || self.status.is_some()
            || !self.metadata_filters.is_empty()
            || self.file_path_prefix.is_some()
            || self.after_date.is_some()
            || self.valid_at.is_some()
            || self.valid_overlaps.is_some()
            || self.time_kind.is_some()
    }

    /// The filter set as `search_text` options, for the filter-only scan.
    fn filter_options(&self) -> TextSearchOptions {
        TextSearchOptions {
            permalink: self.permalink.clone(),
            permalink_match: self.permalink_match.clone(),
            title: self.title.clone(),
            note_types: self.note_types.clone(),
            entity_types: self.entity_types.clone(),
            categories: self.categories.clone(),
            tags: self.tags.clone(),
            status: self.status.clone(),
            metadata_filters: self.metadata_filters.clone(),
            file_path_prefix: self.file_path_prefix.clone(),
            after_date: self.after_date.clone(),
            valid_at: self.valid_at.clone(),
            valid_overlaps: self.valid_overlaps.clone(),
            time_kind: self.time_kind,
            page: 1,
            page_size: VECTOR_FILTER_SCAN_LIMIT,
            query: None,
            relaxed_fallback: false,
        }
    }
}

/// Row cap for the filter-only scan the vector leg intersects against.
///
/// Reference `VECTOR_FILTER_SCAN_LIMIT`.
pub const VECTOR_FILTER_SCAN_LIMIT: u32 = 50_000;

/// One search row with its aggregated chunk matches.
#[derive(Debug, Clone, PartialEq)]
pub struct RowMatch {
    /// Owning search row.
    pub key: SearchKey,
    /// Best chunk similarity for the row.
    pub score: f32,
    /// Every matched chunk of the row as `(similarity, chunk_text)`.
    pub chunks: Vec<(f32, String)>,
}

/// Rank stored chunks and aggregate them per search row.
///
/// Mirrors the reference `vec0` KNN plus its Python-side aggregation: the `k`
/// nearest chunks by similarity (ties broken by entity id, then chunk key) are
/// grouped by their parsed `type:id:index` key, keeping the best similarity per row
/// and the matched chunks needed for `matched_chunk_text`.
pub fn aggregate_matches(
    chunks: &[VectorChunkRow],
    query_vector: &[f32],
    k: usize,
) -> Vec<RowMatch> {
    let mut scored: Vec<(f32, i64, &str, String)> = chunks
        .iter()
        .map(|chunk| {
            (
                // 相识度
                cosine_similarity(query_vector, &chunk.embedding),
                chunk.entity_id,
                chunk.row_key.as_str(),
                chunk.chunk_text.clone(),
            )
        })
        .collect();
    scored.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(right.2))
    });
    scored.truncate(k);

    aggregate_scored_matches(
        scored
            .into_iter()
            .map(|(score, _, row_key, chunk_text)| (row_key.to_owned(), score, chunk_text)),
    )
}

/// Aggregate scored chunks while preserving their encounter order.
fn aggregate_scored_matches(
    matches: impl IntoIterator<Item = (String, f32, String)>,
) -> Vec<RowMatch> {
    let mut order: Vec<SearchKey> = Vec::new();
    let mut rows: HashMap<SearchKey, RowMatch> = HashMap::new();
    for (row_key, score, chunk_text) in matches {
        let Some(key) = row_key_from_chunk_key(&row_key) else {
            continue;
        };
        let row = rows.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            RowMatch {
                key,
                score,
                chunks: Vec::new(),
            }
        });
        row.score = row.score.max(score);
        row.chunks.push((score, chunk_text));
    }
    order
        .into_iter()
        .filter_map(|key| rows.remove(&key))
        .collect()
}

/// Aggregate pre-scored `vec0` hits into the same `RowMatch` shape.
pub fn aggregate_vector_matches(matches: Vec<VectorMatchRow>) -> Vec<RowMatch> {
    aggregate_scored_matches(
        matches
            .into_iter()
            .map(|hit| (hit.row_key, hit.similarity, hit.chunk_text)),
    )
}

/// Candidate chunk window for a page (`semantic_vector_k` with ten times the page).
fn candidate_limit(limit: u32, offset: u32) -> u32 {
    limit
        .saturating_add(offset)
        .saturating_mul(10)
        .max(DEFAULT_VECTOR_CANDIDATES as u32)
}

/// Rank the stored index for one query, applying the similarity threshold.
async fn ranked_matches(
    store: &Store,
    project_id: i64,
    query_vector: &[f32],
    model: &str,
    k: usize,
    min_similarity: f32,
) -> Result<(Vec<RowMatch>, usize)> {
    // The reference executes KNN inside vec0, then groups the nearest chunks by
    // their search row in Python. `k` bounds the KNN window.
    let chunks = store
        .vector_knn(project_id, model, query_vector, k.min(MAX_VECTOR_K))
        .await?;
    let scanned_chunks = chunks.len();
    let mut matches = aggregate_vector_matches(chunks);
    if min_similarity > 0.0 {
        matches.retain(|row| row.score >= min_similarity);
    }
    // The reference sorts by score descending; `sort_by` is stable, so rows with
    // equal scores keep the first-seen (KNN) order.
    matches.sort_by(|left, right| right.score.total_cmp(&left.score));
    // Exhaustion is measured in chunks, not aggregated rows: one long note may fill a
    // chunk window with a single row, and comparing rows to the chunk budget would
    // stop widening while more rows sit just past the window (#1746).
    Ok((matches, scanned_chunks))
}

/// Read the nearest chunks and widen until `row_target` rows survive the filters.
///
/// Mirrors reference `_candidate_window`: an unfiltered search reads once; a filtered
/// one doubles the chunk window while it has too few admitted rows, the ranking has
/// more chunks than the window returned, and the scan limit is not reached.
async fn widened_matches(
    store: &Store,
    project_id: i64,
    query_vector: &[f32],
    model: &str,
    options: &VectorSearchOptions,
    initial_window: usize,
    row_target: usize,
) -> Result<Vec<RowMatch>> {
    let filtered = options.has_structured_filters();
    let mut window = initial_window.max(1);
    loop {
        let (raw, scanned_chunks) = ranked_matches(
            store,
            project_id,
            query_vector,
            model,
            window,
            options.min_similarity,
        )
        .await?;
        let exhausted = scanned_chunks < window || window >= VECTOR_FILTER_SCAN_LIMIT as usize;
        let admitted: Vec<RowMatch> = apply_row_filters(store, project_id, raw, options)
            .await?
            .into_iter()
            .filter(|row| type_allowed(&row.key.item_type, options))
            .collect();
        if !filtered || admitted.len() >= row_target || exhausted {
            return Ok(admitted);
        }
        window = (window * 2).min(VECTOR_FILTER_SCAN_LIMIT as usize);
    }
}

/// One row queued for hydration.
struct HydrationEntry {
    /// Owning search row.
    key: SearchKey,
    /// Score to report (similarity, or the fused hybrid score).
    score: f32,
    /// Matched chunks in descending similarity order.
    chunks: Vec<(f32, String)>,
    /// Whether a row without chunks reports its content snippet as `matched_chunk`
    /// (the reference does this for FTS-only rows inside a hybrid page).
    fallback_to_content: bool,
}

/// Hydrate entries into the reference result shape.
async fn hydrate_entries(
    store: &Store,
    project_id: i64,
    entries: Vec<HydrationEntry>,
) -> Result<Vec<SearchResult>> {
    let mut ids: Vec<i64> = entries.iter().map(|entry| entry.key.id).collect();
    ids.sort_unstable();
    ids.dedup();
    let rows = store.search_rows_by_ids(project_id, &ids).await?;
    let endpoint_ids: Vec<i64> = rows
        .iter()
        .flat_map(|row| [row.from_id, row.to_id])
        .flatten()
        .collect();
    let endpoints = store
        .entity_permalinks_and_external_ids(&endpoint_ids)
        .await?;
    let lookup: HashMap<(String, i64), &SearchRowView> = rows
        .iter()
        .map(|row| ((row.item_type.clone(), row.id), row))
        .collect();

    let mut results = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(row) = lookup.get(&(entry.key.item_type.clone(), entry.key.id)) else {
            continue;
        };
        let Some(item_type) = parse_item_type(&row.item_type) else {
            continue;
        };
        let mut chunks = entry.chunks;
        chunks.sort_by(|left, right| right.0.total_cmp(&left.0));
        let texts: Vec<String> = chunks.into_iter().map(|(_, text)| text).collect();
        let snippet = row.content_snippet.as_deref();
        let matched_chunk = matched_chunk_text(snippet, &texts).or_else(|| {
            (entry.fallback_to_content && !texts.is_empty())
                .then(|| snippet.map(str::to_owned))
                .flatten()
        });
        let hydration = entity_hydration(store, row.entity_id).await?;
        // Upstream 0.24.0 (#1455): report the snippet's real length and whether the
        // preview was cut, so a `compact` page stays honest about what it omits.
        let (content, content_length, content_truncated) = match snippet {
            Some(snippet) => {
                let (content, length) = truncate_content_with_length(snippet);
                (
                    Some(content),
                    Some(length),
                    Some(length > CONTENT_DISPLAY_LIMIT),
                )
            }
            None => (None, None, None),
        };
        results.push(SearchResult {
            title: row.title.clone().unwrap_or_default(),
            item_type,
            score: entry.score,
            entity: hydration.0,
            external_id: hydration.1,
            permalink: row.permalink.clone(),
            content,
            content_length,
            content_truncated,
            matched_chunk,
            file_path: row.file_path.clone(),
            metadata: row.metadata.as_deref().and_then(|raw| {
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw).ok()
            }),
            entity_id: row.entity_id,
            observation_id: (item_type == SearchItemType::Observation).then_some(row.id),
            relation_id: (item_type == SearchItemType::Relation).then_some(row.id),
            category: row.category.clone(),
            from_entity: row
                .from_id
                .and_then(|id| endpoints.get(&id))
                .and_then(|(permalink, _)| permalink.clone()),
            to_entity: row
                .to_id
                .and_then(|id| endpoints.get(&id))
                .and_then(|(permalink, _)| permalink.clone()),
            relation_type: row.relation_type.clone(),
            updated_at: row.updated_at.clone(),
        });
    }
    Ok(results)
}

/// Run one vector search page against the stored chunk index.
///
/// Semantic searches cannot be counted exactly, so the page is a probe: the caller
/// asks for `page_size + 1` rows, derives `has_more` from the extra row, and the
/// response reports `total = 0`, `total_is_exact = false` (reference behavior).
pub async fn search_vector(
    store: &Store,
    project_id: i64,
    query_vector: &[f32],
    model: &str,
    options: &VectorSearchOptions,
    rerank: Option<&RerankRequest<'_>>,
) -> Result<SearchPage> {
    let page = options.page.max(1);
    let page_size = options.page_size.max(1);
    // Both values are caller-controlled `u32`s. Saturate so a page far past the end is an
    // empty page rather than a panic or a wrapped offset.
    let offset = (page - 1).saturating_mul(page_size);
    let limit = page_size.saturating_add(1);

    // A reranker needs the whole candidate pool hydrated: it rescores the fixed prefix
    // and every row it returns has to exist, so the page cannot be sliced before it.
    let candidate_chunks = match rerank {
        Some(request) => rerank_candidate_limit(
            DEFAULT_VECTOR_K,
            request.candidates,
            limit as usize,
            offset as usize,
        ),
        None => candidate_limit(limit, offset) as usize,
    };
    // Upstream 0.24.0 (#1558): a filtered vector search over-fetches until the window
    // holds enough admitted rows. The vector index ranks by similarity alone, so a window
    // taken straight from it and filtered afterwards can hold few admitted rows while more
    // sit just past it — and the page comes back short although matches exist.
    //
    // The growth is bounded (a geometric ladder, the ranking exhausted, or the scan
    // limit), so an over-selective filter costs a few extra reads, not a scan of the
    // vault. Row types count as a filter: the reference restricts the source type
    // inside the vector index and widens until enough rows are admitted.
    let matches = widened_matches(
        store,
        project_id,
        query_vector,
        model,
        options,
        candidate_chunks,
        limit as usize + offset as usize,
    )
    .await?;

    let entries: Vec<HydrationEntry> = matches
        .into_iter()
        .map(|row| HydrationEntry {
            key: row.key,
            score: row.score,
            chunks: row.chunks,
            fallback_to_content: false,
        })
        .collect();
    let results = hydrate_entries(store, project_id, entries).await?;
    let mut results = match rerank {
        Some(request) => rerank_and_paginate(results, offset as usize, limit as usize, request)?,
        None => results
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect(),
    };
    let has_more = results.len() > page_size as usize;
    results.truncate(page_size as usize);
    Ok(SearchPage {
        results,
        total: 0,
        total_is_exact: false,
        has_more,
        current_page: page,
        page_size,
    })
}

/// Run one hybrid page: FTS and vector legs fused with the reference formula.
pub async fn search_hybrid(
    store: &Store,
    project_id: i64,
    text: &str,
    query_vector: &[f32],
    model: &str,
    options: &VectorSearchOptions,
    rerank: Option<&RerankRequest<'_>>,
) -> Result<SearchPage> {
    let page = options.page.max(1);
    let page_size = options.page_size.max(1);
    // Both values are caller-controlled `u32`s. Saturate so a page far past the end is an
    // empty page rather than a panic or a wrapped offset.
    let offset = (page - 1).saturating_mul(page_size);
    let limit = page_size.saturating_add(1);
    // With a reranker the fusion window is already sized for the pool plus its tail
    // headroom; without one the vector leg expands its own chunk pool.
    let candidate_window = match rerank {
        Some(request) => rerank_candidate_limit(
            DEFAULT_VECTOR_K,
            request.candidates,
            limit as usize,
            offset as usize,
        ) as u32,
        None => candidate_limit(limit, offset),
    };
    let vector_chunk_pool = if rerank.is_some() {
        candidate_window as usize
    } else {
        candidate_window as usize * 10
    };

    // The vector leg expands its chunk pool when no reranker narrows it
    // (`candidate_limit * 10`), then reports at most the fusion window. It uses the
    // same admission widening as a vector-only page: a hybrid search with the default
    // entity filter must not lose its entity rows to observation chunks.
    let vector_matches = widened_matches(
        store,
        project_id,
        query_vector,
        model,
        options,
        vector_chunk_pool,
        candidate_window as usize,
    )
    .await?;
    let vector_matches: Vec<RowMatch> = vector_matches
        .into_iter()
        .take(candidate_window as usize)
        .collect();
    let vector_scores: Vec<(SearchKey, f32)> = vector_matches
        .iter()
        .map(|row| (row.key.clone(), row.score))
        .collect();

    // The FTS leg carries the same filters natively (the reference passes them into
    // both legs; only the vector leg needs the extra intersection).
    let mut fts_options = options.filter_options();
    fts_options.query = Some(text.to_owned());
    fts_options.page = 1;
    fts_options.page_size = candidate_window;
    // 全文检索
    let fts_page = store.search_text(project_id, &fts_options).await?;
    let fts_raw: Vec<f32> = fts_page.results.iter().map(|result| result.score).collect();
    let normalized = normalize_fts_scores(&fts_raw);
    let fts_scores: Vec<(SearchKey, f32)> = fts_page
        .results
        .iter()
        .enumerate()
        .map(|(index, result)| {
            (
                SearchKey {
                    item_type: <&str>::from(result.item_type).to_owned(),
                    id: result
                        .relation_id
                        .or(result.observation_id)
                        .or(result.entity_id)
                        .unwrap_or_default(),
                },
                normalized.get(index).copied().unwrap_or_default(),
            )
        })
        .collect();

    // Index chunks by row once; fused keys are ordered, but finding their vector match
    // by scanning the full vector result for each key is quadratic in the candidate window.
    let chunks_by_key: HashMap<SearchKey, Vec<(f32, String)>> = vector_matches
        .into_iter()
        .map(|row| (row.key, row.chunks))
        .collect();
    // 融合全文检索和向量搜索的结果
    let fused = fuse_hybrid(&fts_scores, &vector_scores);
    let entries: Vec<HydrationEntry> = fused
        .into_iter()
        .map(|(key, score)| HydrationEntry {
            chunks: chunks_by_key.get(&key).cloned().unwrap_or_default(),
            key,
            score,
            fallback_to_content: true,
        })
        .collect();
    let results = hydrate_entries(store, project_id, entries).await?;
    let mut page_results = match rerank {
        Some(request) => rerank_and_paginate(results, offset as usize, limit as usize, request)?,
        None => results
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect(),
    };
    let has_more = page_results.len() > page_size as usize;
    page_results.truncate(page_size as usize);
    Ok(SearchPage {
        results: page_results,
        total: 0,
        total_is_exact: false,
        has_more,
        current_page: page,
        page_size,
    })
}

fn type_allowed(item_type: &str, options: &VectorSearchOptions) -> bool {
    options.entity_types.is_empty()
        || options
            .entity_types
            .iter()
            .any(|allowed| <&str>::from(*allowed) == item_type)
}

/// Keep only the ranked rows a filter-only scan also returns.
///
/// Mirrors the reference: when any row filter is requested, the vector candidates are
/// intersected with a filter-only FTS scan keyed on `(type, id)` — reusing the text
/// path's filter semantics (including the legacy note-type spellings) — and the
/// similarity ordering of the survivors is preserved.
async fn apply_row_filters(
    store: &Store,
    project_id: i64,
    matches: Vec<RowMatch>,
    options: &VectorSearchOptions,
) -> Result<Vec<RowMatch>> {
    if !options.filter_requested() {
        return Ok(matches);
    }
    // Ask the text filter set directly which candidates it admits. Paging a
    // filter-only scan capped at 50,000 rows could silently drop a match on a large
    // or heavily filtered vault.
    let candidates: Vec<(String, i64)> = matches
        .iter()
        .map(|row| (row.key.item_type.clone(), row.key.id))
        .collect();
    let allowed = store
        .filter_admitted_keys(project_id, &options.filter_options(), &candidates)
        .await?;
    Ok(matches
        .into_iter()
        .filter(|row| allowed.contains(&(row.key.item_type.clone(), row.key.id)))
        .collect())
}

fn parse_item_type(value: &str) -> Option<SearchItemType> {
    value.parse().ok()
}

/// `(permalink, external_id)` for one entity, when the row has an owning entity.
async fn entity_hydration(
    store: &Store,
    entity_id: Option<i64>,
) -> Result<(Option<String>, Option<String>)> {
    let Some(entity_id) = entity_id else {
        return Ok((None, None));
    };
    let lookup = store
        .entity_permalinks_and_external_ids(&[entity_id])
        .await?;
    Ok(lookup
        .get(&entity_id)
        .map_or((None, None), |(permalink, external)| {
            (permalink.clone(), Some(external.clone()))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chunk for `row_key`, content-addressed so the key does not name the row.
    fn chunk(row_key: &str, chunk_text: &str) -> ChunkRecord {
        let source_hash = format!("hash-{}", chunk_text.len());
        ChunkRecord {
            chunk_key: format!(
                "{}:{source_hash}:0",
                row_key.split(':').next().unwrap_or("")
            ),
            row_key: row_key.to_owned(),
            chunk_text: chunk_text.to_owned(),
            source_hash,
        }
    }

    #[test]
    fn row_keys_parse_into_search_row_keys() {
        let key = row_key_from_chunk_key("relation:12").expect("key");
        assert_eq!(key.item_type, "relation");
        assert_eq!(key.id, 12);
        assert!(row_key_from_chunk_key("entity:not-a-number").is_none());
        assert!(row_key_from_chunk_key("entity").is_none());
        // A content-addressed chunk key is no longer a row key: its second segment is a
        // hash, so treating it as one would invent a row that does not exist.
        assert!(row_key_from_chunk_key("entity:9f8e7d6c:0").is_none());
    }

    #[test]
    fn rank_chunks_keeps_the_best_chunk_per_row() {
        // Row identity comes from `row_key`; the chunk key is content-addressed, so two
        // chunks of one row share the type but never a key.
        let chunks = vec![
            chunk("entity:1", "weak"),
            chunk("entity:1", "strong"),
            chunk("entity:2", "mid"),
        ];
        let mut vectors = HashMap::new();
        vectors.insert(chunks[0].chunk_key.clone(), vec![0.6, 0.8]);
        vectors.insert(chunks[1].chunk_key.clone(), vec![1.0, 0.0]);
        vectors.insert(chunks[2].chunk_key.clone(), vec![0.9, 0.1]);

        let ranked = rank_chunks(&chunks, &vectors, &[1.0, 0.0], 0.55, 10);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].key.id, 1);
        assert!(ranked[0].score > ranked[1].score);
        assert_eq!(ranked[0].chunk_key, chunks[1].chunk_key, "best chunk wins");

        let filtered = rank_chunks(&chunks, &vectors, &[0.0, 1.0], 0.95, 10);
        assert!(filtered.is_empty(), "threshold filters weak chunks");
    }

    #[test]
    fn normalize_fts_scores_uses_the_page_maximum() {
        let normalized = normalize_fts_scores(&[-4.0, -2.0, -1.0]);
        assert!((normalized[0] - 1.0).abs() < 1e-6);
        assert!((normalized[1] - 0.5).abs() < 1e-6);
        assert!((normalized[2] - 0.25).abs() < 1e-6);
        assert!(normalize_fts_scores(&[]).is_empty());
    }

    #[test]
    fn fuse_hybrid_rewards_dual_source_rows() {
        let key = SearchKey {
            item_type: "entity".to_owned(),
            id: 7,
        };
        let fts_only = SearchKey {
            item_type: "entity".to_owned(),
            id: 8,
        };
        let fused = fuse_hybrid(
            &[(key.clone(), 0.5), (fts_only.clone(), 0.25)],
            &[(key.clone(), 1.0)],
        );
        assert_eq!(fused.len(), 2);
        assert_eq!(fused[0].0, key);
        assert!((fused[0].1 - (1.0 + FUSION_BONUS * 0.5)).abs() < 1e-6);
        assert_eq!(fused[1].0, fts_only);
        assert!(
            (fused[1].1 - 0.25).abs() < 1e-6,
            "single-source keeps its score"
        );
    }

    #[test]
    fn matched_chunk_switches_on_note_size() {
        let small = vec!["chunk one".to_owned()];
        assert_eq!(
            matched_chunk_text(Some("short body"), &small).as_deref(),
            Some("short body"),
            "small notes report their body"
        );
        let long = "x".repeat(SMALL_NOTE_CONTENT_LIMIT + 1);
        let chunks: Vec<String> = (0..6).map(|index| format!("chunk {index}")).collect();
        let matched = matched_chunk_text(Some(&long), &chunks).expect("matched");
        assert_eq!(matched.matches("chunk ").count(), TOP_CHUNKS_PER_RESULT);
        assert!(matched.contains("\n---\n"));
    }
}
