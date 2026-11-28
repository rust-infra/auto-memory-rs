//! Relation parsing: explicit `- type [[target]] (context)` and prose wikilinks.
//!
//! comrak resolves Markdown links and identifies code/HTML block line ranges;
//! the relation grammar itself still reads raw source lines, because the reference
//! preserves authored spelling, escapes, labels, and `#bm:` directives.

use crate::domain::permalink::RelationType;
use crate::domain::relation::Relation;
use crate::markdown::comrak_scan::MarkdownScan;
use crate::markdown::path_links::markdown_link_path;
use crate::markdown::wikilinks::{
    blank_inline_code, find_wikilink_spans, mask_inline_code_brackets, normalize_project_reference,
};

/// Parse relations from a note body, preserving document order.
pub fn parse_relations(body: &str) -> Vec<Relation> {
    parse_relations_with_scan(body, &MarkdownScan::scan(body))
}

pub(crate) fn parse_relations_with_scan(body: &str, scan: &MarkdownScan) -> Vec<Relation> {
    let mut relations = Vec::new();
    // Inline code spans may cross soft line breaks, so lines are grouped into the
    // inline blocks Markdown would parse, masked together, then emitted line by
    // line. A segment is `(stripped content, whether the line is a list item,
    // source line index)`.
    let mut segment: Vec<(&str, bool, usize)> = Vec::new();
    let mut segment_kind: Option<LineKind> = None;
    for (line_index, raw_line) in body.lines().enumerate() {
        let trimmed = raw_line.trim_start();
        // comrak marks the full source range of code and HTML blocks; those lines
        // are not prose and never feed the relation grammar.
        if scan.blocked_lines.contains(&line_index) {
            flush_segment(&mut segment, &mut relations, scan);
            segment_kind = None;
            continue;
        }
        // A link reference definition is block syntax, not prose: it feeds the
        // reference links elsewhere in the document and emits nothing itself.
        if is_reference_definition(raw_line) {
            flush_segment(&mut segment, &mut relations, scan);
            segment_kind = None;
            continue;
        }
        let kind = line_kind(trimmed);
        let (in_list, content) = split_line(trimmed);
        if trimmed.is_empty() || content.is_empty() {
            flush_segment(&mut segment, &mut relations, scan);
            segment_kind = None;
            continue;
        }
        if kind == LineKind::Heading {
            flush_segment(&mut segment, &mut relations, scan);
            segment_kind = None;
            // A heading is its own inline block: a code span cannot extend past it.
            let mut heading = vec![(content, in_list, line_index)];
            flush_segment(&mut heading, &mut relations, scan);
            continue;
        }
        let joins = matches!(
            (segment_kind, kind),
            (None, _)
                | (Some(LineKind::Paragraph), LineKind::Paragraph)
                | (Some(LineKind::ListItem), LineKind::Paragraph)
                | (Some(LineKind::Blockquote), LineKind::Blockquote)
        );
        if !joins {
            flush_segment(&mut segment, &mut relations, scan);
            segment_kind = None;
        }
        if segment.is_empty() {
            segment_kind = Some(kind);
        }
        segment.push((content, in_list, line_index));
    }
    flush_segment(&mut segment, &mut relations, scan);
    relations
}

/// The block shape that decides where an inline code span may continue.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Paragraph,
    ListItem,
    Heading,
    Blockquote,
}

fn line_kind(trimmed: &str) -> LineKind {
    if trimmed.starts_with('#') {
        LineKind::Heading
    } else if trimmed.starts_with('>') {
        LineKind::Blockquote
    } else if ["- ", "* ", "+ "]
        .iter()
        .any(|marker| trimmed.starts_with(marker))
    {
        LineKind::ListItem
    } else {
        LineKind::Paragraph
    }
}

/// Parse one inline block: code spans may span its lines, so mask first across
/// the joined content and then emit each line's relations.
fn flush_segment(
    segment: &mut Vec<(&str, bool, usize)>,
    relations: &mut Vec<Relation>,
    scan: &MarkdownScan,
) {
    if segment.is_empty() {
        return;
    }
    let joined = segment
        .iter()
        .map(|(content, _, _)| *content)
        .collect::<Vec<_>>()
        .join("\n");
    let masked = mask_inline_code_brackets(&joined);
    let blanked = blank_inline_code(&joined);
    let mut masked_lines = masked.split('\n');
    let mut blanked_lines = blanked.split('\n');
    let mut markdown_relations = Vec::new();
    let mut semantic_relations = Vec::new();
    for &(content, in_list, line_index) in segment.iter() {
        let (Some(masked), Some(blanked)) = (masked_lines.next(), blanked_lines.next()) else {
            break;
        };
        parse_line(
            LineContext {
                content,
                in_list,
                masked,
                blanked,
                line_index,
                scan,
            },
            &mut semantic_relations,
            &mut markdown_relations,
        );
    }
    // The reference appends a token's Markdown links before the relation plugin's
    // explicit/inline relations.
    relations.extend(markdown_relations);
    relations.extend(semantic_relations);
    segment.clear();
}

