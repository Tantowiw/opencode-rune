//! Delegations (`docs/acp-delegate-plan.md` §2, §5): sessions an orchestrator started through the
//! delegate token (`crate::endpoint`), by way of `crates/acp-mcp`.
//!
//! `POST /acp/delegate/mark {sid, title, record}` makes a session a delegation: its title shows
//! [`crate::session::DELEGATED`] first and keeps it through the agent's renames, and the delegate
//! token may then prompt, interrupt and re-pick it. `record` is the orchestrator's own notes
//! (where the work started, which prompt is the task's), kept in the session map so a restarted
//! orchestrator finds them (`GET /acp/delegate/:sid`). Never the user's own sessions: a session
//! that already has a conversation can't be marked, and the token can drive only marked ones.

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::endpoint::Scope;
use crate::http::{Request, Response};

/// Longest title a mark sets, in characters.
const TITLE_LIMIT: usize = 120;
/// Largest record a mark keeps, serialized.
const RECORD_LIMIT: usize = 16 * 1024;

impl Bridge {
    /// `POST /acp/delegate/mark`.
    pub fn mark(&mut self, body: &Value) -> Response {
        let Some(sid) = body["sid"].as_str() else { return Response::error(400, "sid required") };
        let title: String = body["title"].as_str().unwrap_or("").trim().chars().take(TITLE_LIMIT).collect();
        if title.is_empty() {
            return Response::error(400, "title required");
        }
        let record = match &body["record"] {
            Value::Null => json!({}),
            record @ Value::Object(_) => record.clone(),
            _ => return Response::error(400, "record must be an object"),
        };
        if record.to_string().len() > RECORD_LIMIT {
            return Response::error(413, "record too large");
        }
        let Some(s) = self.sessions.get_mut(sid) else { return Response::error(404, "Session not found") };
        // A session with a conversation is the user's (or another's): marking it would hand it over.
        if s.meta.delegated.is_none() && !s.never_prompted() {
            return Response::error(409, "Only a session with no conversation yet can be marked");
        }
        s.meta.delegated = Some(record);
        self.rename(sid, &title);
        self.save_map_now();
        match self.sessions.get(sid) {
            Some(s) => Response::ok(json!({ "data": s.info(&self.name, crate::config::known(&self.catalog)) })),
            None => Response::error(404, "Session not found"),
        }
    }

    /// `GET /acp/delegate/:sid`: the record the mark kept.
    pub fn delegation(&self, sid: &str) -> Response {
        match self.sessions.get(sid).and_then(|s| s.meta.delegated.as_ref()) {
            Some(record) => Response::ok(json!({ "data": record })),
            None => Response::error(404, "Not a delegation"),
        }
    }

    /// The refusal for a delegate-token request that would drive a session nobody marked.
    pub fn delegate_refusal(&self, req: &Request, segs: &[&str]) -> Option<Response> {
        if req.scope != Scope::Delegate {
            return None;
        }
        let ("POST", ["api", "session", sid, "prompt" | "interrupt" | "model" | "agent"]) = (req.method.as_str(), segs) else { return None };
        match self.sessions.get(*sid) {
            Some(s) if s.meta.delegated.is_none() => Some(Response::error(403, "The delegate token drives only sessions marked as delegations")),
            _ => None,
        }
    }
}
