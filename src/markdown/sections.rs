//! Section splitting: a note's body indexed by heading.
//!
//! Upstream 0.24.0 (#1398) added a `note_section` table so the POSIX-style read tools can
//! address one section of a note: `cat` reads a heading, a line range, or a token budget
//! instead of the whole file. The table is what makes `grep -C 3` cheap — the match is
//! located against the sections, not re-parsed from disk on every call.
//!
//! A section runs from its heading to the next heading **of the same or higher level**, so
//! `## Open items` contains its own `###` children and stops at the next `##`. Text before
//! the first heading is the document's preamble and is indexed as a section with no
//! heading, which is what `cat` returns when the caller asks for lines 1..N of a note that
//! starts with prose.
//!
//! Fenced code blocks are skipped while looking for headings: a `# comment` inside a
//! ``` fence is not a section of the note.

use serde::{Deserialize, Serialize};

/// One heading-delimited section of a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteSection {
    /// Heading level 1–6; 0 for the preamble before the first heading.
    pub level: u8,
    /// Heading text without the leading `#`s, trimmed. Empty for the preamble.
    pub heading: String,
    /// 1-based line where the section starts (the heading line, or 1 for the preamble).
    pub start_line: usize,
    /// 1-based, inclusive last line of the section.
    pub end_line: usize,
    /// The section's own text, heading included.
    pub content: String,
}

impl NoteSection {
    /// A stable anchor for the section: its heading, or `preamble`.
    #[must_use]
    pub fn anchor(&self) -> String {
        if self.heading.is_empty() {
            "preamble".to_owned()
        } else {
            self.heading.clone()
        }
    }

    /// Number of lines the section spans.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.end_line.saturating_sub(self.start_line) + 1
    }
}

/// Split `body` into its heading-delimited sections.
///
/// The returned sections are contiguous and cover the whole document, so their line ranges
/// partition it: a caller can address any line through exactly one section.
#[must_use]
pub fn split_sections(body: &str) -> Vec<NoteSection> {
    let lines: Vec<&str> = body.split('\n').collect();
    // A trailing newline produces one empty final element that is not a line.
    let total = if body.is_empty() {
        0
    } else if body.ends_with('\n') {
        lines.len() - 1
    } else {
        lines.len()
    };
    if total == 0 {
        return Vec::new();
    }

    // Collect heading positions first: a section's extent depends on the *next* heading of
    // the same or higher level, which is not known until every heading is found.
    let mut headings: Vec<(usize, u8, String)> = Vec::new();
    let fenced = crate::markdown::edit::fenced_code_line_flags(&lines[..total]);
    for (index, line) in lines.iter().enumerate().take(total) {
        if fenced[index] {
            continue;
        }
        if let Some((level, text)) = parse_heading(line.trim_start()) {
            headings.push((index, level, text));
        }
    }

    let mut sections: Vec<NoteSection> = Vec::new();
    // The preamble: everything before the first heading.
    let first_heading_line = headings.first().map(|(index, _, _)| *index);
    if first_heading_line.unwrap_or(total) > 0 {
        let end = first_heading_line.unwrap_or(total);
        sections.push(NoteSection {
            level: 0,
            heading: String::new(),
            start_line: 1,
            end_line: end,
            content: lines[..end].join("\n"),
        });
    }

    for (position, (index, level, heading)) in headings.iter().enumerate() {
        // The section's own line range ends at the *next* heading of any level, so the
        // ranges partition the document and a caller can address any line through exactly
        // one section. Its `content` runs further — through its subsections — because that
        // is what "the Open items section" means to a reader.
        let own_end = headings
            .get(position + 1)
            .map_or(total, |(next_index, _, _)| *next_index);
        let mut content_end = total;
        for (next_index, next_level, _) in &headings[position + 1..] {
            if next_level <= level {
                content_end = *next_index;
                break;
            }
        }
        sections.push(NoteSection {
            level: *level,
            heading: heading.clone(),
            start_line: index + 1,
            end_line: own_end,
            content: lines[*index..content_end].join("\n"),
        });
    }
    sections
}

