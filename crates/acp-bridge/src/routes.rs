//! The HTTP routes (`docs/acp-contract.md` §3.2). Each answers at once or defers its reply to
//! the loop ([`crate::bridge::Wait`]).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::bridge::{Bridge, Wait};
use crate::http::{Reply, Request, Response};
use crate::ids;
use crate::link::{Creating, Link};
use crate::list::Query;
use crate::session::{Record, Revert, Session, Transcript, key};

/// How long an operation waits for the agent: under the app's 15 s write timeout, so the app
/// gets an answer instead of timing out and retrying (`initialize` takes ±2.1 s).
const AGENT_WAIT: Duration = Duration::from_secs(12);
/// How long an explicit open waits for its session to load before 503.
const LOAD_WAIT: Duration = Duration::from_secs(25);

impl Bridge {
    pub fn route(&mut self, req: Request, reply: Reply) {
        let segs: Vec<String> = req.segments.clone();
        let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
        let dir = req.directory().map(str::to_owned);
        let dir = dir.as_deref();
        let located = |b: &Bridge, data: Value| Response::ok(json!({ "location": { "directory": dir.unwrap_or(&b.cwd) }, "data": data }));
        // On the way out (state machine 11) nothing new starts; reads still answer.
        if self.life != crate::admin::Life::Serving && req.method != "GET" {
            reply.send(Response::error(503, &format!("The {} bridge is closing", self.title))).ok();
            return;
        }
        if let Some(refusal) = self.delegate_refusal(&req, &segs) {
            reply.send(refusal).ok();
            return;
        }
        let response = match (req.method.as_str(), segs.as_slice()) {
            ("GET", ["api", "info"]) => Response::ok(self.info()),
            ("GET", ["api", "event"]) => Response::Sse(self.hub.subscribe(Instant::now(), req.scope)),
            ("GET", ["api", "project"]) => Response::ok(self.project_list()),
            ("GET", ["api", "location"]) => Response::ok(self.location(dir)),
            ("GET", ["api", "agent"]) => return self.catalog_route(crate::config::CatalogView::Agents, dir.map(str::to_owned), reply),
            ("GET", ["api", "model"]) => return self.catalog_route(crate::config::CatalogView::Models, dir.map(str::to_owned), reply),
            ("GET", ["api", "provider"]) => Response::ok(self.providers(dir)),
            // Never the user's OpenCode config: it can hold credentials (Fase 0 report).
            ("GET", ["api", "config"]) => return self.catalog_route(crate::config::CatalogView::Config, dir.map(str::to_owned), reply),
            ("GET", ["api", "session"]) => return self.list_sessions(&req, reply),
            ("POST", ["api", "session"]) => return self.create(&req, reply),
            ("GET", ["api", "session", "active"]) => {
                let running: serde_json::Map<String, Value> = self.sessions.values().filter(|s| s.running()).map(|s| (s.id.clone(), json!({ "type": "running" }))).collect();
                Response::ok(json!({ "data": running }))
            }
            ("GET", ["api", "session", sid]) => match self.sessions.get(*sid) {
                Some(s) => Response::ok(json!({ "data": s.info(&self.name, crate::config::known(&self.catalog)) })),
                None => Response::error(404, "Session not found"),
            },
            ("PATCH", ["api", "session", sid]) => self.patch(sid, &req.json()),
            ("DELETE", ["api", "session", sid]) => return self.delete(sid, reply),
            ("GET", ["acp", "status"]) => Response::ok(self.acp_status()),
            ("POST", ["acp", "authenticate"]) => return self.authenticate(reply),
            ("POST", ["acp", "delegate", "mark"]) => self.mark(&req.json(), req.scope),
            ("GET", ["acp", "delegate"]) => self.delegations(),
            ("GET", ["acp", "delegate", sid]) => self.delegation(sid),
            ("GET", ["api", "session", sid, "message"]) => return self.messages(sid, &req, reply),
            ("GET", ["api", "session", sid, "message", mid]) => {
                self.ensure_transcript(sid);
                match self.sessions.get(*sid).and_then(|s| s.messages()).and_then(|m| m.iter().find(|m| m["id"] == *mid)) {
                    Some(m) => Response::ok(json!({ "data": m })),
                    None => Response::error(404, "Message not found"),
                }
            }
            ("POST", ["api", "session", sid, "prompt"]) => self.admit(sid, &req.json()),
            ("POST", ["api", "session", sid, "interrupt"]) => self.interrupt(sid, req.q("resume") == Some("true")),
            // The user's mode (agent) and model + thinking level (variant): sent to the agent before
            // the prompt the app sends next (`crates/opencode-kit/src/client.rs:428-454`, `config`).
            ("POST", ["api", "session", sid, "agent" | "model"]) => {
                if let Some(refusal) = self.delegate_picks_refusal(req.scope, &req.json()) {
                    reply.send(refusal).ok();
                    return;
                }
                return self.choose(sid, &req.json(), reply);
            }
            ("POST", ["api", "session", sid, "background"]) => self.known(sid, Response::Empty(204)),
            ("POST", ["api", "session", sid, "view"]) => self.view(sid, &req.json()),
            ("GET", ["api", "session", sid, "permission"]) => self.permissions(sid),
            ("GET", ["api", "session", sid, "diff"]) => return self.turn_diffs(sid, req.q("from"), reply),
            ("GET", ["api", "session", sid, "form"]) => self.known(sid, Response::ok(json!({ "data": [] }))),
            ("POST", ["api", "session", sid, "permission", per, "reply"]) => self.reply_permission(sid, per, &req.json()),
            ("GET", ["api", "session", sid, "inbox"]) => match self.sessions.get(*sid) {
                Some(s) => Response::ok(json!({ "data": s.inbox })),
                None => Response::error(404, "Session not found"),
            },
            ("DELETE", ["api", "session", sid, "inbox", item]) => self.inbox_cancel(sid, item),
            ("PATCH", ["api", "session", sid, "inbox", item]) => self.inbox_delivery(sid, item, &req.json()),
            ("POST", ["api", "experimental", "session", sid, "wait"]) => {
                self.defer(Wait::Idle { sid: (*sid).to_owned() }, reply, AGENT_WAIT);
                return;
            }
            ("POST", ["api", "session", sid, "revert", "stage"]) => self.revert_stage(sid, &req.json()),
            ("POST", ["api", "session", sid, "revert", "commit"]) => self.revert_commit(sid),
            ("DELETE", ["api", "session", sid, "revert"]) => self.revert_clear(sid),
            ("GET", ["api", "form" | "command" | "shell" | "mcp"]) => located(self, json!([])),
            ("GET", ["api", "experimental", "usage", "limits"]) => located(self, Value::Null),
            ("GET", ["api", "worktree"]) => self.worktrees(req.q("projectID")),
            ("POST", ["api", "worktree", "refresh"]) => Response::Empty(204),
            ("GET", ["api", "experimental", "automation" | "job"]) => Response::ok(json!({ "data": [] })),
            ("POST", ["api", "rpc", "opencode.goal", "get"]) => Response::ok(json!({ "output": null })),
            // `experimental/flag`, `experimental/client-mcp` (a WebSocket), `rpc/experimental.browser/*`
            // and anything else: 404 (R7, measured in Fase 1).
            _ => Response::error(404, "Not found"),
        };
        reply.send(response).ok();
    }

