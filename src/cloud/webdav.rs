//! Client for the cloud WebDAV file surface.
//!
//! Mirrors the reference `basic_memory.cli.commands.cloud.webdav`: one
//! recursive `PROPFIND` to enumerate a project, `GET` to fetch a file, `PUT`
//! with `X-OC-Mtime` / `If-None-Match` to write one, and 429 rate-limit
//! retries with `Retry-After` handling.

use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};

use super::CloudClient;

/// Root prefix of the WebDAV surface.
pub const WEBDAV_ROOT: &str = "/webdav";
/// `Depth: infinity` listing request body.
const PROPFIND_BODY: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:propfind xmlns:D=\"DAV:\"><D:allprop/></D:propfind>";
/// How many attempts a rate-limited request makes.
pub const RATE_LIMIT_MAX_ATTEMPTS: u32 = 6;
/// Longest wait between rate-limit attempts.
pub const RATE_LIMIT_MAX_WAIT_SECONDS: f64 = 60.0;
/// Shortest wait between rate-limit attempts.
pub const RATE_LIMIT_MIN_WAIT_SECONDS: f64 = 1.0;
/// Fallback wait when a 429 has no usable `Retry-After`.
pub const RATE_LIMIT_FALLBACK_WAIT_SECONDS: f64 = 5.0;
/// Streaming chunk size for file bodies.
pub const STREAM_CHUNK_BYTES: usize = 1024 * 1024;

/// An error from the WebDAV surface.
#[derive(Debug, Clone)]
pub struct WebdavError(pub String);

impl std::fmt::Display for WebdavError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WebdavError {}

/// One file as reported by a `PROPFIND` listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    /// Project-relative POSIX path.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Entity tag (normalized, weak marker preserved), when reported.
    pub etag: Option<String>,
    /// Last-modified time, when reported.
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Clone)]
struct Entry {
    rel_path: String,
    is_collection: bool,
    size: u64,
    etag: Option<String>,
    modified: Option<SystemTime>,
}

/// Percent-encode `value` keeping only RFC 3986 unreserved characters and
/// any bytes in `safe`.
fn quote(value: &str, safe: &str) -> String {
    let mut safe_set = String::from("._-~");
    safe_set.push_str(safe);
    let safe_bytes: Vec<u8> = safe_set.bytes().collect();
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || safe_bytes.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

/// Percent-decode a URI path component.
fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (
                (bytes[index + 1] as char).to_digit(16),
                (bytes[index + 2] as char).to_digit(16),
            )
        {
            out.push((high * 16 + low) as u8);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Build the request path for a project, or for a file inside it.
pub fn webdav_path(project: &str, rel_path: &str) -> String {
    let encoded_project = quote(project, "");
    if rel_path.is_empty() {
        format!("{WEBDAV_ROOT}/{encoded_project}")
    } else {
        format!("{WEBDAV_ROOT}/{encoded_project}/{}", quote(rel_path, "/"))
    }
}

/// Strip surrounding quotes from an entity tag, keeping any weak `W/` marker.
pub fn normalize_etag(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let value = raw.trim();
    if let Some(inner) = value.strip_prefix("W/") {
        let inner = inner.trim().trim_matches('"');
        return Some(format!("W/{inner}"));
    }
    let stripped = value.trim_matches('"');
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_owned())
    }
}

/// Return the entity tag as a usable MD5 content hash, or `None`.
pub fn etag_content_hash(etag: Option<&str>) -> Option<String> {
    let etag = etag?;
    if etag.len() != 32 || !etag.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(etag.to_ascii_lowercase())
}

/// Parse `Retry-After` (delay-seconds or HTTP-date), clamped to a sane range.
pub fn retry_after_seconds(headers: &HeaderMap) -> f64 {
    let Some(raw) = headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
    else {
        return RATE_LIMIT_FALLBACK_WAIT_SECONDS;
    };
    let candidate = raw.trim();
    let seconds = if !candidate.is_empty() && candidate.bytes().all(|byte| byte.is_ascii_digit()) {
        candidate
            .parse::<f64>()
            .unwrap_or(RATE_LIMIT_FALLBACK_WAIT_SECONDS)
    } else {
        match httpdate::parse_http_date(candidate) {
            Ok(retry_at) => match retry_at.duration_since(SystemTime::now()) {
                Ok(delta) => delta.as_secs_f64(),
                Err(error) => -error.duration().as_secs_f64(),
            },
            Err(_) => return RATE_LIMIT_FALLBACK_WAIT_SECONDS,
        }
    };
    seconds.clamp(RATE_LIMIT_MIN_WAIT_SECONDS, RATE_LIMIT_MAX_WAIT_SECONDS)
}

