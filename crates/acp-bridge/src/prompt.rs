//! Prompts and runs: admission into the inbox, delivery to the agent, and the end of a turn
//! and of a run (`docs/acp-contract.md` §9.1, K1, K5, K6).
//!
//! Rule: write the store first, then broadcast. A `session.step.started` makes the app re-read
//! the page, which must already hold the open step with the text streamed so far.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::http::Response;
use crate::ids;
use crate::link::Link;
use crate::rpc::{Outcome, Purpose};
use crate::session::{self, GateEvent, Session, TranscriptEvent};
use crate::turn::{Finish, Live, TurnEvent};

/// How long a cancelled turn may take to answer `stopReason: cancelled` before it is ended.
const CANCEL_DEADLINE: Duration = Duration::from_secs(10);

impl Bridge {
    /// `POST /api/session/:id/prompt`: admitted at once (`{data: InboxItem}`, `data.id` the
    /// client's id), then sent when the session can take it.
    pub fn admit(&mut self, sid: &str, body: &Value) -> Response {
        // A retried prompt after a restart must find the message already sent.
        self.ensure_transcript(sid);
        let Some(s) = self.sessions.get(sid) else { return Response::error(404, "Session not found") };
        if s.meta.locked {
            return Response::error(409, &format!("This {0} session is open in another {0} process; close it there first", self.title));
        }
        let id = body["id"].as_str().filter(|i| !i.is_empty()).map_or_else(|| ids::ascending("msg"), str::to_owned);
        if let Some(item) = s.inbox.iter().find(|i| i["id"] == id.as_str()) {
            return Response::ok(json!({ "data": item }));
        }
        if s.messages().is_some_and(|m| m.iter().any(|m| m["id"] == id.as_str())) {
            // Already delivered: the same receipt, without sending it again.
            return Response::ok(json!({ "data": { "id": id, "sessionID": sid, "type": "user" } }));
        }
        // Steer and queue both wait for the turn to end: ACP has no way to add to a running turn
        // (decision R5). `delivery` is always present: items without it are dropped by the app
        // (`crates/opencode-kit/src/model/inbox.rs:62`).
        let delivery = match body["delivery"].as_str() {
            Some("queue") => "queue",
            _ => "steer",
        };
        let mut payload = json!({ "text": body["text"].as_str().unwrap_or("") });
        for key in ["metadata", "files"] {
            if !body[key].is_null() {
                payload[key] = body[key].clone();
            }
        }
        let item = json!({ "id": id, "sessionID": sid, "time": { "created": ids::now_ms() }, "type": "user", "payload": payload, "delivery": delivery });
        if let Some(s) = self.sessions.get_mut(sid) {
            s.inbox.push(item.clone());
            // The app re-admits a queue it rewrites with `resume: false`
            // (`crates/opencode-kit/src/client/rewrite.rs:264-287`): that doesn't release a halt.
            if body["resume"] != false {
                session::step_gate(&mut s.gate, GateEvent::Admitted);
            }
        }
        self.emit("session.inbox.enqueued", sid, true, json!({ "inboxID": id, "sessionID": sid, "item": { "type": "user", "payload": payload, "delivery": delivery } }));
        // A session whose last load failed tries again for a new prompt.
        if self.sessions.get(sid).is_some_and(|s| matches!(s.link, Link::Failed { .. })) {
            self.request_load(sid);
        }
        self.pump(sid);
        Response::ok(json!({ "data": item }))
    }

    /// Moves `sid` on: loads it if prompts wait on an unloaded session, sends the next prompt
    /// when it's idle and live, fails the waiting prompts when it can't be reached.
    pub fn pump(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else { return };
        if s.next_item().is_none() || !s.turn.idle() {
            return;
        }
        let reachable = self.agent.ready() || self.agent.pending();
        if reachable && s.never_prompted() && matches!(s.link, Link::Unloaded { .. } | Link::Failed { .. }) {
            self.link_event(sid, crate::link::LinkEvent::Renew);
            return;
        }
        match &s.link {
            Link::Creating(_) | Link::Loading { .. } => {}
            Link::Unloaded { .. } if reachable => self.request_load(sid),
            // The user's model, thinking level and mode reach the agent before the prompt does.
            Link::Active { .. } if self.agent.ready() => {
                if self.sync_config(sid) {
                    self.deliver(sid, true);
                }
            }
            Link::Active { .. } if reachable => {}
            Link::Failed { message, .. } => {
                let message = message.clone();
                self.fail_inbox(sid, &message);
            }
            Link::Unloaded { .. } | Link::Active { .. } => {
                let why = self.agent.why(&self.title);
                self.fail_inbox(sid, &why);
            }
        }
    }

