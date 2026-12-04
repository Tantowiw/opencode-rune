//! Agents that keep one session live at a time (pi through pi-acp 0.0.35, decisions D5 and D7,
//! `docs/acp-contract.md` §14 P11). Its `session/new` and `session/load` stop every other session's
//! pi: a turn running there is never answered. A prompt to a stopped session brings its pi back
//! without stopping the others (pi-acp's `restoreSession`). The plugin says so (`--one-session`):
//! the agent doesn't.
//!
//! - Before `session/new` or `session/load` goes out, every other session's running turn is
//!   cancelled at the agent and ends at once (failed, with why; interrupted when it was being
//!   stopped), and its queue waits for the user as after a Stop (no queued prompt goes to a pi about
//!   to stop). Links stay as they are: the next prompt there brings that session back.
//! - Opening is one at a time (state of the openings, below): the first list (read whole, before any
//!   session is open, D7), the catalog probe, a create, a load. Each waits for the one before.

use serde_json::json;

use crate::bridge::Bridge;
use crate::config::CatalogState;
use crate::link::{Creating, Link, Loading};
use crate::list::ListState;
use crate::session::{GateEvent, step_gate};
use crate::turn::{Finish, Turn, TurnEvent};

impl Bridge {
    /// Before `session/new` or `session/load` for `sid` (`""`: the catalog probe) goes to a
    /// one-session agent.
    pub fn one_session_for(&mut self, sid: &str) {
        if !self.one_session {
            return;
        }
        let others: Vec<String> = self.sessions.iter().filter(|(id, s)| id.as_str() != sid && s.turn.live().is_some()).map(|(id, _)| id.clone()).collect();
        for other in others {
            let Some(s) = self.sessions.get_mut(&other) else { continue };
            let Some(rpc) = s.turn.live().map(|l| l.rpc) else { continue };
            let stopping = matches!(s.turn, Turn::Cancelling { .. });
            // Its queue waits for the user: a prompt sent now would reach a pi about to stop.
            step_gate(&mut s.gate, GateEvent::Stopped { resume: false });
            if let (false, Some(acp)) = (stopping, s.acp()) {
                self.send_line(&crate::rpc::notification("session/cancel", json!({ "sessionId": acp })));
            }
            // The agent will never answer it: its prompt's outcome no longer matters.
            self.rpc.abandon(rpc);
            let finish = if stopping {
                Finish::Interrupted
            } else {
                Finish::Failed(format!("{} runs one session at a time: opening another session stopped this one", self.title))
            };
            self.turn_event(&other, TurnEvent::Ended { rpc, finish });
        }
    }

    /// Whether a one-session agent is opening something now: its first list, the catalog probe, a
    /// create or a load in flight. Anything else to open waits ([`Bridge::pump_opens`]).
    pub fn opening_blocked(&self) -> bool {
        self.one_session
            && (matches!(self.list, ListState::Fetching { .. })
                || matches!(self.catalog, CatalogState::Probing { .. })
                || self.sessions.values().any(|s| matches!(s.link, Link::Creating(Creating::Requested { .. }) | Link::Loading { phase: Loading::Requested { .. }, .. })))
    }

    /// A one-session agent's next opening, when none is in flight: the catalog probe (once), a
    /// waiting create, else the next queued load.
    pub fn pump_opens(&mut self) {
        if !self.one_session || !self.agent.ready() || self.opening_blocked() {
            return;
        }
        if matches!(self.catalog, CatalogState::Unknown) {
            self.probe_catalog();
            if self.opening_blocked() {
                return;
            }
        }
        let waiting = self.sessions.values().find(|s| matches!(s.link, Link::Creating(Creating::AwaitingAgent))).map(|s| s.id.clone());
        match waiting {
            Some(sid) => self.send_new_session(&sid),
            None => self.pump_loads(),
        }
    }
}