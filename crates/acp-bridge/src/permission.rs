//! Permission requests (state machine 7): the agent's `session/request_permission` shown in the
//! app's permission dock as `permission.asked`, answered from `POST …/permission/:id/reply`
//! (`docs/acp-contract.md` §9.5).
//!
//! ```text
//! Asked{request, options} --reply--> Replied     (the chosen option goes to the agent)
//! Asked{request, options} --cancel--> Cancelled  (`cancelled` goes to the agent)
//! ```
//!
//! Every request ends in `permission.replied`, so the dock always closes
//! (`apps/desktop/src/session/events/mod.rs:515-523`). A Stop cancels every waiting request at
//! once, and a request that arrives while the turn is being cancelled is cancelled straight away.
//! Devin's request carries only the tool call's id, so what is asked about comes from the tool
//! call the turn already holds (contract K10). omp asks before it sends the call, and its request
//! carries the call (title, kind, input, locations): the call is made from it, as a `tool_call`
//! would, so the dock and the timeline name what is asked about ("§ omp" in the contract).
//!
//! `Replied` keeps the decision: a call the user refused fails as a rejection even when the agent
//! doesn't mark it so (omp).

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::http::Response;
use crate::ids;
use crate::rpc;
use crate::tools::{self, ToolEvent};
use crate::turn::{Turn, TurnEvent};

/// "Allow always" picks only these options, in this order: Devin's "this session" and "this
/// folder" (omp's `allow_always` holds for the thread only). Never one that reaches past the
/// folder (`allow_always_global`) or turns permissions off (`switch_bypass`), whatever its kind says.
const ALWAYS: [&str; 2] = ["allow_session", "allow_always"];