/// Find the section a heading names, preferring an exact (case-insensitive) match.
///
/// A heading may be given with or without its `#`s: `Open items`, `## Open items` and
/// `#open-items` are all accepted spellings of the same section.
#[must_use]
pub fn find_section<'a>(sections: &'a [NoteSection], wanted: &str) -> Option<&'a NoteSection> {
    let normalized = normalize_heading(wanted);
    sections.iter().find(|section| {
        !section.heading.is_empty() && normalize_heading(&section.heading) == normalized
    })
}

/// Normalize a heading for comparison: drop the `#`s, lowercase, and treat a hyphen or an
/// underscore as the space an anchor slug would have used.
fn normalize_heading(heading: &str) -> String {
    let text = heading
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_end_matches('#')
        .trim()
        .to_lowercase();
    text.chars()
        .map(|character| match character {
            '-' | '_' => ' ',
            other => other,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse `## Heading` into its level and text.
fn parse_heading(line: &str) -> Option<(u8, String)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &line[hashes..];
    // ATX headings require whitespace after the `#`s; `#tag` is not a heading.
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        return None;
    }
    Some((hashes as u8, text.to_owned()))
}

/// Split on Markdown line terminators (`\r\n`, lone `\r`, `\n`), without a phantom
/// line after a final terminator.
#[must_use]
pub fn document_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\n' || bytes[index] == b'\r' {
            lines.push(&text[start..index]);
            if bytes[index] == b'\r' && index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
                index += 2;
            } else {
                index += 1;
            }
            start = index;
        } else {
            index += 1;
        }
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Count the leading lines occupied by a well-formed opening frontmatter block.
#[must_use]
pub fn frontmatter_line_count(full_text: &str) -> usize {
    let lines = document_lines(full_text);
    if lines.first().is_none_or(|line| line.trim() != "---") {
        return 0;
    }
    for (index, line) in lines.iter().enumerate().skip(1) {
        if line.trim() == "---" {
            return index + 1;
        }
    }
    0
}

/// A parsed `section=` selector: heading path segments plus a duplicate index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionSelector {
    /// The caller's original spelling, for error messages.
    pub raw: String,
    /// Heading path segments.
    pub segments: Vec<String>,
    /// Which duplicate of that path to pick (bracketed `[n]` suffix).
    pub duplicate_index: usize,
}

/// Parse a section selector (`Decisions`, `Auth/Decisions`, `Heading[1]`).
#[must_use]
pub fn parse_section_selector(selector: &str) -> Option<SectionSelector> {
    let mut text = selector.trim();
    let mut duplicate_index = 0;
    if let Some(open) = text.rfind('[')
        && let Some(close) = text[open + 1..].find(']')
        && close == text.len() - open - 2
        && let Ok(index) = text[open + 1..open + 1 + close].trim().parse::<usize>()
    {
        duplicate_index = index;
        text = text[..open].trim_end();
    }
    let mut segments = Vec::new();
    for segment in text.split('/') {
        let cleaned = segment.trim().trim_start_matches('#').trim();
        if cleaned.is_empty() {
            return None;
        }
        segments.push(cleaned.to_owned());
    }
    (!segments.is_empty()).then(|| SectionSelector {
        raw: selector.to_owned(),
        segments,
        duplicate_index,
    })
}

#[derive(Debug, Clone)]
struct ScannedSection {
    path: Vec<String>,
    duplicate_index: usize,
    start_line: usize,
    end_line: usize,
}

impl ScannedSection {
    fn heading_path(&self) -> String {
        self.path.join("/")
    }
}