    fn known(&self, sid: &str, response: Response) -> Response {
        if self.sessions.contains_key(sid) { response } else { Response::error(404, "Session not found") }
    }

    /// `GET /api/session`: waits for the agent's first list, then answers from the map.
    fn list_sessions(&mut self, req: &Request, reply: Reply) {
        // Agent sessions have no children; a cursor past the single page is empty.
        if req.q("parentID").is_some_and(|p| p != "null") || req.q("cursor").is_some() {
            reply.send(Response::ok(json!({ "data": [], "cursor": {} }))).ok();
            return;
        }
        self.want_list(Instant::now());
        let query = Query::of(req);
        if !self.list.listed() && (self.agent.pending() || self.agent.ready()) {
            self.defer(Wait::List { query }, reply, AGENT_WAIT);
        } else {
            reply.send(self.session_list(&query)).ok();
        }
    }

    /// `POST /api/session {id, location, agent, model}`: answered once `session/new` is. A
    /// retried create gets the same session; one whose `session/new` failed was dropped and is
    /// made again.
    fn create(&mut self, req: &Request, reply: Reply) {
        let body = req.json();
        if let Some(refusal) = self.delegate_picks_refusal(req.scope, &body) {
            reply.send(refusal).ok();
            return;
        }
        let sid = match body["id"].as_str() {
            Some(id) if crate::store::valid_id(id) => id.to_owned(),
            Some(_) => {
                reply.send(Response::error(400, "Invalid session id")).ok();
                return;
            }
            None => ids::session(),
        };
        if self.sessions.contains_key(&sid) {
            // Active answers at once, Creating when it's made (the deferred answer covers both).
            self.defer(Wait::Create { sid }, reply, AGENT_WAIT);
            return;
        }
        if !self.agent.pending() && !self.agent.ready() {
            reply.send(Response::error(503, &self.agent.why(&self.title))).ok();
            return;
        }
        let directory = body["location"]["directory"].as_str().filter(|d| !d.is_empty()).map_or_else(|| self.cwd.clone(), str::to_owned);
        // The agent takes any `cwd` (Devin made a session in a folder that didn't exist): refuse it
        // here, and a relative one, which would only mean the bridge's own folder.
        if !std::path::Path::new(&directory).is_absolute() || !std::path::Path::new(&directory).is_dir() {
            reply.send(Response::error(400, &format!("No folder at {directory}"))).ok();
            return;
        }
        let now = ids::now_ms();
        let mut meta = self.meta(&directory);
        (meta.created, meta.updated) = (now, now);
        meta.delegable = req.scope == crate::endpoint::Scope::Delegate;
        let transcript = Transcript::Held { messages: Vec::new(), record: Record::Bridge };
        self.sessions.insert(sid.clone(), Session::new(sid.clone(), meta, Link::Creating(Creating::AwaitingAgent), transcript));
        if self.add_project(&directory) {
            self.save_map_now();
        }
        // The model and mode the app made it with, sent once the agent has made it (`config`).
        self.want(&sid, &body);
        self.send_new_session(&sid);
        self.defer(Wait::Create { sid }, reply, AGENT_WAIT);
    }

