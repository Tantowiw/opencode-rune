//! Making and loading agent sessions through the link machine ([`crate::link`]):
//! `session/new` for sessions the app creates, `session/load` (one at a time) for sessions the
//! agent knows but this process hasn't loaded.

use std::time::Duration;

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::link::{self, Link, LinkEffect, LinkEvent, Loading};
use crate::rpc::{Outcome, Purpose};
use crate::session::TranscriptEvent;

impl Bridge {
    /// Steps `sid`'s link and runs the effect.
    pub fn link_event(&mut self, sid: &str, event: LinkEvent) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let effect = link::step(&mut s.link, event);
        match effect {
            LinkEffect::None => {}
            LinkEffect::SendNew { rpc } => {
                self.one_session_for(sid);
                let Some(s) = self.sessions.get(sid) else { return };
                let params = json!({ "cwd": s.meta.directory, "mcpServers": [] });
                self.request_as(rpc, "session/new", params, Purpose::NewSession { sid: sid.to_owned() }, Some(Duration::from_secs(60)));
            }
            LinkEffect::SendLoad { rpc, acp } => {
                self.one_session_for(sid);
                let Some(s) = self.sessions.get(sid) else { return };
                let params = json!({ "sessionId": acp, "cwd": s.meta.directory, "mcpServers": [] });
                self.request_as(rpc, "session/load", params, Purpose::Load { sid: sid.to_owned() }, Some(Duration::from_secs(120)));
            }
            LinkEffect::Enqueue => {
                self.loads.push_back(sid.to_owned());
                self.pump_loads();
            }
            LinkEffect::Created { acp } => {
                self.created(sid, acp);
                self.pump_opens();
            }
            LinkEffect::Renew { old } => {
                self.by_acp.remove(&old);
                self.send_new_session(sid);
            }
            LinkEffect::CreateFailed { message } => {
                self.create_failed(sid, &message);
                self.pump_opens();
            }
            LinkEffect::Ready { mut replay } => {
                // The replay names no mode or model (`replay.rs` puts the agent's name): its turns
                // show the ones the session runs with (the load's answer), as a turn the bridge runs does.
                if let Some(s) = self.sessions.get(sid) {
                    let (agent, model) = s.config.shown(&self.name, crate::config::known(&self.catalog));
                    for m in replay.iter_mut().filter(|m| m["type"] == "assistant" && m["agent"] == self.name.as_str()) {
                        m["agent"] = agent.clone().into();
                        m["model"] = model.clone();
                    }
                }
                self.ensure_transcript(sid);
                // Ignored for a session the bridge owns: its own record wins (R3).
                self.transcript_event(sid, TranscriptEvent::Replayed(replay));
                self.pump(sid);
                self.pump_loads();
                self.pump_opens();
            }
            LinkEffect::LoadFailed { message } => {
                eprintln!("acp-bridge: loading {sid} failed: {message}");
                self.pump(sid);
                self.pump_loads();
                self.pump_opens();
            }
        }
    }

    // ---- session/new ---------------------------------------------------------------------------

    pub fn send_new_session(&mut self, sid: &str) {
        // A one-session agent opens one thing at a time (`single`): it goes when its turn comes.
        if self.agent.ready() && !self.opening_blocked() {
            let rpc = self.rpc.reserve();
            self.link_event(sid, LinkEvent::Send { rpc, since: 0 });
        }
    }

    pub fn on_created(&mut self, sid: &str, rpc: u64, outcome: Outcome) {
        if let Outcome::Answered(Ok(v)) = &outcome {
            if let (Some(acp), Some(text)) = (v["sessionId"].as_str(), v["_meta"]["piAcp"]["startupInfo"].as_str().filter(|t| !t.is_empty())) {
                self.preludes.insert(acp.to_owned(), text.to_owned());
            }
            self.learn_catalog(&v["configOptions"], true);
            self.config_seen(sid, crate::config::Picks::read(&v["configOptions"]));
        }
        let result = match outcome {
            Outcome::Answered(Ok(v)) => v["sessionId"].as_str().map(str::to_owned).ok_or_else(|| "no sessionId in session/new".to_owned()),
            Outcome::Answered(Err(e)) => {
                if e.auth_required() {
                    self.auth_needed();
                }
                Err(self.agent_error(&e))
            }
            Outcome::AgentGone => Err(self.agent.why(&self.title)),
            Outcome::TimedOut => Err("session/new timed out".into()),
        };
        self.link_event(sid, LinkEvent::Created { rpc, result });
    }

    /// The agent made the session: only now is it announced (`session.created`).
    fn created(&mut self, sid: &str, acp: String) {
        self.by_acp.insert(acp, sid.to_owned());
        // The (empty) transcript file goes down before the map that names the session owned: a
        // bridge that dies before the first prompt reads it back as the bridge's own, empty
        // session, not as one to load from the agent (which may not know a session never prompted).
        if let Err(e) = self.disk.append(sid, &[]) {
            eprintln!("acp-bridge: writing a transcript failed: {e}");
        }
        self.save_map_now();
        let Some(s) = self.sessions.get(sid) else { return };
        let (agent, model) = s.config.shown(&self.name, crate::config::known(&self.catalog));
        let data = json!({
            "sessionID": sid, "projectID": s.meta.project, "location": { "directory": s.meta.directory },
            "agent": agent, "model": model,
        });
        self.emit("session.created", sid, true, data);
        self.pump(sid);
    }

    /// `session/new` failed: the session never existed. Its create is answered 503
    /// ([`crate::bridge::Wait::Create`]) and the same id can be created again.
    fn create_failed(&mut self, sid: &str, message: &str) {
        eprintln!("acp-bridge: creating a session failed: {message}");
        self.create_failed_reply(sid, message);
        self.sessions.remove(sid);
        self.disk.remove_transcript(sid);
    }

    // ---- session/load --------------------------------------------------------------------------

    /// Queues `sid` to load; a no-op unless it is `Unloaded` or `Failed`.
    pub fn request_load(&mut self, sid: &str) {
        self.link_event(sid, LinkEvent::Want);
    }

    /// Starts the next queued load when the agent is Ready and no load is in flight.
    pub fn pump_loads(&mut self) {
        let in_flight = self.sessions.values().any(|s| matches!(s.link, Link::Loading { phase: Loading::Requested { .. }, .. }));
        if !self.agent.ready() || in_flight || self.opening_blocked() {
            return;
        }
        while let Some(sid) = self.loads.pop_front() {
            if self.sessions.get(&sid).is_some_and(|s| matches!(s.link, Link::Loading { phase: Loading::Queued, .. })) {
                let rpc = self.rpc.reserve();
                let since = self.sessions.get(&sid).map_or(0, |s| s.meta.created);
                self.link_event(&sid, LinkEvent::Send { rpc, since });
                return;
            }
        }
    }

    /// A replayed update of a loading session: into its replay, never broadcast.
    pub fn replay_update(&mut self, sid: &str, update: &Value) {
        let agent = self.name.clone();
        self.link_event(sid, LinkEvent::Replayed { update, agent: &agent });
    }

    pub fn on_loaded(&mut self, sid: &str, rpc: u64, outcome: Outcome) {
        if let Outcome::Answered(Ok(v)) = &outcome {
            self.config_seen(sid, crate::config::Picks::read(&v["configOptions"]));
        }
        let result = match outcome {
            Outcome::Answered(Ok(_)) => Ok(()),
            Outcome::Answered(Err(e)) => {
                if e.auth_required() {
                    self.auth_needed();
                }
                Err(self.agent_error(&e))
            }
            Outcome::AgentGone => Err(self.agent.why(&self.title)),
            Outcome::TimedOut => Err("session/load timed out".into()),
        };
        self.link_event(sid, LinkEvent::Loaded { rpc, result });
    }
}
