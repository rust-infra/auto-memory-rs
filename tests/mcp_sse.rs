//! End-to-end test of the legacy MCP SSE transport.

mod common;

use std::sync::Arc;
use std::time::Duration;

use auto_memory::adapters::mcp::http::{HostAllowlist, HttpServer, bind, serve_sse_on_guarded};
use common::indexed_store;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

async fn read_until_data(reader: &mut BufReader<TcpStream>, needle: &str) -> String {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).await.expect("read sse");
            assert!(read > 0, "SSE stream ended");
            let line = line.trim_end();
            if let Some(data) = line.strip_prefix("data: ") {
                if data.contains(needle) {
                    return data.to_owned();
                }
            }
        }
    })
    .await
    .expect("timed out waiting for SSE data")
}

#[tokio::test(flavor = "multi_thread")]
async fn sse_endpoint_and_initialize_round_trip() {
    let (scratch, store, project_id) = indexed_store("mcp-sse");
    let vault = scratch.join("vault");
    let server = HttpServer::new(
        Arc::new(Mutex::new(store)),
        project_id,
        "oracle",
        "ext-oracle",
        "oracle",
        &vault,
    );
    let listener = bind("127.0.0.1", 0).await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = serve_sse_on_guarded(server, listener, HostAllowlist::default(), async {
            let _ = shutdown_rx.await;
        })
        .await;
    });

    let stream = TcpStream::connect(addr).await.expect("connect sse");
    let mut reader = BufReader::new(stream);
    reader
        .get_mut()
        .write_all(
            format!("GET /sse HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n\r\n")
                .as_bytes(),
        )
        .await
        .expect("write GET");
    let endpoint = read_until_data(&mut reader, "/messages/?session_id=").await;

    let mut post = TcpStream::connect(addr).await.expect("connect post");
    let body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string();
    post.write_all(
        format!(
            "POST {endpoint} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .expect("write POST");
    let mut post_reader = BufReader::new(post);
    let mut status = String::new();
    post_reader.read_line(&mut status).await.expect("status");
    assert!(status.contains("202"), "{status}");

    let frame = read_until_data(&mut reader, "\"id\":1").await;
    let frame: Value = serde_json::from_str(&frame).expect("frame json");
    assert_eq!(frame["result"]["serverInfo"]["name"], "auto-memory-rs");
    let _ = shutdown.send(());
}
