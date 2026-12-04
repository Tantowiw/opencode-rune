//! The bridge's own business with its parent and the agent's account (Fase 3): leaving when its
//! stdin closes (state machine 11's `ShuttingDown`), signing in (`GET /acp/status`,
//! `POST /acp/authenticate`) and deleting a session in the agent as well (decision R9).
//!
//! Not OpenCode API: the `/acp/*` routes are the bridge's own, for `plugins/acp`, behind the same
//! Basic auth and `Host` check as everything else.

use std::io::Read;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::agent::{self, AgentEffect, AgentEvent};
use crate::bridge::{Bridge, Event, Wait};
use crate::http::{Reply, Response};
use crate::ids;
use crate::link::Link;
use crate::rpc::{Outcome, Purpose};
use crate::turn::TurnEvent;

/// How long the agent may take to close its sessions on the way out.
const CLOSE_DEADLINE: Duration = Duration::from_secs(2);
/// How long a sign-in may take: the agent's flow waits on the user in a browser.
const AUTH_DEADLINE: Duration = Duration::from_secs(300);
/// How long `session/delete` may take (the app gives a delete 15 s).
const DELETE_DEADLINE: Duration = Duration::from_secs(10);
const DELETE_WAIT: Duration = Duration::from_secs(12);

/// What the agent said it supports in `initialize`.
#[derive(Debug, Default)]
pub struct Caps {
    /// `sessionCapabilities.delete`.
    pub delete: bool,
    /// The first sign-in method the agent runs itself (no `type`, or `type: "agent"`).
    pub auth_method: Option<String>,
}

impl Caps {
    pub fn of(init: &Value) -> Caps {
        let auth_method = init["authMethods"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["type"].as_str().is_none_or(|t| t == "agent"))
            .and_then(|m| m["id"].as_str())
            .map(str::to_owned);
        Caps { delete: init["agentCapabilities"]["sessionCapabilities"]["delete"].is_object(), auth_method }
    }
}

/// The bridge's life (state machine 11): serving until its stdin closes, then closing until its
/// sessions are closed or [`CLOSE_DEADLINE`] passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Life {
    Serving,
    Closing { deadline: Instant },
}

/// Reads stdin to its end on a thread of its own, then asks the loop to quit. The plugin keeps
/// the bridge's stdin open (`keepStdin`); it closes when the plugin lets the bridge go or the app
/// ends in any way, a crash included, so no bridge outlives its app.
pub fn watch_stdin(tx: Sender<Event>) {
    std::thread::Builder::new()
        .name("acp-stdin".into())
        .spawn(move || {
            let mut buf = [0u8; 256];
            let stdin = std::io::stdin();
            let mut stdin = stdin.lock();
            while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
            tx.send(Event::Quit).ok();
        })
        .ok();
}

impl Bridge {
    // ---- Leaving --------------------------------------------------------------------------------

    /// Stdin closed: stop running turns, close live sessions in the agent, save the map.
    pub fn quit(&mut self) {
        if self.life != Life::Serving {
            return;
        }
        let now = Instant::now();
        let running: Vec<String> = self.sessions.values().filter(|s| s.turn.stoppable()).map(|s| s.id.clone()).collect();
        for sid in running {
            self.turn_event(&sid, TurnEvent::Cancel { deadline: now });
        }
        if self.agent.ready() {
            let live: Vec<String> = self.sessions.values().filter_map(|s| matches!(s.link, Link::Active { .. }).then(|| s.acp()).flatten()).collect();
            for acp in live {
                self.request("session/close", json!({ "sessionId": acp }), Purpose::Close, Some(CLOSE_DEADLINE));
            }
        }
        self.save_map_now();
        self.life = Life::Closing { deadline: now + CLOSE_DEADLINE };
    }

    /// Whether the loop can end: closing, and the agent closed its sessions or the time is up.
    pub fn finished(&self, now: Instant) -> bool {
        match self.life {
            Life::Serving => false,
            Life::Closing { deadline } => now >= deadline || !self.rpc.waiting_for(|p| matches!(p, Purpose::Close)),
        }
    }

    /// The last of it: the map on disk, the agent stopped.
    pub fn shutdown(&mut self) {
        self.save_map_now();
        if let AgentEffect::Unusable { stop: Some(mut process) } = agent::step(&mut self.agent, AgentEvent::Gone { reason: "the bridge closed".into() }) {
            process.stop();
        }
    }

    // ---- Signing in -----------------------------------------------------------------------------

    /// `GET /acp/status`: where the agent stands, for the plugin's server entry.
    pub fn acp_status(&self) -> Value {
        let state = self.agent.status();
        let message = matches!(state, "auth" | "failed").then(|| self.agent.why(&self.title));
        json!({ "state": state, "message": message, "signIn": self.caps.auth_method.is_some() })
    }

    /// `POST /acp/authenticate`: runs the agent's sign-in; answered when it ends.
    pub fn authenticate(&mut self, reply: Reply) {
        if self.caps.auth_method.is_none() {
            reply.send(Response::error(400, &format!("{} has no sign-in it runs itself", self.title))).ok();
            return;
        }
        if self.agent.status() != "authenticating" {
            let effect = agent::step(&mut self.agent, AgentEvent::AuthStart);
            if matches!(effect, AgentEffect::None) {
                reply.send(Response::error(409, &self.agent.why(&self.title))).ok();
                return;
            }
            self.agent_effect(effect);
        }
        self.defer(Wait::Auth, reply, AUTH_DEADLINE);
    }

