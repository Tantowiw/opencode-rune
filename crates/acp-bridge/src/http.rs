//! A small HTTP/1.1 server (state machine 11's serving half in `docs/acp-plan.md` §6): one thread
//! accepts, one thread per connection reads requests (keep-alive), hands each to the loop and
//! writes the loop's answer.
//!
//! Security (`docs/acp-contract.md` §2): bound to `127.0.0.1` only; `Host` must be
//! `127.0.0.1:<port>` or `localhost:<port>`; every route, `/api/info` and `/api/event` included,
//! needs Basic auth as user `opencode`; no CORS headers. A page in a browser can still send
//! requests here (`fetch` with `no-cors` and a valid `Host`), so nothing is buffered before the
//! request is known to be authorized: the head is read within [`HEAD_LIMIT`] bytes and
//! [`HEAD_DEADLINE`], `Host` and auth are checked from it, and only then is a body (at most
//! [`BODY_LIMIT`]) read. Connections are capped at [`MAX_CONNECTIONS`], and writes time out. The delegate
//! token (`crate::endpoint`) passes the same checks but reaches only a short list of routes.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};

use crate::bridge::Event;
use crate::endpoint::Scope;

/// Idle keep-alive: longer than the 5 s OpenCode's own server keeps (`keep-alive: timeout=5`).
const IDLE: Duration = Duration::from_secs(30);
/// From a request's first byte to the end of its head.
const HEAD_DEADLINE: Duration = Duration::from_secs(10);
const HEAD_LIMIT: usize = 64 * 1024;
/// A prompt with an attached image is the largest body the app sends.
const BODY_LIMIT: usize = 8 * 1024 * 1024;
const BODY_DEADLINE: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// The app keeps a handful (reads, the event stream, writes); this bounds threads a page could open.
const MAX_CONNECTIONS: usize = 64;

pub struct Request {
    pub method: String,
    /// Percent-decoded path segments after the leading `/`.
    pub segments: Vec<String>,
    pub query: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Whether `X-OpenCode-Capabilities` was sent: an explicit open, not a prefetch
    /// (`crates/opencode-kit/src/client/http.rs:150-170`).
    pub capabilities: bool,
    /// Which credential it carried ([`crate::endpoint::Scope`]).
    pub scope: crate::endpoint::Scope,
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
    /// A file's bytes (`GET /api/fs/read`), as `application/octet-stream`.
    Bytes(Vec<u8>),
    Sse(Receiver<Vec<u8>>),
}

impl Response {
    pub fn ok(v: Value) -> Response {
        Response::Json(200, v)
    }

    /// An error as OpenCode's server shapes one (`{_tag, type, message}`).
    pub fn error(status: u16, message: &str) -> Response {
        let tag = match status {
            400 => "BadRequest",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "NotFound",
            409 => "Conflict",
            413 => "PayloadTooLarge",
            503 => "Unavailable",
            _ => "Error",
        };
        Response::Json(status, json!({ "_tag": tag, "type": tag, "message": message }))
    }
}

pub type Reply = Sender<Response>;

pub struct Guard {
    pub password: String,
    /// The delegate token (`crate::endpoint`): opens only the routes the scope lists.
    pub delegate: Option<String>,
    pub port: u16,
    /// The bridge's home folder (`/api/fs/list` is served on the connection thread from it).
    pub home: String,
    /// Session terminals, served on the connection thread too (`term`).
    pub terms: Arc<crate::term::Terminals>,
}

/// Starts accepting on `listener`.
pub fn serve(listener: TcpListener, guard: Arc<Guard>, tx: Sender<Event>) -> std::io::Result<()> {
    let open = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new().name("acp-http-accept".into()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                open.fetch_sub(1, Ordering::SeqCst);
                stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
                write(&mut stream, Response::error(503, "Too many connections"), true).ok();
                continue;
            }
            let (guard, tx, count) = (guard.clone(), tx.clone(), open.clone());
            let spawned = std::thread::Builder::new().name("acp-http-conn".into()).spawn(move || {
                connection(stream, &guard, &tx, &count);
            });
            if spawned.is_err() {
                // The thread never ran, so it never gave its place back.
                open.fetch_sub(1, Ordering::SeqCst);
            }
        }
    })?;
    Ok(())
}

/// Serves one connection, then gives its place under [`MAX_CONNECTIONS`] back (a terminal socket
/// gives it back as it upgrades: sockets have their own limit, `term`).
fn connection(stream: TcpStream, guard: &Guard, tx: &Sender<Event>, count: &AtomicUsize) {
    let upgraded = serve_connection(stream, guard, tx, count);
    if !upgraded {
        count.fetch_sub(1, Ordering::SeqCst);
    }
}