/// One line's relation inputs, bundled so `parse_line` stays a small signature.
struct LineContext<'a> {
    content: &'a str,
    in_list: bool,
    masked: &'a str,
    blanked: &'a str,
    line_index: usize,
    scan: &'a MarkdownScan,
}

fn parse_line(
    line: LineContext<'_>,
    semantic_relations: &mut Vec<Relation>,
    markdown_relations: &mut Vec<Relation>,
) {
    let LineContext {
        content,
        in_list,
        masked,
        blanked,
        line_index,
        scan,
    } = line;
    let (content, masked, has_directive) = remove_links_to_directive(content, masked, blanked);
    if in_list && !has_directive {
        if let Some(relation) = parse_explicit(masked, content) {
            semantic_relations.push(relation);
            return;
        }
    }
    for (start, end) in find_wikilink_spans(masked) {
        let target = normalize_project_reference(content[start..end].trim());
        if target.is_empty() {
            continue;
        }
        if let Ok(relation_type) = RelationType::new("links_to") {
            semantic_relations.push(Relation {
                relation_type,
                target,
                context: None,
            });
        }
    }
    if let Some(targets) = scan.links_by_line.get(&line_index) {
        for url in targets {
            let Some(target) = markdown_link_path(url) else {
                continue;
            };
            if let Ok(relation_type) = RelationType::new("links_to") {
                markdown_relations.push(Relation {
                    relation_type,
                    target,
                    context: None,
                });
            }
        }
    }
}

/// Whether a line is a link reference definition (`[label]: destination`).
///
/// comrak resolves the definition into `Link` nodes; the line itself is block
/// syntax, not prose, so it must not join the surrounding code-span segment.
fn is_reference_definition(raw_line: &str) -> bool {
    let indentation = raw_line.len() - raw_line.trim_start_matches(' ').len();
    if indentation > 3 {
        return false;
    }
    let Some(rest) = raw_line.trim_start().strip_prefix('[') else {
        return false;
    };
    let Some(label_end) = rest.find(']') else {
        return false;
    };
    if rest[..label_end].trim().is_empty() {
        return false;
    }
    let Some(after) = rest[label_end + 1..].strip_prefix(':') else {
        return false;
    };
    !after.trim_start().is_empty()
}

fn split_line(line: &str) -> (bool, &str) {
    let mut content = line;
    let mut in_list = false;
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = content.strip_prefix(marker) {
            content = rest;
            in_list = true;
            break;
        }
    }
    if !in_list {
        // Headings: the reference parses the inline content without the `#` markers.
        let trimmed = content.trim_start_matches('#');
        if trimmed.len() != content.len() {
            content = trimmed.strip_prefix(' ').unwrap_or(trimmed);
        }
        // Blockquotes: strip the marker so inline wikilinks are still found.
        while let Some(rest) = content.strip_prefix('>') {
            content = rest.strip_prefix(' ').unwrap_or(rest);
        }
    }
    (in_list, content.trim())
}

const LINKS_TO_DIRECTIVE: &str = "#bm:links_to";

/// Remove a terminal `#bm:links_to` directive unless it sits inside inline code.
///
/// `source` and `masked` are truncated at the same byte offset, so the masked
/// string keeps standing in for the source while links are located.
fn remove_links_to_directive<'a>(
    source: &'a str,
    masked: &'a str,
    blanked: &str,
) -> (&'a str, &'a str, bool) {
    let trimmed = blanked.trim_end();
    let Some(prefix) = trimmed.strip_suffix(LINKS_TO_DIRECTIVE) else {
        return (source, masked, false);
    };
    // The reference requires whitespace before the directive: without it the
    // marker is part of a word, not a directive.
    if !prefix.chars().next_back().is_some_and(char::is_whitespace) {
        return (source, masked, false);
    }
    let keep = prefix.trim_end().len();
    (&source[..keep], &masked[..keep], true)
}

fn parse_explicit(masked: &str, source: &str) -> Option<Relation> {
    let link_start = masked.find("[[")?;
    let label = masked[..link_start].trim();
    let relation_type = parse_relation_type(label)?;
    let target_end = masked[link_start + 2..].find("]]")? + link_start + 2;
    let target = normalize_project_reference(source[link_start + 2..target_end].trim());
    if target.is_empty() {
        return None;
    }
    let after = masked[target_end + 2..].trim();
    let context = if after.is_empty() {
        None
    } else {
        single_parenthesized(after)?;
        let source_after = source[target_end + 2..].trim();
        let inner = source_after[1..source_after.len() - 1].trim();
        (!inner.is_empty()).then(|| inner.to_owned())
    };
    Some(Relation {
        relation_type: RelationType::new(relation_type).ok()?,
        target,
        context,
    })
}

