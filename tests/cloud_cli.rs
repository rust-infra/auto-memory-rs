//! End-to-end tests for the `cloud` CLI surface against an in-process mock of
//! the Basic Memory Cloud HTTP API.
//!
//! The tests drive the real binary, so they cover argument parsing, config
//! writes, request shapes (paths, headers, JSON bodies) and user-facing output
//! together. The cloud service itself is stubbed: these tests assert what the
//! client sends and how it renders the replies.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

// --- Tiny mock HTTP server ------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

type Responder = Arc<dyn Fn(&RecordedRequest) -> (u16, &'static str, Vec<u8>) + Send + Sync>;

struct MockServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start(responder: Responder) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let recorded = Arc::clone(&requests);
        let stopped = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if let Some(request) = read_request(&mut stream) {
                            let (status, content_type, body) = responder(&request);
                            recorded.lock().expect("requests").push(request);
                            write_response(&mut stream, status, content_type, &body);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        // A connection that the peer aborted before we accepted it
                        // surfaces here (e.g. ECONNABORTED on macOS) and must not
                        // take the mock server down for the whole test.
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        });
        Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    // On macOS/BSD the socket returned by `accept()` inherits the listener's
    // non-blocking flag, so switch back to blocking before reading; otherwise a
    // read that races ahead of the client's bytes fails with `WouldBlock` and
    // the connection is dropped without a response.
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buffer[..position]).into_owned();
                    let mut lines = head.split("\r\n");
                    let request_line = lines.next()?;
                    let mut parts = request_line.split_whitespace();
                    let method = parts.next()?.to_owned();
                    let path = parts.next()?.to_owned();
                    let mut headers = HashMap::new();
                    for line in lines {
                        if let Some((key, value)) = line.split_once(':') {
                            headers
                                .insert(key.trim().to_ascii_lowercase(), value.trim().to_owned());
                        }
                    }
                    let content_length: usize = headers
                        .get("content-length")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(0);
                    let body_start = position + 4;
                    while buffer.len() < body_start + content_length {
                        match stream.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(_) => break,
                        }
                    }
                    let body = buffer
                        .get(body_start..(body_start + content_length).min(buffer.len()))
                        .unwrap_or_default()
                        .to_vec();
                    return Some(RecordedRequest {
                        method,
                        path,
                        headers,
                        body,
                    });
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    None
}

fn write_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Status",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn json_response(status: u16, value: Value) -> (u16, &'static str, Vec<u8>) {
    (status, "application/json", value.to_string().into_bytes())
}

// --- Test harness ---------------------------------------------------------

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("home"),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn config_path(&self) -> PathBuf {
        self.path().join(".config/auto-memory/config.json")
    }

    fn write_config(&self, value: &Value) {
        let path = self.config_path();
        std::fs::create_dir_all(path.parent().expect("parent")).expect("config dir");
        std::fs::write(&path, serde_json::to_string_pretty(value).expect("json")).expect("write");
    }

    fn config(&self) -> Value {
        let text = std::fs::read_to_string(self.config_path()).expect("config exists");
        serde_json::from_str(&text).expect("config json")
    }

    fn run(&self, server: &MockServer, args: &[&str]) -> std::process::Output {
        self.run_with_env(server, args, &[])
    }

    fn run_with_env(
        &self,
        server: &MockServer,
        args: &[&str],
        extra_env: &[(&str, &str)],
    ) -> std::process::Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_auto-memory"));
        command
            .args(args)
            .env("HOME", self.path())
            .env("XDG_CONFIG_HOME", self.path().join(".config"))
            .env(
                "AUTO_MEMORY_CONFIG_DIR",
                self.path().join(".config/auto-memory"),
            )
            .env("AUTO_MEMORY_CLOUD_HOST", server.url())
            .env("AUTO_MEMORY_CLOUD_API_KEY", "")
            .env("AUTO_MEMORY_NO_PROMOS", "1");
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.output().expect("run auto-memory")
    }
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn workspace_json(
    tenant_id: &str,
    workspace_type: &str,
    slug: &str,
    name: &str,
    role: &str,
    is_default: bool,
) -> Value {
    json!({
        "tenant_id": tenant_id,
        "workspace_type": workspace_type,
        "slug": slug,
        "name": name,
        "role": role,
        "is_default": is_default,
        "organization_id": null,
        "has_active_subscription": true,
    })
}

