//! Finding the bridges (`docs/acp-delegate-plan.md` §2): each running bridge writes
//! `<bridges folder>/<agent>/endpoint.json` (`acp_bridge::endpoint`). A file left by a crash is
//! normal, so a bridge counts as there only when it answers `GET /api/info` with its token and names
//! the agent the folder says. Per agent:
//!
//! ```text
//! Unknown --Read(file)--> Found{endpoint}   Unknown --Read(none)--> Stale
//! Found --Failed--> Stale                   Stale --Read(file)--> Found     (read again on a refused or 401 call)
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;

use crate::client::{Endpoint, Failure, Published};

/// The version of the delegation routes this server speaks (`acp_bridge::endpoint::DELEGATE_API`).
pub const DELEGATE_API: u32 = 1;
const PROBE: Duration = Duration::from_secs(3);

enum Slot {
    Unknown,
    Found(Endpoint),
    Stale,
}

enum SlotEvent {
    /// The file was read: its endpoint (the same bridge keeps its connection), or none.
    Read(Option<Endpoint>),
    Failed,
}

fn step(slot: &mut Slot, event: SlotEvent) {
    *slot = match (&*slot, event) {
        (Slot::Found(old), SlotEvent::Read(Some(new))) if old.port == new.port && old.token == new.token => Slot::Found(old.clone()),
        (_, SlotEvent::Read(Some(endpoint))) => Slot::Found(endpoint),
        (_, SlotEvent::Read(None) | SlotEvent::Failed) => Slot::Stale,
    };
}

pub struct Discovery {
    /// `<data folder>/acp-bridge`.
    dir: PathBuf,
    slots: Mutex<BTreeMap<String, Slot>>,
}

