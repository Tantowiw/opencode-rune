//! A small HTTP/1.1 server (state machine 11's serving half in `docs/acp-plan.md` §6): one thread
//! accepts, one thread per connection reads requests (keep-alive, 30 s idle), checks `Host` and
//! Basic auth on every route, hands the request to the loop and writes the loop's answer.
//!
//! Security (`docs/acp-contract.md` §2): bound to `127.0.0.1` only; `Host` must be
//! `127.0.0.1:<port>` or `localhost:<port>` (a page in a browser can't reach it through DNS
//! rebinding); every route, `/api/info` included, needs the password; no CORS headers are sent.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};

use crate::bridge::Event;

/// Idle keep-alive: longer than the 5 s OpenCode's own server keeps (`keep-alive: timeout=5`).
const IDLE: Duration = Duration::from_secs(30);
const HEAD_LIMIT: usize = 64 * 1024;
const BODY_LIMIT: usize = 64 * 1024 * 1024;

pub struct Request {
    pub method: String,
    /// Percent-decoded path segments after the leading `/`.
    pub segments: Vec<String>,
    pub query: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Whether `X-OpenCode-Capabilities` was sent: an explicit open, not a prefetch
    /// (`crates/opencode-kit/src/client/http.rs:150-170`).
    pub capabilities: bool,
}

impl Request {
    pub fn q(&self, key: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// `location[directory]`.
    pub fn directory(&self) -> Option<&str> {
        self.q("location[directory]").filter(|d| !d.is_empty())
    }

    /// The body as JSON (`Null` when empty or not JSON).
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

pub enum Response {
    Json(u16, Value),
    Empty(u16),
    Sse(Receiver<Vec<u8>>),
}

impl Response {
    pub fn ok(v: Value) -> Response {
        Response::Json(200, v)
    }

    /// An error as OpenCode's server shapes one (`{_tag, type, message}`).
    pub fn error(status: u16, message: &str) -> Response {
        let tag = match status {
            401 => "Unauthorized",
            404 => "NotFound",
            409 => "Conflict",
            503 => "Unavailable",
            _ => "Error",
        };
        Response::Json(status, json!({ "_tag": tag, "type": tag, "message": message }))
    }
}

pub type Reply = Sender<Response>;

pub struct Guard {
    pub password: String,
    pub port: u16,
}

/// Starts accepting on `listener`.
pub fn serve(listener: TcpListener, guard: Arc<Guard>, tx: Sender<Event>) -> std::io::Result<()> {
    std::thread::Builder::new().name("acp-http-accept".into()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let (guard, tx) = (guard.clone(), tx.clone());
            std::thread::Builder::new().name("acp-http-conn".into()).spawn(move || connection(stream, &guard, &tx)).ok();
        }
    })?;
    Ok(())
}

fn connection(stream: TcpStream, guard: &Guard, tx: &Sender<Event>) {
    stream.set_read_timeout(Some(IDLE)).ok();
    stream.set_nodelay(true).ok();
    let Ok(read_half) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read_half);
    let mut out = stream;
    loop {
        let Some(head) = read_head(&mut reader) else { return };
        let Some(parsed) = parse(&head, &mut reader) else {
            write(&mut out, Response::error(400, "Malformed request"), true).ok();
            return;
        };
        let (request, headers, close) = parsed;
        let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        if !host_allowed(header("host"), guard.port) {
            write(&mut out, Response::error(403, "Host not allowed"), true).ok();
            return;
        }
        if !authorized(header("authorization"), &guard.password) {
            if write(&mut out, Response::error(401, "Unauthorized"), close).is_err() || close {
                return;
            }
            continue;
        }
        let (reply, answer) = mpsc::channel();
        if tx.send(Event::Http(request, reply)).is_err() {
            return;
        }
        let Ok(response) = answer.recv() else { return };
        if let Response::Sse(frames) = response {
            stream_events(&mut out, &frames);
            return;
        }
        if write(&mut out, response, close).is_err() || close {
            return;
        }
    }
}

