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

/// The bridge's life (state machine 11):
///
/// ```text
/// Serving --Quit(closes: n)--> Closing { deadline, open: n }   (n = 0 → Ended at once)
/// Closing --Closed (open → 0)--> Ended;  Closing --Tick past deadline--> Ended
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Life {
    Serving,
    /// Waiting for the agent to close `open` sessions, until `deadline`.
    Closing { deadline: Instant, open: usize },
    Ended,
}

pub enum LifeEvent {
    /// Stdin closed or a stop signal came: `closes` sessions to close, now.
    Quit { now: Instant, closes: usize },
    /// One `session/close` answered (or gave up).
    Closed,
    Tick(Instant),
}

#[derive(Debug, PartialEq, Eq)]
pub enum LifeEffect {
    None,
    /// Stop turns, close live sessions in the agent, save the map.
    Close,
    /// The loop ends.
    End,
}

pub fn step_life(life: &mut Life, event: LifeEvent) -> LifeEffect {
    let (next, effect) = match (*life, event) {
        (Life::Serving, LifeEvent::Quit { closes: 0, .. }) => (Life::Ended, LifeEffect::Close),
        (Life::Serving, LifeEvent::Quit { now, closes }) => (Life::Closing { deadline: now + CLOSE_DEADLINE, open: closes }, LifeEffect::Close),
        (Life::Closing { open: 1, .. }, LifeEvent::Closed) => (Life::Ended, LifeEffect::End),
        (Life::Closing { deadline, open }, LifeEvent::Closed) => (Life::Closing { deadline, open: open - 1 }, LifeEffect::None),
        (Life::Closing { deadline, .. }, LifeEvent::Tick(now)) if now >= deadline => (Life::Ended, LifeEffect::End),
        (life, _) => (life, LifeEffect::None),
    };
    *life = next;
    effect
}

/// Who the bridge belongs to: the plugin that keeps its stdin open (it ends when stdin closes),
/// or nobody (a development run with the password in the environment: stdin may be a terminal
/// or `/dev/null` and says nothing about a parent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parent {
    Stdin,
    Detached,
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

/// A stop signal (the host's `Kill` on quit or disable sends SIGTERM,
/// `crates/opencode-plugin-runtime/src/process/mod.rs`) asks the loop to quit, as a closed stdin
/// does, so sessions close and the map is saved. Windows ends a child with `TerminateProcess`,
/// which no handler sees: there only a closed stdin (the plugin closes it first) is graceful.
#[cfg(unix)]
pub fn watch_signals(tx: Sender<Event>) {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP]) else { return };
    std::thread::Builder::new()
        .name("acp-signal".into())
        .spawn(move || {
            for _ in signals.forever() {
                if tx.send(Event::Quit).is_err() {
                    return;
                }
            }
        })
        .ok();
}

#[cfg(not(unix))]
pub fn watch_signals(_tx: Sender<Event>) {}

impl Bridge {
    // ---- Leaving --------------------------------------------------------------------------------

    /// Stdin closed or a stop signal: no new work (`route` answers 503), running turns end now
    /// (cancelled and finished, so their partial replies and idle notices are kept), live sessions
    /// close in the agent, the map is saved.
    pub fn quit(&mut self) {
        // Nobody is sent to a bridge on its way out (the file's token says whose it was).
        if let Some(published) = self.published.take() {
            published.retract();
        }
        let now = Instant::now();
        let live: Vec<String> =
            if self.agent.ready() { self.sessions.values().filter_map(|s| matches!(s.link, Link::Active { .. }).then(|| s.acp()).flatten()).collect() } else { Vec::new() };
        if step_life(&mut self.life, LifeEvent::Quit { now, closes: live.len() }) != LifeEffect::Close {
            return;
        }
        let running: Vec<String> = self.sessions.values().filter(|s| !s.turn.idle()).map(|s| s.id.clone()).collect();
        for sid in running {
            if let Some(s) = self.sessions.get_mut(&sid) {
                crate::session::step_gate(&mut s.gate, crate::session::GateEvent::Stopped { resume: false });
            }
            self.turn_event(&sid, TurnEvent::Cancel { deadline: now });
            // The cancel's deadline is now: this tick finishes the turn at once.
            self.turn_event(&sid, TurnEvent::Tick(now));
        }
        for acp in live {
            self.request("session/close", json!({ "sessionId": acp }), Purpose::Close, Some(CLOSE_DEADLINE));
        }
        self.save_map_now();
    }

    /// A `session/close` sent on the way out was answered or gave up.
    pub fn closed_one(&mut self) {
        step_life(&mut self.life, LifeEvent::Closed);
    }

