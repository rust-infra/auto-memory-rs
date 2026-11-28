//! Comrak-backed Markdown scan shared by the line-oriented domain parsers.
//!
//! comrak owns CommonMark syntax: which spans are Markdown links, what resolved
//! a reference link, which lines belong to fenced/indented code, and which lines
//! are an HTML block. The observation/relation grammars still run on raw source
//! lines (they need the author's spelling, escapes, and `#bm:` directives), but
//! those lines are gated by this scan.

use std::collections::{HashMap, HashSet};

use comrak::nodes::{AstNode, NodeValue};
use comrak::{Arena, Options, parse_document};

/// Markdown facts the line-oriented domain parsers need.
#[derive(Debug, Default)]
pub(crate) struct MarkdownScan {
    /// Markdown link destinations grouped by 0-based source line, in source order.
    pub(crate) links_by_line: HashMap<usize, Vec<String>>,
    /// 0-based source lines inside code or HTML blocks.
    pub(crate) blocked_lines: HashSet<usize>,
}

impl MarkdownScan {
    /// Parse `body` once and collect the facts shared by observations and relations.
    pub(crate) fn scan(body: &str) -> Self {
        let arena = Arena::new();
        let root = parse_document(&arena, body, &Options::default());
        let mut scan = Self::default();
        walk(root, &mut scan);
        scan
    }
}

fn walk<'a>(node: &'a AstNode<'a>, scan: &mut MarkdownScan) {
    {
        let data = node.data.borrow();
        match &data.value {
            NodeValue::Link(link) => {
                let line = data.sourcepos.start.line;
                if line >= 1 {
                    scan.links_by_line
                        .entry(line - 1)
                        .or_default()
                        .push(link.url.clone());
                }
            }
            NodeValue::CodeBlock(_) | NodeValue::HtmlBlock(_) => {
                let start = data.sourcepos.start.line.max(1);
                let end = data.sourcepos.end.line;
                for line in start..=end {
                    scan.blocked_lines.insert(line - 1);
                }
            }
            _ => {}
        }
    }
    for child in node.children() {
        walk(child, scan);
    }
}