fn parse_relation_type(label: &str) -> Option<&str> {
    if label.is_empty() {
        return None;
    }
    let first = label.chars().next()?;
    if (first == '"' || first == '\'') && label.ends_with(first) && label.len() >= 2 {
        let inner = label[first.len_utf8()..label.len() - first.len_utf8()].trim();
        return (!inner.is_empty()).then_some(inner);
    }
    if label.chars().any(char::is_whitespace) {
        return None;
    }
    Some(label)
}

/// Return the inner text when `text` is exactly one balanced `(...)` group.
fn single_parenthesized(text: &str) -> Option<&str> {
    if !text.starts_with('(') {
        return None;
    }
    let mut depth = 0usize;
    for (index, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    if index + 1 == text.len() {
                        return Some(&text[1..index]);
                    }
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_explicit_relations() {
        let body = "- depends_on [[a]]\n- \"implemented by\" [[b]] (ctx)\n";
        let relations = parse_relations(body);
        assert_eq!(relations.len(), 2);
        assert_eq!(relations[0].relation_type.as_str(), "depends_on");
        assert_eq!(relations[0].target, "a");
        assert_eq!(relations[1].relation_type.as_str(), "implemented by");
        assert_eq!(relations[1].context.as_deref(), Some("ctx"));
    }

    #[test]
    fn prose_links_become_links_to() {
        let relations = parse_relations("See [[a/b]] and [[c|Label]].");
        assert_eq!(relations.len(), 2);
        assert!(
            relations
                .iter()
                .all(|r| r.relation_type.as_str() == "links_to")
        );
        assert_eq!(relations[1].target, "c|Label");
    }

    #[test]
    fn prose_tail_disqualifies_explicit_relation() {
        let relations = parse_relations("- some other thing [[a]] tail");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].relation_type.as_str(), "links_to");
    }

    #[test]
    fn links_to_directive_forces_inline_handling() {
        let relations = parse_relations("- depends_on [[a]] #bm:links_to");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].relation_type.as_str(), "links_to");
    }

    #[test]
    fn inline_code_wikilinks_do_not_create_relations() {
        let relations =
            parse_relations("The template is `[[Inline Target]]`; prose [[Real Target]].");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "Real Target");

        let relations = parse_relations("``literal ` and [[Double Backtick Target]]``");
        assert!(relations.is_empty());
    }

    #[test]
    fn escaped_wikilinks_do_not_create_relations() {
        assert!(parse_relations(r"\[[Literal]]").is_empty());

        let relations = parse_relations(r"\`see [[Target]]\`");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "Target");
    }

    #[test]
    fn code_spans_inside_a_target_are_preserved() {
        let relations = parse_relations("[[API `[v2]`]]");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "API `[v2]`");

        let relations = parse_relations("[[Outer `[[literal]]` Target]]");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "Outer `[[literal]]` Target");
    }

    #[test]
    fn explicit_relations_are_masked_only_outside_code() {
        let relations = parse_relations("- implemented_by [[Parser]] (`parse()`)");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].relation_type.as_str(), "implemented_by");
        assert_eq!(relations[0].context.as_deref(), Some("`parse()`"));

        let relations = parse_relations("- `example` implemented_by [[Parser]]");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].relation_type.as_str(), "links_to");

        let relations = parse_relations("- calls [[Parser]] `parse()`");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].relation_type.as_str(), "links_to");
    }

    #[test]
    fn inline_code_spans_may_cross_soft_line_breaks() {
        let relations =
            parse_relations("The template is `[[Inline\nTarget]]`; prose [[Real Target]].");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "Real Target");

        let relations = parse_relations("> `[[Inline\n> Target]]` prose [[Real]]");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "Real");

        let relations = parse_relations("- `[[Inline\n  Target]]` prose [[Real]]");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "Real");
    }

    #[test]
    fn inline_code_spans_do_not_cross_block_boundaries() {
        assert_eq!(parse_relations("`unclosed\n\n[[link]]")[0].target, "link");
        assert_eq!(
            parse_relations("`unclosed\n# Heading\n[[link]]")[0].target,
            "link"
        );
        assert_eq!(parse_relations("- `unclosed\n- [[link]]")[0].target, "link");
        assert_eq!(
            parse_relations("- `open\n- close` [[link]]")[0].target,
            "link"
        );
    }

    #[test]
    fn empty_targets_are_ignored() {
        assert!(parse_relations("[[]]").is_empty());
        assert!(parse_relations("[[   ]]").is_empty());
    }

    #[test]
    fn markdown_links_are_normalized_like_the_reference() {
        let relations = parse_relations("See [guide](../Guide%20One.md#section).");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "../Guide One.md");

        let relations = parse_relations("[same](same.md) and [root](/root.md)");
        assert_eq!(relations[0].target, "./same.md");
        assert_eq!(relations[1].target, "/root.md");

        let relations = parse_relations("[a](notes/x.md?q=1#fragment)");
        assert_eq!(relations[0].target, "./notes/x.md");

        let relations = parse_relations("[a](<notes/x y.md> \"title\")");
        assert_eq!(relations[0].target, "./notes/x y.md");
    }

    #[test]
    fn markdown_links_ignore_images_escapes_and_non_paths() {
        assert!(parse_relations("![image](picture.png)").is_empty());
        assert!(parse_relations(r"\[escaped](note.md)").is_empty());
        assert!(parse_relations("[web](https://example.com/note.md)").is_empty());
        assert!(parse_relations("[folder](docs/)").is_empty());
        assert!(parse_relations("[win](a\\b.md)").is_empty());
        assert!(parse_relations("[nul](bad%00.md)").is_empty());
    }

    #[test]
    fn comrak_gates_code_and_html_blocks() {
        let body = concat!(
            "````\n[a](inside.md)\n```\nstill code [b](b.md)\n````\n\n",
            "~~~\n[c](tilde.md)\n~~~\n\n",
            "    [d](indented.md)\n",
        );
        assert!(parse_relations(body).is_empty());

        let body = "<div>\n[a](inside.md)\n</div>\n\n<!-- [b](comment.md) -->\n";
        assert!(parse_relations(body).is_empty());
    }

    #[test]
    fn comrak_handles_multiline_links_entities_and_reference_labels() {
        let relations = parse_relations("[a\nb](x.md)");
        assert_eq!(relations[0].target, "./x.md");

        let relations = parse_relations("[a](a&amp;b.md)");
        assert_eq!(relations[0].target, "./a&b.md");

        let body = "[c][escaped \\[label\\]]\n\n[escaped \\[label\\]]: three.md\n";
        let relations = parse_relations(body);
        assert_eq!(relations[0].target, "./three.md");
    }

    #[test]
    fn markdown_links_keep_climbing_paths_until_indexing() {
        let relations = parse_relations("See [outside](../../outside.md).");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].target, "../../outside.md");
    }

    #[test]
    fn markdown_links_are_emitted_before_semantic_relations() {
        let relations = parse_relations("[[wiki]] and [md](x.md)");
        assert_eq!(relations.len(), 2);
        assert_eq!(relations[0].target, "./x.md");
        assert_eq!(relations[1].target, "wiki");
    }

    #[test]
    fn reference_style_markdown_links_resolve() {
        let body = "See [guide](../Guide%20One.md#section) and [reference][ref].\n\
                    ![image](picture.png) and `[code](code.md)` and [web](https://example.com).\n\
                    [[Existing Wiki]]\n\n[ref]: next.md\n";
        let relations = parse_relations(body);
        let targets: Vec<&str> = relations
            .iter()
            .map(|relation| relation.target.as_str())
            .collect();
        assert_eq!(targets, ["../Guide One.md", "./next.md", "Existing Wiki"]);
    }

    #[test]
    fn reference_labels_are_case_insensitive_and_collapse_whitespace() {
        let body = "[Next][] and [SHORTCUT]\n\n[next]: ./next.md\n[shortcut]: root.md\n";
        let relations = parse_relations(body);
        let targets: Vec<&str> = relations
            .iter()
            .map(|relation| relation.target.as_str())
            .collect();
        assert_eq!(targets, ["./next.md", "./root.md"]);
    }

    #[test]
    fn markdown_link_destinations_follow_commonmark() {
        let relations = parse_relations("[a](foo(bar).md) and [b](foo\\)bar.md)");
        assert_eq!(relations[0].target, "./foo(bar).md");
        assert_eq!(relations[1].target, "./foo)bar.md");

        // A title must be the last thing before `)`; unbalanced parens and a
        // second bare word are prose, not links.
        assert!(parse_relations("[a](x.md \"t\" extra)").is_empty());
        assert!(parse_relations("[a](foo(bar.md)").is_empty());
        assert!(parse_relations("[a](a.md b)").is_empty());

        // Whitespace around the destination is allowed.
        let relations = parse_relations("[a]( x.md )");
        assert_eq!(relations[0].target, "./x.md");

        // Escapes are resolved before the path rules apply.
        assert!(parse_relations("[a](foo\\\\bar.md)").is_empty());
    }
}
