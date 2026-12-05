//! The event loop: the one owner of every piece of state. HTTP connections, the agent's threads
//! and a ticker send it [`Event`]s; it runs each to completion, then answers whatever deferred
//! HTTP replies became answerable ([`Bridge::resolve_waits`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::agent::{self, AgentEffect, AgentEvent, AgentState, Incoming, Process};
use crate::http::{self, Guard, Reply, Request, Response};
use crate::ids;
use crate::link::{Link, LinkEvent};
use crate::list::ListState;
use crate::rpc::{self, Outcome, Purpose, Rpc};
use crate::session::{Meta, Session, Transcript, TranscriptEffect, TranscriptEvent};
use crate::sse::Hub;
use crate::store::Disk;
use crate::turn::TurnEvent;

pub struct Project {
    pub added: i64,
    pub git: bool,
}

/// Whether the map on disk is behind memory. Changes (a view, a rename, a new session) mark it
/// due; the next tick writes it once, so a burst of changes is one write.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MapSave {
    Saved,
    Due,
}

pub enum Event {
    Http(Request, Reply),
    Agent(Incoming),
    Tick,
    /// The bridge's stdin closed: its parent (the app's plugin, which keeps it open) is gone or
    /// let it go. The bridge closes its sessions and ends.
    Quit,
}

/// A reply the loop answers later, once its condition holds or its deadline passes.
pub enum Wait {
    /// `POST /api/session`: until `session/new` answers.
    Create { sid: String },
    /// `GET …/message` of a session being loaded (25 s, then 503).
    Page { sid: String, limit: usize, cursor: Option<String> },
    /// `GET /api/session`: until the agent's first list is read (then what is known).
    List { query: crate::list::Query },
    /// `POST /api/experimental/session/:id/wait`: until the session is idle.
    Idle { sid: String },
    /// `POST /acp/authenticate`: until the agent's sign-in ends.
    Auth,
    /// `DELETE /api/session/:id`: until the agent's `session/delete` (request `rpc`) answers.
    Delete { sid: String, rpc: u64 },
    /// `DELETE /api/session/:id` on a bridge whose agent is still starting: until it is Ready.
    DeleteWhenReady { sid: String },
    /// `POST …/model` / `…/agent`: until the session's picks are with the agent.
    Sync { sid: String },
    /// `GET /api/model` / `/api/agent`: until the agent's choices are known.
    Catalog { view: crate::config::CatalogView, dir: Option<String> },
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
    /// The agent keeps one session live at a time (`single`).
    pub one_session: bool,
    /// The startup text an agent said it will send after a `session/new` answer, by its session
    /// id (pi-acp's `_meta.piAcp.startupInfo`): not part of any reply, dropped when it comes.
    pub preludes: HashMap<String, String>,
    command: Vec<String>,
    pub disk: Disk,
    pub agent: AgentState,
    pub rpc: Rpc,
    pub hub: Hub,
    pub sessions: BTreeMap<String, Session>,
    pub by_acp: HashMap<String, String>,
    /// Canonical project directories: when each was first seen, and whether it is a git
    /// checkout (looked at once, not per request).
    pub projects: BTreeMap<String, Project>,
    /// Agent sessions deleted from the app: not listed again. A tombstone goes once a complete
    /// listing no longer has the session (the agent deleted it for good).
    pub deleted: BTreeSet<String>,
    /// The catalog probes an agent that can't delete keeps (`config`): never listed. Kept apart
    /// from `deleted`, whose tombstones go after a complete listing that may predate the probe.
    pub probes: BTreeSet<String>,
    /// Every agent session id the listing under way has seen so far (for dropping tombstones).
    pub list_seen: BTreeSet<String>,
    pub list: ListState,
    /// Sessions waiting their turn to load (loads run one at a time).
    pub loads: VecDeque<String>,
    waiting: Vec<Waiting>,
    map: MapSave,
    /// `fs::canonicalize` per directory, worked out once (it touches the disk).
    canon: HashMap<String, String>,
    /// The bridge's own folder: the answer to `/api/location` without a location.
    pub cwd: String,
    /// What the agent said it supports in `initialize`.
    pub caps: crate::admin::Caps,
    /// Serving, or closing on the way out.
    pub life: crate::admin::Life,
    /// `session/delete` answers waiting for their deferred reply, by request id.
    pub deletes: HashMap<u64, Result<(), String>>,
    /// The agent's models, thinking levels and modes (`config`).
    pub catalog: crate::config::CatalogState,
    /// Session terminals (`term`): a deleted session's end with it, all end on the way out.
    pub terms: Arc<crate::term::Terminals>,
    /// The delegation endpoint file, while it is published (`endpoint`).
    pub published: Option<crate::endpoint::Published>,
    /// Where `delegate-policy.json` is: the folder above this bridge's own.
    pub policy_dir: std::path::PathBuf,
    /// Delegation worktrees (canonical) by the canonical folder of the project they belong to
    /// (`delegate`).
    pub sandboxes: BTreeMap<String, String>,
}