    /// `GET …/message` (B1): from the store when the bridge has the transcript; a prefetch of a
    /// session not loaded yet is 503 with no side effect; an explicit open (with
    /// `X-OpenCode-Capabilities`) loads it and waits up to 25 s. Never `{data: []}` for a session
    /// the bridge hasn't read.
    fn messages(&mut self, sid: &str, req: &Request, reply: Reply) {
        self.ensure_transcript(sid);
        let limit = req.q("limit").and_then(|l| l.parse().ok()).unwrap_or(50usize).max(1);
        let cursor = req.q("cursor").map(str::to_owned);
        let Some(s) = self.sessions.get(sid) else {
            reply.send(Response::error(404, "Session not found")).ok();
            return;
        };
        if let Some(messages) = s.messages() {
            reply.send(Response::ok(crate::session::page(messages, limit, cursor.as_deref()))).ok();
            return;
        }
        if !req.capabilities {
            reply.send(Response::error(503, "Session not loaded")).ok();
            return;
        }
        if !self.agent.pending() && !self.agent.ready() {
            reply.send(Response::error(503, &self.agent.why(&self.title))).ok();
            return;
        }
        // An explicit open loads it (and retries a load that failed before).
        self.request_load(sid);
        self.defer(Wait::Page { sid: sid.to_owned(), limit, cursor }, reply, LOAD_WAIT);
    }

    fn patch(&mut self, sid: &str, body: &Value) -> Response {
        if !self.sessions.contains_key(sid) {
            return Response::error(404, "Session not found");
        }
        if let Some(title) = body["title"].as_str() {
            self.rename(sid, title);
        }
        // Archive and Unarchive (`crates/opencode-kit/src/session_ops.rs:54-62`): kept by the bridge,
        // announced as the server does (`session.archived` / `session.unarchived`).
        if let Some(archived) = body["archived"].as_bool()
            && let Some(s) = self.sessions.get_mut(sid)
            && s.meta.archived.is_some() != archived
        {
            s.meta.archived = archived.then(ids::now_ms);
            self.save_map_now();
            let ty = if archived { "session.archived" } else { "session.unarchived" };
            self.emit(ty, sid, true, json!({ "sessionID": sid }));
        }
        self.sessions.get(sid).map_or_else(|| Response::error(404, "Session not found"), |s| Response::ok(json!({ "data": s.info(&self.name, crate::config::known(&self.catalog)) })))
    }

