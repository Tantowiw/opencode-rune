//! HTTP to one bridge, as the delegate token (`acp_bridge::endpoint`): Basic auth as user
//! `opencode`, JSON in and out, on 127.0.0.1 only. One agent per bridge, kept as long as the bridge's
//! endpoint is the same (the connection is reused); each call has a time of its own.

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
    http: ureq::Agent,
}

/// Why a call to a bridge did not give an answer.
#[derive(Clone, Debug)]
pub enum Failure {
    /// Nothing answered (refused, reset): the bridge is not running, or is not the one the file says.
    Down(String),
    /// It did not answer in the time given: it is there, and busy.
    Timeout,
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
            Failure::Timeout => "the bridge did not answer in the time allowed (it may be busy)".to_owned(),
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

/// The parts of an `endpoint.json` file.
pub struct Published {
    pub port: u16,
    pub token: String,
    pub name: String,
    pub title: String,
    pub bridge_version: String,
    pub delegate_api: u32,
    pub one_session: bool,
}

impl Endpoint {
    pub fn new(p: Published) -> Endpoint {
        // net-trust's agent for a plain `http://` base (no certificate store is read). No proxy (this is
        // loopback, and `ALL_PROXY` must not take it elsewhere) and no redirect (a bridge sends none).
        let http = net_trust::build_agent(net_trust::agent_config_for(&format!("http://127.0.0.1:{}", p.port)).timeout_connect(Some(Duration::from_secs(3))).http_status_as_error(false).proxy(None).max_redirects(0).build());
        Endpoint { port: p.port, token: p.token, name: p.name, title: p.title, bridge_version: p.bridge_version, delegate_api: p.delegate_api, one_session: p.one_session, http }
    }

    pub fn authorization(&self) -> String {
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("opencode:{}", self.token)))
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The agent, for a stream whose reads have a time of their own (`events`).
    pub fn agent(&self) -> &ureq::Agent {
        &self.http
    }

    pub fn get(&self, path: &str, timeout: Duration) -> Result<Value, Failure> {
        let request = self.http.get(&self.url(path)).config().timeout_global(Some(timeout)).build().header("authorization", self.authorization());
        answer(request.call())
    }

    pub fn post(&self, path: &str, body: &Value, timeout: Duration) -> Result<Value, Failure> {
        let request = self.http.post(&self.url(path)).config().timeout_global(Some(timeout)).build().header("authorization", self.authorization()).content_type("application/json");
        answer(request.send(body.to_string()))
    }
}

fn down(e: ureq::Error) -> Failure {
    match e {
        ureq::Error::Timeout(_) => Failure::Timeout,
        other => Failure::Down(other.to_string()),
    }
}

fn answer(response: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Value, Failure> {
    let mut response = response.map_err(down)?;
    let status = response.status().as_u16();
    let text = response.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().map_err(down)?;
    let value: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).map_err(|e| Failure::Protocol(e.to_string()))? };
    match status {
        200..=299 => Ok(value),
        401 => Err(Failure::Unauthorized),
        _ => Err(Failure::Http { status, message: value["message"].as_str().unwrap_or("").to_owned() }),
    }
}
