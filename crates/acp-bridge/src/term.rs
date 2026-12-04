//! Session terminals (Fase 5, `docs/acp-contract.md` §13): the app's Terminal tab against the
//! bridge, in the wire shapes its client reads (`crates/opencode-kit/src/persistent_pty.rs`,
//! `crates/terminal/src/persistent_pty.rs`): `GET`/`POST /api/experimental/session/:id/terminal`,
//! `PUT`/`DELETE /api/experimental/persistent-pty/:id`, `…/snapshot`, `…/connect-token`,
//! `GET /api/config/shell`, and the socket (`term_ws`). Each terminal is the user's shell in a PTY
//! on this machine, as the official server's are; the agent never sees it.
//!
//! A terminal's life is one state machine ([`Life`], [`step`]): the transition decides, the caller
//! runs its [`Effect`]s (resizing the PTY, writing input, telling and closing sockets, releasing
//! the PTY) outside the lock. Output is pulled: the shell's bytes are kept ([`KEEP`]) and each
//! socket sends from its own position when poked, so a slow client holds only its own socket back
//! and nothing queues without bound. The bridge has no VT emulator: a replay is the raw output,
//! and a few terminal queries a program waits for are answered by [`answers`].

use std::collections::{BTreeMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};

use crate::http::{Request, Response};

/// Output a terminal keeps for replays.
const KEEP: usize = 4 * 1024 * 1024;
/// Largest binary frame a socket sends.
pub const CHUNK: usize = 64 * 1024;
/// Most output a reset's checkpoint carries (`resized`, a socket that fell behind).
const RESET_CHECKPOINT: usize = 256 * 1024;
/// How long a connect ticket stays good; the client uses it at once.
const TICKET_LIFE: Duration = Duration::from_secs(60);
/// After the shell exits, how long its last output may take to arrive before `exited` is sent.
const DRAIN: Duration = Duration::from_millis(500);
/// Most terminals, and most terminal sockets, at once across sessions.
const MAX_TERMINALS: usize = 32;
const MAX_SOCKETS: usize = 48;
/// Largest grid side a terminal takes.
const MAX_SIDE: u16 = 1000;

static SERIAL: AtomicU64 = AtomicU64::new(1);

/// What a socket's loop wakes up for (`term_ws`).
pub enum Wake {
    /// New output to pull.
    Poke,
    /// A control message, as a text frame (after the output before it).
    Text(String),
    /// Close the socket with this code (after the output before it).
    Close(u16),
    /// Bytes the socket's reader has to send (a pong, a close reply).
    Raw(Vec<u8>),
    /// The client's side of the socket ended.
    ClientGone,
}

/// The PTY's handles. Dropping the last one closes it: on Windows, `ClosePseudoConsole` ends what
/// runs in it and its reader.
struct Pty {
    master: Mutex<Box<dyn MasterPty + Send>>,
    input: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

struct Attachment {
    serial: u64,
    /// The client's own id: what `controller_changed` names.
    id: String,
    observer: bool,
    wake: Sender<Wake>,
    /// Set when a poke is on its way, so output sends at most one.
    poked: Arc<AtomicBool>,
}

/// Whose keys and size count.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Nobody,
    Held { serial: u64 },
}

/// A terminal's life: the PTY and its sockets exist only while it runs.
enum Life {
    Running { pty: Arc<Pty>, control: Control, attachments: Vec<Attachment> },
    Exited { code: Option<u32> },
}

enum Title {
    /// The one it was made with.
    Given,
    /// The user's own (`PUT` with a title).
    User(String),
}

struct State {
    title: Title,
    size: (u16, u16),
    /// Bytes `head..head + output.len()` of everything the shell wrote.
    output: VecDeque<u8>,
    head: u64,
    life: Life,
}

enum Event {
    Attach { attachment: Attachment, takeover: bool },
    /// A client frame's head (`crates/terminal/src/persistent_pty.rs:445-454`): 0 size only, 1 input follows.
    Frame { serial: u64, flag: u8, size: (u16, u16) },
    Detach { serial: u64 },
    Rename(Option<String>),
    /// The shell exited and its last output is in.
    Exited { code: Option<u32> },
    /// Deleted, its session deleted, or the bridge closing.
    End,
}

enum Effect {
    Tell(Vec<Sender<Wake>>, String),
    Close(Vec<Sender<Wake>>, u16),
    Resize(Arc<Pty>, (u16, u16)),
    /// Write the frame's input.
    Input(Arc<Pty>),
    /// Let go of the PTY, ending its shell first when `kill`.
    Release { pty: Arc<Pty>, kill: bool },
}

