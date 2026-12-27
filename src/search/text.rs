//! FTS5 text search with reference-compatible filters, ordering, and pagination.
//!
//! The reference runs text search directly against the FTS5 table (no join) and
//! filters on entity columns through subqueries, because column-scoped `MATCH`
//! cannot be combined with a join in the same query level. `entity`/`external_id`
//! are filled in afterwards with a lookup.

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Map, Value as JsonValue};

use crate::domain::search::{SearchItemType, SearchResult};
use crate::error::{Error, Result};
use crate::search::query::{
    prepare_fts_query, prepare_single_term, prepare_title_query, relaxed_query,
};

/// Maximum display length of the reference `content` field.
pub(crate) const CONTENT_DISPLAY_LIMIT: usize = 4000;

/// Options for one text-search page.
#[derive(Debug, Clone)]
pub struct TextSearchOptions {
    /// Full-text query.
    pub query: Option<String>,
    /// Exact permalink filter.
    pub permalink: Option<String>,
    /// Glob permalink filter (`*` supported).
    pub permalink_match: Option<String>,
    /// Title substring filter.
    pub title: Option<String>,
    /// Note type filter (frontmatter `type`, case-insensitive).
    pub note_types: Vec<String>,
    /// Indexed row type filter (defaults to entity rows, like `search_notes`).
    pub entity_types: Vec<SearchItemType>,
    /// Observation category filter.
    pub categories: Vec<String>,
    /// Frontmatter/observation tag filter.
    pub tags: Vec<String>,
    /// Frontmatter `status` filter.
    pub status: Option<String>,
    /// Additional frontmatter filters, with operators (upstream 0.24.0 #1676).
    ///
    /// The legacy `key -> value` map is accepted too: every entry becomes an exact
    /// match, which is what the pre-0.24 surface meant.
    pub metadata_filters: Vec<crate::search::filters::FieldFilter>,
    /// Restrict to a file-path subtree (`find(meta=..., path=...)`).
    pub file_path_prefix: Option<String>,
    /// Whether a zero-result query retries a relaxed form (reference `search_text`).
    pub relaxed_fallback: bool,
    /// Only rows updated after this timestamp.
    pub after_date: Option<String>,
    /// Only observations whose valid-time range covers this instant (upstream 0.24.0
    /// #1426).
    pub valid_at: Option<String>,
    /// Only observations whose valid-time range overlaps `[start, end)`.
    pub valid_overlaps: Option<(String, String)>,
    /// Only observations of this time kind (`effective`, `valid`, ...).
    pub time_kind: Option<crate::domain::valid_time::TimeKind>,
    /// One-based page number.
    pub page: u32,
    /// Page size.
    pub page_size: u32,
}

impl Default for TextSearchOptions {
    fn default() -> Self {
        Self {
            query: None,
            permalink: None,
            permalink_match: None,
            title: None,
            note_types: Vec::new(),
            entity_types: vec![SearchItemType::Entity],
            categories: Vec::new(),
            tags: Vec::new(),
            status: None,
            metadata_filters: Vec::new(),
            file_path_prefix: None,
            relaxed_fallback: true,
            after_date: None,
            valid_at: None,
            valid_overlaps: None,
            time_kind: None,
            page: 1,
            page_size: 10,
        }
    }
}

/// Normalize a `file_path_prefix` the way the reference search validator does:
/// root spellings (`""`, `/`, `.`, `./`) mean no scope; the rest is a slash-trimmed path.
pub fn normalize_file_path_prefix(prefix: Option<&str>) -> Option<String> {
    let trimmed = prefix?.trim().replace('\\', "/");
    let mut value = trimmed.as_str();
    loop {
        if let Some(rest) = value.strip_prefix("./") {
            value = rest;
        } else if let Some(rest) = value.strip_prefix('/') {
            value = rest;
        } else {
            break;
        }
    }
    let value = value.trim_end_matches('/');
    (!value.is_empty() && value != ".").then(|| value.to_owned())
}