#[derive(Debug)]
pub enum AskState {
    /// Waiting: the agent's JSON-RPC request id (answered once) and its options.
    Asked { request: Value, options: Vec<Value> },
    Replied { decision: Decision },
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
    /// Answer the agent's `request` with `outcome` and tell the app (`reply`).
    Answer { request: Value, outcome: Value, reply: &'static str },
}

/// One permission request.
#[derive(Debug)]
pub struct Ask {
    /// `per_…`: the app's id for it.
    pub id: String,
    /// The agent's tool call it is about (`toolCallId`; empty when it named none).
    pub tool: String,
    /// What `permission.asked` said, for `GET …/permission`.
    pub shown: Value,
    pub state: AskState,
    /// When it was asked (ms): `GET …/permission` says it, so a delegate can tell how long it waits.
    pub at: i64,
}

pub fn step(ask: &mut Ask, event: AskEvent) -> AskEffect {
    let state = std::mem::replace(&mut ask.state, AskState::Cancelled);
    let (next, effect) = match (state, event) {
        (AskState::Asked { request, options }, AskEvent::Reply(decision)) => {
            let outcome = match pick(&options, decision) {
                Some(option) => json!({ "outcome": "selected", "optionId": option }),
                None => json!({ "outcome": "cancelled" }),
            };
            // "Always" with no safe option to save it goes as "once", and the app hears so.
            let reply = if matches!(decision, Decision::Always) && always(&options).is_none() { Decision::Once.word() } else { decision.word() };
            (AskState::Replied { decision }, AskEffect::Answer { request, outcome, reply })
        }
        (AskState::Asked { request, .. }, AskEvent::Cancel) => (AskState::Cancelled, AskEffect::Answer { request, outcome: json!({ "outcome": "cancelled" }), reply: "reject" }),
        (state, _) => (state, AskEffect::None),
    };
    ask.state = next;
    effect
}

/// Whether the user refused agent call `acp_call` in the dock.
pub fn refused(asks: &[Ask], acp_call: &str) -> bool {
    !acp_call.is_empty() && asks.iter().any(|a| a.tool == acp_call && matches!(a.state, AskState::Replied { decision: Decision::Reject }))
}

/// The option for "always": the first of [`ALWAYS`] the request offers.
fn always(options: &[Value]) -> Option<String> {
    ALWAYS.iter().find_map(|want| options.iter().find(|o| o["optionId"] == *want).and_then(|o| o["optionId"].as_str()).map(str::to_owned))
}

/// The option for `decision`: `once` → kind `allow_once`; `always` → [`always`], else as
/// `once`; `reject` → kind `reject_once`. Never `reject_always`, which saves a rule the user
/// didn't choose (R11). `None` → `cancelled`.
fn pick(options: &[Value], decision: Decision) -> Option<String> {
    // The option named exactly for it first (Devin's `allow_once` / `reject_once`), else one of
    // its kind, never one that reaches past the folder or turns permissions off.
    let safe = |o: &&Value| o["optionId"].as_str().is_some_and(|id| !id.contains("global") && !id.contains("bypass"));
    let of = |kind: &str| {
        options.iter().find(|o| o["optionId"] == kind).or_else(|| options.iter().filter(safe).find(|o| o["kind"] == kind)).and_then(|o| o["optionId"].as_str()).map(str::to_owned)
    };
    match decision {
        Decision::Once => of("allow_once"),
        Decision::Always => always(options).or_else(|| of("allow_once")),
        Decision::Reject => of("reject_once"),
    }
}

impl Bridge {
    /// `session/request_permission`: shown in the dock; `None` because the answer comes later.
    /// A request with no running turn (or one being cancelled) is cancelled at once.
    pub fn on_permission(&mut self, request: &Value, params: &Value) -> Option<Value> {
        let cancelled = || Some(rpc::result(request, json!({ "outcome": { "outcome": "cancelled" } })));
        let Some(sid) = params["sessionId"].as_str().and_then(|a| self.by_acp.get(a)).cloned() else { return cancelled() };
        // A list of choices dressed as a permission (several options, every one `allow_once`: a pi
        // extension's `select` through pi-acp) isn't one: the dock's Allow would pick the first
        // choice for the user. Cancelled (decision D8; the extension hears "cancelled").
        let options = params["options"].as_array();
        if options.is_some_and(|o| o.len() >= 2 && o.iter().all(|x| x["kind"] == "allow_once")) {
            return cancelled();
        }
        let acp_call = params["toolCall"]["toolCallId"].as_str().unwrap_or("").to_owned();
        // A call the turn hasn't seen yet (omp asks first) is made from the request, when the
        // request describes it (Devin's carries only the id: no call is made from that).
        let described = ["title", "kind", "rawInput"].iter().any(|k| !params["toolCall"][*k].is_null());
        let unseen = described
            && self.sessions.get(&sid).is_some_and(|s| {
                !matches!(s.turn, Turn::Cancelling { .. }) && s.turn.live().is_some_and(|l| !acp_call.is_empty() && !l.tools.iter().any(|t| t.acp == acp_call))
            });
        if unseen {
            let mut call = params["toolCall"].clone();
            // A file operation inside an edit (omp's move or delete) says no kind; its locations
            // name the files it touches.
            if call["kind"].is_null() && call["locations"].as_array().is_some_and(|l| !l.is_empty()) {
                call["kind"] = "edit".into();
            }
            // Not a dialog of the agent's own (kind `other`: a pi extension's `confirm`), which no
            // `tool_call_update` ever closes: the dock shows it without a row in the timeline.
            if call["kind"] != "other" {
                self.turn_event(&sid, TurnEvent::Output);
                self.tool_update(&sid, &acp_call, &call, true);
            }
        }
        let dirs = self.dirs(&sid);
        let id = ids::ascending("per");
        let Some(s) = self.sessions.get_mut(&sid) else { return cancelled() };
        if matches!(s.turn, Turn::Cancelling { .. }) {
            return cancelled();
        }
        let Some(live) = s.turn.live_mut() else { return cancelled() };
        let options = params["options"].as_array().cloned().unwrap_or_default();
        let tool = live.tools.iter().find(|t| t.acp == acp_call);
        let parts = tool.map(|t| t.describe(&dirs)).unwrap_or_default();
        let action = parts.first().map_or_else(|| "other".to_owned(), |(name, _)| name.clone());
        // What it touches, from every part: paths, URLs, patterns, commands.
        let mut resources: Vec<String> = parts.iter().filter_map(|(_, input)| ["command", "url", "pattern", "path"].iter().find_map(|k| input[*k].as_str().filter(|r| !r.is_empty())).map(str::to_owned)).collect();
        if resources.is_empty()
            && let Some(command) = params["toolCall"]["_meta"]["cognition.ai/editableCommand"].as_str().filter(|c| !c.is_empty())
        {
            resources.push(command.to_owned());
        }
        let mut data = json!({ "id": id, "sessionID": sid, "action": action, "resources": resources });
        // As OpenCode asks for a shell or a file (`docs/acp-contract.md` §4.4): no message or
        // input. Anything else shows the agent's input (`crates/opencode-kit/src/model/pending.rs:89-94`).
        if !matches!(action.as_str(), "shell" | "edit" | "write" | "read")
            && let Some(input) = tool.map(|t| t.raw["rawInput"].clone()).filter(Value::is_object)
        {
            let mut cap = crate::tools::PART_LIMIT;
            let (input, _) = crate::tools::fit(input, &mut cap);
            data["metadata"] = json!({ "input": input });
        }
        // "Allow always" is offered only when the same picker would find an option for it.
        if always(&options).is_some() {
            data["save"] = json!(["*"]);
        }
        if let Some(t) = tool {
            data["source"] = json!({ "type": "tool", "messageID": live.assistant, "id": t.call });
        }
        live.asks.push(Ask { id: id.clone(), tool: acp_call, shown: data.clone(), state: AskState::Asked { request: request.clone(), options }, at: ids::now_ms() });
        self.emit("permission.asked", &sid, true, data);
        None
    }