fn senders(attachments: &[Attachment]) -> Vec<Sender<Wake>> {
    attachments.iter().map(|a| a.wake.clone()).collect()
}

fn controller_changed(id: Option<&str>) -> String {
    json!({ "type": "controller_changed", "attachmentID": id }).to_string()
}

/// The transition: decides, and returns what the caller does about it. `given` is the title the
/// terminal was made with.
fn step(s: &mut State, given: &str, event: Event) -> Vec<Effect> {
    let State { title, size, output, head, life } = s;
    if let Event::Rename(name) = event {
        *title = name.map_or(Title::Given, Title::User);
        let shown = match title {
            Title::Given => given,
            Title::User(name) => name.as_str(),
        };
        return match life {
            Life::Running { attachments, .. } => vec![Effect::Tell(senders(attachments), json!({ "type": "title_changed", "title": shown }).to_string())],
            Life::Exited { .. } => Vec::new(),
        };
    }
    let Life::Running { pty, control, attachments } = life else { return Vec::new() };
    let mut fx = Vec::new();
    match event {
        Event::Attach { attachment, takeover } => {
            if !attachment.observer && (takeover || *control == Control::Nobody) {
                *control = Control::Held { serial: attachment.serial };
                fx.push(Effect::Tell(senders(attachments), controller_changed(Some(&attachment.id))));
            }
            attachments.push(attachment);
        }
        Event::Frame { serial, flag, size: wanted } => {
            let Some(a) = attachments.iter().find(|a| a.serial == serial) else { return fx };
            if a.observer {
                return fx;
            }
            // A size-only frame (a click) takes control; with nobody in control, any frame does.
            let held = *control == Control::Held { serial };
            if !held && (flag == 0 || *control == Control::Nobody) {
                *control = Control::Held { serial };
                fx.push(Effect::Tell(senders(attachments), controller_changed(Some(&a.id))));
            } else if !held {
                return fx;
            }
            let wanted = (wanted.0.min(MAX_SIDE), wanted.1.min(MAX_SIDE));
            if wanted.0 > 0 && wanted.1 > 0 && wanted != *size {
                *size = wanted;
                fx.push(Effect::Resize(pty.clone(), wanted));
                let text = json!({ "type": "resized", "cols": wanted.0, "rows": wanted.1, "checkpoint": checkpoint(output, *head, RESET_CHECKPOINT) });
                fx.push(Effect::Tell(senders(attachments), text.to_string()));
            }
            if flag == 1 {
                fx.push(Effect::Input(pty.clone()));
            }
        }
        Event::Detach { serial } => {
            attachments.retain(|a| a.serial != serial);
            if *control == (Control::Held { serial }) {
                *control = Control::Nobody;
                fx.push(Effect::Tell(senders(attachments), controller_changed(None)));
            }
        }
        Event::Exited { code } => {
            let to = senders(attachments);
            let pty = pty.clone();
            *life = Life::Exited { code };
            fx.push(Effect::Tell(to.clone(), json!({ "type": "exited", "exitCode": code }).to_string()));
            fx.push(Effect::Close(to, 1000));
            fx.push(Effect::Release { pty, kill: false });
        }
        Event::End => {
            // Its sockets close as the official server's do for a gone terminal.
            let to = senders(attachments);
            let pty = pty.clone();
            *life = Life::Exited { code: None };
            fx.push(Effect::Close(to, 4404));
            fx.push(Effect::Release { pty, kill: true });
        }
        Event::Rename(_) => {}
    }
    fx
}

/// The kept output from `limit` bytes before its end, starting after a line break when anything
/// before it is missing, so a replay doesn't begin inside an escape sequence.
fn checkpoint(output: &VecDeque<u8>, head: u64, limit: usize) -> String {
    let mut from = output.len().saturating_sub(limit);
    if from > 0 || head > 0 {
        from = output.range(from..).position(|b| *b == b'\n').map_or(output.len(), |i| from + i + 1);
    }
    base64::engine::general_purpose::STANDARD.encode(output.range(from..).copied().collect::<Vec<u8>>())
}