impl Discovery {
    pub fn new(dir: PathBuf) -> Discovery {
        Discovery { dir, slots: Mutex::new(BTreeMap::new()) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn read(&self, agent: &str) -> Option<Endpoint> {
        if !agent.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') || agent.is_empty() {
            return None;
        }
        let v: Value = serde_json::from_slice(&std::fs::read(self.dir.join(agent).join("endpoint.json")).ok()?).ok()?;
        Some(Endpoint::new(Published {
            port: u16::try_from(v["port"].as_u64()?).ok()?,
            token: v["token"].as_str()?.to_owned(),
            name: v["name"].as_str()?.to_owned(),
            title: v["title"].as_str().unwrap_or_else(|| v["name"].as_str().unwrap_or("")).to_owned(),
            bridge_version: v["bridge_version"].as_str().unwrap_or("").to_owned(),
            delegate_api: u32::try_from(v["delegate_api"].as_u64().unwrap_or(0)).unwrap_or(0),
            one_session: v["one_session"].as_bool().unwrap_or(false),
        }))
    }

    /// Reads `agent`'s file again (after a refused or 401 call, or the first time).
    pub fn refresh(&self, agent: &str) -> Option<Endpoint> {
        let read = self.read(agent);
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = slots.entry(agent.to_owned()).or_insert(Slot::Unknown);
        step(slot, SlotEvent::Read(read));
        match slot {
            Slot::Found(endpoint) => Some(endpoint.clone()),
            Slot::Unknown | Slot::Stale => None,
        }
    }

    fn failed(&self, agent: &str) {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        step(slots.entry(agent.to_owned()).or_insert(Slot::Unknown), SlotEvent::Failed);
    }

    /// The endpoint last read for `agent` (read now when none was).
    pub fn endpoint(&self, agent: &str) -> Option<Endpoint> {
        let known = match self.slots.lock().unwrap_or_else(PoisonError::into_inner).get(agent) {
            Some(Slot::Found(endpoint)) => Some(endpoint.clone()),
            _ => None,
        };
        known.or_else(|| self.refresh(agent))
    }

    /// Runs `call` against `agent`'s bridge; a refused or 401 call reads the file again and tries
    /// once more (the app restarts a bridge with a new port and token).
    pub fn call<T>(&self, agent: &str, call: impl Fn(&Endpoint) -> Result<T, Failure>) -> Result<T, Failure> {
        let first = self.endpoint(agent).ok_or_else(|| Failure::Down(format!("no {agent} bridge is published")))?;
        match call(&first) {
            Err(f) if f.stale() => {
                let again = self.refresh(agent).ok_or_else(|| Failure::Down(format!("no {agent} bridge is published")))?;
                call(&again).inspect_err(|f| {
                    if f.stale() {
                        self.failed(agent);
                    }
                })
            }
            other => other,
        }
    }

    /// Every bridge of this folder that answers (its `/api/info` too), by agent.
    pub fn live(&self) -> Vec<(Endpoint, Value)> {
        let mut found = Vec::new();
        for agent in self.agents() {
            let Some(endpoint) = self.refresh(&agent) else { continue };
            if endpoint.name != agent {
                continue;
            }
            match endpoint.get("/api/info", PROBE) {
                Ok(info) if info["acp"]["agent"] == agent.as_str() => found.push((endpoint, info)),
                _ => self.failed(&agent),
            }
        }
        found
    }

    /// The folders under the bridges folder that could hold a bridge (an `endpoint.json` file).
    fn agents(&self) -> Vec<String> {
        let mut agents: Vec<String> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().join("endpoint.json").is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        agents.sort();
        agents
    }

    /// The live bridge of `agent`, or why there is none, in words for the orchestrator's user.
    pub fn connect(&self, agent: &str) -> Result<(Endpoint, Value), String> {
        let Some(endpoint) = self.endpoint(agent) else { return Err(self.none_found(Some(agent))) };
        let info = match self.call(agent, |e| e.get("/api/info", PROBE)) {
            Ok(info) if info["acp"]["agent"] == agent => info,
            Ok(_) => return Err(format!("The bridge published for {agent} answers as another agent. Restart OpenCode (Rune).")),
            Err(Failure::Timeout) => return Err(format!("The {agent} bridge is there but did not answer in {} s (busy?). Try again.", PROBE.as_secs())),
            Err(_) => return Err(self.none_found(Some(agent))),
        };
        let endpoint = self.endpoint(agent).unwrap_or(endpoint);
        if endpoint.delegate_api != DELEGATE_API {
            return Err(format!(
                "The {agent} bridge (version {}) speaks delegation API {}, this server speaks {DELEGATE_API}: update OpenCode (Rune) so both come from one build.",
                endpoint.bridge_version, endpoint.delegate_api
            ));
        }
        Ok((endpoint, info))
    }

    /// Why no bridge (for `agent`, or any) answers: where this server looked, and bridges of other builds.
    pub fn none_found(&self, agent: Option<&str>) -> String {
        let (which, enabled) = match agent {
            Some(a) => (format!("{a} bridge"), format!("the {a} agent")),
            None => ("agent bridge".to_owned(), "an agent".to_owned()),
        };
        let mut message = format!(
            "No running {which} found in {}. OpenCode (Rune) must be running with {enabled} enabled (Settings, Servers), and this MCP server must come from the same build.",
            self.dir.display()
        );
        let others = self.siblings();
        if !others.is_empty() {
            message.push_str(&format!(" Other builds have bridges: {}; register the MCP server from that app (or pass --data-dir) instead.", others.join(", ")));
        }
        message
    }

    /// Other `rune-opencode*` data folders next to this one that hold a published bridge.
    fn siblings(&self) -> Vec<String> {
        let Some(data) = self.dir.parent() else { return Vec::new() };
        let Some(root) = data.parent() else { return Vec::new() };
        let mut out: Vec<String> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("rune-opencode") && e.path() != data)
            .filter(|e| std::fs::read_dir(e.path().join("acp-bridge")).into_iter().flatten().flatten().any(|b| b.path().join("endpoint.json").is_file()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }
}