/// A request body that can be replayed for rate-limit retries.
pub enum RequestBody {
    /// No body.
    None,
    /// Fixed string/bytes body.
    Bytes(Vec<u8>),
    /// A file re-read from offset 0 on each attempt.
    File(std::path::PathBuf),
}

impl RequestBody {
    fn to_bytes(&self) -> Result<Option<Vec<u8>>, WebdavError> {
        match self {
            Self::None => Ok(None),
            Self::Bytes(bytes) => Ok(Some(bytes.clone())),
            Self::File(path) => std::fs::read(path).map(Some).map_err(|error| {
                WebdavError(format!("Failed to read {}: {error}", path.display()))
            }),
        }
    }
}

/// Send one request, retrying 429s up to the attempt cap.
///
/// Non-success responses are read in full so callers can quote them; a
/// successful response body is left unread so downloads can stream.
pub async fn rate_limited_request(
    client: &CloudClient,
    method: Method,
    request_path: &str,
    body: &RequestBody,
    headers: &[(String, String)],
) -> Result<reqwest::Response, WebdavError> {
    let mut attempt: u32 = 1;
    loop {
        let payload = body.to_bytes()?;
        let mut builder = client.request(method.clone(), request_path);
        for (key, value) in headers {
            builder = builder.header(key.as_str(), value.as_str());
        }
        if let Some(payload) = payload {
            builder = builder.body(payload);
        }
        let response = builder
            .send()
            .await
            .map_err(|error| WebdavError(format!("{error}")))?;
        if response.status() != StatusCode::TOO_MANY_REQUESTS || attempt == RATE_LIMIT_MAX_ATTEMPTS
        {
            return Ok(response);
        }
        let wait = retry_after_seconds(response.headers());
        // Drop the 429 body before sleeping, like the reference's `await response.aclose()`.
        let _ = response.bytes().await;
        tokio::time::sleep(Duration::from_secs_f64(wait)).await;
        attempt += 1;
    }
}

async fn response_text(response: reqwest::Response) -> String {
    response.text().await.unwrap_or_default()
}

fn rate_limit_detail(status: StatusCode, headers: &HeaderMap) -> String {
    if status != StatusCode::TOO_MANY_REQUESTS {
        return String::new();
    }
    let mut known = Vec::new();
    for (label, header) in [
        ("limit", "x-ratelimit-limit"),
        ("remaining", "x-ratelimit-remaining"),
        ("retry after", "retry-after"),
        ("resets at", "x-ratelimit-reset"),
    ] {
        if let Some(value) = headers.get(header).and_then(|value| value.to_str().ok()) {
            known.push(format!("{label} {value}"));
        }
    }
    if known.is_empty() {
        String::new()
    } else {
        format!(" (rate limit: {})", known.join(", "))
    }
}

async fn describe_response(response: reqwest::Response) -> String {
    let status = response.status();
    let headers = response.headers().clone();
    let text = response_text(response).await;
    let detail = format!("HTTP {} - {}", status.as_u16(), text.trim());
    format!("{detail}{}", rate_limit_detail(status, &headers))
}

/// Enumerate every file in a cloud project with one recursive `PROPFIND`.
pub async fn list_project_files(
    client: &CloudClient,
    project: &str,
) -> Result<Vec<RemoteFile>, WebdavError> {
    let request_path = webdav_path(project, "");
    let headers = vec![
        ("Depth".to_owned(), "infinity".to_owned()),
        ("Content-Type".to_owned(), "application/xml".to_owned()),
    ];
    let response = rate_limited_request(
        client,
        Method::from_bytes(b"PROPFIND").expect("method"),
        &request_path,
        &RequestBody::Bytes(PROPFIND_BODY.as_bytes().to_vec()),
        &headers,
    )
    .await
    .map_err(|error| WebdavError(format!("Failed to list cloud project '{project}': {error}")))?;

    let status = response.status();
    if status == StatusCode::FORBIDDEN {
        let body = response_text(response).await;
        if is_finite_depth_refusal(&body) {
            return Err(WebdavError(format!(
                "The cloud refused to list project '{project}' in one request: it has \
                 more files than one listing may describe. Push and pull cannot run \
                 on this project yet."
            )));
        }
        return Err(WebdavError(format!(
            "Failed to list cloud project '{project}': HTTP 403 - {}",
            body.trim()
        )));
    }
    if !status.is_success() {
        return Err(WebdavError(format!(
            "Failed to list cloud project '{project}': {}",
            describe_response(response).await
        )));
    }
    let listing_xml = response_text(response).await;
    let entries = parse_propfind(&listing_xml, &request_path)?;
    require_recursive_listing(&entries, project)?;
    Ok(entries
        .into_iter()
        .filter(|entry| !entry.is_collection)
        .map(|entry| RemoteFile {
            path: entry.rel_path,
            size: entry.size,
            etag: entry.etag,
            modified: entry.modified,
        })
        .collect())
}

