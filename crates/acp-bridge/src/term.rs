//! Session terminals (Fase 5, `docs/acp-plan.md`): the app's Terminal tab against the bridge, in
//! the wire shapes its client reads (`crates/opencode-kit/src/persistent_pty.rs`,
//! `crates/terminal/src/persistent_pty.rs`): `GET`/`POST /api/experimental/session/:id/terminal`,
//! `PUT`/`DELETE /api/experimental/persistent-pty/:id`, `…/snapshot`, `…/connect-token`, and the
//! socket (`term_ws`). Each terminal is the user's shell in a PTY on this machine, as the official
//! server's are; the agent never sees it.
//!
//! The bridge has no VT emulator, so a terminal keeps its raw output ([`KEEP`] bytes) and an
//! attachment replays it from its cursor; once older output is dropped, the snapshot's checkpoint
//! is what is left. Served on the HTTP connection's thread: no session state is touched, only
//! [`Terminals`] behind its lock.

use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};

use crate::http::{Request, Response};

/// Output a terminal keeps for replays.
const KEEP: usize = 4 * 1024 * 1024;
/// Most output a `resized` message's checkpoint carries (the client resets its screen on one).
const RESIZE_CHECKPOINT: usize = 256 * 1024;
/// How long a connect ticket stays good; the client uses it at once.
const TICKET_LIFE: Duration = Duration::from_secs(60);
/// After the shell exits, how long its last output may take to arrive before `exited` is sent.
const DRAIN: Duration = Duration::from_millis(500);
/// Most terminals at once, across sessions.
const MAX_TERMINALS: usize = 64;

/// What an attachment's socket loop wakes up for (`term_ws`).
pub enum Wake {
    /// Shell output, as a binary frame.
    Bytes(Vec<u8>),
    /// A control message, as a text frame.
    Text(String),
    /// Close the socket with this code.
    Close(u16),
    /// Bytes the client sent.
    Client(Vec<u8>),
    /// The client's side of the socket ended.
    ClientGone,
}

/// A terminal's life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Life {
    Running,
    Exited { code: Option<u32> },
}

struct Attachment {
    id: String,
    observer: bool,
    tx: Sender<Wake>,
}

struct State {
    title: String,
    /// The user's own name for it (`PUT` with a title), `None` for the title it was made with.
    user_title: Option<String>,
    size: (u16, u16),
    /// Bytes `head..head + output.len()` of everything the shell wrote.
    output: Vec<u8>,
    head: u64,
    life: Life,
    /// The attachment whose keys and size count.
    controller: Option<String>,
    attachments: Vec<Attachment>,
}

impl State {
    fn tail(&self) -> u64 {
        self.head + self.output.len() as u64
    }

    fn broadcast(&mut self, text: &str) {
        self.attachments.retain(|a| a.tx.send(Wake::Text(text.to_owned())).is_ok());
    }

    /// The kept output from `limit` bytes before its end, starting after a line break so a
    /// replay doesn't begin inside an escape sequence.
    fn checkpoint(&self, limit: usize) -> String {
        let mut from = self.output.len().saturating_sub(limit);
        if from > 0 {
            from = self.output[from..].iter().position(|b| *b == b'\n').map_or(self.output.len(), |i| from + i + 1);
        }
        base64::engine::general_purpose::STANDARD.encode(&self.output[from..])
    }
}