fn scan_document_sections(body: &str) -> Vec<ScannedSection> {
    let lines = document_lines(body);
    if lines.is_empty() {
        return Vec::new();
    }
    let fenced = crate::markdown::edit::fenced_code_line_flags(&lines);
    let mut headings: Vec<(usize, u8, String)> = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if fenced.get(index).copied().unwrap_or(false) {
            index += 1;
            continue;
        }
        if let Some((level, text)) = parse_heading(line.trim_start()) {
            headings.push((index, level, text));
            index += 1;
            continue;
        }
        // Setext heading: a non-empty line followed by an underline of `=` or `-`.
        if !line.trim().is_empty()
            && index + 1 < lines.len()
            && !fenced.get(index + 1).copied().unwrap_or(false)
        {
            let underline = lines[index + 1].trim();
            let setext = if !underline.is_empty() && underline.chars().all(|c| c == '=') {
                Some(1)
            } else if !underline.is_empty() && underline.chars().all(|c| c == '-') {
                Some(2)
            } else {
                None
            };
            if let Some(level) = setext
                && !line.trim_start().starts_with(['-', '*', '+', '>'])
                && !line
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit())
            {
                headings.push((index, level, line.trim().to_owned()));
                index += 2;
                continue;
            }
        }
        index += 1;
    }
    let mut path_stack: Vec<(u8, String)> = Vec::new();
    let mut duplicate_counts: std::collections::HashMap<Vec<String>, usize> =
        std::collections::HashMap::new();
    let mut sections = Vec::new();
    for (position, (line_index, level, text)) in headings.iter().enumerate() {
        while path_stack
            .last()
            .is_some_and(|(open_level, _)| open_level >= level)
        {
            path_stack.pop();
        }
        path_stack.push((*level, text.clone()));
        let path: Vec<String> = path_stack.iter().map(|(_, title)| title.clone()).collect();
        let duplicate_index = *duplicate_counts.get(&path).unwrap_or(&0);
        duplicate_counts.insert(path.clone(), duplicate_index + 1);
        let end_line = headings[position + 1..]
            .iter()
            .find(|(_, later_level, _)| later_level <= level)
            .map_or(lines.len(), |(later_index, _, _)| *later_index);
        sections.push(ScannedSection {
            path,
            duplicate_index,
            start_line: line_index + 1,
            end_line,
        });
    }
    sections
}

fn section_labels(sections: &[ScannedSection]) -> Vec<String> {
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for section in sections {
        *counts.entry(section.heading_path()).or_default() += 1;
    }
    sections
        .iter()
        .map(|section| {
            let path = section.heading_path();
            if counts.get(&path).copied().unwrap_or(0) > 1 {
                format!("{path}[{}]", section.duplicate_index)
            } else {
                path
            }
        })
        .collect()
}

fn find_scanned_section<'a>(
    sections: &'a [ScannedSection],
    selector: &SectionSelector,
    note_title: Option<&str>,
) -> std::result::Result<(&'a ScannedSection, String), String> {
    let note_label = note_title.map_or_else(String::new, |title| format!(" in note '{title}'"));
    let matches: Vec<&ScannedSection> = sections
        .iter()
        .filter(|section| {
            section.path.len() >= selector.segments.len()
                && section.path[section.path.len() - selector.segments.len()..]
                    == selector.segments[..]
        })
        .collect();
    if matches.is_empty() {
        let available = if sections.is_empty() {
            "(note has no headings)".to_owned()
        } else {
            section_labels(sections).join(", ")
        };
        return Err(format!(
            "Section '{}' not found{note_label}. Available sections: {available}",
            selector.raw
        ));
    }
    let distinct: Vec<String> = {
        let mut paths: Vec<String> = Vec::new();
        for section in &matches {
            let path = section.heading_path();
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        paths
    };
    if distinct.len() > 1 {
        return Err(format!(
            "Section '{}' is ambiguous{note_label}. Qualify it: {}",
            selector.raw,
            distinct.join(", ")
        ));
    }
    matches
        .iter()
        .find(|section| section.duplicate_index == selector.duplicate_index)
        .map(|section| {
            let label = if matches.len() > 1 {
                format!("{}[{}]", section.heading_path(), section.duplicate_index)
            } else {
                section.heading_path()
            };
            (*section, label)
        })
        .ok_or_else(|| {
            format!(
                "Section '{}' not found{note_label}: {} section(s) share the path '{}' \
                 (duplicate indexes 0-{}).",
                selector.raw,
                matches.len(),
                distinct[0],
                matches.len() - 1
            )
        })
}

/// One served slice of a note, with document-absolute coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteSlice {
    /// Sliced content.
    pub content: String,
    /// Matched section label, when a heading selector was used.
    pub section: Option<String>,
    /// First line, 1-based.
    pub start_line: usize,
    /// Last line returned, 1-based inclusive.
    pub end_line: usize,
    /// Total lines in the stored document.
    pub total_lines: usize,
    /// Whether `max_tokens` cut the content.
    pub truncated: bool,
    /// First line to resume from when truncated.
    pub continue_line: Option<usize>,
}

/// Truncation marker appended when `max_tokens` cuts a slice.
const TRUNCATION_MARKER: &str =
    "… [truncated at max_tokens={max_tokens}; continue with lines={continue_line}-]";

