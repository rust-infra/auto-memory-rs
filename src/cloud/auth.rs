//! WorkOS OAuth device-authorization flow for Basic Memory Cloud.
//!
//! Mirrors the reference `basic_memory.cli.auth.CLIAuth`: PKCE device
//! authorization, tokens stored in `<config dir>/basic-memory-cloud.json` with
//! mode 0600, and refresh when the access token is near expiry.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{Config, user_config_path};

use super::http_client;

/// Tokens as saved on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokens {
    /// Access token.
    pub access_token: String,
    /// Refresh token, when the server issued one.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Unix timestamp (seconds) when the access token expires.
    #[serde(default)]
    pub expires_at: i64,
    /// Token type, normally `Bearer`.
    #[serde(default = "default_token_type")]
    pub token_type: String,
}

fn default_token_type() -> String {
    "Bearer".to_owned()
}

impl OAuthTokens {
    /// Whether the access token is still valid (with a 60-second skew buffer).
    pub fn is_valid(&self) -> bool {
        now_unix() < self.expires_at - 60
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// The directory holding the port's per-user state: the directory beside the
/// user config file, or `AUTO_MEMORY_CONFIG_DIR` when set.
pub fn data_dir() -> PathBuf {
    if let Some(directory) = std::env::var_os("AUTO_MEMORY_CONFIG_DIR") {
        return PathBuf::from(directory);
    }
    user_config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The default location of the stored OAuth tokens.
pub fn token_file() -> PathBuf {
    data_dir().join("basic-memory-cloud.json")
}

/// The client driving the device-authorization flow.
pub struct CliAuth {
    /// OAuth client id.
    pub client_id: String,
    /// AuthKit domain.
    pub authkit_domain: String,
    /// Where tokens are saved/loaded.
    pub token_file: PathBuf,
    /// PKCE verifier for the in-flight login.
    code_verifier: Option<String>,
    /// PKCE challenge for the in-flight login.
    code_challenge: Option<String>,
}

impl CliAuth {
    /// Build an auth client from the configuration.
    pub fn new(config: &Config) -> Self {
        Self {
            client_id: config.cloud_client_id.clone(),
            authkit_domain: config.cloud_domain.clone(),
            token_file: token_file(),
            code_verifier: None,
            code_challenge: None,
        }
    }

    /// Build an auth client against an explicit token file (tests).
    pub fn with_token_file(client_id: &str, domain: &str, token_file: impl Into<PathBuf>) -> Self {
        Self {
            client_id: client_id.to_owned(),
            authkit_domain: domain.to_owned(),
            token_file: token_file.into(),
            code_verifier: None,
            code_challenge: None,
        }
    }

    /// Generate one PKCE verifier/challenge pair.
    pub fn pkce_pair() -> (String, String) {
        let mut bytes = [0u8; 32];
        let _ = getrandom::fill(&mut bytes);
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        let digest = Sha256::digest(verifier.as_bytes());
        let challenge = URL_SAFE_NO_PAD.encode(digest);
        (verifier, challenge)
    }

    /// Save tokens to the token file with owner-only permissions.
    pub fn save_tokens(&self, tokens: &OAuthTokens) {
        if let Some(parent) = self.token_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(tokens) {
            let _ = std::fs::write(&self.token_file, text);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if let Ok(metadata) = std::fs::metadata(&self.token_file) {
                let mut permissions = metadata.permissions();
                permissions.set_mode(0o600);
                let _ = std::fs::set_permissions(&self.token_file, permissions);
            }
        }
        println!("Tokens saved to {}", self.token_file.display());
    }

    /// Load tokens, or `None` when the file is absent or unreadable.
    pub fn load_tokens(&self) -> Option<OAuthTokens> {
        let text = std::fs::read_to_string(&self.token_file).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Request a device authorization code.
    pub async fn request_device_authorization(&mut self) -> Option<Value> {
        let device_auth_url = format!(
            "{}/oauth2/device_authorization",
            self.authkit_domain.trim_end_matches('/')
        );
        let (verifier, challenge) = Self::pkce_pair();
        self.code_verifier = Some(verifier);
        self.code_challenge = Some(challenge);
        let form = [
            ("client_id", self.client_id.as_str()),
            ("scope", "openid profile email offline_access"),
            ("code_challenge_method", "S256"),
        ];
        let challenge = self.code_challenge.clone().unwrap_or_default();
        let mut fields: Vec<(&str, &str)> = form.to_vec();
        fields.push(("code_challenge", challenge.as_str()));
        let client = http_client(Duration::from_secs(30));
        match client.post(&device_auth_url).form(&fields).send().await {
            Ok(response) if response.status().is_success() => response.json().await.ok(),
            Ok(response) => {
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                eprintln!("Device authorization failed: {status} - {text}");
                None
            }
            Err(error) => {
                eprintln!("Device authorization error: {error}");
                None
            }
        }
    }

    /// Print the user-facing device authorization instructions.
    pub fn display_user_instructions(&self, device_response: &Value) {
        let user_code = device_response
            .get("user_code")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let verification_uri = device_response
            .get("verification_uri")
            .and_then(Value::as_str)
            .unwrap_or_default();
        println!("\nAuthentication Required");
        println!("\nTo authenticate, please visit:");
        println!("{verification_uri}");
        println!("\nAnd enter this code: {user_code}");
        if let Some(complete) = device_response
            .get("verification_uri_complete")
            .and_then(Value::as_str)
        {
            println!("\nOr for one-click access, visit:");
            println!("{complete}");
            open_browser(complete);
        }
        println!("\nWaiting for you to complete authentication in your browser...");
    }

    /// Poll the token endpoint until the device code is approved or expires.
    pub async fn poll_for_token(&self, device_code: &str, interval: u64) -> Option<OAuthTokens> {
        let token_url = format!("{}/oauth2/token", self.authkit_domain.trim_end_matches('/'));
        let client = http_client(Duration::from_secs(30));
        let mut current_interval = interval.max(1);
        for _ in 0..60u32 {
            let verifier = self.code_verifier.as_deref().unwrap_or_default();
            let fields = [
                ("client_id", self.client_id.as_str()),
                ("device_code", device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("code_verifier", verifier),
            ];
            match client.post(&token_url).form(&fields).send().await {
                Ok(response) if response.status().is_success() => {
                    if let Ok(tokens) = response.json::<OAuthTokens>().await {
                        return Some(tokens);
                    }
                    eprintln!("Token polling error: invalid token response");
                    return None;
                }
                Ok(response) => {
                    let status = response.status();
                    let body: Value = response.json().await.unwrap_or(Value::Null);
                    let error = body
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match error {
                        "authorization_pending" => {}
                        "slow_down" => {
                            current_interval += 5;
                            println!("Slowing down polling rate...");
                        }
                        "access_denied" => {
                            eprintln!("Authentication was denied by user");
                            return None;
                        }
                        "expired_token" => {
                            eprintln!("Device code has expired. Please try again.");
                            return None;
                        }
                        "" => {
                            eprintln!("Token polling error: HTTP {status}");
                            return None;
                        }
                        other => {
                            eprintln!("Token polling error: {other}");
                            return None;
                        }
                    }
                }
                Err(error) => eprintln!("Token polling request error: {error}"),
            }
            tokio::time::sleep(Duration::from_secs(current_interval)).await;
        }
        eprintln!("Authentication timeout. Please try again.");
        None
    }

    /// Refresh the access token using a refresh token.
    pub async fn refresh_token(&self, refresh_token: &str) -> Option<OAuthTokens> {
        let token_url = format!("{}/oauth2/token", self.authkit_domain.trim_end_matches('/'));
        let fields = [
            ("client_id", self.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        let client = http_client(Duration::from_secs(30));
        match client.post(&token_url).form(&fields).send().await {
            Ok(response) if response.status().is_success() => {
                let mut tokens: OAuthTokens = response.json().await.ok()?;
                // A refresh response may omit expires_in/expires_at; default to one hour.
                if tokens.expires_at == 0 {
                    tokens.expires_at = now_unix() + 3600;
                }
                Some(tokens)
            }
            Ok(response) => {
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                eprintln!("Token refresh failed: {status} - {text}");
                None
            }
            Err(error) => {
                eprintln!("Token refresh error: {error}");
                None
            }
        }
    }

    /// Return a valid access token, refreshing it when needed.
    pub async fn get_valid_token(&self) -> Option<String> {
        let tokens = self.load_tokens()?;
        if tokens.is_valid() {
            return Some(tokens.access_token);
        }
        let Some(refresh_token) = tokens.refresh_token else {
            println!("No refresh token available. Please run 'login' again.");
            return None;
        };
        println!("Access token expired, refreshing...");
        match self.refresh_token(&refresh_token).await {
            Some(mut fresh) => {
                if fresh.refresh_token.is_none() {
                    fresh.refresh_token = Some(refresh_token);
                }
                let access = fresh.access_token.clone();
                self.save_tokens(&fresh);
                println!("Token refreshed successfully");
                Some(access)
            }
            None => {
                println!("Token refresh failed. Please run 'login' again.");
                None
            }
        }
    }

    /// Run the full device-authorization login flow.
    pub async fn login(&mut self) -> bool {
        println!("Initiating authentication...");
        let Some(device_response) = self.request_device_authorization().await else {
            return false;
        };
        self.display_user_instructions(&device_response);
        let device_code = device_response
            .get("device_code")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let interval = device_response
            .get("interval")
            .and_then(Value::as_u64)
            .unwrap_or(5);
        let Some(mut tokens) = self.poll_for_token(&device_code, interval).await else {
            return false;
        };
        if tokens.expires_at == 0 {
            tokens.expires_at = now_unix() + 3600;
        }
        self.save_tokens(&tokens);
        println!("\nSuccessfully authenticated with Basic Memory Cloud!");
        true
    }

    /// Remove stored authentication tokens.
    pub fn logout(&self) {
        if self.token_file.exists() {
            let _ = std::fs::remove_file(&self.token_file);
            println!("Logged out successfully");
        } else {
            println!("No stored authentication found");
        }
    }
}

/// Best-effort browser open for the device verification URL.
fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let command = ("open", vec![url]);
    #[cfg(target_os = "windows")]
    let command = ("cmd", vec!["/C", "start", "", url]);
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let command = ("xdg-open", vec![url]);
    let _ = std::process::Command::new(command.0)
        .args(command.1)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}