/// True when it became a terminal socket (its place already given back).
fn serve_connection(stream: TcpStream, guard: &Guard, tx: &Sender<Event>, count: &AtomicUsize) -> bool {
    stream.set_nodelay(true).ok();
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
    let Ok(read_half) = stream.try_clone() else { return false };
    let mut reader = BufReader::new(read_half);
    let mut out = stream;
    loop {
        let head = match read_head(&mut reader) {
            Head::Lines(lines) => lines,
            Head::Closed => return false,
            Head::TooLarge => {
                write(&mut out, Response::error(431, "Request head too large"), true).ok();
                return false;
            }
        };
        let Some(parsed) = parse_head(&head) else {
            write(&mut out, Response::error(400, "Malformed request"), true).ok();
            return false;
        };
        if !host_allowed(parsed.header("host"), guard.port) {
            write(&mut out, Response::error(403, "Host not allowed"), true).ok();
            return false;
        }
        // A terminal's socket carries no Authorization: its single-use ticket, minted behind the
        // password, is its pass (`crates/opencode-kit/src/persistent_pty.rs:168-191`).
        if let Some(pty) = crate::term_ws::target(&parsed.method, &parsed.segments) {
            let upgrade = parsed.header("upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
            let Some(key) = parsed.header("sec-websocket-key").filter(|_| upgrade).map(str::to_owned) else {
                write(&mut out, Response::error(400, "Expected a WebSocket upgrade"), true).ok();
                return false;
            };
            let q = |k: &str| parsed.query.iter().find(|(name, _)| name == k).map(|(_, v)| v.as_str());
            let Some(slot) = guard.terms.redeem(q("ticket").unwrap_or(""), &pty) else {
                write(&mut out, Response::error(401, "Unauthorized"), true).ok();
                return false;
            };
            let attachment = q("attachment_id").filter(|a| !a.is_empty()).map_or_else(|| crate::ids::ascending("att"), str::to_owned);
            let connect = crate::term_ws::Connect {
                pty,
                cursor: q("cursor").and_then(|c| c.parse().ok()).unwrap_or(0),
                attachment,
                observer: q("role") == Some("observer"),
                takeover: q("takeover") == Some("true"),
            };
            count.fetch_sub(1, Ordering::SeqCst);
            let early = reader.buffer().to_vec();
            crate::term_ws::serve(out, early, &key, &guard.terms, &connect, slot);
            return true;
        }
        // The body (if any) is never read for an unauthorized request: the connection closes.
        let Some(scope) = authorize(parsed.header("authorization"), guard) else {
            write(&mut out, Response::error(401, "Unauthorized"), true).ok();
            return false;
        };
        // The delegate token's reach is checked here, before the files and terminal routes answer.
        if scope == Scope::Delegate && !crate::endpoint::delegate_allows(&parsed.method, &parsed.segments) {
            write(&mut out, Response::error(403, "Not within the delegation scope"), true).ok();
            return false;
        }
        let body = match read_body(&mut reader, &parsed) {
            Body::Read(body) => body,
            Body::TooLarge => {
                write(&mut out, Response::error(413, "Request body too large"), true).ok();
                return false;
            }
            Body::Failed => return false,
        };
        let close = parsed.close;
        let request = Request { method: parsed.method, segments: parsed.segments, query: parsed.query, body, capabilities: parsed.capabilities && scope == Scope::Full, scope };
        // Disk and git reads that touch no session state stay off the event loop (`files`).
        if let Some(response) = crate::files::serve(&guard.home, &request).or_else(|| guard.terms.serve(&guard.home, &request)) {
            if write(&mut out, response, close).is_err() || close {
                return false;
            }
            continue;
        }
        let (reply, answer) = mpsc::channel();
        if tx.send(Event::Http(request, reply)).is_err() {
            return false;
        }
        let Ok(response) = answer.recv() else { return false };
        if let Response::Sse(frames) = response {
            stream_events(&mut out, &frames);
            return false;
        }
        if write(&mut out, response, close).is_err() || close {
            return false;
        }
    }
}

enum Head {
    Lines(Vec<String>),
    Closed,
    TooLarge,
}

/// The request line and headers, up to the blank line. Waits [`IDLE`] for a request to start,
/// then allows [`HEAD_DEADLINE`] and [`HEAD_LIMIT`] bytes for the whole head, however slowly it
/// trickles in.
fn read_head(reader: &mut BufReader<TcpStream>) -> Head {
    let mut lines = Vec::new();
    let mut size = 0usize;
    let mut deadline: Option<Instant> = None;
    loop {
        let mut line = Vec::new();
        loop {
            let timeout = match deadline {
                None => IDLE,
                Some(at) => match at.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => left,
                    _ => return Head::Closed,
                },
            };
            if reader.get_ref().set_read_timeout(Some(timeout)).is_err() {
                return Head::Closed;
            }
            let available = match reader.fill_buf() {
                Ok([]) | Err(_) => return Head::Closed,
                Ok(bytes) => bytes,
            };
            deadline.get_or_insert_with(|| Instant::now() + HEAD_DEADLINE);
            let (take, done) = match available.iter().position(|b| *b == b'\n') {
                Some(i) => (i + 1, true),
                None => (available.len(), false),
            };
            if size + take > HEAD_LIMIT {
                return Head::TooLarge;
            }
            line.extend_from_slice(&available[..take]);
            reader.consume(take);
            size += take;
            if done {
                break;
            }
        }
        let text = String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_owned();
        if text.is_empty() {
            if lines.is_empty() {
                continue;
            }
            return Head::Lines(lines);
        }
        lines.push(text);
    }
}