pub struct Term {
    id: String,
    session: String,
    cwd: String,
    command: String,
    base_title: String,
    state: Mutex<State>,
    input: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Term {
    fn info(&self, s: &State) -> Value {
        let (status, code) = match s.life {
            Life::Running => ("running", None),
            Life::Exited { code } => ("exited", code),
        };
        json!({
            "id": self.id, "sessionID": self.session, "title": s.title, "userTitle": s.user_title,
            "cwd": self.cwd, "status": status, "exitCode": code,
            "size": { "cols": s.size.0, "rows": s.size.1 },
            "output": { "head": s.head, "tail": s.tail() }, "command": self.command,
        })
    }

    fn output(&self, bytes: &[u8]) {
        let mut s = locked(&self.state);
        s.output.extend_from_slice(bytes);
        if s.output.len() > KEEP {
            let drop = s.output.len() - KEEP;
            s.output.drain(..drop);
            s.head += drop as u64;
        }
        s.attachments.retain(|a| a.tx.send(Wake::Bytes(bytes.to_vec())).is_ok());
    }

    fn exited(&self, code: Option<u32>) {
        let mut s = locked(&self.state);
        if s.life != Life::Running {
            return;
        }
        s.life = Life::Exited { code };
        s.controller = None;
        let text = json!({ "type": "exited", "exitCode": code }).to_string();
        for a in s.attachments.drain(..) {
            a.tx.send(Wake::Text(text.clone())).ok();
            a.tx.send(Wake::Close(1000)).ok();
        }
    }

    /// Ends the shell; its sockets close as the official server's do for a gone terminal (4404).
    fn end(&self) {
        locked(&self.killer).kill().ok();
        let mut s = locked(&self.state);
        if s.life == Life::Running {
            s.life = Life::Exited { code: None };
        }
        for a in s.attachments.drain(..) {
            a.tx.send(Wake::Close(4404)).ok();
        }
    }
}

struct Ticket {
    value: String,
    pty: String,
    until: Instant,
}

#[derive(Default)]
pub struct Terminals {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    terms: BTreeMap<String, Arc<Term>>,
    tickets: Vec<Ticket>,
}

/// What attaching found.
pub enum Attach {
    /// No such terminal, or its shell has exited.
    Gone,
    /// The `attached` message and the output to replay from the cursor.
    Live { attached: String, replay: Vec<u8> },
}

impl Terminals {
    fn get(&self, id: &str) -> Option<Arc<Term>> {
        locked(&self.inner).terms.get(id).cloned()
    }

    /// The answer to a terminal route, or `None` when `req` is not one.
    pub fn serve(&self, home: &str, req: &Request) -> Option<Response> {
        let segs: Vec<&str> = req.segments.iter().map(String::as_str).collect();
        Some(match (req.method.as_str(), segs.as_slice()) {
            ("GET", ["api", "experimental", "session", sid, "terminal"]) => self.list(sid),
            ("POST", ["api", "experimental", "session", sid, "terminal"]) => self.create(sid, &req.json(), home),
            ("PUT", ["api", "experimental", "persistent-pty", id]) => self.rename(id, &req.json()),
            ("DELETE", ["api", "experimental", "persistent-pty", id]) => self.remove(id),
            ("GET", ["api", "experimental", "persistent-pty", id, "snapshot"]) => self.snapshot(id),
            ("POST", ["api", "experimental", "persistent-pty", id, "connect-token"]) => self.ticket(id),
            _ => return None,
        })
    }

    fn list(&self, sid: &str) -> Response {
        let terms: Vec<Arc<Term>> = locked(&self.inner).terms.values().filter(|t| t.session == sid).cloned().collect();
        Response::ok(json!({ "data": terms.iter().map(|t| t.info(&locked(&t.state))).collect::<Vec<_>>() }))
    }

    fn create(&self, sid: &str, body: &Value, home: &str) -> Response {
        if locked(&self.inner).terms.len() >= MAX_TERMINALS {
            return Response::error(409, "Too many terminals");
        }
        let dim = |k: &str, default: u16| body["size"][k].as_u64().filter(|v| (1..=1000).contains(v)).map_or(default, |v| v as u16);
        let size = (dim("cols", 80), dim("rows", 24));
        let cwd = body["cwd"].as_str().filter(|c| !c.is_empty() && std::path::Path::new(c).is_dir()).unwrap_or(home).to_owned();
        let title = body["title"].as_str().filter(|t| !t.is_empty()).unwrap_or("Terminal").to_owned();
        let (program, args) = match body["command"].as_str().filter(|c| !c.is_empty()) {
            Some(c) => (c.to_owned(), body["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect()),
            None => default_shell(),
        };
        let env: Vec<(String, String)> = body["env"].as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned()))).collect();
        match spawn(sid, &cwd, &program, &args, &env, size, title) {
            Ok(term) => {
                let info = term.info(&locked(&term.state));
                locked(&self.inner).terms.insert(term.id.clone(), term);
                Response::ok(json!({ "data": info }))
            }
            Err(error) => Response::error(500, &format!("Couldn't start {program}: {error}")),
        }
    }