    /// Starts the next prompt's turn: `[execution.started] → inbox.delivered → step.started`.
    /// `new_run`: no run is going (a run goes on while prompts wait). The store is written
    /// before each event. `own`: the turn goes to the agent, so the bridge's record becomes the
    /// session's (a turn that only fails doesn't take over an agent session's history). Returns
    /// the turn's request id and the prompt's ACP content.
    fn begin(&mut self, sid: &str, new_run: bool, own: bool) -> Option<(u64, Vec<Value>)> {
        self.ensure_transcript(sid);
        if own {
            self.transcript_event(sid, TranscriptEvent::Own);
        }
        let (agent, now, rpc) = (self.name.clone(), ids::now_ms(), self.rpc.reserve());
        let s = self.sessions.get_mut(sid)?;
        let item = s.inbox.remove(s.next_item()?);
        let id = item["id"].as_str().unwrap_or("").to_owned();
        let payload = &item["payload"];
        // A prompt that waited keeps its id but takes its delivery time, so it sorts after the
        // work it waited behind (`crates/opencode-kit/src/model/parse.rs:188-200`).
        let mut user = json!({ "id": id, "time": { "created": now }, "type": "user", "text": payload["text"] });
        for key in ["metadata", "files"] {
            if !payload[key].is_null() {
                user[key] = payload[key].clone();
            }
        }
        let assistant = ids::ascending("msg");
        // The mode and model the agent runs this turn with (`config`).
        let (agent, model) = s.config.shown(&agent, crate::config::known(&self.catalog));
        // The reply starts after the prompt, as the server's does, so the two never tie on time.
        let reply = json!({ "id": assistant, "type": "assistant", "agent": agent, "model": model, "time": { "created": now + 1 }, "content": [] });
        if let Some(messages) = s.messages_mut() {
            messages.push(user.clone());
            messages.push(reply);
        }
        if new_run {
            s.meta.busy = Some(now);
        }
        s.meta.updated = now;
        crate::turn::step(&mut s.turn, TurnEvent::Started { assistant: assistant.clone(), rpc });
        let content = content(payload);
        self.persist(sid, &[user]);
        if new_run {
            self.emit("session.execution.started", sid, false, json!({ "sessionID": sid }));
        }
        self.emit("session.inbox.delivered", sid, true, json!({ "sessionID": sid, "inboxID": id }));
        self.emit("session.step.started", sid, true, json!({ "sessionID": sid, "agent": agent, "model": model, "assistantMessageID": assistant, "started": now + 1 }));
        Some((rpc, content))
    }

    /// Sends the next prompt to the agent.
    fn deliver(&mut self, sid: &str, new_run: bool) {
        let Some((rpc, prompt)) = self.begin(sid, new_run, true) else { return };
        let acp = self.sessions.get(sid).and_then(Session::acp).unwrap_or_default();
        self.request_as(rpc, "session/prompt", json!({ "sessionId": acp, "prompt": prompt }), Purpose::Prompt { sid: sid.to_owned() }, None);
    }

    /// Prompts that can't reach the agent: each runs and fails at once, so the app shows why.
    fn fail_inbox(&mut self, sid: &str, message: &str) {
        while self.sessions.get(sid).is_some_and(|s| s.next_item().is_some() && s.turn.idle()) {
            let Some((rpc, _)) = self.begin(sid, true, false) else { return };
            self.turn_event(sid, TurnEvent::Ended { rpc, finish: Finish::Failed(message.to_owned()) });
        }
    }

