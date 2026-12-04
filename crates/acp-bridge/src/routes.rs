//! The HTTP routes (`docs/acp-contract.md` §3.2). Each answers at once or defers its reply to
//! the loop ([`crate::bridge::Wait`]).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::bridge::{Bridge, ListState, Wait};
use crate::http::{Reply, Request, Response};
use crate::ids;
use crate::rpc::Purpose;
use crate::session::{Link, Meta, Revert, Session, Transcript};

/// How long an operation waits for the agent (`initialize` ±2.1 s; create and prompt caps 15 s).
const AGENT_WAIT: Duration = Duration::from_secs(15);
/// How long an explicit open waits for its session to load before 503.
const LOAD_WAIT: Duration = Duration::from_secs(25);

impl Bridge {
    pub fn route(&mut self, req: Request, reply: Reply) {
        let segs: Vec<String> = req.segments.clone();
        let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
        let dir = req.directory().map(str::to_owned);
        let dir = dir.as_deref();
        let empty_located = |b: &Bridge, data: Value| Response::ok(json!({ "location": { "directory": dir.unwrap_or(&b.cwd) }, "data": data }));
        let response = match (req.method.as_str(), segs.as_slice()) {
            ("GET", ["api", "info"]) => Response::ok(self.info()),
            ("GET", ["api", "event"]) => Response::Sse(self.hub.subscribe(Instant::now())),
            ("GET", ["api", "project"]) => Response::ok(self.project_list()),
            ("GET", ["api", "location"]) => Response::ok(self.location(dir)),
            ("GET", ["api", "agent"]) => Response::ok(self.agents(dir)),
            ("GET", ["api", "model"]) => Response::ok(self.models(dir)),
            ("GET", ["api", "provider"]) => Response::ok(self.providers(dir)),
            // Never the user's OpenCode config: it can hold credentials (Fase 0 report).
            ("GET", ["api", "config"]) => Response::ok(json!([])),
            ("GET", ["api", "session"]) => return self.list_sessions(&req, reply),
            ("POST", ["api", "session"]) => return self.create(&req, reply),
            ("GET", ["api", "session", "active"]) => {
                let running: serde_json::Map<String, Value> = self.sessions.values().filter(|s| s.running()).map(|s| (s.id.clone(), json!({ "type": "running" }))).collect();
                Response::ok(json!({ "data": running }))
            }
            ("GET", ["api", "session", sid]) => match self.sessions.get(*sid) {
                Some(s) => Response::ok(json!({ "data": s.info(&self.name) })),
                None => Response::error(404, "Session not found"),
            },
            ("PATCH", ["api", "session", sid]) => self.patch(sid, &req.json()),
            ("DELETE", ["api", "session", sid]) => self.delete(sid),
            ("GET", ["api", "session", sid, "message"]) => return self.messages(sid, &req, reply),
            ("GET", ["api", "session", sid, "message", mid]) => {
                self.ensure_transcript(sid);
                match self.sessions.get(*sid).and_then(|s| s.messages()).and_then(|m| m.iter().find(|m| m["id"] == *mid)) {
                    Some(m) => Response::ok(json!({ "data": m })),
                    None => Response::error(404, "Message not found"),
                }
            }
            ("POST", ["api", "session", sid, "prompt"]) => self.admit(sid, &req.json()),
            ("POST", ["api", "session", sid, "interrupt"]) => self.interrupt(sid),
            // One agent and one model: switching is a no-op that must still succeed
            // (`crates/opencode-kit/src/client.rs:428-454`).
            ("POST", ["api", "session", sid, "agent" | "model" | "background"]) => self.known(sid, Response::Empty(204)),
            ("POST", ["api", "session", sid, "view"]) => self.view(sid, &req.json()),
            ("GET", ["api", "session", sid, "permission" | "form"]) => self.known(sid, Response::ok(json!({ "data": [] }))),
            ("POST", ["api", "session", _, "permission", _, "reply"]) => Response::error(404, "Permission request not found"),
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
            ("GET", ["api", "form" | "command" | "shell" | "mcp"]) => empty_located(self, json!([])),
            ("GET", ["api", "fs", "find"]) => empty_located(self, json!([])),
            ("GET", ["api", "vcs"]) => empty_located(self, json!({ "branch": {} })),
            ("GET", ["api", "experimental", "usage", "limits"]) => empty_located(self, Value::Null),
            ("GET", ["api", "worktree"]) => Response::ok(json!([])),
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

    /// `GET /api/session`: waits for the agent's first list (15 s), then answers from the map.
    fn list_sessions(&mut self, req: &Request, reply: Reply) {
        // Agent sessions have no children; a cursor past the single page is empty.
        if req.q("parentID").is_some_and(|p| p != "null") || req.q("cursor").is_some() {
            reply.send(Response::ok(json!({ "data": [], "cursor": {} }))).ok();
            return;
        }
        self.start_list();
        let first_read = matches!(self.list, ListState::NotFetched | ListState::Fetching { .. });
        if first_read && (self.agent.pending() || self.agent.ready()) {
            self.defer(Wait::List, reply, AGENT_WAIT);
        } else {
            reply.send(self.session_list()).ok();
        }
    }

    /// `POST /api/session {id, location, agent, model}`: answered once `session/new` is.
    fn create(&mut self, req: &Request, reply: Reply) {
        let body = req.json();
        let sid = body["id"].as_str().filter(|i| i.starts_with("ses_")).map_or_else(ids::session, str::to_owned);
        if let Some(s) = self.sessions.get(&sid) {
            reply.send(Response::ok(json!({ "data": s.info(&self.name) }))).ok();
            return;
        }
        let directory = body["location"]["directory"].as_str().filter(|d| !d.is_empty()).map_or_else(|| self.cwd.clone(), str::to_owned);
        let now = ids::now_ms();
        let meta = Meta { directory: directory.clone(), created: now, updated: now, owned: true, ..Meta::default() };
        let link = if self.agent.pending() || self.agent.ready() { Link::Creating { rpc: None } } else { Link::Failed { message: self.agent.why() } };
        let mut session = Session::new(sid.clone(), None, meta, link);
        session.transcript = Transcript::Known(Vec::new());
        self.sessions.insert(sid.clone(), session);
        if self.add_project(&directory) {
            self.save_map();
        }
        if self.agent.ready() {
            self.send_new_session(&sid);
        }
        let project = ids::project_id(&crate::session::canonical(&directory));
        let model = json!({ "id": self.name, "providerID": self.name });
        self.emit("session.created", &sid, true, json!({ "sessionID": sid, "projectID": project, "location": { "directory": directory }, "agent": self.name, "model": model }));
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
        let Some(s) = self.sessions.get_mut(sid) else {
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
            reply.send(Response::error(503, &self.agent.why())).ok();
            return;
        }
        // An explicit open retries a load that failed before.
        if matches!(s.link, Link::Failed { .. }) {
            s.link = Link::Unloaded;
        }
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
        self.sessions.get(sid).map_or_else(|| Response::error(404, "Session not found"), |s| Response::ok(json!({ "data": s.info(&self.name) })))
    }

    /// Deletes the session from the app: the bridge forgets it (and its transcript) and closes it
    /// in the agent; the agent's own history stays (Devin keeps its sessions until `devin rm`).
    fn delete(&mut self, sid: &str) -> Response {
        let Some(s) = self.sessions.remove(sid) else { return Response::error(404, "Session not found") };
        if let Some(acp) = &s.acp {
            self.by_acp.remove(acp);
            self.deleted.insert(acp.clone());
            if matches!(s.link, Link::Active) {
                self.request("session/close", json!({ "sessionId": acp }), Purpose::Close, Some(Duration::from_secs(10)));
            }
        }
        self.disk.remove_transcript(sid);
        self.save_map();
        self.emit_as(ids::ascending("evt"), "session.deleted", sid, false, json!({ "sessionID": sid }));
        Response::Empty(204)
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
        self.emit("session.inbox.delivery.changed", sid, true, json!({ "sessionID": sid, "inboxID": item, "delivery": delivery }));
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

    /// Commits a staged rewind by hiding the message and everything after it from the bridge's
    /// transcript (decision R4). The agent's own history does not go back: ACP has no rewind,
    /// so Devin still remembers the hidden prompt in later turns.
    fn revert_commit(&mut self, sid: &str) -> Response {
        self.ensure_transcript(sid);
        let Some(s) = self.sessions.get_mut(sid) else { return Response::error(404, "Session not found") };
        let Revert::Staged { message } = std::mem::replace(&mut s.revert, Revert::None) else { return Response::Empty(204) };
        let key = |m: &Value| (m["time"]["created"].as_i64().unwrap_or(0), m["id"].as_str().unwrap_or("").to_owned());
        let mut dropped = Vec::new();
        if let Some(messages) = s.messages_mut() {
            let from = messages.iter().find(|m| m["id"] == message.as_str()).map(key);
            if let Some(from) = from {
                dropped = messages.iter().filter(|m| key(m) >= from).map(|m| m["id"].clone()).collect();
                messages.retain(|m| key(m) < from);
            }
        }
        if !dropped.is_empty() && s.meta.owned
            && let Err(error) = self.disk.append(sid, &[json!({ "drop": dropped })])
        {
            eprintln!("acp-bridge: writing {sid}: {error}");
        }
        self.emit("session.revert.committed", sid, false, json!({ "sessionID": sid, "to": message }));
        Response::Empty(204)
    }
}