/// The implicit `entity_types` default for a query.
///
/// The reference applies this after deciding a request has criteria: entity rows
/// otherwise, but **observation** rows when a category filter was supplied, because
/// categories only exist on observation rows — defaulting to entity rows would AND the
/// category against a `NULL` column and return nothing.
pub fn default_entity_types(categories: &[String]) -> Vec<SearchItemType> {
    if categories.is_empty() {
        vec![SearchItemType::Entity]
    } else {
        vec![SearchItemType::Observation]
    }
}

/// The implicit row scope for a search, given its filters.
///
/// Upstream 0.24.0 (#1426): a category filter scopes to observation rows because
/// categories only exist there, and a valid-time filter does the same for the same reason —
/// an observation's range lives on the observation row. Any explicit `entity_types` still
/// wins.
#[must_use]
pub fn implicit_entity_types(
    categories: &[String],
    valid_at: Option<&str>,
    valid_overlaps: Option<&(String, String)>,
    time_kind: Option<crate::domain::valid_time::TimeKind>,
) -> Vec<SearchItemType> {
    if !categories.is_empty()
        || valid_at.is_some()
        || valid_overlaps.is_some()
        || time_kind.is_some()
    {
        vec![SearchItemType::Observation]
    } else {
        vec![SearchItemType::Entity]
    }
}

/// One page of search results.
#[derive(Debug, Clone)]
pub struct SearchPage {
    /// Result rows in reference order.
    pub results: Vec<SearchResult>,
    /// Total matching rows.
    pub total: usize,
    /// Whether the total is exact.
    pub total_is_exact: bool,
    /// Whether more rows exist after this page.
    pub has_more: bool,
    /// Echoed page number.
    pub current_page: u32,
    /// Echoed page size.
    pub page_size: u32,
}

/// Run a text search against the derived index.
pub fn search_text(
    conn: &Connection,
    project_id: i64,
    options: &TextSearchOptions,
) -> Result<SearchPage> {
    let page = options.page.max(1);
    let page_size = options.page_size.max(1);

    let (strict, script_query) = options
        .query
        .as_deref()
        .and_then(crate::search::query::prepare_script_query_with_classification)
        .map_or_else(
            || (options.query.as_deref().and_then(prepare_fts_query), false),
            |(prepared, script_query)| (Some(prepared), script_query),
        );
    let result = run_query(
        conn,
        project_id,
        options,
        strict.as_deref(),
        page,
        page_size,
        script_query,
    )?;
    if result.total == 0
        && options.relaxed_fallback
        && let Some(input) = options.query.as_deref()
        && let Some(relaxed) = relaxed_query(input)
    {
        return run_query(
            conn,
            project_id,
            options,
            Some(&relaxed),
            page,
            page_size,
            false,
        );
    }
    Ok(result)
}