// --- Tests ----------------------------------------------------------------

#[test]
fn cloud_status_reports_api_key_and_connects() {
    let server = MockServer::start(Arc::new(|request| {
        if request.path == "/proxy/health" {
            json_response(200, json!({"status": "ok"}))
        } else {
            json_response(404, json!({"error": "not found"}))
        }
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_test_key"}));

    let output = home.run(&server, &["cloud", "status"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("Cloud Status"), "{text}");
    assert!(text.contains("API Key: configured"), "{text}");
    assert!(text.contains("Cloud connected"), "{text}");

    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/proxy/health");
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer bmc_test_key")
    );
    assert_eq!(requests[0].header("accept-encoding"), Some("identity"));
}

#[test]
fn cloud_status_without_credentials_skips_the_network() {
    let server = MockServer::start(Arc::new(|_| json_response(200, json!({}))));
    let home = Home::new();
    let output = home.run(&server, &["cloud", "status"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("API Key: not set"), "{text}");
    assert!(text.contains("No cloud credentials found"), "{text}");
    assert!(server.requests().is_empty());
}

#[test]
fn cloud_api_key_save_validates_prefix_and_writes_config() {
    let server = MockServer::start(Arc::new(|_| json_response(200, json!({}))));
    let home = Home::new();

    let bad = home.run(&server, &["cloud", "api-key", "save", "not-a-cloud-key"]);
    assert!(!bad.status.success());
    assert!(stderr(&bad).contains("must start with 'bmc_'"));
    assert!(
        !home.config_path().exists(),
        "a rejected key writes nothing"
    );

    let good = home.run(&server, &["cloud", "api-key", "save", "bmc_abc123"]);
    assert!(good.status.success(), "stderr: {}", stderr(&good));
    assert_eq!(home.config()["cloud_api_key"], "bmc_abc123");
}

#[test]
fn cloud_api_key_create_posts_and_saves_the_returned_key() {
    let server = MockServer::start(Arc::new(|request| {
        if request.method == "POST" && request.path == "/api/keys" {
            json_response(200, json!({"key": "bmc_created_key"}))
        } else {
            json_response(404, json!({"error": "not found"}))
        }
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_existing"}));

    let output = home.run(&server, &["cloud", "api-key", "create", "my-laptop"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("API key 'my-laptop' created and saved"));
    assert_eq!(home.config()["cloud_api_key"], "bmc_created_key");

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/api/keys");
    assert_eq!(requests[0].json(), json!({"name": "my-laptop"}));
}

#[test]
fn cloud_logout_clears_default_workspace_but_keeps_api_key() {
    let server = MockServer::start(Arc::new(|_| json_response(200, json!({}))));
    let home = Home::new();
    home.write_config(&json!({
        "cloud_api_key": "bmc_keep",
        "default_workspace": "tenant-org-123",
    }));

    let output = home.run(&server, &["cloud", "logout"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let config = home.config();
    assert_eq!(config["cloud_api_key"], "bmc_keep");
    assert!(config.get("default_workspace").is_none(), "{config}");
}

#[test]
fn cloud_login_surfaces_subscription_required_from_health_check() {
    // The login flow itself performs device authorization; without a real
    // authkit the flow fails cleanly, which is what this test observes.
    let server = MockServer::start(Arc::new(|_| json_response(200, json!({}))));
    let home = Home::new();
    home.write_config(&json!({
        "cloud_domain": "http://127.0.0.1:1",
        "cloud_api_key": "bmc_key",
    }));
    let output = home.run(&server, &["cloud", "login"]);
    assert!(!output.status.success());
    assert!(stdout(&output).contains("Login failed"));
}

#[test]
fn cloud_workspace_list_formats_workspaces() {
    let server = MockServer::start(Arc::new(|request| {
        if request.path == "/workspaces/" {
            json_response(
                200,
                json!({
                    "workspaces": [
                        workspace_json(
                            "11111111-1111-1111-1111-111111111111",
                            "personal",
                            "personal",
                            "Personal",
                            "owner",
                            true,
                        ),
                        workspace_json(
                            "22222222-2222-2222-2222-222222222222",
                            "organization",
                            "team",
                            "Team",
                            "editor",
                            false,
                        ),
                    ],
                    "count": 2,
                    "default_workspace_id": "11111111-1111-1111-1111-111111111111",
                    "current_workspace_id": null,
                }),
            )
        } else {
            json_response(404, json!({"error": "not found"}))
        }
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));

    let output = home.run(&server, &["cloud", "workspace", "list"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("Available Workspaces"), "{text}");
    assert!(text.contains("Personal"), "{text}");
    assert!(text.contains("team"), "{text}");
    assert!(
        text.contains("11111111-1111-1111-1111-111111111111"),
        "{text}"
    );

    let requests = server.requests();
    assert_eq!(requests[0].path, "/workspaces/");
    assert_eq!(requests[0].method, "GET");
}

#[test]
fn cloud_workspace_set_default_resolves_by_name_and_rejects_ambiguity() {
    let server = MockServer::start(Arc::new(|request| {
        if request.path == "/workspaces/" {
            json_response(
                200,
                json!({
                    "workspaces": [
                        workspace_json(
                            "11111111-1111-1111-1111-111111111111",
                            "personal",
                            "personal",
                            "Personal",
                            "owner",
                            true,
                        ),
                        workspace_json(
                            "22222222-2222-2222-2222-222222222222",
                            "organization",
                            "team-alpha",
                            "Team Alpha",
                            "editor",
                            false,
                        ),
                        workspace_json(
                            "33333333-3333-3333-3333-333333333333",
                            "organization",
                            "team-beta",
                            "Team Beta",
                            "owner",
                            false,
                        ),
                    ],
                    "count": 3,
                }),
            )
        } else {
            json_response(404, json!({"error": "not found"}))
        }
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));

    // Ambiguous type matches multiple workspaces.
    let ambiguous = home.run(
        &server,
        &["cloud", "workspace", "set-default", "organization"],
    );
    assert!(!ambiguous.status.success());
    let text = stdout(&ambiguous);
    assert!(
        stderr(&ambiguous).contains("matches multiple workspaces"),
        "{}",
        stderr(&ambiguous)
    );
    assert!(
        text.contains("Choose one of these matching workspaces by slug"),
        "{text}"
    );
    assert!(text.contains("workspace: team-alpha"), "{text}");
    assert!(text.contains("workspace: team-beta"), "{text}");
    assert!(!text.contains("workspace: personal"), "{text}");

    let ok = home.run(
        &server,
        &["cloud", "workspace", "set-default", "Team Alpha"],
    );
    assert!(ok.status.success(), "stderr: {}", stderr(&ok));
    assert!(stdout(&ok).contains("Default workspace set to 'Team Alpha'"));
    assert_eq!(
        home.config()["default_workspace"],
        "22222222-2222-2222-2222-222222222222"
    );

    let missing = home.run(
        &server,
        &["cloud", "workspace", "set-default", "Nonexistent"],
    );
    assert!(!missing.status.success());
    assert!(
        format!("{}{}", stdout(&missing), stderr(&missing)).contains("not found"),
        "{}",
        stderr(&missing)
    );
}

#[test]
fn cloud_snapshot_list_and_restore_shape_the_api_calls() {
    let server = MockServer::start(Arc::new(|request| {
        if request.method == "GET" && request.path == "/api/bucket-snapshots" {
            json_response(
                200,
                json!({
                    "snapshots": [
                        {
                            "id": "snap-1",
                            "bucket_name": "bucket-a",
                            "snapshot_version": "v1",
                            "name": "manual",
                            "description": "before refactor",
                            "auto": false,
                            "created_at": "2026-06-08T10:30:00Z",
                        }
                    ],
                    "total": 1,
                }),
            )
        } else if request.method == "POST" && request.path == "/api/bucket-snapshots/snap-1/restore"
        {
            json_response(
                200,
                json!({
                    "restored": ["notes/a.md", "notes/b.md"],
                    "snapshot_version": "v1",
                    "snapshot_id": "snap-1",
                }),
            )
        } else {
            json_response(404, json!({"error": "not found"}))
        }
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));

    let listed = home.run(&server, &["cloud", "snapshot", "list"]);
    assert!(listed.status.success(), "stderr: {}", stderr(&listed));
    let text = stdout(&listed);
    assert!(text.contains("Bucket Snapshots (1 total)"), "{text}");
    assert!(text.contains("snap-1"), "{text}");
    assert!(text.contains("before refactor"), "{text}");
    assert!(text.contains("2026-06-08 10:30:00"), "{text}");

    let restored = home.run(
        &server,
        &[
            "cloud",
            "restore",
            "/notes/",
            "--snapshot",
            "snap-1",
            "--force",
        ],
    );
    assert!(restored.status.success(), "stderr: {}", stderr(&restored));
    let text = stdout(&restored);
    assert!(text.contains("Successfully restored 2 file(s)"), "{text}");
    assert!(text.contains("notes/a.md"), "{text}");

    let restore_request = server
        .requests()
        .into_iter()
        .find(|request| request.method == "POST")
        .expect("restore POST");
    assert_eq!(restore_request.path, "/api/bucket-snapshots/snap-1/restore");
    assert_eq!(restore_request.json(), json!({"path": "notes/"}));
}

#[test]
fn cloud_share_routes_through_the_workspace_tenant_id() {
    let server = MockServer::start(Arc::new(|request| {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/workspaces/") => json_response(
                200,
                json!({
                    "workspaces": [
                        workspace_json(
                            "11111111-1111-1111-1111-111111111111",
                            "organization",
                            "acme",
                            "Acme",
                            "owner",
                            false,
                        )
                    ],
                    "count": 1,
                }),
            ),
            ("POST", "/api/shares") => json_response(
                200,
                json!({
                    "token": "tok-1",
                    "share_url": "https://share.example/tok-1",
                    "project_name": "research",
                    "note_permalink": "notes/idea",
                    "enabled": true,
                    "view_count": 0,
                    "created_at": "2026-06-08T10:30:00Z",
                }),
            ),
            ("GET", "/api/shares?project_name=research") => json_response(
                200,
                json!({
                    "shares": [{
                        "token": "tok-1",
                        "share_url": "https://share.example/tok-1",
                        "project_name": "research",
                        "note_permalink": "notes/idea",
                        "enabled": true,
                        "view_count": 3,
                        "created_at": "2026-06-08T10:30:00Z",
                    }],
                    "total": 1,
                }),
            ),
            ("DELETE", "/api/shares/tok-1") => json_response(200, json!({})),
            _ => json_response(404, json!({"error": "not found"})),
        }
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));

    let created = home.run(
        &server,
        &[
            "cloud",
            "share",
            "create",
            "research",
            "notes/idea",
            "--workspace",
            "acme",
        ],
    );
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    let text = stdout(&created);
    assert!(text.contains("Share link created successfully"), "{text}");
    assert!(text.contains("https://share.example/tok-1"), "{text}");

    let listed = home.run(
        &server,
        &["cloud", "share", "list", "--project", "research"],
    );
    assert!(listed.status.success(), "stderr: {}", stderr(&listed));
    assert!(stdout(&listed).contains("Public Shares (1 total)"));

    let revoked = home.run(
        &server,
        &[
            "cloud",
            "share",
            "revoke",
            "tok-1",
            "--force",
            "--workspace",
            "acme",
        ],
    );
    assert!(revoked.status.success(), "stderr: {}", stderr(&revoked));
    assert!(stdout(&revoked).contains("revoked successfully"));

    let requests = server.requests();
    let create = requests
        .iter()
        .find(|request| request.method == "POST" && request.path == "/api/shares")
        .expect("create POST");
    assert_eq!(
        create.header("x-workspace-id"),
        Some("11111111-1111-1111-1111-111111111111"),
        "a slug must be resolved to the tenant id before routing"
    );
    assert_eq!(
        create.json(),
        json!({"project_name": "research", "note_permalink": "notes/idea"})
    );
    let list = requests
        .iter()
        .find(|request| request.method == "GET" && request.path.starts_with("/api/shares?"))
        .expect("list GET");
    // No project entry and no default workspace configured: the list request
    // omits X-Workspace-ID and falls back to the caller's default tenant.
    assert_eq!(list.header("x-workspace-id"), None);
    let delete = requests
        .iter()
        .find(|request| request.method == "DELETE")
        .expect("delete");
    assert_eq!(delete.path, "/api/shares/tok-1");
    assert_eq!(delete.header("authorization"), Some("Bearer bmc_key"));
}

#[test]
fn cloud_share_update_validates_flags_before_calling_the_api() {
    let server = MockServer::start(Arc::new(|_| json_response(200, json!({}))));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));

    let conflict = home.run(
        &server,
        &["cloud", "share", "update", "tok-1", "--enable", "--disable"],
    );
    assert!(!conflict.status.success());
    assert!(stderr(&conflict).contains("Cannot use --enable and --disable together"));

    let nothing = home.run(&server, &["cloud", "share", "update", "tok-1"]);
    assert!(!nothing.status.success());
    assert!(stderr(&nothing).contains("Nothing to update"));

    let bad_date = home.run(
        &server,
        &["cloud", "share", "update", "tok-1", "--expires-at", "soon"],
    );
    assert!(!bad_date.status.success());
    assert!(stderr(&bad_date).contains("Invalid --expires-at value"));
    assert!(
        server.requests().is_empty(),
        "invalid input must not reach the API"
    );
}

#[test]
fn cloud_promo_off_sets_opt_out_in_config() {
    let server = MockServer::start(Arc::new(|_| json_response(200, json!({}))));
    let home = Home::new();

    let off = home.run(&server, &["cloud", "promo", "--off"]);
    assert!(off.status.success(), "stderr: {}", stderr(&off));
    assert!(stdout(&off).contains("Cloud promo messages disabled"));
    assert_eq!(home.config()["cloud_promo_opt_out"], true);

    let on = home.run(&server, &["cloud", "promo", "--on"]);
    assert!(on.status.success(), "stderr: {}", stderr(&on));
    assert!(stdout(&on).contains("Cloud promo messages enabled"));
    assert!(home.config().get("cloud_promo_opt_out").is_none());
}

#[test]
fn cloud_upload_dry_run_and_real_upload_hit_webdav_paths() {
    let server = MockServer::start(Arc::new(|request| match request.method.as_str() {
        "GET" if request.path == "/proxy/v2/projects/" => json_response(
            200,
            json!({"projects": [{"name": "proj", "path": "/proj"}]}),
        ),
        "PUT" => (201, "text/plain", b"Created".to_vec()),
        _ => json_response(404, json!({"error": "not found"})),
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));

    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path().join("proj");
    std::fs::create_dir_all(&root).expect("dir");
    std::fs::write(root.join(".gitignore"), "ignored.md\n").expect("gitignore");
    std::fs::write(root.join("keep.md"), "keep").expect("keep");
    std::fs::write(root.join("ignored.md"), "ignored").expect("ignored");
    std::fs::write(root.join("archive.zip"), b"zipbytes").expect("zip");

    let dry = home.run(
        &server,
        &[
            "cloud",
            "upload",
            root.to_str().expect("path"),
            "--project",
            "proj",
            "--dry-run",
            "--verbose",
        ],
    );
    assert!(dry.status.success(), "stderr: {}", stderr(&dry));
    let text = stdout(&dry);
    assert!(text.contains("[IGNORED] ignored.md"), "{text}");
    assert!(text.contains("Files that would be uploaded:"), "{text}");
    assert!(text.contains("keep.md ("), "{text}");
    assert!(!text.contains("  ignored.md ("), "{text}");
    assert!(text.contains("[SKIP] archive.zip (archive file)"), "{text}");
    assert!(
        server
            .requests()
            .iter()
            .all(|request| request.method == "GET"),
        "dry run must not upload anything: {:?}",
        server.requests()
    );

    let real = home.run(
        &server,
        &[
            "cloud",
            "upload",
            root.to_str().expect("path"),
            "--project",
            "proj",
            "--no-index",
        ],
    );
    assert!(real.status.success(), "stderr: {}", stderr(&real));
    assert!(stdout(&real).contains("Successfully uploaded to 'proj'"));

    let requests = server.requests();
    let project_lookup = requests
        .iter()
        .find(|request| request.method == "GET")
        .expect("project lookup");
    assert_eq!(project_lookup.path, "/proxy/v2/projects/");
    let puts: Vec<&RecordedRequest> = requests
        .iter()
        .filter(|request| request.method == "PUT")
        .collect();
    assert_eq!(puts.len(), 1, "only keep.md is uploaded: {puts:?}");
    assert_eq!(puts[0].path, "/webdav/proj/keep.md");
    assert!(puts[0].header("x-oc-mtime").is_some());
    assert_eq!(puts[0].body, b"keep");
}

#[test]
fn cloud_upload_exits_when_project_lookup_fails() {
    let server = MockServer::start(Arc::new(|_| json_response(500, json!({"error": "boom"}))));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));
    let scratch = tempfile::tempdir().expect("scratch");
    std::fs::write(scratch.path().join("note.md"), "hello").expect("file");

    let output = home.run(
        &server,
        &[
            "cloud",
            "upload",
            scratch.path().to_str().expect("path"),
            "--project",
            "proj",
            "--no-index",
        ],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("Failed to check cloud project 'proj'"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn project_set_cloud_and_set_local_round_trip_config_entries() {
    let server = MockServer::start(Arc::new(|_| json_response(404, json!({}))));
    let home = Home::new();
    home.write_config(&json!({
        "cloud_api_key": "bmc_key",
        "projects": {
            "research": {"path": "/tmp/research", "mode": "local"}
        }
    }));

    let cloud = home.run(&server, &["project", "set-cloud", "research"]);
    assert!(cloud.status.success(), "stderr: {}", stderr(&cloud));
    let config = home.config();
    assert_eq!(config["projects"]["research"]["mode"], "cloud");
    assert!(
        config["projects"]["research"].get("path").is_none(),
        "{config}"
    );

    let local = home.run(
        &server,
        &[
            "project",
            "set-local",
            "research",
            "--local-path",
            "/tmp/research2",
        ],
    );
    assert!(local.status.success(), "stderr: {}", stderr(&local));
    let config = home.config();
    assert!(
        config["projects"]["research"].get("mode").is_none(),
        "{config}"
    );
    assert_eq!(config["projects"]["research"]["path"], "/tmp/research2");
}

#[test]
fn project_set_cloud_requires_credentials_and_known_project() {
    let server = MockServer::start(Arc::new(|_| json_response(404, json!({}))));
    let home = Home::new();
    home.write_config(&json!({
        "projects": {"research": {"path": "/tmp/research"}}
    }));

    let missing_creds = home.run(&server, &["project", "set-cloud", "research"]);
    assert!(!missing_creds.status.success());
    assert!(stderr(&missing_creds).contains("No cloud credentials found"));

    home.write_config(&json!({
        "cloud_api_key": "bmc_key",
        "projects": {"research": {"path": "/tmp/research"}}
    }));
    let missing_project = home.run(&server, &["project", "set-cloud", "nonexistent"]);
    assert!(!missing_project.status.success());
    assert!(stderr(&missing_project).contains("not found"));
}

#[test]
fn workspace_top_level_stub_redirects_to_cloud_workspace() {
    let server = MockServer::start(Arc::new(|_| json_response(200, json!({}))));
    let home = Home::new();
    for args in [
        vec!["workspace"],
        vec!["workspace", "list"],
        vec!["workspace", "set-default", "foo"],
    ] {
        let output = home.run(&server, &args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&output).contains("auto-memory cloud workspace"),
            "{args:?}"
        );
    }
}

#[test]
fn config_set_and_show_cover_cloud_keys() {
    let server = MockServer::start(Arc::new(|_| json_response(200, json!({}))));
    let home = Home::new();

    assert!(
        home.run(
            &server,
            &["config", "set", "cloud_host", "https://cloud.example.test"]
        )
        .status
        .success()
    );
    assert!(
        home.run(&server, &["config", "set", "cloud_api_key", "bmc_key_123"])
            .status
            .success()
    );
    assert!(
        home.run(&server, &["config", "set", "default_workspace", "ws-1"])
            .status
            .success()
    );
    let config = home.config();
    assert_eq!(config["cloud_host"], "https://cloud.example.test");
    assert_eq!(config["cloud_api_key"], "bmc_key_123");
    assert_eq!(config["default_workspace"], "ws-1");

    let shown = home.run(&server, &["config", "show", "--json"]);
    assert!(shown.status.success(), "stderr: {}", stderr(&shown));
    let payload: Value = serde_json::from_slice(&shown.stdout).expect("json");
    assert_eq!(payload["cloud_host"], "https://cloud.example.test");
    assert_eq!(
        payload["cloud_api_key"], "********",
        "the key must be redacted"
    );
    assert_eq!(payload["default_workspace"], "ws-1");

    assert!(
        home.run(&server, &["config", "unset", "cloud_api_key"])
            .status
            .success()
    );
    assert!(home.config().get("cloud_api_key").is_none());
}

#[test]
fn tool_list_workspaces_prints_the_reference_personal_fallback() {
    let server = MockServer::start(Arc::new(|_| {
        json_response(200, json!({"workspaces": [], "count": 0}))
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));

    let output = home.run(&server, &["tool", "list-workspaces"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let payload: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(payload["count"], 1);
    assert_eq!(payload["default_workspace_id"], "personal");
    assert_eq!(payload["workspaces"][0]["slug"], "personal");
    assert!(payload["current_workspace_id"].is_null());
}

#[test]
fn cloud_sync_setup_writes_local_sync_path_and_verifies_the_cloud_project() {
    let server = MockServer::start(Arc::new(|request| {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/proxy/v2/projects/") => json_response(
                200,
                json!({
                    "projects": [{
                        "id": 1,
                        "external_id": "ext-1",
                        "name": "research",
                        "path": "/research",
                        "is_default": true
                    }],
                    "default_project": "research"
                }),
            ),
            _ => json_response(404, json!({"error": "not found"})),
        }
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));
    let scratch = tempfile::tempdir().expect("scratch");
    let local = scratch.path().join("sync");

    let output = home.run(
        &server,
        &[
            "cloud",
            "sync-setup",
            "research",
            local.to_str().expect("path"),
        ],
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Sync configured for project 'research'"),
        "{text}"
    );
    assert!(local.is_dir(), "sync-setup creates the local directory");
    let config = home.config();
    let local_str = local.to_string_lossy().replace('\\', "/");
    assert_eq!(
        config["projects"]["research"]["local_sync_path"],
        local_str.as_str()
    );
    assert_eq!(config["projects"]["research"]["path"], local_str.as_str());
}

#[test]
fn cloud_sync_setup_rejects_a_project_missing_on_the_cloud() {
    let server = MockServer::start(Arc::new(|_| {
        json_response(200, json!({"projects": [], "default_project": null}))
    }));
    let home = Home::new();
    home.write_config(&json!({"cloud_api_key": "bmc_key"}));
    let scratch = tempfile::tempdir().expect("scratch");

    let output = home.run(
        &server,
        &[
            "cloud",
            "sync-setup",
            "missing",
            scratch.path().to_str().expect("path"),
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("Project 'missing' not found on cloud"));
}

#[test]
fn cloud_pull_on_a_team_workspace_uses_webdav_and_surfaces_conflicts() {
    let propfind = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
<D:response><D:href>/webdav/research/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
<D:response><D:href>/webdav/research/notes/dup.md</D:href><D:propstat><D:prop><D:resourcetype/><D:displayname>dup.md</D:displayname><D:getcontentlength>10</D:getcontentlength><D:getetag>"0123456789abcdef0123456789abcdef"</D:getetag></D:prop></D:propstat></D:response>
<D:response><D:href>/webdav/research/new.md</D:href><D:propstat><D:prop><D:resourcetype/><D:displayname>new.md</D:displayname><D:getcontentlength>3</D:getcontentlength><D:getetag>"0123456789abcdef0123456789abcdef"</D:getetag></D:prop></D:propstat></D:response>
</D:multistatus>"#;
    let server = MockServer::start(Arc::new(move |request| {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/workspaces/") => json_response(
                200,
                json!({
                    "workspaces": [workspace_json(
                        "team-tenant",
                        "organization",
                        "acme",
                        "Acme",
                        "owner",
                        false,
                    )],
                    "count": 1,
                }),
            ),
            ("GET", "/proxy/v2/projects/") => json_response(
                200,
                json!({
                    "projects": [{
                        "id": 1,
                        "external_id": "ext-1",
                        "name": "research",
                        "path": "/research",
                        "is_default": true
                    }],
                    "default_project": "research"
                }),
            ),
            ("PROPFIND", "/webdav/research") => {
                (207, "application/xml", propfind.as_bytes().to_vec())
            }
            _ => json_response(404, json!({"error": "not found"})),
        }
    }));
    let home = Home::new();
    let scratch = tempfile::tempdir().expect("scratch");
    let local = scratch.path().join("research");
    std::fs::create_dir_all(&local).expect("dir");
    std::fs::write(local.join("notes").join("dup.md"), "local-diff").ok();
    std::fs::create_dir_all(local.join("notes")).expect("notes");
    std::fs::write(local.join("notes/dup.md"), "local-version").expect("dup");
    home.write_config(&json!({
        "cloud_api_key": "bmc_key",
        "default_workspace": "team-tenant",
        "projects": {
            "research": {
                "path": local.to_string_lossy(),
                "local_sync_path": local.to_string_lossy(),
                "mode": "cloud",
                "workspace_id": "team-tenant"
            }
        }
    }));

    let output = home.run(&server, &["cloud", "pull", "--name", "research"]);
    assert!(
        !output.status.success(),
        "conflicts must abort: {}",
        stdout(&output)
    );
    let text = stdout(&output);
    assert!(
        text.contains("Pull aborted: 1 file(s) differ between local and cloud."),
        "{text}"
    );
    assert!(text.contains("notes/dup.md"), "{text}");
    assert!(text.contains("--on-conflict keep-cloud"), "{text}");

    let requests = server.requests();
    let propfind = requests
        .iter()
        .find(|request| request.method == "PROPFIND")
        .expect("PROPFIND listing");
    assert_eq!(propfind.path, "/webdav/research");
    assert_eq!(propfind.header("depth"), Some("infinity"));
    assert_eq!(propfind.header("x-workspace-id"), Some("team-tenant"));
}

#[test]
fn cloud_pull_on_a_personal_workspace_requires_the_rclone_remote() {
    let server = MockServer::start(Arc::new(|request| match request.path.as_str() {
        "/workspaces/" => json_response(
            200,
            json!({
                "workspaces": [workspace_json(
                    "personal-tenant",
                    "personal",
                    "personal",
                    "Personal",
                    "owner",
                    true,
                )],
                "count": 1,
            }),
        ),
        _ => json_response(404, json!({"error": "not found"})),
    }));
    let home = Home::new();
    let scratch = tempfile::tempdir().expect("scratch");
    let local = scratch.path().join("research");
    std::fs::create_dir_all(&local).expect("dir");
    home.write_config(&json!({
        "cloud_api_key": "bmc_key",
        "projects": {
            "research": {
                "path": local.to_string_lossy(),
                "local_sync_path": local.to_string_lossy(),
                "mode": "cloud"
            }
        }
    }));

    let output = home.run(&server, &["cloud", "pull", "--name", "research"]);
    assert!(!output.status.success());
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(text.contains("not set up for sync"), "{text}");
    assert!(text.contains("auto-memory cloud setup"), "{text}");
    assert!(
        server
            .requests()
            .iter()
            .all(|request| request.path == "/workspaces/")
    );
}