/// The request line and headers, up to the blank line; `None` at EOF, idle timeout or overflow.
fn read_head(reader: &mut BufReader<TcpStream>) -> Option<Vec<String>> {
    let mut lines = Vec::new();
    let mut size = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        size += n;
        if size > HEAD_LIMIT {
            return None;
        }
        let line = line.trim_end_matches(['\r', '\n']).to_owned();
        if line.is_empty() {
            if lines.is_empty() {
                continue;
            }
            return Some(lines);
        }
        lines.push(line);
    }
}

type Parsed = (Request, Vec<(String, String)>, bool);

fn parse(head: &[String], reader: &mut BufReader<TcpStream>) -> Option<Parsed> {
    let mut parts = head.first()?.split(' ');
    let (method, target, version) = (parts.next()?.to_owned(), parts.next()?, parts.next().unwrap_or("HTTP/1.1"));
    let headers: Vec<(String, String)> = head[1..]
        .iter()
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let close = header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) || version == "HTTP/1.0";
    let body = if header("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked")) {
        read_chunked(reader)?
    } else {
        let length: usize = header("content-length").map_or(Some(0), |l| l.parse().ok())?;
        if length > BODY_LIMIT {
            return None;
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).ok()?;
        body
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let segments = path.split('/').filter(|s| !s.is_empty()).map(decode).collect();
    let query = query.split('&').filter(|kv| !kv.is_empty()).map(|kv| kv.split_once('=').unwrap_or((kv, ""))).map(|(k, v)| (decode(k), decode(v))).collect();
    let capabilities = header("x-opencode-capabilities").is_some();
    Some((Request { method, segments, query, body, capabilities }, headers, close))
}

fn read_chunked(reader: &mut BufReader<TcpStream>) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let size = usize::from_str_radix(line.trim().split(';').next()?.trim(), 16).ok()?;
        if size == 0 {
            let mut end = String::new();
            reader.read_line(&mut end).ok()?;
            return Some(body);
        }
        if body.len() + size > BODY_LIMIT {
            return None;
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..]).ok()?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).ok()?;
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn host_allowed(host: Option<&str>, port: u16) -> bool {
    host.is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"))
}

fn authorized(header: Option<&str>, password: &str) -> bool {
    let Some(encoded) = header.and_then(|h| h.strip_prefix("Basic ").or_else(|| h.strip_prefix("basic "))) else { return false };
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else { return false };
    let Some(given) = decoded.iter().position(|b| *b == b':').map(|i| &decoded[i + 1..]) else { return false };
    // Constant time over the longer length, so the comparison doesn't tell how much matched.
    let want = password.as_bytes();
    let mut diff = given.len() ^ want.len();
    for i in 0..given.len().max(want.len()) {
        diff |= usize::from(given.get(i).copied().unwrap_or(0) ^ want.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

fn write(out: &mut TcpStream, response: Response, close: bool) -> std::io::Result<()> {
    let connection = if close { "close" } else { "keep-alive" };
    let (status, body) = match response {
        Response::Json(status, v) => (status, serde_json::to_vec(&v).unwrap_or_default()),
        Response::Empty(status) => (status, Vec::new()),
        Response::Sse(_) => (500, Vec::new()),
    };
    let kind = if body.is_empty() { "" } else { "content-type: application/json\r\n" };
    let head = format!("HTTP/1.1 {status} {}\r\n{kind}content-length: {}\r\nconnection: {connection}\r\n\r\n", reason(status), body.len());
    out.write_all(head.as_bytes())?;
    out.write_all(&body)?;
    out.flush()
}

/// Streams `frames` as a chunked `text/event-stream` until the loop drops the sender or the
/// client goes away.
fn stream_events(out: &mut TcpStream, frames: &Receiver<Vec<u8>>) {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache, no-transform\r\nx-accel-buffering: no\r\nconnection: keep-alive\r\ntransfer-encoding: chunked\r\n\r\n";
    if out.write_all(head.as_bytes()).and_then(|()| out.flush()).is_err() {
        return;
    }
    for frame in frames {
        let chunk = [format!("{:x}\r\n", frame.len()).into_bytes(), frame, b"\r\n".to_vec()].concat();
        if out.write_all(&chunk).and_then(|()| out.flush()).is_err() {
            return;
        }
    }
    out.write_all(b"0\r\n\r\n").ok();
}