    /// `POST …/view {idle}`: read up to `idle` (`crates/opencode-kit/src/session_ops.rs:44-47`).
    fn view(&mut self, sid: &str, body: &Value) -> Response {
        let Some(s) = self.sessions.get_mut(sid) else { return Response::error(404, "Session not found") };
        s.meta.viewed = Some(body["idle"].as_i64().unwrap_or_else(ids::now_ms));
        self.save_map();
        Response::Empty(204)
    }

    fn inbox_cancel(&mut self, sid: &str, item: &str) -> Response {
        let Some(s) = self.sessions.get_mut(sid) else { return Response::error(404, "Session not found") };
        let before = s.inbox.len();
        s.inbox.retain(|i| i["id"] != item);
        if s.inbox.len() == before {
            return Response::error(404, "Inbox item not found");
        }
        self.emit("session.inbox.cancelled", sid, true, json!({ "sessionID": sid, "inboxID": item }));
        Response::Empty(204)
    }

    fn inbox_delivery(&mut self, sid: &str, item: &str, body: &Value) -> Response {
        let Some(delivery) = body["delivery"].as_str().filter(|d| matches!(*d, "steer" | "queue")) else { return Response::error(400, "delivery must be steer or queue") };
        let Some(entry) = self.sessions.get_mut(sid).and_then(|s| s.inbox.iter_mut().find(|i| i["id"] == item)) else { return Response::error(404, "Inbox item not found") };
        entry["delivery"] = delivery.into();
        // Turning a queued prompt into a steer is the user asking for it now, as a new prompt is.
        if delivery == "steer"
            && let Some(s) = self.sessions.get_mut(sid)
        {
            crate::session::step_gate(&mut s.gate, crate::session::GateEvent::Admitted);
        }
        self.emit("session.inbox.delivery.changed", sid, true, json!({ "sessionID": sid, "inboxID": item, "delivery": delivery }));
        // A queued prompt turned into a steer can go now.
        self.pump(sid);
        Response::Empty(204)
    }

    fn revert_stage(&mut self, sid: &str, body: &Value) -> Response {
        let Some(message) = body["messageID"].as_str().map(str::to_owned) else { return Response::error(400, "messageID required") };
        let Some(s) = self.sessions.get_mut(sid) else { return Response::error(404, "Session not found") };
        s.revert = Revert::Staged { message: message.clone() };
        let revert = json!({ "messageID": message, "snapshot": "", "files": [] });
        self.emit("session.revert.staged", sid, true, json!({ "sessionID": sid, "revert": revert }));
        Response::ok(json!({ "data": revert }))
    }

    /// `DELETE …/revert`: the staged rewind is dropped and the messages show again.
    fn revert_clear(&mut self, sid: &str) -> Response {
        let Some(s) = self.sessions.get_mut(sid) else { return Response::error(404, "Session not found") };
        if matches!(std::mem::replace(&mut s.revert, Revert::None), Revert::Staged { .. }) {
            self.emit("session.revert.cleared", sid, true, json!({ "sessionID": sid }));
        }
        Response::Empty(204)
    }

    /// Commits a staged rewind by hiding the message and everything after it from the bridge's
    /// transcript (decision R4), and dropping prompts waiting behind it, as the app does
    /// (`apps/desktop/src/session/events/mod.rs:541-548`). The agent's own history does not go
    /// back: ACP has no rewind, so Devin still remembers the hidden prompt in later turns.
    fn revert_commit(&mut self, sid: &str) -> Response {
        self.ensure_transcript(sid);
        let Some(s) = self.sessions.get_mut(sid) else { return Response::error(404, "Session not found") };
        let Revert::Staged { message } = std::mem::replace(&mut s.revert, Revert::None) else { return Response::Empty(204) };
        let mut dropped = Vec::new();
        if let Some(messages) = s.messages_mut()
            && let Some(from) = messages.iter().find(|m| m["id"] == message.as_str()).map(key)
        {
            dropped = messages.iter().filter(|m| key(m) >= from).map(|m| m["id"].clone()).collect();
            messages.retain(|m| key(m) < from);
        }
        s.inbox.retain(|i| i["id"].as_str().is_some_and(|id| id < message.as_str()));
        if !dropped.is_empty()
            && s.transcript.owned()
            && let Err(error) = self.disk.append(sid, &[json!({ "drop": dropped })])
        {
            eprintln!("acp-bridge: writing {sid}: {error}");
        }
        self.emit("session.revert.committed", sid, false, json!({ "sessionID": sid, "to": message }));
        Response::Empty(204)
    }
}
