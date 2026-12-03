//! Wikilink scanning (`[[target]]`, `[[target|label]]`, nested brackets).

use crate::domain::document::Wikilink;

/// Byte ranges of the inner text of every outer-most, unescaped `[[...]]`.
///
/// Delimiters preceded by an odd number of backslashes are literal text, matching
/// the reference's `_is_escaped` rule.
pub fn find_wikilink_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if &bytes[index..index + 2] != b"[[" {
            index += 1;
            continue;
        }
        if is_escaped_at(text, index) {
            index += 2;
            continue;
        }
        let start = index + 2;
        let mut depth = 1usize;
        let mut position = start;
        let mut end = None;
        while position + 1 < bytes.len() {
            if &bytes[position..position + 2] == b"[[" && !is_escaped_at(text, position) {
                depth += 1;
                position += 2;
            } else if &bytes[position..position + 2] == b"]]" && !is_escaped_at(text, position) {
                depth -= 1;
                if depth == 0 {
                    end = Some(position);
                    break;
                }
                position += 2;
            } else {
                position += 1;
            }
        }
        let Some(end) = end else {
            break;
        };
        spans.push((start, end));
        index = end + 2;
    }
    spans
}

/// Find every outer-most `[[...]]` link in `text`, in document order.
pub fn find_wikilinks(text: &str) -> Vec<Wikilink> {
    find_wikilink_spans(text)
        .into_iter()
        .map(|(start, end)| build_link(&text[start..end]))
        .collect()
}

/// Byte ranges of inline code spans, including their backtick delimiters.
///
/// Follows CommonMark's backtick-run rule: a run of `n` backticks opens a span
/// that closes at the next run of exactly `n` backticks, across soft line breaks.
/// An escaped opening run is literal; delimiters inside a span are not
/// escape-processed.
pub fn inline_code_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'`' {
            index += 1;
            continue;
        }
        let open_start = index;
        let mut open_end = index + 1;
        while open_end < bytes.len() && bytes[open_end] == b'`' {
            open_end += 1;
        }
        let ticks = open_end - open_start;
        if is_escaped_at(text, open_start) {
            index = open_end;
            continue;
        }
        let mut position = open_end;
        let mut closing = None;
        while position < bytes.len() {
            if bytes[position] != b'`' {
                position += 1;
                continue;
            }
            let mut run_end = position + 1;
            while run_end < bytes.len() && bytes[run_end] == b'`' {
                run_end += 1;
            }
            if run_end - position == ticks {
                closing = Some(run_end);
                break;
            }
            position = run_end;
        }
        match closing {
            Some(end) => {
                spans.push((open_start, end));
                index = end;
            }
            None => index = open_end,
        }
    }
    spans
}

/// Replace `[` and `]` inside inline code spans with spaces.
///
/// Only brackets are masked, and the string keeps its byte length, so link spans
/// found in the masked text can still be sliced from the original source.
pub fn mask_inline_code_brackets(text: &str) -> String {
    let mut bytes = text.as_bytes().to_vec();
    for (start, end) in inline_code_spans(text) {
        for byte in &mut bytes[start..end] {
            if matches!(*byte, b'[' | b']') {
                *byte = b' ';
            }
        }
    }
    String::from_utf8(bytes).expect("masking ASCII brackets preserves UTF-8")
}

/// Replace everything but line endings inside inline code spans with spaces.
///
/// Byte offsets and line structure are preserved, so a masked block can still be
/// split back into lines.
pub fn blank_inline_code(text: &str) -> String {
    let mut bytes = text.as_bytes().to_vec();
    for (start, end) in inline_code_spans(text) {
        for byte in &mut bytes[start..end] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }
    String::from_utf8(bytes).expect("masking to ASCII spaces preserves UTF-8")
}

/// Whether the character at `position` is escaped by an odd run of backslashes.
pub(crate) fn is_escaped_at(text: &str, position: usize) -> bool {
    let bytes = text.as_bytes();
    let mut backslashes = 0;
    let mut index = position;
    while index > 0 && bytes[index - 1] == b'\\' {
        backslashes += 1;
        index -= 1;
    }
    backslashes % 2 == 1
}

fn build_link(raw: &str) -> Wikilink {
    let raw_target = raw.trim().to_owned();
    match raw_target.split_once('|') {
        Some((target, label)) => Wikilink {
            target: target.trim().to_owned(),
            label: Some(label.trim().to_owned()),
            raw_target,
        },
        None => Wikilink {
            target: raw_target.clone(),
            label: None,
            raw_target,
        },
    }
}

/// Remove a display label (`target|label` → `target`).
pub fn strip_label(raw_target: &str) -> &str {
    raw_target
        .split_once('|')
        .map_or(raw_target, |(target, _)| target)
        .trim()
}

/// Normalize `project::note` references to `project/note` (reference behavior).
pub fn normalize_project_reference(identifier: &str) -> String {
    match identifier.split_once("::") {
        Some((project, remainder)) => {
            format!("{project}/{}", remainder.trim_start_matches('/'))
        }
        None => identifier.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_plain_and_labeled_links() {
        let links = find_wikilinks("see [[a/b]] and [[c/d|Label]]");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].target, "a/b");
        assert_eq!(links[1].target, "c/d");
        assert_eq!(links[1].label.as_deref(), Some("Label"));
        assert_eq!(links[1].raw_target, "c/d|Label");
    }

    #[test]
    fn finds_nested_links() {
        let links = find_wikilinks("[[outer [[inner]] tail]]");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, "outer [[inner]] tail");
    }

    #[test]
    fn skips_escaped_delimiters() {
        assert!(find_wikilinks(r"\[[Literal]]").is_empty());
        assert!(find_wikilinks(r"[[Literal\]]").is_empty());
        assert_eq!(find_wikilinks(r"\[[a]] [[b]]")[0].target, "b");
        // An even run of backslashes does not escape the delimiter.
        assert_eq!(find_wikilinks(r"\\[[a]]")[0].target, "a");
    }

    #[test]
    fn finds_inline_code_spans() {
        assert_eq!(inline_code_spans("`a` and ``b``"), vec![(0, 3), (8, 13)]);
        // A longer run does not close a shorter opener; runs must match exactly.
        assert_eq!(inline_code_spans("``a`b``"), vec![(0, 7)]);
        // Escaped backticks are literal, but escapes do not apply inside a span.
        assert!(inline_code_spans(r"\`literal\`").is_empty());
        assert_eq!(inline_code_spans(r"`a\`b`"), vec![(0, 4)]);
    }

    #[test]
    fn masks_brackets_only_inside_code() {
        let text = "[[API `[v2]`]]";
        assert_eq!(mask_inline_code_brackets(text), "[[API ` v2 `]]");
        assert_eq!(blank_inline_code("a `[[x]]` b"), "a         b");
        // Code spans may cross line breaks; masking preserves the line structure.
        assert_eq!(mask_inline_code_brackets("`[[a\nb]]`"), "`  a\nb  `");
        assert_eq!(blank_inline_code("`[[a\nb]]`"), "    \n    ");
    }

    #[test]
    fn normalizes_project_namespace() {
        assert_eq!(normalize_project_reference("proj::notes/a"), "proj/notes/a");
        assert_eq!(normalize_project_reference("notes/a"), "notes/a");
    }
}