pub fn run(config: crate::Config, disk: Disk, listener: TcpListener, port: u16) -> i32 {
    let (tx, rx) = mpsc::channel();
    // The bridge's "server location": the user's home, as a shell's would be, never the folder the
    // app happened to start in (`/` when macOS opens it from the Finder).
    let home = std::env::home_dir().or_else(|| std::env::current_dir().ok()).and_then(|p| p.to_str().map(str::to_owned)).unwrap_or_else(|| "/".into());
    let terms = Arc::new(crate::term::Terminals::default());
    let delegate = crate::endpoint::new_token();
    let guard = Arc::new(Guard { password: config.password.clone(), delegate: delegate.clone(), port, home: home.clone(), terms: terms.clone() });
    if let Err(error) = http::serve(listener, guard, tx.clone()) {
        eprintln!("acp-bridge: serve: {error}");
        return 1;
    }
    // Published once the bridge serves, so a reader never finds an endpoint nobody answers on.
    let published = delegate.as_deref().and_then(|token| {
        let endpoint = crate::endpoint::Endpoint { port, token, name: &config.name, title: &config.title, one_session: config.one_session };
        crate::endpoint::Published::write(&config.data_dir, &endpoint).map_err(|error| eprintln!("acp-bridge: writing {}: {error}", crate::endpoint::FILE)).ok()
    });
    let ticker = tx.clone();
    std::thread::Builder::new()
        .name("acp-tick".into())
        .spawn(move || {
            while ticker.send(Event::Tick).is_ok() {
                std::thread::sleep(Duration::from_millis(500));
            }
        })
        .ok();
    if config.parent == crate::admin::Parent::Stdin {
        crate::admin::watch_stdin(tx.clone());
    }
    crate::admin::watch_signals(tx.clone());
    let mut bridge = Bridge::new(config, disk, tx, home, terms);
    bridge.published = published;
    bridge.start_agent();
    // The loop holds a sender itself: it ends when the bridge's life does (state machine 11).
    for event in rx {
        bridge.handle(event);
        if bridge.finished() {
            break;
        }
    }
    bridge.shutdown();
    0
}

impl Bridge {
    fn new(config: crate::Config, disk: Disk, tx: Sender<Event>, cwd: String, terms: Arc<crate::term::Terminals>) -> Bridge {
        let policy_dir = config.data_dir.parent().map_or_else(|| config.data_dir.clone(), std::path::Path::to_path_buf);
        let mut bridge = Bridge {
            tx,
            name: config.name,
            title: config.title,
            one_session: config.one_session,
            preludes: HashMap::new(),
            command: config.agent,
            disk,
            agent: AgentState::Spawning,
            rpc: Rpc::default(),
            hub: Hub::default(),
            sessions: BTreeMap::new(),
            by_acp: HashMap::new(),
            projects: BTreeMap::new(),
            deleted: BTreeSet::new(),
            probes: BTreeSet::new(),
            list_seen: BTreeSet::new(),
            list: ListState::NotFetched,
            loads: VecDeque::new(),
            waiting: Vec::new(),
            map: MapSave::Saved,
            canon: HashMap::new(),
            cwd,
            caps: crate::admin::Caps::default(),
            terms,
            life: crate::admin::Life::Serving,
            deletes: HashMap::new(),
            catalog: crate::config::CatalogState::Unknown,
            published: None,
            policy_dir,
            sandboxes: BTreeMap::new(),
        };
        bridge.restore_map();
        bridge
    }

    fn start_agent(&mut self) {
        match Process::spawn(&self.command, self.tx.clone()) {
            Ok(process) => {
                agent::step(&mut self.agent, AgentEvent::Spawned { process });
                let params = json!({
                    "protocolVersion": 1,
                    // The bridge serves no files or terminals to the agent (`docs/acp-plan.md` §9).
                    "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                    "clientInfo": { "name": "opencode-rune-acp-bridge", "version": env!("CARGO_PKG_VERSION") },
                });
                self.request("initialize", params, Purpose::Initialize, Some(Duration::from_secs(60)));
            }
            Err(error) => self.agent_gone(format!("could not start {}: {error}", self.command.join(" "))),
        }
    }