    /// The agent answered `session/prompt` request `rpc` (or can't).
    pub fn on_prompt_done(&mut self, sid: &str, rpc: u64, outcome: Outcome) {
        let finish = match &outcome {
            Outcome::Answered(Ok(v)) => match v["stopReason"].as_str() {
                Some("end_turn") => Finish::Succeeded,
                Some("cancelled") => Finish::Interrupted,
                Some(other) => Finish::Failed(format!("{} stopped: {other}", self.title)),
                None => Finish::Failed(format!("{} answered without a stopReason", self.title)),
            },
            Outcome::Answered(Err(e)) => Finish::Failed(self.agent_error(e)),
            Outcome::AgentGone => Finish::Failed(self.agent.why(&self.title)),
            Outcome::TimedOut => Finish::Failed(format!("{} timed out", self.title)),
        };
        if matches!(&outcome, Outcome::Answered(Err(e)) if e.auth_required()) {
            self.auth_needed();
        }
        if let Outcome::Answered(Ok(v)) = &outcome
            && let Some(assistant) = self.sessions.get(sid).and_then(|s| s.turn.live().filter(|l| l.rpc == rpc).map(|l| l.assistant.clone()))
            && let Some(m) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(&assistant))
        {
            m["tokens"] = tokens(&v["usage"]);
        }
        self.turn_event(sid, TurnEvent::Ended { rpc, finish });
    }

    /// The end of a turn: its step's end, then the next waiting prompt in the same run, or the
    /// run's end (`idle` message and `session.execution.*` with one shared id suffix).
    pub fn finish(&mut self, sid: &str, mut live: Live, finish: Finish) {
        // What the turn leaves open closes with it, in OpenCode's order (`tool.failed →
        // permission.replied → step.failed`): calls still open complete when the turn ended on
        // its own and fail as interrupted otherwise; waiting permission requests are cancelled.
        let close = if finish == Finish::Succeeded { crate::tools::ToolEvent::Complete } else { crate::tools::ToolEvent::Cancel };
        for tool in &mut live.tools {
            let effects = crate::tools::step(&mut tool.state, close);
            self.tool_effects(sid, &live.assistant, tool, effects);
        }
        for ask in &mut live.asks {
            let effect = crate::permission::step(ask, crate::permission::AskEvent::Cancel);
            let id = ask.id.clone();
            self.ask_effect(sid, &id, effect);
        }
        let (now, assistant) = (ids::now_ms(), live.assistant.as_str());
        let mut settled = None;
        if let Some(m) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(assistant)) {
            m["time"]["streamed"] = now.into();
            m["time"]["completed"] = now.into();
            if m["tokens"].is_null() {
                m["tokens"] = tokens(&Value::Null);
            }
            match &finish {
                Finish::Succeeded => {
                    (m["finish"], m["rawFinish"], m["cost"]) = ("stop".into(), "end_turn".into(), 0.into());
                }
                Finish::Interrupted => {
                    m["finish"] = "error".into();
                    m["error"] = json!({ "type": "aborted", "message": "Step interrupted" });
                }
                Finish::Failed(message) => {
                    m["finish"] = "error".into();
                    m["error"] = json!({ "type": "error", "message": message });
                }
            }
            settled = Some(m.clone());
        }
        // A rewind may have taken the message away meanwhile: nothing of it is written back.
        let tokens = settled.as_ref().map_or_else(|| tokens(&Value::Null), |m| m["tokens"].clone());
        let error = settled.as_ref().map_or(Value::Null, |m| m["error"].clone());
        if let Some(m) = settled {
            self.persist(sid, &[m]);
        }
        self.emit("session.step.streamed", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant }));
        match &finish {
            Finish::Succeeded => self.emit("session.step.ended", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "finish": "stop", "rawFinish": "end_turn", "tokens": tokens, "cost": 0 })),
            _ => self.emit("session.step.failed", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "error": error, "tokens": tokens, "cost": 0 })),
        }
        self.emit("session.usage.updated", sid, false, json!({ "sessionID": sid, "cost": 0, "tokens": tokens }));
        if let Some(s) = self.sessions.get_mut(sid) {
            // A stop set the gate when it was asked (`interrupt`).
            match finish {
                Finish::Succeeded => session::step_gate(&mut s.gate, GateEvent::RunSucceeded),
                Finish::Failed(_) => session::step_gate(&mut s.gate, GateEvent::RunFailed),
                Finish::Interrupted => {}
            }
        }
        let more = self.sessions.get(sid).is_some_and(|s| s.next_item().is_some() && matches!(s.link, Link::Active { .. }));
        if finish == Finish::Succeeded && more && self.agent.ready() {
            self.deliver(sid, false);
            return;
        }
        let (idle_id, event_id) = ids::pair();
        let outcome = match &finish {
            Finish::Succeeded => "succeeded",
            Finish::Interrupted => "interrupted",
            Finish::Failed(_) => "failed",
        };
        let idle = json!({ "id": idle_id, "time": { "created": now }, "type": "idle", "outcome": outcome });
        if let Some(s) = self.sessions.get_mut(sid) {
            if let Some(messages) = s.messages_mut() {
                messages.push(idle.clone());
            }
            s.meta.idle = Some(now);
            s.meta.updated = now;
            s.meta.outcome = Some(outcome.to_owned());
        }
        self.persist(sid, &[idle]);
        self.save_map();
        match finish {
            Finish::Succeeded => self.emit_as(event_id, "session.execution.succeeded", sid, false, json!({ "sessionID": sid })),
            Finish::Interrupted => self.emit_as(event_id, "session.execution.interrupted", sid, false, json!({ "sessionID": sid, "reason": "user" })),
            Finish::Failed(message) => self.emit_as(event_id, "session.execution.failed", sid, false, json!({ "sessionID": sid, "error": { "message": message } })),
        }
        // Steers still waiting after a stop or a failure start a run of their own; queued
        // prompts stay parked after a stop (contract §12).
        self.pump(sid);
    }

    /// `POST …/interrupt[?resume=true]`: `{interrupted}` says whether anything was stopped. A
    /// turn is cancelled; steers waiting on a create or load are withdrawn. `resume` decides
    /// whether waiting steers go on afterwards ([`session::Gate`]).
    pub fn interrupt(&mut self, sid: &str, resume: bool) -> Response {
        let Some(s) = self.sessions.get_mut(sid) else { return Response::error(404, "Session not found") };
        if !s.turn.idle() {
            // A second interrupt while the first is being cancelled (Stop, then Rewind's plain
            // interrupt, `crates/opencode-kit/src/session_ops.rs:81-85`) still says what happens to
            // the waiting steers.
            session::step_gate(&mut s.gate, GateEvent::Stopped { resume });
            if s.turn.stoppable() {
                self.turn_event(sid, TurnEvent::Cancel { deadline: Instant::now() + CANCEL_DEADLINE });
            }
            return Response::ok(json!({ "interrupted": true }));
        }
        if s.turn.idle() && matches!(s.link, Link::Creating(_) | Link::Loading { .. }) {
            let withdrawn: Vec<String> = s.inbox.iter().filter(|i| i["delivery"] != "queue").filter_map(|i| i["id"].as_str().map(str::to_owned)).collect();
            s.inbox.retain(|i| i["delivery"] == "queue");
            session::step_gate(&mut s.gate, GateEvent::Stopped { resume });
            for id in &withdrawn {
                self.emit("session.inbox.cancelled", sid, true, json!({ "sessionID": sid, "inboxID": id }));
            }
            return Response::ok(json!({ "interrupted": !withdrawn.is_empty() }));
        }
        Response::ok(json!({ "interrupted": false }))
    }
}