    pub fn send_authenticate(&mut self) {
        let method = self.caps.auth_method.clone().unwrap_or_default();
        self.request("authenticate", json!({ "methodId": method }), Purpose::Authenticate, Some(AUTH_DEADLINE));
    }

    pub fn on_authenticated(&mut self, outcome: Outcome) {
        let result = match outcome {
            Outcome::Answered(Ok(_)) => Ok(()),
            Outcome::Answered(Err(e)) => Err(e.message),
            Outcome::AgentGone => Err(self.agent.why(&self.title)),
            Outcome::TimedOut => Err("the sign-in timed out".into()),
        };
        if let Err(message) = &result {
            eprintln!("acp-bridge: sign-in failed: {message}");
        }
        let effect = agent::step(&mut self.agent, AgentEvent::Authenticated(result));
        self.agent_effect(effect);
    }

    pub fn auth_answer(&self, late: bool) -> Option<Response> {
        match self.agent.status() {
            "ready" => Some(Response::Empty(204)),
            "authenticating" if late => Some(Response::error(504, "The sign-in took too long")),
            "authenticating" => None,
            _ => Some(Response::error(409, &self.agent.why(&self.title))),
        }
    }

    /// The agent said it needs a sign-in (an `auth_required` error to any request).
    pub fn auth_needed(&mut self) {
        let effect = agent::step(&mut self.agent, AgentEvent::AuthNeeded);
        self.agent_effect(effect);
    }

    // ---- Deleting (R9) --------------------------------------------------------------------------

    /// `DELETE /api/session/:id`. The app asked to confirm and gave 8 s to undo before sending it
    /// (`features/session-menu/src/delete.rs:1-10`), so it is final: the session goes from the
    /// agent's history too (`session/delete`, which Devin answers in milliseconds and treats as
    /// idempotent, Fase 3 spike). A failure answers 5xx and the bridge keeps the session, so the
    /// app puts it back with a toast; it never falls back to only forgetting it.
    pub fn delete(&mut self, sid: &str, reply: Reply) {
        let Some(s) = self.sessions.get(sid) else {
            reply.send(Response::error(404, "Session not found")).ok();
            return;
        };
        if s.meta.locked {
            reply.send(Response::error(409, &format!("The session is open in another {} window; close it there first", self.title))).ok();
            return;
        }
        // A running turn is cancelled first: the agent stops, waiting permissions are answered
        // `cancelled`.
        if s.turn.stoppable() {
            self.turn_event(sid, TurnEvent::Cancel { deadline: Instant::now() });
        }
        let Some(acp) = self.sessions.get(sid).and_then(crate::session::Session::acp) else {
            // Never made in the agent (still being created): nothing to delete there.
            self.forget(sid);
            reply.send(Response::Empty(204)).ok();
            return;
        };
        if !self.caps.delete {
            reply.send(Response::error(501, &format!("{} can't delete sessions", self.title))).ok();
            return;
        }
        if !self.agent.ready() {
            reply.send(Response::error(503, &self.agent.why(&self.title))).ok();
            return;
        }
        let rpc = self.request("session/delete", json!({ "sessionId": acp }), Purpose::Delete { sid: sid.to_owned() }, Some(DELETE_DEADLINE));
        self.defer(Wait::Delete { sid: sid.to_owned(), rpc }, reply, DELETE_WAIT);
    }

    pub fn on_deleted(&mut self, rpc: u64, sid: &str, outcome: Outcome) {
        let result = match outcome {
            Outcome::Answered(Ok(_)) => Ok(()),
            // ACP: `-32002` (resource not found) counts as deleted.
            Outcome::Answered(Err(e)) if e.code == -32002 => Ok(()),
            Outcome::Answered(Err(e)) => Err(e.message),
            Outcome::AgentGone => Err(self.agent.why(&self.title)),
            Outcome::TimedOut => Err(format!("{} did not delete the session in time", self.title)),
        };
        if result.is_ok() {
            self.forget(sid);
        }
        self.deletes.insert(rpc, result);
    }

    pub fn delete_answer(&mut self, sid: &str, rpc: u64, late: bool) -> Option<Response> {
        match self.deletes.remove(&rpc) {
            Some(Ok(())) => Some(Response::Empty(204)),
            Some(Err(message)) => {
                eprintln!("acp-bridge: deleting {sid} failed: {message}");
                Some(Response::error(502, &message))
            }
            None if late => Some(Response::error(504, &format!("{} did not delete the session in time", self.title))),
            None => None,
        }
    }

    /// Drops the session from the bridge: its record, transcript and map entry; the app hears
    /// `session.deleted`. Its agent id stays as a tombstone so a listing can't bring it back.
    fn forget(&mut self, sid: &str) {
        let Some(s) = self.sessions.remove(sid) else { return };
        if let Some(acp) = s.acp() {
            self.by_acp.remove(&acp);
            self.deleted.insert(acp);
        }
        self.disk.remove_transcript(sid);
        self.save_map_now();
        self.emit_as(ids::ascending("evt"), "session.deleted", sid, false, json!({ "sessionID": sid }));
    }
}