struct Parsed {
    method: String,
    segments: Vec<String>,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    close: bool,
    capabilities: bool,
}

impl Parsed {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

fn parse_head(head: &[String]) -> Option<Parsed> {
    let mut parts = head.first()?.split(' ');
    let (method, target, version) = (parts.next()?.to_owned(), parts.next()?, parts.next().unwrap_or("HTTP/1.1"));
    let headers: Vec<(String, String)> = head[1..]
        .iter()
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let find = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let close = find("connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) || version == "HTTP/1.0";
    let capabilities = find("x-opencode-capabilities").is_some();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let segments = path.split('/').filter(|s| !s.is_empty()).map(decode).collect();
    let query = query.split('&').filter(|kv| !kv.is_empty()).map(|kv| kv.split_once('=').unwrap_or((kv, ""))).map(|(k, v)| (decode(k), decode(v))).collect();
    Some(Parsed { method, segments, query, headers, close, capabilities })
}

enum Body {
    Read(Vec<u8>),
    TooLarge,
    Failed,
}

fn read_body(reader: &mut BufReader<TcpStream>, head: &Parsed) -> Body {
    if reader.get_ref().set_read_timeout(Some(BODY_DEADLINE)).is_err() {
        return Body::Failed;
    }
    if head.header("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked")) {
        return read_chunked(reader);
    }
    let Some(length) = head.header("content-length").map_or(Some(0usize), |l| l.parse().ok()) else { return Body::Failed };
    if length > BODY_LIMIT {
        return Body::TooLarge;
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return Body::Failed;
    }
    Body::Read(body)
}

fn read_chunked(reader: &mut BufReader<TcpStream>) -> Body {
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        if reader.by_ref().take(128).read_line(&mut line).is_err() {
            return Body::Failed;
        }
        let Some(size) = line.trim().split(';').next().and_then(|s| usize::from_str_radix(s.trim(), 16).ok()) else { return Body::Failed };
        if size == 0 {
            let mut end = String::new();
            reader.by_ref().take(128).read_line(&mut end).ok();
            return Body::Read(body);
        }
        let Some(total) = body.len().checked_add(size).filter(|t| *t <= BODY_LIMIT) else { return Body::TooLarge };
        let start = body.len();
        body.resize(total, 0);
        let mut crlf = [0u8; 2];
        if reader.read_exact(&mut body[start..]).and_then(|()| reader.read_exact(&mut crlf)).is_err() {
            return Body::Failed;
        }
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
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

/// Basic auth as user `opencode` (`crates/opencode-kit/src/client.rs:205-207`), with the password
/// ([`Scope::Full`]) or the delegate token ([`Scope::Delegate`]). Both are compared, so the time
/// taken doesn't say which one was near.
fn authorize(header: Option<&str>, guard: &Guard) -> Option<Scope> {
    let encoded = header.and_then(|h| h.strip_prefix("Basic ").or_else(|| h.strip_prefix("basic ")))?;
    let decoded = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).ok()?;
    let i = decoded.iter().position(|b| *b == b':')?;
    let (user, given) = (&decoded[..i], &decoded[i + 1..]);
    // A bridge with no delegate token (the OS gave no random bytes) has no delegate scope at all.
    let (full, delegate) = (same(given, guard.password.as_bytes()), guard.delegate.as_deref().is_some_and(|d| same(given, d.as_bytes())));
    match (user == b"opencode", full, delegate) {
        (true, true, _) => Some(Scope::Full),
        (true, false, true) => Some(Scope::Delegate),
        _ => None,
    }
}

/// Constant time over the longer length, so the comparison doesn't tell how much matched.
fn same(given: &[u8], want: &[u8]) -> bool {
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
        501 => "Not Implemented",
        502 => "Bad Gateway",
        504 => "Gateway Timeout",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

fn write(out: &mut TcpStream, response: Response, close: bool) -> std::io::Result<()> {
    let connection = if close { "close" } else { "keep-alive" };
    let (status, body, kind) = match response {
        Response::Json(status, v) => (status, serde_json::to_vec(&v).unwrap_or_default(), "content-type: application/json\r\n"),
        Response::Empty(status) => (status, Vec::new(), ""),
        Response::Bytes(bytes) => (200, bytes, "content-type: application/octet-stream\r\n"),
        Response::Sse(_) => (500, Vec::new(), ""),
    };
    let head = format!("HTTP/1.1 {status} {}\r\n{kind}content-length: {}\r\nconnection: {connection}\r\n\r\n", reason(status), body.len());
    out.write_all(head.as_bytes())?;
    out.write_all(&body)?;
    out.flush()
}

/// Streams `frames` as a chunked `text/event-stream` until the loop drops the sender or the
/// client goes away (a write that times out ends it too).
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