/// Which of `candidates` a filter-only query admits.
///
/// The vector leg intersects its ranked rows with the text filters. Asking for the
/// filter-matched rows directly — instead of paging a 50,000-row filter scan — means a
/// candidate is never dropped merely because the vault has more filtered rows than one
/// page (#1431/#1746).
pub(crate) fn filter_scan_keys(
    conn: &Connection,
    project_id: i64,
    options: &TextSearchOptions,
    candidates: &[(String, i64)],
) -> Result<HashSet<(String, i64)>> {
    let mut allowed = HashSet::new();
    // Keep the SQL statement and its bind list bounded; candidate ids are already
    // batched by the caller's window.
    const BATCH: usize = 400;
    for batch in candidates.chunks(BATCH) {
        let (clause, mut params) =
            build_filters_with_column(project_id, options, None, None, false)?;
        let mut predicates = Vec::with_capacity(batch.len());
        for (item_type, id) in batch {
            predicates.push("(search_index.type = ? AND search_index.id = ?)");
            params.push(Value::Text(item_type.clone()));
            params.push(Value::Integer(*id));
        }
        let sql = format!(
            "SELECT search_index.type, search_index.id FROM search_index \
             WHERE ({clause}) AND ({})",
            predicates.join(" OR ")
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(params.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            allowed.insert(row?);
        }
    }
    Ok(allowed)
}

fn run_query(
    conn: &Connection,
    project_id: i64,
    options: &TextSearchOptions,
    match_query: Option<&str>,
    page: u32,
    page_size: u32,
    script_query: bool,
) -> Result<SearchPage> {
    run_query_with_match(
        conn,
        project_id,
        options,
        match_query,
        None,
        page,
        page_size,
        script_query,
    )
}

/// Run one page, optionally against the `cjk_grams` column instead of the word columns.
///
/// `match_column` names the column the `MATCH` predicate targets; `None` keeps the
/// historical word-index shape. Everything else — filters, ordering, pagination, the
/// content-length fields — is shared, so the two legs cannot drift.
// The MATCH target is a separate axis from paging; folding it into `options` would
// make the two legs harder to compare, which is the property this helper protects.
#[allow(clippy::too_many_arguments)]
fn run_query_with_match(
    conn: &Connection,
    project_id: i64,
    options: &TextSearchOptions,
    match_query: Option<&str>,
    match_column: Option<&str>,
    page: u32,
    page_size: u32,
    script_query: bool,
) -> Result<SearchPage> {
    let (where_clause, mut params) =
        build_filters_with_column(project_id, options, match_query, match_column, script_query)?;
    let from_clause = "FROM search_index";

    let count_sql = format!("SELECT count(*) {from_clause} WHERE {where_clause}");
    let total: i64 = conn.query_row(&count_sql, params_from_iter(params.iter()), |row| {
        row.get(0)
    })?;

    let has_match = match_query.is_some() || options.title.is_some();
    let score_expr = if has_match {
        "bm25(search_index)"
    } else {
        "0.0"
    };
    let order_clause = if has_match {
        if options.after_date.is_some() {
            "score ASC, search_index.updated_at DESC"
        } else {
            "score ASC"
        }
    } else {
        "search_index.updated_at DESC"
    };

    // `page` and `page_size` arrive from an MCP caller as `u32`, and their product can
    // exceed `i64::MAX`. Saturate rather than panic: an offset that large serves an empty
    // page, which is what the reference's unbounded integer paging does.
    let offset = i64::from(page.saturating_sub(1)).saturating_mul(i64::from(page_size));
    let sql = format!(
        "SELECT search_index.id, search_index.title, search_index.type, search_index.permalink,
                search_index.file_path, search_index.content_snippet, search_index.metadata,
                search_index.entity_id, search_index.category, search_index.relation_type,
                search_index.updated_at, {score_expr} AS score,
                search_index.from_id, search_index.to_id
         {from_clause}
         WHERE {where_clause}
         ORDER BY {order_clause}
         LIMIT ? OFFSET ?"
    );
    params.push(Value::Integer(i64::from(page_size)));
    params.push(Value::Integer(offset));

    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(params_from_iter(params.iter()), |row| {
        Ok(RawRow {
            id: row.get(0)?,
            title: row.get(1)?,
            item_type: row.get(2)?,
            permalink: row.get(3)?,
            file_path: row.get(4)?,
            snippet: row.get(5)?,
            metadata: row.get(6)?,
            entity_id: row.get(7)?,
            category: row.get(8)?,
            relation_type: row.get(9)?,
            updated_at: row.get(10)?,
            score: row.get(11)?,
            from_id: row.get(12)?,
            to_id: row.get(13)?,
        })
    })?;
    let raw_rows = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    drop(statement);

    let entity_ids: Vec<i64> = raw_rows
        .iter()
        .flat_map(|row| [row.entity_id, row.from_id, row.to_id])
        .flatten()
        .collect();
    let entity_info = lookup_entities(conn, &entity_ids)?;

    let mut results = Vec::with_capacity(raw_rows.len());
    for row in &raw_rows {
        let parsed_type =
            row.item_type
                .parse::<SearchItemType>()
                .map_err(|_| Error::Frontmatter {
                    message: format!("unknown search row type: {}", row.item_type),
                })?;
        let (entity_permalink, entity_external_id) = row
            .entity_id
            .and_then(|id| entity_info.get(&id).cloned())
            .unwrap_or_default();
        // Upstream 0.24.0 (#1455): a result says how long the whole note is and whether
        // `content` is only a prefix of it, so a caller can decide to read the note
        // instead of trusting a truncated preview.
        let (content, content_length, content_truncated) = match row.snippet.as_deref() {
            Some(snippet) => {
                let (content, length) = truncate_content_with_length(snippet);
                let truncated = length > CONTENT_DISPLAY_LIMIT;
                (Some(content), Some(length), Some(truncated))
            }
            None => (None, None, None),
        };
        results.push(SearchResult {
            title: row.title.clone().unwrap_or_default(),
            item_type: parsed_type,
            score: row.score as f32,
            entity: entity_permalink,
            external_id: entity_external_id,
            permalink: row.permalink.clone(),
            content: content.clone(),
            content_length,
            content_truncated,
            // The reference only fills `matched_chunk` for vector/hybrid hits; FTS
            // results omit the field entirely.
            matched_chunk: None,
            file_path: row.file_path.clone(),
            updated_at: row.updated_at.clone(),
            metadata: row
                .metadata
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Map<String, JsonValue>>(raw).ok()),
            entity_id: row.entity_id,
            observation_id: (parsed_type == SearchItemType::Observation).then_some(row.id),
            relation_id: (parsed_type == SearchItemType::Relation).then_some(row.id),
            category: row.category.clone(),
            from_entity: row
                .from_id
                .and_then(|id| entity_info.get(&id))
                .and_then(|(permalink, _)| permalink.clone()),
            to_entity: row
                .to_id
                .and_then(|id| entity_info.get(&id))
                .and_then(|(permalink, _)| permalink.clone()),
            relation_type: row.relation_type.clone(),
        });
    }

    let total = usize::try_from(total).unwrap_or(usize::MAX);
    let has_more = (offset as usize + results.len()) < total;
    Ok(SearchPage {
        results,
        total,
        total_is_exact: true,
        has_more,
        current_page: page,
        page_size,
    })
}

