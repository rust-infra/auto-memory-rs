//! Project-local file targets: Markdown links and path-shaped wikilinks.
//!
//! Mirrors `basic_memory.markdown.path_links`: the parser records the author's
//! spelling (a bare relative path gains `./` so it reads as a path, not a title),
//! and resolution against the note's own location happens later, when a project
//! path is known.

const PATH_TARGET_PREFIXES: [&str; 3] = ["/", "./", "../"];

/// Whether a relation target names a project file by path rather than identity.
pub fn is_path_target(target: &str) -> bool {
    PATH_TARGET_PREFIXES
        .iter()
        .any(|prefix| target.starts_with(prefix))
}

/// Return the authored project path of a Markdown link, or `None` for anything
/// else.
///
/// URLs, `mailto:`/`file:` links, fragment-only links, network locations, paths
/// with backslashes or NUL bytes, and folder paths are prose, not relations.
/// Percent-encoding is decoded and the query/fragment dropped. A bare relative
/// path gains `./` so the stored target says it is a path, not a title.
pub fn markdown_link_path(href: &str) -> Option<String> {
    if href.starts_with("//") || has_scheme(href) {
        return None;
    }
    let path_end = href.find(['?', '#']).unwrap_or(href.len());
    let raw_path = &href[..path_end];
    if raw_path.is_empty() {
        return None;
    }
    let path = percent_decode(raw_path);
    if path.contains('\\') || path.contains('\0') || path.ends_with('/') {
        return None;
    }
    if is_path_target(&path) {
        Some(path)
    } else {
        Some(format!("./{path}"))
    }
}

/// Resolve a path target against the note that carries it, as a rooted project
/// path (`/folder/note.md`). The target must be a path target.
pub fn resolve_project_path(target: &str, source_path: Option<&str>) -> Option<String> {
    if !is_path_target(target) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    if !target.starts_with('/')
        && let Some(source) = source_path
    {
        let mut segments: Vec<&str> = source.split('/').collect();
        segments.pop();
        for part in segments {
            if !part.is_empty() && part != "." {
                parts.push(part);
            }
        }
    }
    for part in target.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            parts.pop()?;
        } else {
            parts.push(part);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("/{}", parts.join("/")))
    }
}

/// Whether a path target climbs past the project root from the note at
/// `source_path`. Such a target names no project file, so it is not a relation.
pub fn climbs_out_of_project(target: &str, source_path: &str) -> bool {
    is_path_target(target) && resolve_project_path(target, Some(source_path)).is_none()
}

/// Whether `href` begins with an RFC 3986 scheme (`https:`, `mailto:`, `file:`).
fn has_scheme(href: &str) -> bool {
    let Some(colon) = href.find(':') else {
        return false;
    };
    let scheme = &href[..colon];
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
}

/// Decode `%XX` escapes as UTF-8, replacing invalid sequences like Python's
/// `unquote`. Malformed escapes are left as written.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            decoded.push(high * 16 + low);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_links_keep_the_authored_path() {
        assert_eq!(
            markdown_link_path("../Guide%20One.md#section").as_deref(),
            Some("../Guide One.md")
        );
        assert_eq!(markdown_link_path("same.md").as_deref(), Some("./same.md"));
        assert_eq!(
            markdown_link_path("./nested/../same.md").as_deref(),
            Some("./nested/../same.md")
        );
        assert_eq!(markdown_link_path("/root.md").as_deref(), Some("/root.md"));
        assert_eq!(
            markdown_link_path("../../outside.md").as_deref(),
            Some("../../outside.md")
        );
        assert_eq!(
            markdown_link_path("notes/x.md?q=1").as_deref(),
            Some("./notes/x.md")
        );
    }

    #[test]
    fn non_paths_are_ignored() {
        for href in [
            "https://example.com/note.md",
            "//example.com/note.md",
            "mailto:me@example.com",
            "file:///tmp/note.md",
            "https://[broken",
            "#section",
            "bad%00.md",
            "bad%5Cpath.md",
            "./",
            "../",
            "docs/",
        ] {
            assert_eq!(markdown_link_path(href), None, "{href}");
        }
    }

    #[test]
    fn path_targets_resolve_against_the_note() {
        assert_eq!(
            resolve_project_path("../Guide One.md", Some("notes/source.md")).as_deref(),
            Some("/Guide One.md")
        );
        assert_eq!(
            resolve_project_path("./same.md", Some("notes/source.md")).as_deref(),
            Some("/notes/same.md")
        );
        assert_eq!(
            resolve_project_path("./nested/../same.md", Some("notes/source.md")).as_deref(),
            Some("/notes/same.md")
        );
        assert_eq!(
            resolve_project_path("/root.md", Some("notes/source.md")).as_deref(),
            Some("/root.md")
        );
        assert_eq!(
            resolve_project_path("./same.md", None).as_deref(),
            Some("/same.md")
        );
        assert_eq!(
            resolve_project_path("../../outside.md", Some("notes/source.md")),
            None
        );
        assert_eq!(resolve_project_path("../same.md", None), None);
        assert_eq!(
            resolve_project_path("Guide One", Some("notes/source.md")),
            None
        );
    }

    #[test]
    fn climbing_out_of_the_project_is_not_a_relation() {
        assert!(climbs_out_of_project(
            "../../../../outside.md",
            "links/sub/source.md"
        ));
        assert!(!climbs_out_of_project(
            "../../inside.md",
            "links/sub/source.md"
        ));
        assert!(climbs_out_of_project("../up.md", "source.md"));
        assert!(!climbs_out_of_project("./same.md", "source.md"));
        assert!(!climbs_out_of_project("Guide", "source.md"));
    }
}