    fn agent_gone(&mut self, reason: String) {
        eprintln!("acp-bridge: agent gone: {reason}");
        let effect = agent::step(&mut self.agent, AgentEvent::Gone { reason });
        self.agent_effect(effect);
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Http(request, reply) => self.route(request, reply),
            Event::Agent(Incoming::Line(msg)) => self.on_agent_line(msg),
            Event::Agent(Incoming::Eof) => self.agent_gone("its output closed".into()),
            Event::Agent(Incoming::WriteFailed(error)) => self.agent_gone(format!("writing to it failed: {error}")),
            Event::Quit => self.quit(),
            Event::Tick => {
                let now = Instant::now();
                for (id, purpose, outcome) in self.rpc.tick(now) {
                    self.on_outcome(id, purpose, outcome);
                }
                let busy: Vec<String> = self.sessions.values().filter(|s| !s.turn.idle()).map(|s| s.id.clone()).collect();
                for sid in busy {
                    self.turn_event(&sid, TurnEvent::Tick(now));
                }
                self.hub.tick(now);
                if self.map == MapSave::Due {
                    self.write_map();
                }
                self.life_tick(now);
            }
        }
        self.resolve_waits();
    }

    /// Sends a request to the agent; its id.
    pub fn request(&mut self, method: &str, params: Value, purpose: Purpose, timeout: Option<Duration>) -> u64 {
        let id = self.rpc.reserve();
        self.request_as(id, method, params, purpose, timeout);
        id
    }

    /// Sends a request under an id reserved earlier. A write that can't even be queued settles
    /// the call at once, as if the agent had gone.
    pub fn request_as(&mut self, id: u64, method: &str, params: Value, purpose: Purpose, timeout: Option<Duration>) {
        let line = self.rpc.start(id, method, params, purpose, timeout);
        if !self.agent.process().is_some_and(|p| p.send(&line))
            && let Some((id, purpose, _)) = self.rpc.answer(&json!({ "id": id, "result": null }))
        {
            self.on_outcome(id, purpose, Outcome::AgentGone);
        }
    }

    pub fn send_line(&mut self, line: &Value) {
        if let Some(p) = self.agent.process() {
            p.send(line);
        }
    }

    fn on_agent_line(&mut self, msg: Value) {
        match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
            (Some(method), Some(id)) => {
                let id = id.clone();
                if let Some(answer) = self.agent_request(method, &id, &msg["params"]) {
                    self.send_line(&answer);
                }
            }
            (Some("session/update"), None) => {
                let acp = msg["params"]["sessionId"].as_str().unwrap_or("");
                if let Some(sid) = self.by_acp.get(acp).cloned() {
                    self.on_update(&sid, &msg["params"]["update"]);
                }
            }
            // Other notifications (`_cognition.ai/*` and the like) carry nothing the app shows.
            (Some(_), None) => {}
            (None, _) => {
                if let Some((id, purpose, outcome)) = self.rpc.answer(&msg) {
                    self.on_outcome(id, purpose, outcome);
                }
            }
        }
    }

    /// The agent's own requests: `None` when the answer comes later. Only
    /// `session/request_permission` is part of what the bridge advertises; anything else is
    /// `-32601`.
    fn agent_request(&mut self, method: &str, id: &Value, params: &Value) -> Option<Value> {
        if method != "session/request_permission" {
            return Some(rpc::error(id, -32601, "Method not found"));
        }
        self.on_permission(id, params)
    }

    pub fn on_outcome(&mut self, id: u64, purpose: Purpose, outcome: Outcome) {
        match purpose {
            Purpose::Initialize => {
                if let Outcome::Answered(Ok(v)) = &outcome {
                    self.caps = crate::admin::Caps::of(v);
                }
                let result = match outcome {
                    Outcome::Answered(r) => r,
                    Outcome::AgentGone | Outcome::TimedOut => Err(rpc::RpcError { code: -1, message: "no answer to initialize".into() }),
                };
                let effect = agent::step(&mut self.agent, AgentEvent::Initialized(result));
                self.agent_effect(effect);
            }
            Purpose::NewSession { sid } => self.on_created(&sid, id, outcome),
            Purpose::Load { sid } => self.on_loaded(&sid, id, outcome),
            Purpose::Prompt { sid } => self.on_prompt_done(&sid, id, outcome),
            Purpose::List => self.on_list(id, outcome),
            Purpose::Close => self.closed_one(),
            Purpose::Authenticate => self.on_authenticated(outcome),
            Purpose::Delete { sid } => self.on_deleted(id, &sid, outcome),
            Purpose::Probe => self.on_probed(id, outcome),
            Purpose::Config { sid, id } => self.on_config_set(&sid, &id, outcome),
            Purpose::Forget => {}
        }
    }

    pub fn agent_effect(&mut self, effect: AgentEffect) {
        match effect {
            AgentEffect::None => {}
            AgentEffect::Authenticate => self.send_authenticate(),
            AgentEffect::Ready => {
                self.want_list(Instant::now());
                self.probe_catalog();
                let creating: Vec<String> = self.sessions.values().filter(|s| matches!(s.link, Link::Creating(_))).map(|s| s.id.clone()).collect();
                for sid in creating {
                    self.send_new_session(&sid);
                }
                self.pump_loads();
                let waiting: Vec<String> = self.sessions.values().filter(|s| !s.inbox.is_empty()).map(|s| s.id.clone()).collect();
                for sid in waiting {
                    self.pump(&sid);
                }
            }
            AgentEffect::Unusable { stop } => {
                if let Some(mut process) = stop {
                    eprintln!("acp-bridge: agent process ended: {}", process.stop());
                }
                let why = self.agent.why(&self.title);
                for (id, purpose, outcome) in self.rpc.gone() {
                    self.on_outcome(id, purpose, outcome);
                }
                self.loads.clear();
                let ids: Vec<String> = self.sessions.keys().cloned().collect();
                for sid in ids {
                    self.link_event(&sid, LinkEvent::AgentLost { why: why.clone() });
                    self.pump(&sid);
                }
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
            // A delete that waited for the agent to start runs now (it may wait again, on the agent).
            if let Wait::DeleteWhenReady { sid } = &w.wait {
                if !self.agent.pending() {
                    let sid = sid.clone();
                    self.delete(&sid, w.reply);
                } else if late {
                    w.reply.send(Response::error(503, &self.agent.why(&self.title))).ok();
                } else {
                    self.waiting.push(w);
                }
                continue;
            }
            match self.answer_wait(&w.wait, late) {
                Some(response) => {
                    w.reply.send(response).ok();
                }
                None => self.waiting.push(w),
            }
        }
    }

    /// `session/new` for `sid` failed: its waiting create hears why, in the agent's words (pi's
    /// "Authentication required: …", "Could not start pi: …"), not only that it failed.
    pub fn create_failed_reply(&mut self, sid: &str, message: &str) {
        let (mine, rest): (Vec<Waiting>, Vec<Waiting>) = std::mem::take(&mut self.waiting).into_iter().partition(|w| matches!(&w.wait, Wait::Create { sid: s } if s == sid));
        self.waiting = rest;
        let why = format!("{} could not create the session: {message}", self.title);
        for w in mine {
            w.reply.send(Response::error(503, &why)).ok();
        }
    }

    /// The answer to a deferred reply, if it has one now (`late`: its deadline passed).
    fn answer_wait(&mut self, wait: &Wait, late: bool) -> Option<Response> {
        match wait {
            Wait::Create { sid } => match self.sessions.get(sid) {
                Some(s) if matches!(s.link, Link::Active { .. }) => Some(Response::ok(json!({ "data": s.info(&self.name, crate::config::known(&self.catalog)) }))),
                Some(_) if late => Some(Response::error(503, &format!("{} did not create the session in time", self.title))),
                Some(_) => None,
                // Dropped because `session/new` failed (`create_failed`): say why when the agent can't
                // take work (a sign-in it wants, say).
                None if self.agent.ready() => Some(Response::error(503, &format!("{} could not create the session", self.title))),
                None => Some(Response::error(503, &self.agent.why(&self.title))),
            },
            Wait::Page { sid, limit, cursor } => {
                let Some(s) = self.sessions.get(sid) else { return Some(Response::error(404, "Session not found")) };
                match (s.messages(), &s.link) {
                    (Some(messages), _) => Some(Response::ok(crate::session::page(messages, *limit, cursor.as_deref()))),
                    (None, Link::Failed { message, .. }) => Some(Response::error(503, message)),
                    _ if late => Some(Response::error(503, "The session is still loading")),
                    _ => None,
                }
            }
            Wait::List { query } => {
                let unreachable = !self.agent.pending() && !self.agent.ready();
                (late || unreachable || self.list.listed()).then(|| self.session_list(query))
            }
            Wait::Idle { sid } => (late || self.sessions.get(sid).is_none_or(|s| !s.running())).then_some(Response::Empty(204)),
            Wait::Auth => self.auth_answer(late),
            Wait::Delete { sid, rpc } => self.delete_answer(sid, *rpc, late),
            Wait::Sync { sid } => self.sync_answer(sid, late),
            Wait::DeleteWhenReady { .. } => None,
            Wait::Catalog { view, dir } => {
                let known = matches!(self.catalog, crate::config::CatalogState::Known(_) | crate::config::CatalogState::Unprobed) || !(self.agent.ready() || self.agent.pending());
                (known || late).then(|| Response::ok(self.catalog_answer(*view, dir.as_deref())))
            }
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
        // A delegate hears that something happened to its own sessions, and nothing of what.
        let hint = self.sessions.get(sid).filter(|s| s.meta.delegated.is_some()).map(|_| json!({ "type": ty, "sessionID": sid }));
        self.hub.broadcast(&envelope, hint.as_ref(), Instant::now());
    }

    // ---- Paths ----------------------------------------------------------------------------------

    /// The canonical form of `dir` (B2), cached; the path as given when it doesn't resolve.
    pub fn canonical(&mut self, dir: &str) -> String {
        if let Some(c) = self.canon.get(dir) {
            return c.clone();
        }
        let resolved = std::fs::canonicalize(dir).ok().and_then(|p| p.to_str().map(str::to_owned)).unwrap_or_else(|| dir.to_owned());
        // Windows' canonical paths carry the verbatim prefix; the app's paths don't.
        let resolved = resolved.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(resolved);
        self.canon.insert(dir.to_owned(), resolved.clone());
        resolved
    }

    /// A session record for `directory` (its project worked out once).
    pub fn meta(&mut self, directory: &str) -> Meta {
        let owner = self.owner_of(directory);
        Meta { directory: directory.to_owned(), project: ids::project_id(&owner), ..Meta::default() }
    }

    /// Remembers `dir`'s project; true when it is new.
    pub fn add_project(&mut self, dir: &str) -> bool {
        if dir.is_empty() {
            return false;
        }
        let canonical = self.canonical(dir);
        // A delegation's worktree belongs to its parent's project.
        if self.projects.contains_key(&canonical) || self.sandboxes.contains_key(&canonical) {
            return false;
        }
        let git = std::path::Path::new(&canonical).join(".git").exists();
        self.projects.insert(canonical, Project { added: ids::now_ms(), git });
        true
    }

    // ---- The map file and transcripts -----------------------------------------------------------

    fn restore_map(&mut self) {
        let map = self.disk.load_map();
        for entry in map["sessions"].as_array().into_iter().flatten() {
            let (Some(id), Some(acp)) = (entry["id"].as_str(), entry["acp"].as_str()) else { continue };
            if !crate::store::valid_id(id) {
                continue;
            }
            let mut meta = self.meta(entry["directory"].as_str().unwrap_or(""));
            meta.title = entry["title"].as_str().unwrap_or("").to_owned();
            meta.created = entry["created"].as_i64().unwrap_or(0);
            meta.updated = entry["updated"].as_i64().unwrap_or(0);
            meta.busy = entry["busy"].as_i64();
            meta.idle = entry["idle"].as_i64();
            meta.viewed = entry["viewed"].as_i64();
            meta.archived = entry["archived"].as_i64();
            meta.outcome = entry["outcome"].as_str().map(str::to_owned);
            meta.delegated = entry["delegated"].as_object().map(|o| Value::Object(o.clone()));
            let transcript = if entry["owned"] == true { Transcript::Stored } else { Transcript::Absent };
            self.by_acp.insert(acp.to_owned(), id.to_owned());
            let mut session = Session::new(id.to_owned(), meta, Link::Unloaded { acp: acp.to_owned() }, transcript);
            session.config.current = crate::config::Picks::from_json(&entry["picks"]);
            self.sessions.insert(id.to_owned(), session);
        }
        for p in map["projects"].as_array().into_iter().flatten() {
            if let Some(dir) = p["canonical"].as_str() {
                let git = std::path::Path::new(dir).join(".git").exists();
                self.projects.insert(dir.to_owned(), Project { added: p["added"].as_i64().unwrap_or(0), git });
            }
        }
        self.deleted = map["deleted"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        self.probes = map["probes"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        self.restore_sandboxes();
        // The agent's choices as last seen: the app's pickers have them before the agent answers.
        self.learn_catalog(&map["catalog"]["options"].clone(), true);
        if let (crate::config::CatalogState::Known(c), Some(defaults)) = (&mut self.catalog, map["catalog"]["defaults"].as_object()) {
            let get = |k: &str| defaults.get(k).and_then(Value::as_str).map(str::to_owned);
            c.defaults = crate::config::Picks { model: get("model"), effort: get("effort"), speed: get("speed"), mode: get("mode") };
        }
    }

    /// Marks the map due for the next tick's write: for changes a lost write only makes stale
    /// (a view, a rename, a turn's times).
    pub fn save_map(&mut self) {
        // Windows ends a child with `TerminateProcess`, which no handler sees: there every change
        // is written at once rather than on the next tick.
        if cfg!(windows) {
            self.write_map();
        } else {
            self.map = MapSave::Due;
        }
    }

    /// Writes the map now: for changes a lost write would undo in a way the app sees (a session
    /// made, whose id and transcript the map ties together, or one deleted, which would come back).
    pub fn save_map_now(&mut self) {
        self.write_map();
    }

    fn write_map(&mut self) {
        self.map = MapSave::Saved;
        let sessions: Vec<Value> = self
            .sessions
            .values()
            .filter_map(|s| {
                let m = &s.meta;
                Some(json!({
                    "id": s.id, "acp": s.acp()?, "directory": m.directory, "title": m.title,
                    "created": m.created, "updated": m.updated, "busy": m.busy, "idle": m.idle,
                    "viewed": m.viewed, "outcome": m.outcome, "archived": m.archived, "owned": s.transcript.owned(), "picks": s.config.current.to_json(), "delegated": m.delegated,
                }))
            })
            .collect();
        let projects: Vec<Value> = self.projects.iter().map(|(dir, p)| json!({ "canonical": dir, "added": p.added })).collect();
        let catalog = match &self.catalog {
            crate::config::CatalogState::Known(c) => json!({ "options": c.raw, "defaults": { "model": c.defaults.model, "effort": c.defaults.effort, "speed": c.defaults.speed, "mode": c.defaults.mode } }),
            _ => Value::Null,
        };
        let map = json!({ "version": 1, "sessions": sessions, "projects": projects, "deleted": self.deleted, "probes": self.probes, "catalog": catalog });
        if let Err(error) = self.disk.save_map(&map) {
            eprintln!("acp-bridge: saving the session map: {error}");
        }
    }

    /// Steps `sid`'s transcript, running the effect (writing its file).
    pub fn transcript_event(&mut self, sid: &str, event: TranscriptEvent) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        match crate::session::step_transcript(&mut s.transcript, event) {
            TranscriptEffect::None => {}
            TranscriptEffect::WriteAll(messages) => {
                self.disk.remove_transcript(sid);
                self.persist(sid, &messages);
            }
        }
    }

    /// Reads the bridge's own transcript of `sid` from disk, the first time it's needed.
    pub fn ensure_transcript(&mut self, sid: &str) {
        if self.sessions.get(sid).is_some_and(|s| matches!(s.transcript, Transcript::Stored)) {
            let mut read = self.disk.load_transcript(sid);
            let was_running = self.sessions.get(sid).is_some_and(|s| s.meta.busy > s.meta.idle);
            let repaired = read.as_mut().map(|m| crate::session::close_dangling(m, was_running)).unwrap_or_default();
            self.transcript_event(sid, TranscriptEvent::Read(read));
            if !repaired.is_empty() {
                self.persist(sid, &repaired);
                if let Some(s) = self.sessions.get_mut(sid)
                    && s.meta.busy > s.meta.idle
                {
                    s.meta.idle = Some(ids::now_ms());
                    s.meta.outcome = Some("interrupted".into());
                    self.save_map();
                }
            }
        }
    }

    /// Writes `messages` of `sid` to its file, when the bridge owns its record.
    pub fn persist(&self, sid: &str, messages: &[Value]) {
        if self.sessions.get(sid).is_some_and(|s| s.transcript.owned()) && !messages.is_empty() {
            let ops: Vec<Value> = messages.iter().map(|m| json!({ "msg": m })).collect();
            if let Err(error) = self.disk.append(sid, &ops) {
                eprintln!("acp-bridge: writing {sid}: {error}");
            }
        }
    }
}