    fn rename(&self, id: &str, body: &Value) -> Response {
        let Some(term) = self.get(id) else { return Response::error(404, "Terminal not found") };
        let mut s = locked(&term.state);
        s.user_title = body["title"].as_str().filter(|t| !t.trim().is_empty()).map(str::to_owned);
        s.title = s.user_title.clone().unwrap_or_else(|| term.base_title.clone());
        let text = json!({ "type": "title_changed", "title": s.title }).to_string();
        s.broadcast(&text);
        Response::ok(json!({ "data": term.info(&s) }))
    }

    fn remove(&self, id: &str) -> Response {
        let Some(term) = locked(&self.inner).terms.remove(id) else { return Response::error(404, "Terminal not found") };
        term.end();
        Response::Empty(204)
    }

    fn snapshot(&self, id: &str) -> Response {
        let Some(term) = self.get(id) else { return Response::error(404, "Terminal not found") };
        let s = locked(&term.state);
        // With nothing dropped the client replays all from 0 and ignores the checkpoint.
        let checkpoint = if s.head == 0 { String::new() } else { s.checkpoint(KEEP) };
        Response::ok(json!({ "data": { "info": term.info(&s), "checkpoint": checkpoint } }))
    }

    fn ticket(&self, id: &str) -> Response {
        let mut inner = locked(&self.inner);
        if !inner.terms.contains_key(id) {
            return Response::error(404, "Terminal not found");
        }
        let now = Instant::now();
        inner.tickets.retain(|t| t.until > now);
        let value = secret();
        inner.tickets.push(Ticket { value: value.clone(), pty: id.to_owned(), until: now + TICKET_LIFE });
        Response::ok(json!({ "data": { "ticket": value } }))
    }

    /// Spends a connect ticket for terminal `pty`: the socket's only credential.
    pub fn redeem(&self, ticket: &str, pty: &str) -> bool {
        let mut inner = locked(&self.inner);
        let now = Instant::now();
        inner.tickets.retain(|t| t.until > now);
        let Some(i) = inner.tickets.iter().position(|t| t.pty == pty && same(&t.value, ticket)) else { return false };
        inner.tickets.remove(i);
        true
    }

    /// Attaches socket `att` to terminal `pty`, replaying from `cursor`. A taking-over attachment
    /// (or the first) becomes the controller; an observer only watches.
    pub fn attach(&self, pty: &str, att: &str, cursor: u64, observer: bool, takeover: bool, tx: Sender<Wake>) -> Attach {
        let Some(term) = self.get(pty) else { return Attach::Gone };
        let mut s = locked(&term.state);
        if s.life != Life::Running {
            return Attach::Gone;
        }
        if !observer && (takeover || s.controller.is_none()) && s.controller.as_deref() != Some(att) {
            s.controller = Some(att.to_owned());
            let text = json!({ "type": "controller_changed", "attachmentID": att }).to_string();
            s.broadcast(&text);
        }
        let role = if s.controller.as_deref() == Some(att) { "controller" } else { "observer" };
        let attached = json!({ "type": "attached", "role": role, "inputProtocol": 1, "info": term.info(&s) }).to_string();
        let from = (cursor.saturating_sub(s.head) as usize).min(s.output.len());
        let replay = s.output[from..].to_vec();
        s.attachments.push(Attachment { id: att.to_owned(), observer, tx });
        Attach::Live { attached, replay }
    }

    /// A frame from attachment `att` (`crates/terminal/src/persistent_pty.rs:445-454`): flag
    /// (0 size only, 1 input follows), cols and rows (u16 big-endian), then input. A size-only
    /// frame takes control at that size; input from anyone but the controller is dropped.
    pub fn frame(&self, pty: &str, att: &str, frame: &[u8]) {
        let Some(term) = self.get(pty) else { return };
        if frame.len() < 5 {
            return;
        }
        let (flag, cols, rows) = (frame[0], u16::from_be_bytes([frame[1], frame[2]]), u16::from_be_bytes([frame[3], frame[4]]));
        {
            let mut s = locked(&term.state);
            if s.life != Life::Running || s.attachments.iter().any(|a| a.id == att && a.observer) {
                return;
            }
            if flag == 0 && s.controller.as_deref() != Some(att) {
                s.controller = Some(att.to_owned());
                let text = json!({ "type": "controller_changed", "attachmentID": att }).to_string();
                s.broadcast(&text);
            }
            if s.controller.as_deref() != Some(att) {
                return;
            }
            if cols > 0 && rows > 0 && (cols, rows) != s.size {
                let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
                if locked(&term.master).resize(size).is_ok() {
                    s.size = (cols, rows);
                    let text = json!({ "type": "resized", "cols": cols, "rows": rows, "checkpoint": s.checkpoint(RESIZE_CHECKPOINT) }).to_string();
                    s.broadcast(&text);
                }
            }
        }
        if flag == 1 && frame.len() > 5 {
            let mut input = locked(&term.input);
            input.write_all(&frame[5..]).and_then(|()| input.flush()).ok();
        }
    }