/// OpenCode's step tokens from ACP's prompt `usage`. Assumption (unconfirmed): Devin's
/// `inputTokens` includes `cachedReadTokens` (its `totalTokens` is input + output, and the cached
/// count never exceeded the input in the recordings), while OpenCode's `input` excludes cache reads.
fn tokens(usage: &Value) -> Value {
    let read = usage["cachedReadTokens"].as_i64().unwrap_or(0);
    json!({
        "input": (usage["inputTokens"].as_i64().unwrap_or(0) - read).max(0),
        "output": usage["outputTokens"].as_i64().unwrap_or(0),
        "reasoning": 0,
        "cache": { "read": read, "write": 0 },
    })
}

/// A prompt's ACP content: its text, then each attached file. A `data:` image goes as an image,
/// other `data:` files as embedded resources, `file://` paths as resource links (the agent reads
/// them itself); Devin's `promptCapabilities` take images and embedded context.
fn content(payload: &Value) -> Vec<Value> {
    let mut out = vec![json!({ "type": "text", "text": payload["text"].as_str().unwrap_or("") })];
    for file in payload["files"].as_array().into_iter().flatten() {
        let (uri, name) = (file["uri"].as_str().unwrap_or(""), file["name"].as_str().unwrap_or("attachment"));
        if let Some((head, data)) = uri.strip_prefix("data:").and_then(|u| u.split_once(',')) {
            let mime = file["mime"].as_str().unwrap_or_else(|| head.split(';').next().unwrap_or("application/octet-stream"));
            let resource_uri = format!("attachment:///{name}");
            match (mime.starts_with("image/"), head.ends_with(";base64")) {
                (true, true) => out.push(json!({ "type": "image", "mimeType": mime, "data": data })),
                (false, true) => out.push(json!({ "type": "resource", "resource": { "uri": resource_uri, "mimeType": mime, "blob": data } })),
                (_, false) => out.push(json!({ "type": "resource", "resource": { "uri": resource_uri, "mimeType": mime, "text": data } })),
            }
        } else if uri.starts_with("file://") {
            out.push(json!({ "type": "resource_link", "uri": uri, "name": name }));
        }
    }
    out
}
