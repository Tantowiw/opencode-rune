//! The event loop: the one owner of every piece of state. HTTP connections, the agent's reader
//! threads and a ticker send it [`Event`]s; it runs each to completion, then answers whatever
//! deferred HTTP replies became answerable ([`Bridge::resolve_waits`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::agent::{self, AgentEffect, AgentEvent, AgentState, Incoming, Process};
use crate::http::{self, Guard, Reply, Request, Response};
use crate::ids;
use crate::rpc::{self, Outcome, Purpose, Rpc};
use crate::session::{Link, Meta, Session, Transcript};
use crate::sse::Hub;
use crate::store::Disk;

pub enum Event {
    Http(Request, Reply),
    Agent(Incoming),
    Tick,
}

/// The agent's session list (`session/list`, decision R8).
pub enum ListState {
    NotFetched,
    /// The first read: a page request in flight, `found` sessions merged so far. `GET
    /// /api/session` waits for it.
    Fetching { found: usize },
    Fetched { at: Instant },
    /// A re-read while the last list stands: `GET /api/session` answers at once.
    Refreshing { found: usize },
}

/// A reply the loop answers later, once its condition holds or its deadline passes.
pub enum Wait {
    /// `POST /api/session`: until `session/new` answers (15 s).
    Create { sid: String },
    /// `GET …/message` of a session being loaded (25 s, then 503).
    Page { sid: String, limit: usize, cursor: Option<String> },
    /// `GET /api/session`: until the agent's list is read (15 s, then what is known).
    List,
    /// `POST /api/experimental/session/:id/wait`: until the session is idle (15 s).
    Idle { sid: String },
}

struct Waiting {
    wait: Wait,
    reply: Reply,
    deadline: Instant,
}

pub struct Bridge {
    pub tx: Sender<Event>,
    pub name: String,
    pub title: String,
    command: Vec<String>,
    pub disk: Disk,
    process: Option<Process>,
    pub agent: AgentState,
    pub rpc: Rpc,
    pub hub: Hub,
    pub sessions: BTreeMap<String, Session>,
    pub by_acp: HashMap<String, String>,
    /// Canonical project directories and when each was first seen.
    pub projects: BTreeMap<String, i64>,
    /// Agent sessions deleted from the app: not listed again.
    pub deleted: BTreeSet<String>,
    pub list: ListState,
    /// Sessions waiting their turn to load (loads run one at a time).
    pub loads: VecDeque<String>,
    waiting: Vec<Waiting>,
    /// The bridge's own folder: the answer to `/api/location` without a location.
    pub cwd: String,
}

pub fn run(config: crate::Config, listener: TcpListener, port: u16) -> i32 {
    let (tx, rx) = mpsc::channel();
    let guard = Arc::new(Guard { password: config.password.clone(), port });
    if let Err(error) = http::serve(listener, guard, tx.clone()) {
        eprintln!("acp-bridge: serve: {error}");
        return 1;
    }
    let ticker = tx.clone();
    std::thread::Builder::new()
        .name("acp-tick".into())
        .spawn(move || {
            while ticker.send(Event::Tick).is_ok() {
                std::thread::sleep(Duration::from_millis(500));
            }
        })
        .ok();
    let disk = match Disk::open(&config.data_dir) {
        Ok(disk) => disk,
        Err(error) => {
            eprintln!("acp-bridge: data folder {}: {error}", config.data_dir.display());
            return 1;
        }
    };
    let mut bridge = Bridge::new(config, disk, tx);
    bridge.start_agent();
    for event in rx {
        bridge.handle(event);
    }
    bridge.stop_agent();
    0
}

impl Bridge {
    fn new(config: crate::Config, disk: Disk, tx: Sender<Event>) -> Bridge {
        let cwd = std::env::current_dir().ok().and_then(|p| p.to_str().map(str::to_owned)).unwrap_or_else(|| "/".into());
        let mut bridge = Bridge {
            tx,
            name: config.name,
            title: config.title,
            command: config.agent,
            disk,
            process: None,
            agent: AgentState::Spawning,
            rpc: Rpc::default(),
            hub: Hub::default(),
            sessions: BTreeMap::new(),
            by_acp: HashMap::new(),
            projects: BTreeMap::new(),
            deleted: BTreeSet::new(),
            list: ListState::NotFetched,
            loads: VecDeque::new(),
            waiting: Vec::new(),
            cwd,
        };
        bridge.restore_map();
        bridge
    }