    /// `GET …/permission`: the requests still waiting (authoritative after a reconnect).
    pub fn permissions(&self, sid: &str) -> Response {
        let Some(s) = self.sessions.get(sid) else { return Response::error(404, "Session not found") };
        let mut asked: Vec<Value> = Vec::new();
        for a in s.turn.live().into_iter().flat_map(|l| l.asks.iter()).filter(|a| matches!(a.state, AskState::Asked { .. })) {
            let mut shown = a.shown.clone();
            shown["askedAt"] = a.at.into();
            asked.push(shown);
        }
        Response::ok(json!({ "data": asked }))
    }

    /// `POST …/permission/:id/reply {decision}` → 204; 404 when the request is no longer waiting.
    pub fn reply_permission(&mut self, sid: &str, per: &str, body: &Value) -> Response {
        let Some(decision) = body["decision"].as_str().and_then(Decision::parse) else { return Response::error(400, "decision must be once, always or reject") };
        let effect = self.sessions.get_mut(sid).and_then(|s| s.turn.live_mut()).and_then(|l| l.asks.iter_mut().find(|a| a.id == per)).map(|a| step(a, AskEvent::Reply(decision)));
        match effect {
            Some(effect @ AskEffect::Answer { .. }) => {
                self.ask_effect(sid, per, effect);
                Response::Empty(204)
            }
            _ => Response::error(404, "Permission request not found"),
        }
    }

    /// Runs an ask's effect: the agent's answer, then `permission.replied`.
    pub fn ask_effect(&mut self, sid: &str, per: &str, effect: AskEffect) {
        if let AskEffect::Answer { request, outcome, reply } = effect {
            self.send_line(&rpc::result(&request, json!({ "outcome": outcome })));
            self.emit("permission.replied", sid, true, json!({ "sessionID": sid, "requestID": per, "reply": reply }));
        }
    }

    /// Cancels every waiting request of `sid`'s turn: its tool call fails first, then the agent
    /// gets `cancelled` and the dock closes (`tool.failed → permission.replied`).
    pub fn cancel_asks(&mut self, sid: &str) {
        let Some(live) = self.sessions.get(sid).and_then(|s| s.turn.live()) else { return };
        let assistant = live.assistant.clone();
        let waiting: Vec<(String, String)> = live.asks.iter().filter(|a| matches!(a.state, AskState::Asked { .. })).map(|a| (a.id.clone(), a.tool.clone())).collect();
        for (per, acp_call) in waiting {
            let taken = self.sessions.get_mut(sid).and_then(|s| s.turn.live_mut()).and_then(|l| l.tools.iter().position(|t| t.acp == acp_call).map(|i| l.tools.remove(i)));
            if let Some(mut tool) = taken {
                let effects = tools::step(&mut tool.state, ToolEvent::Cancel);
                self.tool_effects(sid, &assistant, &tool, effects);
                if let Some(live) = self.sessions.get_mut(sid).and_then(|s| s.turn.live_mut()) {
                    live.tools.push(tool);
                }
            }
            let effect = self.sessions.get_mut(sid).and_then(|s| s.turn.live_mut()).and_then(|l| l.asks.iter_mut().find(|a| a.id == per)).map(|a| step(a, AskEvent::Cancel));
            if let Some(effect) = effect {
                self.ask_effect(sid, &per, effect);
            }
        }
    }

    /// The session's folder, both as given and canonical: tool paths are shown relative to it.
    pub fn dirs(&mut self, sid: &str) -> Vec<String> {
        let Some(dir) = self.sessions.get(sid).map(|s| s.meta.directory.clone()) else { return Vec::new() };
        let canonical = self.canonical(&dir);
        vec![dir, canonical]
    }
}