pub struct Term {
    id: String,
    session: String,
    cwd: String,
    command: String,
    given_title: String,
    state: Mutex<State>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a socket pulls next.
pub enum Pull {
    Bytes(Vec<u8>),
    /// The output it hadn't sent is gone: a reset with what is kept, then on from `tail`.
    Behind { reset: String, tail: u64 },
    UpToDate,
}

impl Term {
    fn info(&self, s: &State) -> Value {
        let (status, code) = match s.life {
            Life::Running { .. } => ("running", None),
            Life::Exited { code } => ("exited", code),
        };
        let user = match &s.title {
            Title::Given => None,
            Title::User(name) => Some(name.as_str()),
        };
        json!({
            "id": self.id, "sessionID": self.session, "title": user.unwrap_or(&self.given_title), "userTitle": user,
            "cwd": self.cwd, "status": status, "exitCode": code,
            "size": { "cols": s.size.0, "rows": s.size.1 },
            "output": { "head": s.head, "tail": s.head + s.output.len() as u64 }, "command": self.command,
        })
    }

    /// Runs `event` and its effects; `input` is a frame's input bytes.
    fn apply(&self, event: Event, input: &[u8]) {
        let fx = step(&mut locked(&self.state), &self.given_title, event);
        for effect in fx {
            match effect {
                Effect::Tell(to, text) => to.iter().for_each(|w| drop(w.send(Wake::Text(text.clone())))),
                Effect::Close(to, code) => to.iter().for_each(|w| drop(w.send(Wake::Close(code)))),
                Effect::Resize(pty, (cols, rows)) => drop(locked(&pty.master).resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })),
                Effect::Input(pty) => {
                    let mut w = locked(&pty.input);
                    w.write_all(input).and_then(|()| w.flush()).ok();
                }
                Effect::Release { pty, kill } => {
                    if kill {
                        locked(&pty.killer).kill().ok();
                    }
                    drop(pty);
                }
            }
        }
    }

    fn output(&self, bytes: &[u8]) {
        let mut s = locked(&self.state);
        s.output.extend(bytes);
        if s.output.len() > KEEP {
            let drop = s.output.len() - KEEP;
            s.output.drain(..drop);
            s.head += drop as u64;
        }
        if let Life::Running { attachments, .. } = &s.life {
            for a in attachments {
                if !a.poked.swap(true, Ordering::AcqRel) {
                    a.wake.send(Wake::Poke).ok();
                }
            }
        }
    }

    /// The next piece of output from `sent`.
    pub fn pull(&self, sent: u64) -> Pull {
        let s = locked(&self.state);
        let tail = s.head + s.output.len() as u64;
        if sent < s.head {
            let reset = json!({ "type": "resized", "cols": s.size.0, "rows": s.size.1, "checkpoint": checkpoint(&s.output, s.head, RESET_CHECKPOINT) });
            return Pull::Behind { reset: reset.to_string(), tail };
        }
        if sent >= tail {
            return Pull::UpToDate;
        }
        let from = (sent - s.head) as usize;
        Pull::Bytes(s.output.range(from..(from + CHUNK).min(s.output.len())).copied().collect())
    }

    /// A client frame from socket `serial`: flag, cols and rows (u16 big-endian), then input.
    pub fn frame(&self, serial: u64, frame: &[u8]) {
        if frame.len() < 5 || frame[0] > 1 {
            return;
        }
        let size = (u16::from_be_bytes([frame[1], frame[2]]), u16::from_be_bytes([frame[3], frame[4]]));
        self.apply(Event::Frame { serial, flag: frame[0], size }, &frame[5..]);
    }

    /// Socket `serial` closed: if it held control, nobody does until one takes it.
    pub fn detach(&self, serial: u64) {
        self.apply(Event::Detach { serial }, &[]);
    }
}

struct Ticket {
    value: String,
    pty: String,
    until: Instant,
}

/// Whether new terminals may start.
#[derive(Default, PartialEq, Eq)]
enum Gate {
    #[default]
    Open,
    /// The bridge is closing.
    Closed,
}

#[derive(Default)]
pub struct Terminals {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    gate: Gate,
    terms: BTreeMap<String, Arc<Term>>,
    tickets: Vec<Ticket>,
    sockets: usize,
}

/// What attaching found.
pub enum Attach {
    /// No such terminal, or its shell has exited.
    Gone,
    Live { term: Arc<Term>, serial: u64, attached: String, poked: Arc<AtomicBool> },
}

/// A socket's place under [`MAX_SOCKETS`], given back when dropped.
pub struct Slot<'a>(&'a Terminals);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut inner = locked(&self.0.inner);
        inner.sockets = inner.sockets.saturating_sub(1);
    }
}