/// Stream one file's bytes into `sink`, returning the reported last-modified time.
pub async fn download_file<W: Write>(
    client: &CloudClient,
    project: &str,
    rel_path: &str,
    sink: &mut W,
) -> Result<Option<SystemTime>, WebdavError> {
    let request_path = webdav_path(project, rel_path);
    let mut response =
        rate_limited_request(client, Method::GET, &request_path, &RequestBody::None, &[])
            .await
            .map_err(|error| WebdavError(format!("Failed to download {rel_path}: {error}")))?;

    let status = response.status();
    if !status.is_success() {
        return Err(WebdavError(format!(
            "Failed to download {rel_path}: {}",
            describe_response(response).await
        )));
    }
    let modified = response
        .headers()
        .get("last-modified")
        .and_then(|value| value.to_str().ok())
        .and_then(parse_http_date);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| WebdavError(format!("Failed to download {rel_path}: {error}")))?
    {
        sink.write_all(&chunk)
            .map_err(|error| WebdavError(format!("Failed to download {rel_path}: {error}")))?;
    }
    Ok(modified)
}

/// Upload one local file to the project, advertising its mtime.
///
/// `create_only` sends `If-None-Match: *`; a 412 then returns `Ok(false)`.
pub async fn upload_file(
    client: &CloudClient,
    project: &str,
    rel_path: &str,
    source: &Path,
    create_only: bool,
) -> Result<bool, WebdavError> {
    let request_path = webdav_path(project, rel_path);
    let metadata = std::fs::metadata(source)
        .map_err(|error| WebdavError(format!("Failed to upload {rel_path}: {error}")))?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let mut headers = vec![
        ("X-OC-Mtime".to_owned(), mtime.to_string()),
        ("Content-Length".to_owned(), metadata.len().to_string()),
    ];
    if create_only {
        headers.push(("If-None-Match".to_owned(), "*".to_owned()));
    }
    let response = rate_limited_request(
        client,
        Method::PUT,
        &request_path,
        &RequestBody::File(source.to_path_buf()),
        &headers,
    )
    .await
    .map_err(|error| WebdavError(format!("Failed to upload {rel_path}: {error}")))?;

    let status = response.status();
    if create_only && status == StatusCode::PRECONDITION_FAILED {
        return Ok(false);
    }
    if !status.is_success() {
        return Err(WebdavError(format!(
            "Failed to upload {rel_path}: {}",
            describe_response(response).await
        )));
    }
    Ok(true)
}

// --- PROPFIND parsing -----------------------------------------------------

/// Whether a 403 body is the RFC 4918 refusal of an infinite-depth PROPFIND.
pub fn is_finite_depth_refusal(xml_text: &str) -> bool {
    let Ok(document) = roxmltree::Document::parse(xml_text) else {
        return false;
    };
    document.root_element().children().any(|child| {
        child.is_element()
            && child.tag_name().name() == "propfind-finite-depth"
            && child.tag_name().namespace() == Some("DAV:")
    })
}

fn dav_name<'a>(node: roxmltree::Node<'a, '_>) -> &'a str {
    node.tag_name().name()
}

fn is_dav(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node.tag_name().namespace() == Some("DAV:")
}

fn text_of(node: Option<roxmltree::Node<'_, '_>>) -> Option<String> {
    let text = node?.text()?.trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}

fn href_path(href: &str) -> String {
    let without_fragment = href.split('#').next().unwrap_or(href);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    // An absolute URI keeps only its path component.
    let path = if let Some(scheme_end) = without_query.find("://") {
        let rest = &without_query[scheme_end + 3..];
        rest.find('/').map(|start| &rest[start..]).unwrap_or("/")
    } else {
        without_query
    };
    unquote(path)
}

fn same_path(href: &str, request_path: &str) -> bool {
    href_path(href).trim_end_matches('/') == unquote(request_path).trim_end_matches('/')
}