/// The error for a range that starts after the document's last line.
#[must_use]
pub fn line_range_past_end(start_line: usize, total_lines: usize) -> Option<String> {
    if start_line <= total_lines.max(1) {
        return None;
    }
    Some(format!(
        "start_line {start_line} is past the end of the document ({total_lines} lines)"
    ))
}

fn token_budget_line_count(text: &str, text_lines: &[&str], budget_chars: usize) -> Option<usize> {
    if text.chars().count() <= budget_chars {
        return None;
    }
    let line_count = text_lines.len();
    if line_count <= 1 {
        return None;
    }
    let mut prefix_lengths = vec![0usize];
    for (index, line) in text_lines.iter().enumerate() {
        let separator = usize::from(index > 0);
        let previous = *prefix_lengths.last().unwrap_or(&0);
        prefix_lengths.push(previous + separator + line.chars().count());
    }
    let fits =
        |kept: usize| prefix_lengths.get(kept).copied().unwrap_or(usize::MAX) <= budget_chars;
    let sections = scan_document_sections(text);
    let mut fitting: Vec<usize> = sections
        .iter()
        .filter(|section| section.start_line > 1)
        .map(|section| section.start_line - 1)
        .filter(|kept| *kept >= 1 && fits(*kept))
        .collect();
    if let Some(best) = fitting.iter().copied().max() {
        return Some(best);
    }
    fitting = text_lines
        .iter()
        .enumerate()
        .filter(|(index, line)| *index >= 1 && line.trim().is_empty())
        .map(|(index, _)| index)
        .filter(|kept| fits(*kept))
        .collect();
    if let Some(best) = fitting.iter().copied().max() {
        return Some(best);
    }
    for kept in (1..line_count).rev() {
        if fits(kept) {
            return Some(kept);
        }
    }
    Some(1)
}