struct RawRow {
    id: i64,
    title: Option<String>,
    item_type: String,
    permalink: Option<String>,
    file_path: String,
    snippet: Option<String>,
    metadata: Option<String>,
    entity_id: Option<i64>,
    category: Option<String>,
    relation_type: Option<String>,
    updated_at: Option<String>,
    from_id: Option<i64>,
    to_id: Option<i64>,
    score: f64,
}

/// Truncate a snippet to the reference display limit and return its full character count.
pub(crate) fn truncate_content_with_length(text: &str) -> (String, usize) {
    let mut displayed = String::new();
    let mut length = 0;
    for character in text.chars() {
        length += 1;
        if length <= CONTENT_DISPLAY_LIMIT {
            displayed.push(character);
        }
    }
    if length <= CONTENT_DISPLAY_LIMIT {
        (text.to_owned(), length)
    } else {
        (displayed, length)
    }
}

/// `(permalink, external_id)` for one entity.
type EntityInfo = (Option<String>, Option<String>);

fn lookup_entities(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, EntityInfo>> {
    let mut info = HashMap::new();
    let mut unique: Vec<i64> = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    for id in unique {
        let row = conn
            .query_row(
                "SELECT permalink, external_id FROM entity WHERE id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                },
            )
            .ok();
        if let Some(value) = row {
            info.insert(id, value);
        }
    }
    Ok(info)
}

/// One `MATCH` predicate, kept symbolic until every filter is known.
///
/// FTS5 rejects a query that puts an OR-connected `MATCH` group beside a second `MATCH`
/// constraint ("unable to use function MATCH in the requested context"), which is what
/// `--title`/`--permalink-match` combined with a text query used to produce. Collecting
/// the legs first lets [`match_filter`] decide between the historical one-clause form and
/// a single table-level `MATCH`.
enum MatchPredicate {
    /// The text leg, which the reference scopes to three columns with OR.
    Text(String),
    /// A title-only leg.
    Title(String),
    /// A single-term permalink leg.
    Permalink(String),
}

impl MatchPredicate {
    /// The FTS5 expression reproducing this leg's scope inside a shared `MATCH`.
    fn fts_expression(&self) -> String {
        match self {
            Self::Text(query) => format!("{{title content_stems content_snippet}} : ({query})"),
            Self::Title(title) => format!("{{title}} : ({title})"),
            Self::Permalink(permalink) => format!("{{permalink}} : ({permalink})"),
        }
    }
}

/// Fold the collected predicates into one WHERE fragment plus its parameters.
///
/// A single predicate keeps the SQL the goldens pin verbatim. Two or more become one
/// `search_index MATCH ?` whose column filters (`{title} : (…)`) carry the scopes the
/// separate clauses carried, because FTS5 only accepts that shape.
/// Fold predicates into a WHERE fragment, optionally targeting one named column.
///
/// A `Some(column)` makes every text leg a `column MATCH ?`, which is how the `cjk_grams`
/// retry runs: the n-gram terms only exist in that column, so pointing the ordinary
/// three-column OR at them would match nothing.
fn match_filter_with_column(
    predicates: &[MatchPredicate],
    options: &TextSearchOptions,
    match_column: Option<&str>,
    script_query: bool,
) -> Option<(String, Vec<Value>)> {
    if let Some(column) = match_column {
        let query = predicates.iter().find_map(|predicate| match predicate {
            MatchPredicate::Text(query) => Some(query.clone()),
            _ => None,
        })?;
        return Some((
            format!("search_index.{column} MATCH ?"),
            vec![Value::Text(query)],
        ));
    }
    match predicates {
        [] => None,
        [MatchPredicate::Text(query)] => {
            // Upstream 0.24.0 (#1683): a boolean query must be evaluated over the whole
            // note. The three-column OR form evaluates `NOT` per column, so
            // `coffee NOT pour` matched a note whose *title* has "coffee" and whose
            // *body* has "pour" — the exclusion applied to each column separately and
            // never to the note.
            //
            // The check is on the caller's own query, not on the prepared expression:
            // the *relaxed* fallback is itself an `a* OR b*` disjunction, so testing the
            // prepared text would route every relaxed search through this branch and
            // change its scores. `options.query` is the raw input.
            //
            // A script query is one table-level expression by construction: it combines
            // the word columns and `cjk_grams` with AND.
            let table_level = script_query
                || options
                    .query
                    .as_deref()
                    .is_some_and(has_user_boolean_operator);
            if table_level {
                return Some((
                    "search_index MATCH ?".to_owned(),
                    vec![Value::Text(query.clone())],
                ));
            }
            Some((
                "(search_index.title MATCH ? OR search_index.content_stems MATCH ? OR \
                 search_index.content_snippet MATCH ?)"
                    .to_owned(),
                vec![Value::Text(query.clone()); 3],
            ))
        }
        [MatchPredicate::Title(title)] => Some((
            "search_index.title MATCH ?".to_owned(),
            vec![Value::Text(title.clone())],
        )),
        [MatchPredicate::Permalink(permalink)] => Some((
            "search_index.permalink MATCH ?".to_owned(),
            vec![Value::Text(permalink.clone())],
        )),
        many => {
            let expression = many
                .iter()
                .map(MatchPredicate::fts_expression)
                .collect::<Vec<_>>()
                .join(" AND ");
            Some((
                "search_index MATCH ?".to_owned(),
                vec![Value::Text(expression)],
            ))
        }
    }
}

/// Whether the caller's own query carries an FTS5 boolean operator.
///
/// Distinct from [`crate::search::query::has_boolean_operators`], which also matches the
/// ` OR ` the *relaxed* fallback joins its terms with. Only the caller's text decides
/// whether the boolean path applies.
fn has_user_boolean_operator(query: &str) -> bool {
    [" AND ", " OR ", " NOT "]
        .iter()
        .any(|op| format!(" {query} ").contains(op))
}

/// Compile the WHERE clause, optionally pointing the text `MATCH` at `cjk_grams`.
fn build_filters_with_column(
    project_id: i64,
    options: &TextSearchOptions,
    match_query: Option<&str>,
    match_column: Option<&str>,
    script_query: bool,
) -> Result<(String, Vec<Value>)> {
    let mut clauses = vec!["search_index.project_id = ?".to_owned()];
    let mut params: Vec<Value> = vec![Value::Integer(project_id)];
    let mut matches: Vec<MatchPredicate> = Vec::new();

    if let Some(query) = match_query {
        matches.push(MatchPredicate::Text(query.to_owned()));
    }

    // Upstream 0.24.0 (#1426): a valid-time filter can only match observation rows, so it
    // implies them the same way a category filter does. Without this the default
    // `entity`-only scope would make every time filter match nothing.
    let time_filtered = options.valid_at.is_some()
        || options.valid_overlaps.is_some()
        || options.time_kind.is_some();
    let entity_types: Vec<&str> = if !options.entity_types.is_empty() {
        options
            .entity_types
            .iter()
            .map(|item| <&str>::from(*item))
            .collect()
    } else if time_filtered {
        vec!["observation"]
    } else {
        vec!["entity"]
    };

    clauses.push(format!(
        "search_index.type IN ({})",
        placeholders(entity_types.len())
    ));
    params.extend(
        entity_types
            .iter()
            .map(|value| Value::Text((*value).to_owned())),
    );

    if !options.note_types.is_empty() {
        // Reference `build_note_type_predicate`: resolve the owning note for every row
        // type, so a note-type filter still matches observations and relations.
        clauses.push(format!(
            "(search_index.project_id, search_index.entity_id) IN (\
                SELECT project_id, id FROM search_index \
                 WHERE type = 'entity' AND project_id = ? \
                   AND LOWER(json_extract(metadata, '$.note_type')) IN ({}))",
            placeholders(options.note_types.len())
        ));
        params.push(Value::Integer(project_id));
        params.extend(
            options
                .note_types
                .iter()
                .map(|value| Value::Text(value.to_lowercase())),
        );
    }

    if !options.categories.is_empty() {
        clauses.push(format!(
            "search_index.category IN ({})",
            placeholders(options.categories.len())
        ));
        params.extend(options.categories.iter().cloned().map(Value::Text));
    }

    if !options.tags.is_empty() {
        // Reference merges `tags` into the metadata filters: every requested tag must
        // be present on the owning note's frontmatter (an observation's inline tags
        // are not a substitute).
        let mut conditions = Vec::with_capacity(options.tags.len());
        for _ in &options.tags {
            conditions.push(
                "EXISTS (SELECT 1 FROM json_each(\
                 COALESCE(json_extract(entity_metadata, '$.tags'), '[]')) \
                 WHERE json_each.value = ?)"
                    .to_owned(),
            );
        }
        clauses.push(format!(
            "search_index.entity_id IN (SELECT id FROM entity \
             WHERE project_id = ? AND {})",
            conditions.join(" AND ")
        ));
        params.push(Value::Integer(project_id));
        params.extend(options.tags.iter().cloned().map(Value::Text));
    }

    if let Some(status) = &options.status {
        clauses.push(
            "search_index.entity_id IN (SELECT id FROM entity WHERE project_id = ? \
             AND json_extract(entity_metadata, '$.status') = ?)"
                .to_owned(),
        );
        params.push(Value::Integer(project_id));
        params.push(Value::Text(status.clone()));
    }

    // Upstream 0.24.0 (#1676): each field filter compiles to its own comparison, and
    // several operators on one field AND together. The subquery keeps the filter scoped
    // to this project and to entity rows.
    for filter in &options.metadata_filters {
        let compiled = crate::search::filters::compile_field_filter(filter)?;
        clauses.push(format!(
            "search_index.entity_id IN (SELECT id FROM entity WHERE project_id = ? \
             AND {})",
            compiled.sql
        ));
        params.push(Value::Integer(project_id));
        params.extend(compiled.params);
    }

    if let Some(prefix) = normalize_file_path_prefix(options.file_path_prefix.as_deref()) {
        let escaped = prefix
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        clauses.push(
            "(search_index.file_path = ? OR search_index.file_path LIKE ? ESCAPE '\\')".to_owned(),
        );
        params.push(Value::Text(prefix));
        params.push(Value::Text(format!("{escaped}/%")));
    }

    if let Some(title) = &options.title
        && let Some(prepared) = prepare_title_query(title)
    {
        matches.push(MatchPredicate::Title(prepared));
    }

    if let Some(permalink) = &options.permalink {
        clauses.push("search_index.permalink = ?".to_owned());
        params.push(Value::Text(permalink.clone()));
    }

    if let Some(permalink_match) = &options.permalink_match {
        let pattern = permalink_match.to_lowercase();
        if pattern.contains('*') {
            clauses.push("search_index.permalink GLOB ?".to_owned());
            params.push(Value::Text(pattern));
        } else if pattern.contains('/') {
            clauses.push("search_index.permalink = ?".to_owned());
            params.push(Value::Text(pattern));
        } else {
            matches.push(MatchPredicate::Permalink(prepare_single_term(
                &pattern, false,
            )));
        }
    }

    if let Some(after_date) = &options.after_date {
        clauses.push("datetime(search_index.updated_at) > datetime(?)".to_owned());
        params.push(Value::Text(after_date.clone()));
    }

    // Upstream 0.24.0 (#1426): valid-time filters apply to observation rows, whose range
    // lives in the `observation` table. A search that filters by time therefore implies
    // observation rows, the same way a category filter does.
    if options.valid_at.is_some() || options.valid_overlaps.is_some() || options.time_kind.is_some()
    {
        // The row type is already constrained to `observation` above, so these predicates
        // only have to match the observation's own range.
        if let Some(instant) = &options.valid_at {
            // Half-open: `start <= instant < end`. An instant-valued qualifier stores the
            // same value twice, so it covers exactly that one day.
            clauses.push(
                "search_index.id IN (SELECT id FROM observation \
                 WHERE valid_start IS NOT NULL AND valid_start <= ? AND valid_end > ?)"
                    .to_owned(),
            );
            params.push(Value::Text(instant.clone()));
            params.push(Value::Text(instant.clone()));
        }
        if let Some((start, end)) = &options.valid_overlaps {
            clauses.push(
                "search_index.id IN (SELECT id FROM observation \
                 WHERE valid_start IS NOT NULL AND valid_start < ? AND valid_end > ?)"
                    .to_owned(),
            );
            params.push(Value::Text(end.clone()));
            params.push(Value::Text(start.clone()));
        }
        if let Some(kind) = options.time_kind {
            clauses.push(
                "search_index.id IN (SELECT id FROM observation WHERE time_kind = ?)".to_owned(),
            );
            params.push(Value::Text(kind.as_str().to_owned()));
        }
    }

    if let Some((clause, match_params)) =
        match_filter_with_column(&matches, options, match_column, script_query)
    {
        // The MATCH predicate sits directly after the project filter, so its parameters
        // sit directly after the project id.
        clauses.insert(1, clause);
        params.splice(1..1, match_params);
    }

    Ok((clauses.join(" AND "), params))
}

fn placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One exact-match filter, built the way the MCP layer builds it.
    fn exact_filter(key: &str, value: &str) -> crate::search::filters::FieldFilter {
        crate::search::filters::FieldFilter {
            key: key.to_owned(),
            ops: vec![crate::search::filters::FilterOp::Eq(
                serde_json::Value::String(value.to_owned()),
            )],
        }
    }

    #[test]
    fn filter_sql_defaults_to_entity_rows() {
        let (clause, params) =
            build_filters_with_column(1, &TextSearchOptions::default(), None, None, false)
                .expect("filters");
        assert!(clause.contains("search_index.type IN (?)"));
        assert_eq!(params[0], Value::Integer(1));
        assert_eq!(params[1], Value::Text("entity".to_owned()));
    }

    #[test]
    fn a_boolean_query_uses_one_table_level_match() {
        // Upstream 0.24.0 (#1683): `NOT` must apply to the whole note, not per column.
        let options = TextSearchOptions {
            query: Some("coffee NOT pour".to_owned()),
            ..TextSearchOptions::default()
        };
        let (clause, params) =
            build_filters_with_column(1, &options, Some("coffee* NOT pour*"), None, false)
                .expect("filters");
        assert_eq!(clause.matches("MATCH").count(), 1, "{clause}");
        assert!(clause.contains("search_index MATCH ?"), "{clause}");
        assert!(!clause.contains("content_stems MATCH"), "{clause}");
        assert!(params.contains(&Value::Text("coffee* NOT pour*".to_owned())));
    }

    #[test]
    fn a_non_boolean_query_keeps_the_column_scoped_or() {
        let options = TextSearchOptions {
            query: Some("rust".to_owned()),
            ..TextSearchOptions::default()
        };
        let (clause, _) =
            build_filters_with_column(1, &options, Some("rust*"), None, false).expect("filters");
        assert!(clause.contains("search_index.title MATCH ?"), "{clause}");
        assert!(clause.contains("content_stems MATCH"), "{clause}");
    }

    #[test]
    fn a_metadata_filter_compiles_to_an_exact_match() {
        let options = TextSearchOptions {
            metadata_filters: vec![exact_filter("status", "active")],
            ..TextSearchOptions::default()
        };
        let (clause, params) =
            build_filters_with_column(1, &options, None, None, false).expect("filters");
        assert!(
            clause.contains("json_extract(entity_metadata, ?) = ?"),
            "{clause}"
        );
        // The path is a bound parameter, so the key never reaches the SQL text.
        assert!(!clause.contains("status"), "{clause}");
        assert!(params.contains(&Value::Text("$.\"status\"".to_owned())));
        assert!(params.contains(&Value::Text("active".to_owned())));
    }

    #[test]
    fn an_unsafe_metadata_key_is_refused_before_sql_is_built() {
        // The parser rejects a key that cannot be a frontmatter identifier, which is what
        // keeps it out of the `json_extract` path. Hyphens and dot paths are allowed;
        // whitespace and quotes are not.
        let error =
            crate::search::filters::parse_metadata_filters(&serde_json::json!({ "bad key": "x" }))
                .expect_err("unsafe key");
        assert!(
            error.to_string().contains("invalid metadata filter key"),
            "{error}"
        );
        assert!(
            crate::search::filters::parse_metadata_filters(
                &serde_json::json!({ "review-state": "done", "schema.confidence": 0.5 })
            )
            .is_ok(),
            "hyphens and dot paths are valid frontmatter keys"
        );
    }

    #[test]
    fn text_match_uses_column_scoped_or() {
        let (clause, params) =
            build_filters_with_column(1, &TextSearchOptions::default(), Some("rust*"), None, false)
                .expect("filters");
        assert!(clause.contains("content_stems MATCH"));
        assert_eq!(
            params
                .iter()
                .filter(|value| **value == Value::Text("rust*".to_owned()))
                .count(),
            3
        );
    }

    /// `--title`/`--permalink-match` beside a text query used to emit two MATCH
    /// predicates, and FTS5 rejects that shape with "unable to use function MATCH in the
    /// requested context" (the OR group is what it cannot combine). The two legs now
    /// share one table-level MATCH whose column filters keep their scopes.
    #[test]
    fn title_and_text_legs_share_one_match_constraint() {
        let options = TextSearchOptions {
            title: Some("Alpha".to_owned()),
            ..TextSearchOptions::default()
        };
        let (clause, params) =
            build_filters_with_column(1, &options, Some("rust*"), None, false).expect("filters");
        assert_eq!(clause.matches("MATCH").count(), 1, "{clause}");
        assert!(clause.contains("search_index MATCH ?"), "{clause}");
        assert_eq!(params[0], Value::Integer(1));
        assert_eq!(
            params[1],
            Value::Text(
                "{title content_stems content_snippet} : (rust*) AND {title} : (Alpha)".to_owned()
            )
        );
    }

    #[test]
    fn permalink_match_and_text_legs_share_one_match_constraint() {
        let options = TextSearchOptions {
            permalink_match: Some("alpha".to_owned()),
            ..TextSearchOptions::default()
        };
        let (clause, params) =
            build_filters_with_column(1, &options, Some("rust*"), None, false).expect("filters");
        assert_eq!(clause.matches("MATCH").count(), 1, "{clause}");
        assert_eq!(
            params[1],
            Value::Text(
                "{title content_stems content_snippet} : (rust*) AND {permalink} : (alpha)"
                    .to_owned()
            )
        );
    }
}