impl Terminals {
    fn get(&self, id: &str) -> Option<Arc<Term>> {
        locked(&self.inner).terms.get(id).cloned()
    }

    /// The answer to a terminal route, or `None` when `req` is not one.
    pub fn serve(self: &Arc<Self>, home: &str, req: &Request) -> Option<Response> {
        let segs: Vec<&str> = req.segments.iter().map(String::as_str).collect();
        Some(match (req.method.as_str(), segs.as_slice()) {
            ("GET", ["api", "config", "shell"]) => Response::ok(json!(shells().iter().map(|(name, path)| json!({ "name": name, "path": path })).collect::<Vec<_>>())),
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

    fn create(self: &Arc<Self>, sid: &str, body: &Value, home: &str) -> Response {
        let dim = |k: &str, default: u16| body["size"][k].as_u64().filter(|v| (1..=u64::from(MAX_SIDE)).contains(v)).map_or(default, |v| v as u16);
        let size = (dim("cols", 80), dim("rows", 24));
        let cwd = body["cwd"].as_str().filter(|c| !c.is_empty() && std::path::Path::new(c).is_dir()).unwrap_or(home).to_owned();
        let title = body["title"].as_str().filter(|t| !t.is_empty()).unwrap_or("Terminal").to_owned();
        let (program, args) = match body["command"].as_str().filter(|c| !c.is_empty()) {
            Some(c) => (c.to_owned(), body["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect()),
            None => default_shell(),
        };
        let env: Vec<(String, String)> = body["env"].as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned()))).collect();
        // Counted and added under one lock, so two at once can't pass the limit.
        let mut inner = locked(&self.inner);
        if inner.gate == Gate::Closed {
            return Response::error(503, "The bridge is closing");
        }
        if inner.terms.len() >= MAX_TERMINALS {
            return Response::error(409, "Too many terminals");
        }
        let start = Start { sid, cwd: &cwd, program: &program, args: &args, env: &env, size, title };
        match spawn(&start, Arc::downgrade(self)) {
            Ok(term) => {
                let info = term.info(&locked(&term.state));
                inner.terms.insert(term.id.clone(), term);
                Response::ok(json!({ "data": info }))
            }
            Err(error) => Response::error(500, &format!("Couldn't start {program}: {error}")),
        }
    }

    fn rename(&self, id: &str, body: &Value) -> Response {
        let Some(term) = self.get(id) else { return Response::error(404, "Terminal not found") };
        term.apply(Event::Rename(body["title"].as_str().filter(|t| !t.trim().is_empty()).map(str::to_owned)), &[]);
        Response::ok(json!({ "data": term.info(&locked(&term.state)) }))
    }

    fn remove(&self, id: &str) -> Response {
        let Some(term) = locked(&self.inner).terms.remove(id) else { return Response::error(404, "Terminal not found") };
        term.apply(Event::End, &[]);
        Response::Empty(204)
    }

    fn snapshot(&self, id: &str) -> Response {
        let Some(term) = self.get(id) else { return Response::error(404, "Terminal not found") };
        let s = locked(&term.state);
        // With nothing dropped the client replays all from 0 and ignores the checkpoint.
        let checkpoint = if s.head == 0 { String::new() } else { checkpoint(&s.output, s.head, KEEP) };
        Response::ok(json!({ "data": { "info": term.info(&s), "checkpoint": checkpoint } }))
    }

    fn ticket(&self, id: &str) -> Response {
        let mut inner = locked(&self.inner);
        if !inner.terms.contains_key(id) {
            return Response::error(404, "Terminal not found");
        }
        let now = Instant::now();
        inner.tickets.retain(|t| t.until > now);
        let Some(value) = secret() else { return Response::error(500, "No randomness for a ticket") };
        inner.tickets.push(Ticket { value: value.clone(), pty: id.to_owned(), until: now + TICKET_LIFE });
        Response::ok(json!({ "data": { "ticket": value } }))
    }

    /// Spends a connect ticket for terminal `pty` (the socket's only credential) and takes a
    /// socket's place; `None` when the ticket isn't good or every place is taken.
    pub fn redeem(&self, ticket: &str, pty: &str) -> Option<Slot<'_>> {
        let mut inner = locked(&self.inner);
        let now = Instant::now();
        inner.tickets.retain(|t| t.until > now);
        let i = inner.tickets.iter().position(|t| t.pty == pty && same(&t.value, ticket))?;
        inner.tickets.remove(i);
        if inner.sockets >= MAX_SOCKETS {
            return None;
        }
        inner.sockets += 1;
        Some(Slot(self))
    }

    /// Attaches a socket (the client's `id`) to terminal `pty`. A taking-over socket, or the first,
    /// gets control; an observer only watches.
    pub fn attach(&self, pty: &str, id: &str, observer: bool, takeover: bool, wake: Sender<Wake>) -> Attach {
        let Some(term) = self.get(pty) else { return Attach::Gone };
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let poked = Arc::new(AtomicBool::new(false));
        if !matches!(locked(&term.state).life, Life::Running { .. }) {
            return Attach::Gone;
        }
        let attachment = Attachment { serial, id: id.to_owned(), observer, wake, poked: poked.clone() };
        term.apply(Event::Attach { attachment, takeover }, &[]);
        let s = locked(&term.state);
        let role = match &s.life {
            Life::Running { control: Control::Held { serial: held }, .. } if *held == serial => "controller",
            Life::Running { .. } => "observer",
            Life::Exited { .. } => return Attach::Gone,
        };
        let attached = json!({ "type": "attached", "role": role, "inputProtocol": 1, "info": term.info(&s) }).to_string();
        drop(s);
        Attach::Live { term, serial, attached, poked }
    }

    /// Terminal `id`'s shell exited: it's no longer listed (the app drops its tab without a DELETE).
    fn forget(&self, id: &str) {
        locked(&self.inner).terms.remove(id);
    }

    /// Session `sid` was deleted: its terminals end with it.
    pub fn end_session(&self, sid: &str) {
        let gone: Vec<Arc<Term>> = {
            let mut inner = locked(&self.inner);
            let ids: Vec<String> = inner.terms.values().filter(|t| t.session == sid).map(|t| t.id.clone()).collect();
            ids.iter().filter_map(|id| inner.terms.remove(id)).collect()
        };
        gone.iter().for_each(|t| t.apply(Event::End, &[]));
    }

    /// The bridge is closing: every shell ends and none starts.
    pub fn end_all(&self) {
        let gone: Vec<Arc<Term>> = {
            let mut inner = locked(&self.inner);
            inner.gate = Gate::Closed;
            std::mem::take(&mut inner.terms).into_values().collect()
        };
        gone.iter().for_each(|t| t.apply(Event::End, &[]));
    }
}

/// The shells this machine has, as the official server lists them (`GET /api/config/shell`, read
/// by `features/terminal-surface/src/calls.rs:128-173`): on Windows PowerShell 7, Windows
/// PowerShell, Git Bash, cmd; elsewhere the user's `SHELL`. The bridge is its own native process
/// with no `AppEnv`: the environment the app started it with is the host's.
#[allow(clippy::disallowed_methods)]
fn shells() -> Vec<(String, String)> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let found = |name: &str, path: String| std::path::Path::new(&path).is_file().then(|| (name.to_owned(), path));
    if cfg!(windows) {
        let root = var("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let programs = var("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into());
        [
            found("pwsh", format!(r"{programs}\PowerShell\7\pwsh.exe")),
            found("powershell", format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe")),
            found("bash", format!(r"{programs}\Git\bin\bash.exe")),
            found("cmd", var("COMSPEC").unwrap_or_else(|| format!(r"{root}\System32\cmd.exe"))),
        ]
        .into_iter()
        .flatten()
        .collect()
    } else {
        let shell = var("SHELL").unwrap_or_else(|| if cfg!(target_os = "macos") { "/bin/zsh".into() } else { "/bin/sh".into() });
        let name = std::path::Path::new(&shell).file_stem().map_or_else(|| shell.clone(), |n| n.to_string_lossy().into_owned());
        vec![(name, shell)]
    }
}

/// The first shell, as a login shell outside Windows so its `PATH` is the one the user's terminal has.
fn default_shell() -> (String, Vec<String>) {
    let shell = shells().into_iter().next().map_or_else(|| if cfg!(windows) { "cmd.exe".into() } else { "/bin/sh".into() }, |(_, path)| path);
    let args = if cfg!(windows) { Vec::new() } else { vec!["-l".into()] };
    (shell, args)
}

struct Start<'a> {
    sid: &'a str,
    cwd: &'a str,
    program: &'a str,
    args: &'a [String],
    env: &'a [(String, String)],
    size: (u16, u16),
    title: String,
}

