//! HTTP to one bridge, as the delegate token (`acp_bridge::endpoint`): Basic auth as user
//! `opencode`, JSON in and out, on 127.0.0.1 only.

use std::time::Duration;

use base64::Engine;
use serde_json::Value;

/// Where a bridge is and the token that opens its delegation routes (`endpoint.json`).
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub port: u16,
    pub token: String,
    pub name: String,
    pub title: String,
    pub bridge_version: String,
    pub delegate_api: u32,
    pub one_session: bool,
}

/// Why a call to a bridge did not give an answer.
#[derive(Clone, Debug)]
pub enum Failure {
    /// Nothing answered (refused, reset, timed out): the bridge is not running, or is not the one
    /// the file says.
    Down(String),
    /// The token is not this bridge's: the app restarted it with a new one.
    Unauthorized,
    /// The bridge answered with an error.
    Http { status: u16, message: String },
    /// An answer that is not what the bridge sends.
    Protocol(String),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Failure::Down(why) => format!("the bridge does not answer ({why})"),
            Failure::Unauthorized => "the bridge refused the token (it was restarted)".to_owned(),
            Failure::Http { status, message } => format!("the bridge said {status}: {message}"),
            Failure::Protocol(why) => format!("unexpected answer from the bridge: {why}"),
        }
    }

    /// Whether a fresh read of `endpoint.json` may fix it.
    pub fn stale(&self) -> bool {
        matches!(self, Failure::Down(_) | Failure::Unauthorized)
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    // No proxy: this is loopback, and `ALL_PROXY` in the environment must not take it elsewhere.
    ureq::Agent::config_builder().timeout_global(Some(timeout)).timeout_connect(Some(Duration::from_secs(3))).http_status_as_error(false).proxy(None).build().into()
}

/// Percent-encodes a query value.
pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl Endpoint {
    pub fn authorization(&self) -> String {
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("opencode:{}", self.token)))
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub fn get(&self, path: &str, timeout: Duration) -> Result<Value, Failure> {
        let response = agent(timeout).get(&self.url(path)).header("authorization", self.authorization()).call();
        answer(response)
    }

    pub fn post(&self, path: &str, body: &Value, timeout: Duration) -> Result<Value, Failure> {
        let request = agent(timeout).post(&self.url(path)).header("authorization", self.authorization()).content_type("application/json");
        answer(request.send(body.to_string()))
    }
}

fn answer(response: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Value, Failure> {
    let mut response = response.map_err(|e| Failure::Down(e.to_string()))?;
    let status = response.status().as_u16();
    let text = response.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().map_err(|e| Failure::Down(e.to_string()))?;
    let value: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).map_err(|e| Failure::Protocol(e.to_string()))? };
    match status {
        200..=299 => Ok(value),
        401 => Err(Failure::Unauthorized),
        _ => Err(Failure::Http { status, message: value["message"].as_str().unwrap_or("").to_owned() }),
    }
}