fn relative_path(href: &str, request_path: &str) -> Result<String, WebdavError> {
    let collection = format!("{}/", unquote(request_path).trim_end_matches('/'));
    let path = href_path(href);
    if !path.starts_with(&collection) {
        return Err(WebdavError(format!(
            "The cloud listing for '{request_path}' names '{href}', outside it"
        )));
    }
    let rel_path = path[collection.len()..].trim_matches('/').to_owned();
    if rel_path.is_empty() {
        return Err(WebdavError(format!(
            "The cloud listing for '{request_path}' repeats the collection itself"
        )));
    }
    Ok(rel_path)
}

fn parse_propfind(xml_text: &str, request_path: &str) -> Result<Vec<Entry>, WebdavError> {
    let document = roxmltree::Document::parse(xml_text).map_err(|error| {
        WebdavError(format!(
            "Could not parse the cloud listing for '{request_path}': {error}"
        ))
    })?;
    let root = document.root_element();
    let responses: Vec<roxmltree::Node<'_, '_>> = root
        .children()
        .filter(|child| is_dav(*child, "response"))
        .collect();
    let mut entries = Vec::new();
    for (index, response) in responses.into_iter().enumerate() {
        let href =
            text_of(response.children().find(|child| is_dav(*child, "href"))).ok_or_else(|| {
                WebdavError(format!(
                    "The cloud listing for '{request_path}' contains an entry with no href"
                ))
            })?;

        if index == 0 && same_path(&href, request_path) {
            continue;
        }

        let rel_path = relative_path(&href, request_path)?;
        let props = merged_props(response);

        if let Some(display_name) = props
            .get("displayname")
            .and_then(|node| text_of(Some(*node)))
        {
            let last_segment = rel_path.rsplit('/').next().unwrap_or(&rel_path);
            if display_name != last_segment {
                return Err(WebdavError(format!(
                    "The cloud listing for '{request_path}' names {display_name:?} \
                     at an href that decodes to {rel_path:?}"
                )));
            }
        }

        entries.push(Entry {
            rel_path,
            is_collection: is_collection(&props),
            size: parse_size(&props)?,
            etag: normalize_etag(
                props
                    .get("getetag")
                    .and_then(|node| text_of(Some(*node)))
                    .as_deref(),
            ),
            modified: parse_http_date_prop(
                props
                    .get("getlastmodified")
                    .and_then(|node| text_of(Some(*node)))
                    .as_deref(),
            )?,
        });
    }
    Ok(entries)
}

fn merged_props<'a, 'input>(
    response: roxmltree::Node<'a, 'input>,
) -> std::collections::HashMap<String, roxmltree::Node<'a, 'input>> {
    let mut props = std::collections::HashMap::new();
    for propstat in response
        .children()
        .filter(|child| is_dav(*child, "propstat"))
    {
        let Some(prop) = propstat.children().find(|child| is_dav(*child, "prop")) else {
            continue;
        };
        for child in prop.children().filter(|child| child.is_element()) {
            props.entry(dav_name(child).to_owned()).or_insert(child);
        }
    }
    props
}

fn is_collection(props: &std::collections::HashMap<String, roxmltree::Node<'_, '_>>) -> bool {
    let Some(resource_type) = props.get("resourcetype") else {
        return false;
    };
    resource_type
        .children()
        .any(|child| is_dav(child, "collection"))
}

fn parse_size(
    props: &std::collections::HashMap<String, roxmltree::Node<'_, '_>>,
) -> Result<u64, WebdavError> {
    let Some(raw) = props
        .get("getcontentlength")
        .and_then(|node| text_of(Some(*node)))
    else {
        return Ok(0);
    };
    if raw.is_empty() {
        return Ok(0);
    }
    raw.parse::<u64>().map_err(|_| {
        WebdavError(format!(
            "The cloud reported a non-numeric file size: '{raw}'"
        ))
    })
}

fn parse_http_date(raw: &str) -> Option<SystemTime> {
    httpdate::parse_http_date(raw).ok()
}

fn parse_http_date_prop(raw: Option<&str>) -> Result<Option<SystemTime>, WebdavError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    match httpdate::parse_http_date(raw) {
        Ok(time) => Ok(Some(time)),
        Err(_) => Err(WebdavError(format!(
            "The cloud reported an unparseable timestamp: '{raw}'"
        ))),
    }
}

fn require_recursive_listing(entries: &[Entry], project: &str) -> Result<(), WebdavError> {
    let mut directories_with_files: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    for entry in entries.iter().filter(|entry| !entry.is_collection) {
        let mut current = entry.rel_path.as_str();
        while let Some((parent, _)) = current.rsplit_once('/') {
            directories_with_files.insert(parent.to_owned());
            current = parent;
        }
    }
    let empty: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.is_collection && !directories_with_files.contains(&entry.rel_path))
        .map(|entry| entry.rel_path.as_str())
        .collect();
    if !empty.is_empty() {
        return Err(WebdavError(format!(
            "The cloud answered the listing of project '{project}' one level deep, so it \
             does not yet support the recursive listing (Depth: infinity) this version \
             of auto-memory needs. Retry after the cloud service has been updated."
        )));
    }
    Ok(())
}