    pub fn life_tick(&mut self, now: Instant) {
        step_life(&mut self.life, LifeEvent::Tick(now));
    }

    /// Whether the loop can end.
    pub fn finished(&self) -> bool {
        self.life == Life::Ended
    }

    /// The last of it: the map on disk, the agent stopped.
    pub fn shutdown(&mut self) {
        self.save_map_now();
        self.terms.end_all();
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
        if self.agent.ready() {
            // Already signed in (the plugin's status was a few seconds old).
            reply.send(Response::Empty(204)).ok();
            return;
        }
        if !self.agent.authenticating() {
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
        let effect = agent::step(&mut self.agent, AgentEvent::Authenticated(result));
        self.agent_effect(effect);
    }

    pub fn auth_answer(&self, late: bool) -> Option<Response> {
        if self.agent.ready() {
            Some(Response::Empty(204))
        } else if self.agent.authenticating() {
            late.then(|| Response::error(504, "The sign-in took too long"))
        } else {
            // Why it failed, as the agent said (`AuthReason::Failed`), or why the agent is gone.
            Some(Response::error(409, &self.agent.why(&self.title)))
        }
    }

    /// The agent said it needs a sign-in (an `auth_required` error to any request). An agent that
    /// offers no sign-in the bridge can run (pi's is in its own terminal, decision D6) stays Ready:
    /// that request fails with [`Bridge::agent_error`], and the next one tries again once the user
    /// has signed in there.
    pub fn auth_needed(&mut self) {
        if self.caps.auth_method.is_none() {
            return;
        }
        let effect = agent::step(&mut self.agent, AgentEvent::AuthNeeded);
        self.agent_effect(effect);
    }

    /// What a failed request tells the user: the agent's words, and for a sign-in the bridge can't
    /// run, where to sign in.
    pub fn agent_error(&self, e: &crate::rpc::RpcError) -> String {
        if e.auth_required() && self.caps.auth_method.is_none() {
            format!("{} (sign in to {} in a terminal, then try again)", e.message, self.title)
        } else {
            e.message.clone()
        }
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
        let Some(acp) = s.acp() else {
            // Never made in the agent (still being created): nothing to delete there.
            self.forget(sid);
            reply.send(Response::Empty(204)).ok();
            return;
        };
        // A bridge just started may not know yet what its agent can do: the delete waits for it.
        if self.agent.pending() {
            self.defer(Wait::DeleteWhenReady { sid: sid.to_owned() }, reply, DELETE_WAIT);
            return;
        }
        if !self.agent.ready() {
            reply.send(Response::error(503, &self.agent.why(&self.title))).ok();
            return;
        }
        if !self.caps.delete {
            reply.send(Response::error(501, &format!("{} can't delete sessions", self.title))).ok();
            return;
        }
        // The delete goes ahead: nothing more runs in the session. Waiting prompts are withdrawn and
        // a running turn is cancelled (the agent stops, waiting permissions are answered
        // `cancelled`). R9 also asked for a fresh `isLocked` read and a `session/close` first;
        // the Fase 3 spike showed Devin deletes a live session as it is, and a lock taken in the
        // last 30 s is the agent's to refuse (an error answers 502 and the session stays).
        let withdrawn: Vec<String> = self.sessions.get_mut(sid).map(|s| {
            crate::session::step_gate(&mut s.gate, crate::session::GateEvent::Stopped { resume: false });
            s.inbox.drain(..).filter_map(|i| i["id"].as_str().map(str::to_owned)).collect()
        }).unwrap_or_default();
        for id in withdrawn {
            self.emit("session.inbox.cancelled", sid, true, json!({ "sessionID": sid, "inboxID": id }));
        }
        if self.sessions.get(sid).is_some_and(|s| s.turn.stoppable()) {
            self.turn_event(sid, TurnEvent::Cancel { deadline: Instant::now() });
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
    pub(crate) fn forget(&mut self, sid: &str) {
        let Some(s) = self.sessions.remove(sid) else { return };
        // A session waiting its turn to load (or loading) no longer holds up the queue.
        self.loads.retain(|q| q != sid);
        if let Some(acp) = s.acp() {
            self.by_acp.remove(&acp);
            self.preludes.remove(&acp);
            self.deleted.insert(acp);
        }
        self.disk.remove_transcript(sid);
        self.terms.end_session(sid);
        self.save_map_now();
        self.emit_as(ids::ascending("evt"), "session.deleted", sid, false, json!({ "sessionID": sid }));
        self.pump_loads();
    }
}