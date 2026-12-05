//! OpenRouter OAuth PKCE flow with a temporary localhost callback server.

use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use crate::secret::SecretString;

const OPENROUTER_AUTH_URL: &str = "https://openrouter.ai/auth";
const OPENROUTER_EXCHANGE_URL: &str = "https://openrouter.ai/api/v1/auth/keys";
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    #[error("failed to generate random PKCE verifier: {0}")]
    Random(String),

    #[error("invalid OAuth URL: {0}")]
    Url(#[from] url::ParseError),

    #[error("could not start localhost callback server: {0}")]
    Io(#[from] std::io::Error),

    #[error("timed out waiting for browser login")]
    TimedOut,

    #[error("OpenRouter authorization returned an error: {0}")]
    Rejected(String),

    #[error("OpenRouter key exchange failed: {0}")]
    ExchangeHttp(#[from] reqwest::Error),

    #[error("OpenRouter key exchange failed ({status}): {body}")]
    ExchangeStatus { status: u16, body: String },

    #[error("OpenRouter key exchange returned an empty key")]
    EmptyKey,
}

/// An in-flight OpenRouter OAuth PKCE login waiting for the localhost browser callback.
pub struct PendingOAuth {
    pub auth_url: String,
    listener: TcpListener,
    verifier: SecretString,
    exchange_url: String,
}

impl PendingOAuth {
    /// Generates a PKCE challenge, binds a localhost callback port, and builds the
    /// OpenRouter login URL.
    pub async fn start() -> Result<Self, OAuthError> {
        Self::start_with(OPENROUTER_AUTH_URL, OPENROUTER_EXCHANGE_URL).await
    }

    /// Same as [`PendingOAuth::start`], with configurable endpoints for testing.
    pub async fn start_with(auth_base: &str, exchange_url: &str) -> Result<Self, OAuthError> {
        let verifier = generate_verifier()?;
        let challenge = pkce_challenge(verifier.expose());

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let callback_url = format!("http://localhost:{port}/callback");

        let mut url = Url::parse(auth_base)?;
        url.query_pairs_mut()
            .append_pair("callback_url", &callback_url)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");

        Ok(PendingOAuth {
            auth_url: url.into(),
            listener,
            verifier,
            exchange_url: exchange_url.to_owned(),
        })
    }

    /// Waits for the browser redirect on localhost and exchanges the code for an API key.
    pub async fn wait_for_key(self) -> Result<SecretString, OAuthError> {
        let code = tokio::time::timeout(CALLBACK_TIMEOUT, accept_callback(&self.listener))
            .await
            .map_err(|_| OAuthError::TimedOut)??;
        exchange_code(&self.exchange_url, &code, &self.verifier).await
    }
}

/// Attempts to open `url` in the system browser without writing to stdout/stderr.
pub fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

fn generate_verifier() -> Result<SecretString, OAuthError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| OAuthError::Random(err.to_string()))?;
    Ok(SecretString::new(URL_SAFE_NO_PAD.encode(bytes)))
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

async fn accept_callback(listener: &TcpListener) -> Result<String, OAuthError> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let Some(target) = read_request_target(&mut socket).await? else {
            continue;
        };
        let Ok(parsed) = Url::parse(&format!("http://localhost{target}")) else {
            send_html(&mut socket, "400 Bad Request", "Invalid callback request.").await;
            continue;
        };
        if parsed.path() != "/callback" {
            send_html(&mut socket, "404 Not Found", "Not found.").await;
            continue;
        }

        let mut code = None;
        let mut error = None;
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" if !v.is_empty() => code = Some(v.into_owned()),
                "error" | "error_description" if !v.is_empty() => error = Some(v.into_owned()),
                _ => {}
            }
        }

        if let Some(err) = error {
            send_html(
                &mut socket,
                "400 Bad Request",
                "Login failed. You can close this tab and return to Girdle.",
            )
            .await;
            return Err(OAuthError::Rejected(err));
        }

        let Some(code) = code else {
            send_html(
                &mut socket,
                "400 Bad Request",
                "Missing authorization code. You can close this tab and return to Girdle.",
            )
            .await;
            return Err(OAuthError::Rejected("missing authorization code".into()));
        };

        send_html(
            &mut socket,
            "200 OK",
            "Login complete. You can close this tab and return to Girdle.",
        )
        .await;
        return Ok(code);
    }
}