    /// Attachment `att` closed: if it held control, nobody does until one takes it.
    pub fn detach(&self, pty: &str, att: &str) {
        let Some(term) = self.get(pty) else { return };
        let mut s = locked(&term.state);
        s.attachments.retain(|a| a.id != att);
        if s.controller.as_deref() == Some(att) {
            s.controller = None;
            s.broadcast(&json!({ "type": "controller_changed", "attachmentID": null }).to_string());
        }
    }

    /// Session `sid` was deleted: its terminals end with it.
    pub fn end_session(&self, sid: &str) {
        let gone: Vec<Arc<Term>> = {
            let mut inner = locked(&self.inner);
            let ids: Vec<String> = inner.terms.values().filter(|t| t.session == sid).map(|t| t.id.clone()).collect();
            ids.iter().filter_map(|id| inner.terms.remove(id)).collect()
        };
        gone.iter().for_each(|t| t.end());
    }

    /// The bridge is closing: every shell ends.
    pub fn end_all(&self) {
        let gone: Vec<Arc<Term>> = std::mem::take(&mut locked(&self.inner).terms).into_values().collect();
        gone.iter().for_each(|t| t.end());
    }
}

/// The user's shell, as a login shell so its `PATH` is the one their terminal has. The bridge is
/// its own native process with no `AppEnv`: the environment the app started it with is the host's.
#[allow(clippy::disallowed_methods)]
fn default_shell() -> (String, Vec<String>) {
    if cfg!(windows) {
        (std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into()), Vec::new())
    } else {
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| if cfg!(target_os = "macos") { "/bin/zsh".into() } else { "/bin/sh".into() });
        (shell, vec!["-l".into()])
    }
}

fn spawn(sid: &str, cwd: &str, program: &str, args: &[String], env: &[(String, String)], size: (u16, u16), title: String) -> Result<Arc<Term>, String> {
    let pair = native_pty_system().openpty(PtySize { rows: size.1, cols: size.0, pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    cmd.cwd(cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let term = Arc::new(Term {
        id: crate::ids::ascending("pty"),
        session: sid.to_owned(),
        cwd: cwd.to_owned(),
        command: program.to_owned(),
        base_title: title.clone(),
        state: Mutex::new(State { title, user_title: None, size, output: Vec::new(), head: 0, life: Life::Running, controller: None, attachments: Vec::new() }),
        input: Mutex::new(writer),
        killer: Mutex::new(child.clone_killer()),
        master: Mutex::new(pair.master),
    });
    let (drained, drain) = mpsc::channel::<()>();
    let out = term.clone();
    std::thread::Builder::new()
        .name("acp-pty-read".into())
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                out.output(&buf[..n]);
            }
            drop(drained);
        })
        .map_err(|e| e.to_string())?;
    let waits = term.clone();
    std::thread::Builder::new()
        .name("acp-pty-wait".into())
        .spawn(move || {
            let code = child.wait().ok().map(|s| s.exit_code());
            // The last output first, where the PTY gives an end (ConPTY doesn't until it closes).
            drain.recv_timeout(DRAIN).ok();
            waits.exited(code);
        })
        .map_err(|e| e.to_string())?;
    Ok(term)
}

/// 128 unguessable bits: `RandomState`'s keys come from the OS's randomness.
fn secret() -> String {
    (0..2u64)
        .map(|i| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i);
            format!("{:016x}", h.finish())
        })
        .collect()
}

/// Compares in time independent of where they differ.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}