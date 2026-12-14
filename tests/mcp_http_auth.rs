//! End-to-end test of the optional bearer token on the MCP HTTP transports.
//!
//! Both transports mount the same auth layer, so the Streamable HTTP cases drive the
//! 401 and accepted-token paths and the SSE case confirms the legacy routes are not
//! exempt.

mod common;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use auto_memory::adapters::mcp::http::{
    AuthToken, HostAllowlist, HttpServer, bind, serve_on_guarded, serve_sse_on_guarded,
};
use common::indexed_store;
use serde_json::{Value, json};
use tokio::sync::Mutex;

struct Response {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

impl Response {
    fn frame(&self, id: u64) -> Value {
        for line in self.body.lines() {
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(data.trim()) else {
                continue;
            };
            if value["id"] == id {
                return value;
            }
        }
        panic!("no frame for id {id} in body:\n{}", self.body);
    }
}

/// One HTTP/1.1 request, with an optional bearer token.
fn request(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<&Value>,
    bearer: Option<&str>,
) -> Response {
    let body = body.map(ToString::to_string).unwrap_or_default();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n\
         Accept: application/json, text/event-stream\r\nConnection: close\r\n"
    );
    if !body.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    if let Some(token) = bearer {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(&body);

    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(request.as_bytes()).expect("write request");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read response");

    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("header terminator");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("status line");
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let body = if headers.get("transfer-encoding").map(String::as_str) == Some("chunked") {
        dechunk(&raw[split + 4..])
    } else {
        String::from_utf8_lossy(&raw[split + 4..]).into_owned()
    };
    Response {
        status,
        headers,
        body,
    }
}

fn initialize_body() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "mcp-auth-test", "version": "0.1.0" },
        },
    })
}

/// Decode an HTTP/1.1 chunked body.
fn dechunk(raw: &[u8]) -> String {
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some(end) = rest.windows(2).position(|window| window == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&rest[..end]).trim(), 16)
            .expect("chunk size");
        if size == 0 {
            break;
        }
        let start = end + 2;
        out.extend_from_slice(&rest[start..start + size]);
        rest = &rest[start + size + 2..];
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn server(auth: AuthToken) -> (common::Scratch, HttpServer) {
    let (scratch, store, project_id) = indexed_store("mcp-http-auth");
    let external_id = common::block_on(store.project_by_permalink("oracle"))
        .expect("read project")
        .expect("project row")
        .external_id;
    let vault = scratch.join("vault");
    (
        scratch,
        HttpServer::new(
            Arc::new(Mutex::new(store)),
            project_id,
            "oracle",
            external_id,
            "oracle",
            vault,
        )
        .with_auth(auth),
    )
}

async fn spawn_streamable(auth: AuthToken) -> (common::Scratch, std::net::SocketAddr) {
    let (scratch, server) = server(auth);
    let listener = bind("127.0.0.1", 0).await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = serve_on_guarded(
            server,
            listener,
            "/mcp",
            HostAllowlist::default(),
            async move {
                let _ = shutdown_rx.await;
            },
        )
        .await;
    });
    std::mem::forget(shutdown);
    (scratch, addr)
}

async fn spawn_sse(auth: AuthToken) -> (common::Scratch, std::net::SocketAddr) {
    let (scratch, server) = server(auth);
    let listener = bind("127.0.0.1", 0).await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = serve_sse_on_guarded(server, listener, HostAllowlist::default(), async move {
            let _ = shutdown_rx.await;
        })
        .await;
    });
    std::mem::forget(shutdown);
    (scratch, addr)
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_without_a_token_are_refused() {
    let (_scratch, addr) = spawn_streamable(AuthToken::new("s3cret").expect("token")).await;
    let response = request(addr, "POST", "/mcp", Some(&initialize_body()), None);
    assert_eq!(response.status, 401, "body: {}", response.body);
    assert_eq!(
        response.headers.get("www-authenticate").map(String::as_str),
        Some("Bearer")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_token_is_refused() {
    let (_scratch, addr) = spawn_streamable(AuthToken::new("s3cret").expect("token")).await;
    let response = request(
        addr,
        "POST",
        "/mcp",
        Some(&initialize_body()),
        Some("not-the-token"),
    );
    assert_eq!(response.status, 401, "body: {}", response.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_file_is_trimmed_and_accepted() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("token");
    std::fs::write(&path, "s3cret\n").expect("write token");
    let auth = AuthToken::from_file(&path).expect("token file");
    let (_scratch, addr) = spawn_streamable(auth).await;
    let response = request(
        addr,
        "POST",
        "/mcp",
        Some(&initialize_body()),
        Some("s3cret"),
    );
    assert_eq!(response.status, 200, "body: {}", response.body);
    assert!(response.headers.contains_key("mcp-session-id"));
    assert_eq!(
        response.frame(1)["result"]["serverInfo"]["name"],
        json!("auto-memory-rs")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sse_routes_require_the_token() {
    let (_scratch, addr) = spawn_sse(AuthToken::new("s3cret").expect("token")).await;
    let stream = request(addr, "GET", "/sse", None, None);
    assert_eq!(stream.status, 401, "body: {}", stream.body);
    let message = request(addr, "POST", "/messages/?session_id=missing", None, None);
    assert_eq!(message.status, 401, "body: {}", message.body);
}

#[test]
fn auth_flags_must_be_used_together() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args([
            "mcp",
            "--http",
            "--auth-token",
            "s3cret",
            "--auth-token-file",
            "token",
        ])
        .output()
        .expect("run auto-memory");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot be used with") || stderr.contains("mutually exclusive"),
        "{stderr}"
    );
}

#[test]
fn auth_flags_require_an_http_transport() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["mcp", "--auth-token", "s3cret"])
        .output()
        .expect("run auto-memory");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("require an HTTP transport"), "{stderr}");
}

#[test]
fn a_missing_token_file_is_reported() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args([
            "mcp",
            "--http",
            "--auth-token-file",
            "/definitely/not/a/token/file",
        ])
        .output()
        .expect("run auto-memory");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to read auth token file"),
        "{stderr}"
    );
}