async fn read_request_target(socket: &mut TcpStream) -> Result<Option<String>, OAuthError> {
    let mut buf = [0u8; 4096];
    let mut data = Vec::new();
    loop {
        let n = socket.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if data.windows(4).any(|w| w == b"\r\n\r\n") || data.len() >= 16_384 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&data);
    let Some(first_line) = text.lines().next() else {
        return Ok(None);
    };
    let mut parts = first_line.split_whitespace();
    let _method = parts.next();
    Ok(parts.next().map(str::to_owned))
}

async fn send_html(socket: &mut TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><html><body style=\"font-family:sans-serif;padding:2rem\">\
         <h2>Girdle</h2><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}

async fn exchange_code(
    exchange_url: &str,
    code: &str,
    verifier: &SecretString,
) -> Result<SecretString, OAuthError> {
    #[derive(Deserialize)]
    struct ExchangeResponse {
        key: Option<String>,
    }

    let response = reqwest::Client::new()
        .post(exchange_url)
        .json(&json!({
            "code": code,
            "code_verifier": verifier.expose(),
            "code_challenge_method": "S256",
        }))
        .send()
        .await?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(OAuthError::ExchangeStatus {
            status: status.as_u16(),
            body,
        });
    }

    let parsed: ExchangeResponse = response.json().await?;
    let Some(key) = parsed.key.filter(|k| !k.trim().is_empty()) else {
        return Err(OAuthError::EmptyKey);
    };
    Ok(SecretString::new(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_sha256_base64url() {
        let challenge = pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[tokio::test]
    async fn callback_and_code_exchange_return_secret_key() {
        let exchange_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let exchange_addr = exchange_listener.local_addr().unwrap();
        let exchange_url = format!("http://{exchange_addr}/api/v1/auth/keys");

        let pending = PendingOAuth::start_with("https://openrouter.ai/auth", &exchange_url)
            .await
            .unwrap();
        let auth_url = Url::parse(&pending.auth_url).unwrap();
        let callback_url = auth_url
            .query_pairs()
            .find(|(k, _)| k == "callback_url")
            .map(|(_, v)| v.into_owned())
            .unwrap();
        let callback_port = Url::parse(&callback_url).unwrap().port().unwrap();
        let expected_verifier = pending.verifier.expose().to_owned();

        let exchange_task = tokio::spawn(async move {
            let (mut sock, _) = exchange_listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = req.split("\r\n\r\n").nth(1).unwrap();
            let json: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(json["code"], "auth_code_123");
            assert_eq!(json["code_verifier"], expected_verifier);
            assert_eq!(json["code_challenge_method"], "S256");

            let reply = r#"{"key":"sk-or-v1-oauth-secret"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.shutdown().await.unwrap();
        });

        let wait_task = tokio::spawn(pending.wait_for_key());

        // Simulate the browser hitting /favicon.ico first, then /callback?code=...
        let mut sock = TcpStream::connect(("127.0.0.1", callback_port))
            .await
            .unwrap();
        sock.write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        drop(sock);

        let mut sock = TcpStream::connect(("127.0.0.1", callback_port))
            .await
            .unwrap();
        sock.write_all(b"GET /callback?code=auth_code_123 HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        assert!(resp.contains("200 OK"));
        assert!(resp.contains("Login complete"));

        let secret = wait_task.await.unwrap().unwrap();
        assert_eq!(secret.expose(), "sk-or-v1-oauth-secret");
        exchange_task.await.unwrap();
    }
}