    fn start_agent(&mut self) {
        match Process::spawn(&self.command, self.tx.clone()) {
            Ok(process) => {
                self.process = Some(process);
                let params = json!({
                    "protocolVersion": 1,
                    // The bridge serves no files or terminals to the agent (`docs/acp-plan.md` §9).
                    "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                    "clientInfo": { "name": "opencode-rune-acp-bridge", "version": env!("CARGO_PKG_VERSION") },
                });
                if self.request("initialize", params, Purpose::Initialize, Some(Duration::from_secs(60))).is_some() {
                    agent::step(&mut self.agent, AgentEvent::InitializeSent);
                }
            }
            Err(error) => {
                let effect = agent::step(&mut self.agent, AgentEvent::Gone { reason: format!("could not start {:?}: {error}", self.command), tail: Vec::new() });
                self.agent_effect(effect);
            }
        }
    }

    fn stop_agent(&mut self) {
        if let Some(process) = self.process.as_mut() {
            process.stop();
        }
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Http(request, reply) => self.route(request, reply),
            Event::Agent(Incoming::Line(msg)) => self.on_agent_line(msg),
            Event::Agent(Incoming::Eof) => {
                let (reason, tail) = self.process.as_mut().map_or_else(|| ("gone".into(), Vec::new()), |p| (p.reap(), p.tail()));
                eprintln!("acp-bridge: agent exited ({reason})");
                for line in &tail {
                    eprintln!("acp-bridge:   {line}");
                }
                let effect = agent::step(&mut self.agent, AgentEvent::Gone { reason, tail });
                self.agent_effect(effect);
            }
            Event::Tick => {
                let now = Instant::now();
                for (purpose, outcome) in self.rpc.expire(now) {
                    self.on_outcome(purpose, outcome);
                }
                self.hub.tick(now);
            }
        }
        self.resolve_waits();
    }

    /// Sends a request to the agent; `None` when it can't be written.
    pub fn request(&mut self, method: &str, params: Value, purpose: Purpose, timeout: Option<Duration>) -> Option<u64> {
        let (id, line) = self.rpc.request(method, params, purpose, timeout);
        match self.process.as_mut().map(|p| p.send(&line)) {
            Some(Ok(())) => Some(id),
            _ => {
                // Settled at once as if the agent had gone, so the caller's machine moves on.
                if let Some((purpose, _)) = self.rpc.answer(&json!({ "id": id, "error": { "code": -1, "message": "agent not running" } })) {
                    self.on_outcome(purpose, Outcome::AgentGone);
                }
                None
            }
        }
    }

    pub fn notify(&mut self, method: &str, params: Value) {
        if let Some(p) = self.process.as_mut() {
            p.send(&rpc::notification(method, params)).ok();
        }
    }

    fn on_agent_line(&mut self, msg: Value) {
        match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
            (Some(method), Some(id)) => {
                let id = id.clone();
                let answer = self.agent_request(method, &id, &msg["params"]);
                if let Some(p) = self.process.as_mut() {
                    p.send(&answer).ok();
                }
            }
            (Some("session/update"), None) => {
                let acp = msg["params"]["sessionId"].as_str().unwrap_or("").to_owned();
                if let Some(sid) = self.by_acp.get(&acp).cloned() {
                    self.on_update(&sid, &msg["params"]["update"]);
                }
            }
            // Other notifications (`_cognition.ai/*` and the like) carry nothing the app shows.
            (Some(_), None) => {}
            (None, _) => {
                if let Some((purpose, outcome)) = self.rpc.answer(&msg) {
                    self.on_outcome(purpose, outcome);
                }
            }
        }
    }

    /// The agent's own requests. Only `session/request_permission` is part of what the bridge
    /// advertises; anything else is `-32601`.
    fn agent_request(&mut self, method: &str, id: &Value, params: &Value) -> Value {
        if method != "session/request_permission" {
            return rpc::error(id, -32601, "Method not found");
        }
        // Fase 1 has no permission dock yet (Fase 2): refuse the call rather than run a tool the
        // user never approved. The agent marks the tool failed and carries on (contract K12).
        let options = params["options"].as_array().cloned().unwrap_or_default();
        let pick = ["reject_once", "reject_always"].iter().find_map(|kind| options.iter().find(|o| o["kind"] == *kind));
        eprintln!("acp-bridge: permission asked (Fase 1 rejects it): {}", params["toolCall"]["_meta"]["cognition.ai/editableCommand"]);
        match pick.and_then(|o| o["optionId"].as_str()) {
            Some(option) => rpc::result(id, json!({ "outcome": { "outcome": "selected", "optionId": option } })),
            None => rpc::result(id, json!({ "outcome": { "outcome": "cancelled" } })),
        }
    }

    pub fn on_outcome(&mut self, purpose: Purpose, outcome: Outcome) {
        match purpose {
            Purpose::Initialize => {
                let result = match outcome {
                    Outcome::Answered(r) => r,
                    Outcome::AgentGone | Outcome::TimedOut => Err(rpc::RpcError { code: -1, message: "no answer to initialize".into() }),
                };
                let effect = agent::step(&mut self.agent, AgentEvent::Initialized(result));
                self.agent_effect(effect);
            }
            Purpose::NewSession { sid } => self.on_created(&sid, outcome),
            Purpose::Load { sid } => self.on_load(&sid, outcome),
            Purpose::Prompt { sid } => self.on_prompt_done(&sid, outcome),
            Purpose::List => self.on_list(outcome),
            Purpose::Close => {}
        }
    }

    pub fn agent_effect(&mut self, effect: AgentEffect) {
        match effect {
            AgentEffect::None => {}
            AgentEffect::Ready => {
                self.start_list();
                let creating: Vec<String> = self.sessions.values().filter(|s| matches!(s.link, Link::Creating { rpc: None })).map(|s| s.id.clone()).collect();
                for sid in creating {
                    self.send_new_session(&sid);
                }
                let waiting: Vec<String> = self.sessions.values().filter(|s| !s.inbox.is_empty()).map(|s| s.id.clone()).collect();
                for sid in waiting {
                    self.pump(&sid);
                }
                self.pump_loads();
            }
            AgentEffect::Unusable => {
                let why = self.agent.why();
                for (purpose, outcome) in self.rpc.gone() {
                    self.on_outcome(purpose, outcome);
                }
                let ids: Vec<String> = self.sessions.keys().cloned().collect();
                for sid in ids {
                    let Some(s) = self.sessions.get_mut(&sid) else { continue };
                    match s.link {
                        Link::Creating { .. } | Link::Loading { .. } => s.link = Link::Failed { message: why.clone() },
                        Link::Active => s.link = Link::Unloaded,
                        Link::Unloaded | Link::Failed { .. } => {}
                    }
                    self.pump(&sid);
                }
                self.loads.clear();
            }
        }
    }

    /// Defers `reply` until `wait` can be answered or `timeout` passes.
    pub fn defer(&mut self, wait: Wait, reply: Reply, timeout: Duration) {
        self.waiting.push(Waiting { wait, reply, deadline: Instant::now() + timeout });
    }

    fn resolve_waits(&mut self) {
        let now = Instant::now();
        let waiting = std::mem::take(&mut self.waiting);
        for w in waiting {
            let late = now >= w.deadline;
            match self.answer_wait(&w.wait, late) {
                Some(response) => {
                    w.reply.send(response).ok();
                }
                None => self.waiting.push(w),
            }
        }
    }

    /// The answer to a deferred reply, if it has one now (`late`: its deadline passed).
    fn answer_wait(&mut self, wait: &Wait, late: bool) -> Option<Response> {
        match wait {
            Wait::Create { sid } => match self.sessions.get(sid).map(|s| &s.link) {
                Some(Link::Active) => self.sessions.get(sid).map(|s| Response::ok(json!({ "data": s.info(&self.name) }))),
                Some(Link::Failed { message }) => Some(Response::error(503, message)),
                None => Some(Response::error(404, "Session not found")),
                _ if late => Some(Response::error(503, &format!("{} did not create the session in time", self.title))),
                _ => None,
            },
            Wait::Page { sid, limit, cursor } => {
                let s = self.sessions.get(sid)?;
                match (&s.transcript, &s.link) {
                    (Transcript::Known(messages), _) => Some(Response::ok(crate::session::page(messages, *limit, cursor.as_deref()))),
                    (Transcript::Unknown, Link::Failed { message }) => Some(Response::error(503, message)),
                    _ if late => Some(Response::error(503, "The session is still loading")),
                    _ => None,
                }
            }
            Wait::List => {
                let unreachable = !self.agent.pending() && !self.agent.ready();
                (late || unreachable || matches!(self.list, ListState::Fetched { .. } | ListState::Refreshing { .. })).then(|| self.session_list())
            }
            Wait::Idle { sid } => (late || self.sessions.get(sid).is_none_or(|s| !s.running())).then_some(Response::Empty(204)),
        }
    }

    /// One event envelope to every subscriber (`docs/acp-contract.md` §2). `located` adds the
    /// session's directory as `location`, as OpenCode does for most `session.*` events.
    pub fn emit(&mut self, ty: &str, sid: &str, located: bool, data: Value) {
        self.emit_as(ids::ascending("evt"), ty, sid, located, data);
    }

    pub fn emit_as(&mut self, id: String, ty: &str, sid: &str, located: bool, data: Value) {
        let mut envelope = json!({ "id": id, "created": ids::now_ms(), "type": ty, "data": data });
        if located && let Some(s) = self.sessions.get(sid) {
            envelope["location"] = json!({ "directory": s.meta.directory });
        }
        self.hub.broadcast(&envelope, Instant::now());
    }

    // ---- The map file -------------------------------------------------------------------------

    fn restore_map(&mut self) {
        let map = self.disk.load_map();
        for entry in map["sessions"].as_array().into_iter().flatten() {
            let (Some(id), Some(acp)) = (entry["id"].as_str(), entry["acp"].as_str()) else { continue };
            let meta = Meta {
                directory: entry["directory"].as_str().unwrap_or("").to_owned(),
                title: entry["title"].as_str().unwrap_or("").to_owned(),
                created: entry["created"].as_i64().unwrap_or(0),
                updated: entry["updated"].as_i64().unwrap_or(0),
                busy: entry["busy"].as_i64(),
                idle: entry["idle"].as_i64(),
                viewed: entry["viewed"].as_i64(),
                outcome: entry["outcome"].as_str().map(str::to_owned),
                owned: entry["owned"].as_bool().unwrap_or(false),
                locked: false,
            };
            self.by_acp.insert(acp.to_owned(), id.to_owned());
            self.sessions.insert(id.to_owned(), Session::new(id.to_owned(), Some(acp.to_owned()), meta, Link::Unloaded));
        }
        for p in map["projects"].as_array().into_iter().flatten() {
            if let Some(dir) = p["canonical"].as_str() {
                self.projects.insert(dir.to_owned(), p["added"].as_i64().unwrap_or(0));
            }
        }
        self.deleted = map["deleted"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    }

    pub fn save_map(&self) {
        let sessions: Vec<Value> = self
            .sessions
            .values()
            .filter_map(|s| {
                let m = &s.meta;
                Some(json!({
                    "id": s.id, "acp": s.acp.as_ref()?, "directory": m.directory, "title": m.title,
                    "created": m.created, "updated": m.updated, "busy": m.busy, "idle": m.idle,
                    "viewed": m.viewed, "outcome": m.outcome, "owned": m.owned,
                }))
            })
            .collect();
        let projects: Vec<Value> = self.projects.iter().map(|(dir, added)| json!({ "canonical": dir, "added": added })).collect();
        let map = json!({ "version": 1, "sessions": sessions, "projects": projects, "deleted": self.deleted });
        if let Err(error) = self.disk.save_map(&map) {
            eprintln!("acp-bridge: saving the session map: {error}");
        }
    }

    /// Remembers `dir`'s project; true when it is new.
    pub fn add_project(&mut self, dir: &str) -> bool {
        if dir.is_empty() {
            return false;
        }
        let canonical = crate::session::canonical(dir);
        if self.projects.contains_key(&canonical) {
            return false;
        }
        self.projects.insert(canonical, ids::now_ms());
        true
    }

    /// Reads the transcript of a session the bridge owns from disk, the first time it's needed.
    pub fn ensure_transcript(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if matches!(s.transcript, Transcript::Unknown) && s.meta.owned {
            s.transcript = Transcript::Known(self.disk.load_transcript(sid).unwrap_or_default());
        }
    }

    /// Writes `messages` of `sid` to its transcript, when the bridge owns it.
    pub fn persist(&self, sid: &str, messages: &[Value]) {
        if self.sessions.get(sid).is_some_and(|s| s.meta.owned) && !messages.is_empty() {
            let ops: Vec<Value> = messages.iter().map(|m| json!({ "msg": m })).collect();
            if let Err(error) = self.disk.append(sid, &ops) {
                eprintln!("acp-bridge: writing {sid}: {error}");
            }
        }
    }

    /// From now on the bridge's transcript is `sid`'s record: everything known so far is written.
    pub fn own(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if s.meta.owned {
            return;
        }
        s.meta.owned = true;
        let messages = s.messages().cloned().unwrap_or_default();
        self.disk.remove_transcript(sid);
        self.persist(sid, &messages);
        self.save_map();
    }
}
