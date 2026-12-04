//! Permission requests (state machine 7): the agent's `session/request_permission` shown in the
//! app's permission dock as `permission.asked`, answered from `POST …/permission/:id/reply`
//! (`docs/acp-contract.md` §9.5).
//!
//! ```text
//! Asked --reply--> Replied      (the chosen option goes to the agent; `permission.replied`)
//! Asked --turn ends--> Cancelled (`cancelled` goes to the agent; `permission.replied`)
//! ```
//!
//! Every request ends in `permission.replied`, so the dock always closes
//! (`apps/desktop/src/session/events/mod.rs:515-523`). Options are picked by kind: Devin's
//! request carries only the tool call's id, so what is asked about comes from the tool call
//! the turn already holds (contract K10).

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::http::Response;
use crate::ids;
use crate::rpc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskState {
    Asked,
    Replied,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Once,
    Always,
    Reject,
}

impl Decision {
    pub fn parse(s: &str) -> Option<Decision> {
        match s {
            "once" => Some(Decision::Once),
            "always" => Some(Decision::Always),
            "reject" => Some(Decision::Reject),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Decision::Once => "once",
            Decision::Always => "always",
            Decision::Reject => "reject",
        }
    }
}

pub enum AskEvent {
    Reply(Decision),
    Cancel,
}

#[derive(Debug, PartialEq)]
pub enum AskEffect {
    None,
    /// Answer the agent's request with `outcome` and tell the app (`reply`).
    Answer { outcome: Value, reply: &'static str },
}

/// One permission request.
#[derive(Debug)]
pub struct Ask {
    /// `per_…`: the app's id for it.
    pub id: String,
    /// The agent's JSON-RPC request id, answered once.
    pub request: Value,
    pub options: Vec<Value>,
    /// What `permission.asked` said, for `GET …/permission`.
    pub shown: Value,
    pub state: AskState,
}

pub fn step(ask: &mut Ask, event: AskEvent) -> AskEffect {
    match (ask.state, event) {
        (AskState::Asked, AskEvent::Reply(decision)) => {
            ask.state = AskState::Replied;
            let outcome = match pick(&ask.options, decision) {
                Some(option) => json!({ "outcome": "selected", "optionId": option }),
                None => json!({ "outcome": "cancelled" }),
            };
            AskEffect::Answer { outcome, reply: decision.word() }
        }
        (AskState::Asked, AskEvent::Cancel) => {
            ask.state = AskState::Cancelled;
            AskEffect::Answer { outcome: json!({ "outcome": "cancelled" }), reply: "reject" }
        }
        _ => AskEffect::None,
    }
}

/// The option for `decision`: `once` → `allow_once`; `always` → the first `allow_always`
/// (Devin's is "this session", `allow_session`), else `allow_once`; `reject` → `reject_once`.
/// Never `reject_always`, which saves a rule the user didn't choose (R11). `None` → `cancelled`.
fn pick(options: &[Value], decision: Decision) -> Option<String> {
    let of = |kind: &str| options.iter().find(|o| o["kind"] == kind).and_then(|o| o["optionId"].as_str()).map(str::to_owned);
    match decision {
        Decision::Once => of("allow_once"),
        Decision::Always => of("allow_always").or_else(|| of("allow_once")),
        Decision::Reject => of("reject_once"),
    }
}

impl Bridge {
    /// `session/request_permission`: shown in the dock; `None` because the answer comes later.
    /// A request for no running turn (or an unknown session) is cancelled at once.
    pub fn on_permission(&mut self, request: &Value, params: &Value) -> Option<Value> {
        let cancelled = || Some(rpc::result(request, json!({ "outcome": { "outcome": "cancelled" } })));
        let Some(sid) = params["sessionId"].as_str().and_then(|a| self.by_acp.get(a)).cloned() else { return cancelled() };
        let acp_call = params["toolCall"]["toolCallId"].as_str().unwrap_or("").to_owned();
        let dirs = self.dirs(&sid);
        let id = ids::ascending("per");
        let Some(s) = self.sessions.get_mut(&sid) else { return cancelled() };
        let Some(live) = s.turn.live_mut() else { return cancelled() };
        let options = params["options"].as_array().cloned().unwrap_or_default();
        let tool = live.tools.iter().find(|t| t.acp == acp_call);
        let (action, input, call) = match tool.map(|t| (t.describe(&dirs), t.call.clone())) {
            Some((parts, call)) => {
                let (name, input) = parts.into_iter().next().unwrap_or_else(|| ("other".into(), json!({})));
                (name, input, Some(call))
            }
            None => ("other".to_owned(), json!({}), None),
        };
        let editable = params["toolCall"]["_meta"]["cognition.ai/editableCommand"].as_str();
        let resource = input["command"].as_str().or(editable).or_else(|| input["path"].as_str()).unwrap_or("").to_owned();
        let assistant = live.assistant.clone();
        let can_save = options.iter().any(|o| o["kind"] == "allow_always");
        // As OpenCode asks (`docs/acp-contract.md` §4.4): the action and what it touches, no
        // message or input (the dock would show the command twice).
        let mut data = json!({ "id": id, "sessionID": sid, "action": action, "resources": [resource] });
        if can_save {
            data["save"] = json!(["*"]);
        }
        if let Some(call) = call {
            data["source"] = json!({ "type": "tool", "messageID": assistant, "id": call });
        }
        live.asks.push(Ask { id: id.clone(), request: request.clone(), options, shown: data.clone(), state: AskState::Asked });
        self.emit("permission.asked", &sid, true, data);
        None
    }

    /// `GET …/permission`: the requests still waiting (authoritative after a reconnect).
    pub fn permissions(&self, sid: &str) -> Response {
        let Some(s) = self.sessions.get(sid) else { return Response::error(404, "Session not found") };
        let asked: Vec<Value> = s.turn.live().into_iter().flat_map(|l| l.asks.iter()).filter(|a| a.state == AskState::Asked).map(|a| a.shown.clone()).collect();
        Response::ok(json!({ "data": asked }))
    }

    /// `POST …/permission/:id/reply {decision}` → 204.
    pub fn reply_permission(&mut self, sid: &str, per: &str, body: &Value) -> Response {
        let Some(decision) = body["decision"].as_str().and_then(Decision::parse) else { return Response::error(400, "decision must be once, always or reject") };
        let effect = self.sessions.get_mut(sid).and_then(|s| s.turn.live_mut()).and_then(|l| l.asks.iter_mut().find(|a| a.id == per)).map(|a| (a.request.clone(), step(a, AskEvent::Reply(decision))));
        match effect {
            Some((request, effect)) => {
                self.ask_effect(sid, per, &request, effect);
                Response::Empty(204)
            }
            None => Response::error(404, "Permission request not found"),
        }
    }

    /// Runs an ask's effect: the agent's answer, then `permission.replied`.
    pub fn ask_effect(&mut self, sid: &str, per: &str, request: &Value, effect: AskEffect) {
        if let AskEffect::Answer { outcome, reply } = effect {
            self.send_line(&rpc::result(request, json!({ "outcome": outcome })));
            self.emit("permission.replied", sid, true, json!({ "sessionID": sid, "requestID": per, "reply": reply }));
        }
    }

    /// The session's folder, both as given and canonical: tool paths are shown relative to it.
    pub fn dirs(&mut self, sid: &str) -> Vec<String> {
        let Some(dir) = self.sessions.get(sid).map(|s| s.meta.directory.clone()) else { return Vec::new() };
        let canonical = self.canonical(&dir);
        vec![dir, canonical]
    }
}