fn spawn(start: &Start, terms: Weak<Terminals>) -> Result<Arc<Term>, String> {
    let (cols, rows) = start.size;
    let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new(start.program);
    cmd.args(start.args);
    cmd.cwd(start.cwd);
    // The bridge's secrets stay out of the shell, as out of the agent (`agent.rs`).
    for secret in crate::agent::SECRETS {
        cmd.env_remove(secret);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    for (k, v) in start.env {
        cmd.env(k, v);
    }
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let handles = pair.master.try_clone_reader().and_then(|r| Ok((r, pair.master.take_writer()?)));
    let (mut reader, writer) = match handles {
        Ok(h) => h,
        Err(e) => {
            child.kill().ok();
            return Err(e.to_string());
        }
    };
    let pty = Arc::new(Pty { master: Mutex::new(pair.master), input: Mutex::new(writer), killer: Mutex::new(child.clone_killer()) });
    let term = Arc::new(Term {
        id: crate::ids::ascending("pty"),
        session: start.sid.to_owned(),
        cwd: start.cwd.to_owned(),
        command: start.program.to_owned(),
        given_title: start.title.clone(),
        state: Mutex::new(State {
            title: Title::Given,
            size: start.size,
            output: VecDeque::new(),
            head: 0,
            life: Life::Running { pty: pty.clone(), control: Control::Nobody, attachments: Vec::new() },
        }),
    });
    // Neither thread keeps the terminal or its PTY alive: a released PTY closes, and its reader ends.
    let (drained, drain) = mpsc::channel::<()>();
    let (out, replies) = (Arc::downgrade(&term), Arc::downgrade(&pty));
    let read = std::thread::Builder::new().name("acp-pty-read".into()).spawn(move || {
        let mut buf = vec![0u8; CHUNK];
        let mut carry = Vec::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let Some(term) = out.upgrade() else { break };
                    term.output(&buf[..n]);
                    let reply = answers(&mut carry, &buf[..n]);
                    if let (false, Some(pty)) = (reply.is_empty(), replies.upgrade()) {
                        let mut w = locked(&pty.input);
                        w.write_all(&reply).and_then(|()| w.flush()).ok();
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        drop(drained);
    });
    let (id, exits) = (term.id.clone(), Arc::downgrade(&term));
    let wait = read.and_then(|_| {
        std::thread::Builder::new().name("acp-pty-wait".into()).spawn(move || {
            let code = child.wait().ok().map(|s| s.exit_code());
            // The last output first, where the PTY gives an end (ConPTY doesn't until it closes).
            drain.recv_timeout(DRAIN).ok();
            if let Some(term) = exits.upgrade() {
                term.apply(Event::Exited { code }, &[]);
            }
            if let Some(terms) = terms.upgrade() {
                terms.forget(&id);
            }
        })
    });
    if let Err(e) = wait {
        locked(&pty.killer).kill().ok();
        return Err(e.to_string());
    }
    Ok(term)
}

/// Replies to the terminal queries a program waits on, which the client leaves to the server
/// (`crates/terminal/src/persistent_pty.rs:3-5`): primary device attributes and status always,
/// and on Windows the cursor position ConPTY asks for as it starts (portable-pty opens it with
/// `PSEUDOCONSOLE_INHERIT_CURSOR`). Without an emulator the position is the top left. `carry`
/// holds the end of the last read, so a query split across reads is still seen.
fn answers(carry: &mut Vec<u8>, bytes: &[u8]) -> Vec<u8> {
    const QUERIES: [(&[u8], &[u8], bool); 4] = [
        (b"\x1b[c", b"\x1b[?62;22c", true),
        (b"\x1b[0c", b"\x1b[?62;22c", true),
        (b"\x1b[5n", b"\x1b[0n", true),
        (b"\x1b[6n", b"\x1b[1;1R", cfg!(windows)),
    ];
    let seen = carry.len();
    let mut all = std::mem::take(carry);
    all.extend_from_slice(bytes);
    let mut reply = Vec::new();
    for i in 0..all.len() {
        for (query, answer, on) in QUERIES {
            // Only matches ending in the new bytes: the carry's own were answered last time.
            if on && all[i..].starts_with(query) && i + query.len() > seen {
                reply.extend_from_slice(answer);
            }
        }
    }
    *carry = all[all.len().saturating_sub(3)..].to_vec();
    reply
}

/// 128 bits from the OS's randomness.
fn secret() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Compares in time independent of where they differ.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}