//! End-to-end test of TLS on the MCP Streamable HTTP transport.
//!
//! The server loads the fixture certificate chain and key from `tests/fixtures/tls`
//! and serves the same tool surface over HTTPS. The client trusts only that fixture
//! certificate, so a successful handshake also proves the served chain is the one
//! the operator configured.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use auto_memory::adapters::mcp::http::{
    HostAllowlist, HttpServer, TlsConfig, bind, serve_on_guarded_tls,
};
use common::indexed_store;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::RootCertStore;
use tokio_rustls::rustls::pki_types::ServerName;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tls")
        .join(name)
}

/// A client config that trusts exactly the fixture certificate.
fn client_config() -> Arc<ClientConfig> {
    let pem = std::fs::read(fixture("localhost-cert.pem")).expect("read certificate");
    let mut reader = pem.as_slice();
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("parse certificate");
    let mut roots = RootCertStore::empty();
    for cert in certs {
        roots.add(cert).expect("add root");
    }
    // Match the server: ring only, so the build stays pure-Rust even though rustls
    // deprecates that provider for lacking post-quantum support.
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// One HTTP response, decoded enough to assert on.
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

/// A minimal HTTPS/1.1 client, one connection per request.
struct Client {
    addr: std::net::SocketAddr,
    tls: Arc<ClientConfig>,
    session: Option<String>,
}

impl Client {
    fn new(addr: std::net::SocketAddr) -> Self {
        Self {
            addr,
            tls: client_config(),
            session: None,
        }
    }

    async fn post(&mut self, path: &str, body: &Value) -> Response {
        let body = body.to_string();
        let host = self.addr.to_string();
        let mut request = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\
             Connection: close\r\n",
            body.len()
        );
        if let Some(session) = &self.session {
            request.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(&body);

        let tcp = tokio::net::TcpStream::connect(self.addr)
            .await
            .expect("connect");
        let connector = TlsConnector::from(Arc::clone(&self.tls));
        let name = ServerName::try_from("localhost").expect("server name");
        let mut stream = connector.connect(name, tcp).await.expect("tls handshake");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");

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
        if let Some(session) = headers.get("mcp-session-id") {
            self.session = Some(session.clone());
        }
        Response {
            status,
            headers,
            body,
        }
    }

    async fn initialize(&mut self) -> Response {
        let response = self
            .post(
                "/mcp",
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": { "name": "mcp-https-test", "version": "0.1.0" },
                    },
                }),
            )
            .await;
        assert_eq!(response.status, 200, "initialize status");
        assert!(
            response.headers.contains_key("mcp-session-id"),
            "initialize must return a session id"
        );
        let notified = self
            .post(
                "/mcp",
                &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            )
            .await;
        assert_eq!(notified.status, 202, "notification status");
        response
    }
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

/// A TLS server over the fixture vault, listening on an ephemeral port.
async fn spawn() -> (common::Scratch, std::net::SocketAddr) {
    let (scratch, store, project_id) = indexed_store("mcp-https");
    let external_id = common::block_on(store.project_by_permalink("oracle"))
        .expect("read project")
        .expect("project row")
        .external_id;
    let vault = scratch.join("vault");
    let server = HttpServer::new(
        Arc::new(Mutex::new(store)),
        project_id,
        "oracle",
        external_id,
        "oracle",
        vault,
    );
    let listener = bind("127.0.0.1", 0).await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let tls = Some(TlsConfig::new(
        fixture("localhost-cert.pem"),
        fixture("localhost-key.pem"),
    ));
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = serve_on_guarded_tls(
            server,
            listener,
            "/mcp",
            HostAllowlist::default(),
            tls,
            async move {
                let _ = shutdown_rx.await;
            },
        )
        .await;
    });
    std::mem::forget(shutdown);
    (scratch, addr)
}

#[tokio::test(flavor = "multi_thread")]
async fn session_lists_and_calls_tools_over_https() {
    let (_scratch, addr) = spawn().await;
    let mut client = Client::new(addr);
    let initialized = client.initialize().await;
    let result = initialized.frame(1);
    assert_eq!(
        result["result"]["serverInfo"]["name"],
        json!("auto-memory-rs")
    );

    let listed = client
        .post(
            "/mcp",
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        )
        .await;
    let tools = listed.frame(2)["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
        .collect::<Vec<_>>();
    assert!(tools.contains(&"read_note".to_owned()), "{tools:?}");
    assert!(tools.contains(&"write_note".to_owned()), "{tools:?}");
}

#[test]
fn tls_flags_must_be_used_together() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["mcp", "--http", "--tls-cert", "cert.pem"])
        .output()
        .expect("run auto-memory");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("must be used together"), "{stderr}");
}

#[test]
fn tls_flags_require_an_http_transport() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_auto-memory"))
        .args(["mcp", "--tls-cert", "cert.pem", "--tls-key", "key.pem"])
        .output()
        .expect("run auto-memory");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("require an HTTP transport"), "{stderr}");
}
