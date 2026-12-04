//! Agents that keep one session live at a time (pi through pi-acp 0.0.35, decision D5,
//! `docs/acp-contract.md` §14 P11). Its `session/new` and `session/load` stop every other session's
//! pi: a turn running there is never answered, and a `session/cancel` to it does nothing. The plugin
//! says so (`--one-session`): the agent doesn't.
//!
//! So, before the bridge sends `session/new` or `session/load` to such an agent, every other
//! session's running turn ends at once as failed, with why, and every other live session is let go
//! (`Link::Unloaded`): its next prompt loads it again. The catalog probe is skipped (it would stop a
//! session too): the catalog comes from the first real `session/new` and is kept in the map.

use crate::bridge::Bridge;
use crate::link::{Link, LinkEvent};
use crate::turn::{Finish, TurnEvent};

impl Bridge {
    /// Before `session/new` or `session/load` for `sid` goes to a one-session agent.
    pub fn one_session_for(&mut self, sid: &str) {
        if !self.one_session {
            return;
        }
        let others: Vec<String> = self.sessions.keys().filter(|s| s.as_str() != sid).cloned().collect();
        for other in others {
            if let Some(rpc) = self.sessions.get(&other).and_then(|s| s.turn.live().map(|l| l.rpc)) {
                // The agent will never answer it: its prompt's outcome no longer matters.
                self.rpc.abandon(rpc);
                let why = format!("{} runs one session at a time: opening another session stopped this one", self.title);
                self.turn_event(&other, TurnEvent::Ended { rpc, finish: Finish::Failed(why) });
            }
            if matches!(self.sessions.get(&other).map(|s| &s.link), Some(Link::Active { .. })) {
                let why = format!("{} keeps one session open", self.title);
                self.link_event(&other, LinkEvent::AgentLost { why });
            }
        }
    }
}