impl From<super::CloudApiError> for WebdavError {
    fn from(error: super::CloudApiError) -> Self {
        Self(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webdav_path_encodes_project_and_keeps_path_separators() {
        assert_eq!(webdav_path("proj", ""), "/webdav/proj");
        assert_eq!(
            webdav_path("my project", "notes/a b.md"),
            "/webdav/my%20project/notes/a%20b.md"
        );
        assert_eq!(
            webdav_path("proj", "a#draft?.md"),
            "/webdav/proj/a%23draft%3F.md"
        );
    }

    #[test]
    fn normalize_etag_strips_quotes_and_preserves_weak_marker() {
        assert_eq!(normalize_etag(Some("\"abc\"")), Some("abc".to_owned()));
        assert_eq!(normalize_etag(Some("W/\"abc\"")), Some("W/abc".to_owned()));
        assert_eq!(normalize_etag(Some("\"\"")), None);
        assert_eq!(normalize_etag(None), None);
    }

    #[test]
    fn etag_content_hash_accepts_only_single_part_md5() {
        assert_eq!(
            etag_content_hash(Some("D41D8CD98F00B204E9800998ECF8427E")),
            Some("d41d8cd98f00b204e9800998ecf8427e".to_owned())
        );
        assert_eq!(
            etag_content_hash(Some("W/d41d8cd98f00b204e9800998ecf8427e")),
            None
        );
        assert_eq!(
            etag_content_hash(Some("d41d8cd98f00b204e9800998ecf8427e-2")),
            None
        );
        assert_eq!(etag_content_hash(Some("opaque")), None);
        assert_eq!(etag_content_hash(None), None);
    }

    #[test]
    fn retry_after_parses_delay_and_http_date() {
        let mut headers = HeaderMap::new();
        assert_eq!(
            retry_after_seconds(&headers),
            RATE_LIMIT_FALLBACK_WAIT_SECONDS
        );
        headers.insert("retry-after", "7".parse().expect("value"));
        assert_eq!(retry_after_seconds(&headers), 7.0);
        headers.insert("retry-after", "0".parse().expect("value"));
        assert_eq!(retry_after_seconds(&headers), RATE_LIMIT_MIN_WAIT_SECONDS);
        headers.insert("retry-after", "999".parse().expect("value"));
        assert_eq!(retry_after_seconds(&headers), RATE_LIMIT_MAX_WAIT_SECONDS);
        headers.insert("retry-after", "not-a-date".parse().expect("value"));
        assert_eq!(
            retry_after_seconds(&headers),
            RATE_LIMIT_FALLBACK_WAIT_SECONDS
        );
    }

    #[test]
    fn propfind_parsing_reads_files_and_collections() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
<D:response><D:href>/webdav/proj/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
<D:response><D:href>/webdav/proj/notes/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
<D:response><D:href>/webdav/proj/notes/a%20b.md</D:href><D:propstat><D:prop><D:resourcetype/><D:displayname>a b.md</D:displayname><D:getcontentlength>5</D:getcontentlength><D:getetag>"d41d8cd98f00b204e9800998ecf8427e"</D:getetag><D:getlastmodified>Mon, 08 Jun 2026 10:30:00 GMT</D:getlastmodified></D:prop></D:propstat></D:response>
</D:multistatus>"#;
        let entries = parse_propfind(xml, "/webdav/proj").expect("parse");
        assert_eq!(entries.len(), 2);
        let dir = entries
            .iter()
            .find(|entry| entry.is_collection)
            .expect("dir");
        assert_eq!(dir.rel_path, "notes");
        let file = entries
            .iter()
            .find(|entry| !entry.is_collection)
            .expect("file");
        assert_eq!(file.rel_path, "notes/a b.md");
        assert_eq!(file.size, 5);
        assert_eq!(
            file.etag.as_deref(),
            Some("d41d8cd98f00b204e9800998ecf8427e")
        );
        assert!(file.modified.is_some());
    }

    #[test]
    fn finite_depth_refusal_is_recognized() {
        assert!(is_finite_depth_refusal(
            "<D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>"
        ));
        assert!(!is_finite_depth_refusal(
            "<D:error xmlns:D=\"DAV:\"><D:other/></D:error>"
        ));
        assert!(!is_finite_depth_refusal("not xml"));
    }
}