/// Slice a stored note by section, line range, and/or token budget.
///
/// The algorithm mirrors basic-memory 0.24.1 `markdown.sections.slice_note_content`:
/// line ranges are document-absolute (frontmatter included), section and budget
/// slices exclude frontmatter, and `max_tokens` cuts at a section, paragraph, or
/// line boundary with an explicit marker and `continue_line`.
pub fn slice_note_content(
    full_text: &str,
    section: Option<&str>,
    line_range: Option<(usize, Option<usize>)>,
    max_tokens: Option<usize>,
    note_title: Option<&str>,
) -> crate::error::Result<NoteSlice> {
    if section.is_some() && line_range.is_some() {
        return Err(crate::error::Error::InvalidArgument {
            message: "section and lines are mutually exclusive".to_owned(),
        });
    }
    if section.is_none() && line_range.is_none() && max_tokens.is_none() {
        return Err(crate::error::Error::InvalidArgument {
            message: "slice_note_content requires section, lines, or max_tokens".to_owned(),
        });
    }
    let doc_lines = document_lines(full_text);
    let total_lines = doc_lines.len();
    let mut section_label = None;
    let (start_line, end_line) = if let Some(raw) = section {
        let Some(selector) = parse_section_selector(raw) else {
            return Err(crate::error::Error::InvalidArgument {
                message: format!("invalid section selector '{raw}'"),
            });
        };
        let frontmatter_lines = frontmatter_line_count(full_text);
        let body = doc_lines[frontmatter_lines.min(doc_lines.len())..].join("\n");
        let sections = scan_document_sections(&body);
        let (matched, label) = find_scanned_section(&sections, &selector, note_title)
            .map_err(|message| crate::error::Error::InvalidArgument { message })?;
        section_label = Some(label);
        (
            frontmatter_lines + matched.start_line,
            frontmatter_lines + matched.end_line,
        )
    } else if let Some((first, requested_end)) = line_range {
        if let Some(message) = line_range_past_end(first, total_lines) {
            return Err(crate::error::Error::InvalidArgument { message });
        }
        let end = requested_end.map_or(total_lines, |end| end.min(total_lines));
        (first, end)
    } else {
        let frontmatter_lines = frontmatter_line_count(full_text);
        (frontmatter_lines + 1, total_lines)
    };
    let selected: Vec<&str> = doc_lines
        .get(start_line.saturating_sub(1)..end_line.min(total_lines))
        .unwrap_or(&[])
        .to_vec();
    let content = selected.join("\n");
    let mut truncated = false;
    let mut continue_line = None;
    let mut end_line = end_line;
    let mut content = content;
    if let Some(budget) = max_tokens
        && let Some(kept) = token_budget_line_count(&content, &selected, budget * 4)
    {
        continue_line = Some(start_line + kept);
        end_line = start_line + kept - 1;
        let marker = TRUNCATION_MARKER
            .replace("{max_tokens}", &budget.to_string())
            .replace("{continue_line}", &(start_line + kept).to_string());
        content = format!("{}\n{marker}", selected[..kept].join("\n"));
        truncated = true;
    }
    Ok(NoteSlice {
        content,
        section: section_label,
        start_line,
        end_line,
        total_lines,
        truncated,
        continue_line,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "# Title\n\nIntro line.\n\n## Open items\n\n- one\n- two\n\n### Nested\n\nnested body\n\n## Closed\n\ndone\n";

    #[test]
    fn sections_partition_the_document() {
        let sections = split_sections(NOTE);
        // Every line belongs to exactly one section, and they are in order.
        let mut expected_start = 1;
        for section in &sections {
            assert_eq!(section.start_line, expected_start, "{section:?}");
            expected_start = section.end_line + 1;
        }
        assert_eq!(expected_start, NOTE.lines().count() + 1);
    }

    #[test]
    fn a_subsection_belongs_to_its_parent() {
        let sections = split_sections(NOTE);
        let open = find_section(&sections, "Open items").expect("open items");
        assert_eq!(open.level, 2);
        // The section runs through its `###` child and stops at the next `##`.
        assert!(open.content.contains("### Nested"), "{}", open.content);
        assert!(open.content.contains("nested body"), "{}", open.content);
        assert!(!open.content.contains("## Closed"), "{}", open.content);
    }

    #[test]
    fn a_heading_matches_with_or_without_its_hashes() {
        let sections = split_sections(NOTE);
        for spelling in [
            "Open items",
            "## Open items",
            "#open-items",
            "  OPEN ITEMS  ",
        ] {
            assert!(
                find_section(&sections, spelling).is_some(),
                "spelling {spelling:?} must match"
            );
        }
        assert!(find_section(&sections, "Missing").is_none());
    }

    #[test]
    fn the_preamble_is_a_section_when_the_note_starts_with_prose() {
        let body = "Some prose first.\n\n# Heading\n\nbody\n";
        let sections = split_sections(body);
        assert_eq!(sections[0].level, 0);
        assert_eq!(sections[0].anchor(), "preamble");
        assert_eq!(sections[0].start_line, 1);
        assert!(
            sections[0].content.contains("Some prose first."),
            "the preamble keeps the text before the first heading"
        );
    }

    #[test]
    fn a_note_starting_with_a_heading_has_no_preamble() {
        let sections = split_sections("# Only\n\nbody\n");
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].heading, "Only");
        assert_eq!(sections[0].start_line, 1);
    }

    #[test]
    fn a_heading_inside_a_fence_is_not_a_section() {
        let body = "# Real\n\n```sh\n# not a heading\n```\n\n## Also real\n\nbody\n";
        let sections = split_sections(body);
        let headings: Vec<&str> = sections
            .iter()
            .filter(|section| !section.heading.is_empty())
            .map(|section| section.heading.as_str())
            .collect();
        assert_eq!(headings, vec!["Real", "Also real"], "{headings:?}");
    }

    #[test]
    fn a_hashtag_is_not_a_heading() {
        // `#tag` has no space after the `#`, so it is prose.
        let sections = split_sections("#real\n\nbody\n");
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].level, 0);
    }

    #[test]
    fn an_empty_note_has_no_sections() {
        assert!(
            split_sections("").is_empty(),
            "an empty note has no sections"
        );
    }

    #[test]
    fn line_counts_cover_the_sections_own_lines() {
        let sections = split_sections(NOTE);
        let body_lines: Vec<&str> = NOTE.split('\n').collect();
        for section in &sections {
            // `content` may include subsections, so it is at least as long as the range.
            let own: Vec<&str> = body_lines[section.start_line - 1..section.end_line].to_vec();
            assert_eq!(own.len(), section.line_count(), "{section:?}");
            assert!(
                section.content.starts_with(own[0]),
                "{section:?} must start at its own first line"
            );
        }
    }
}
