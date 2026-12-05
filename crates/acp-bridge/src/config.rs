//! The agent's models, thinking levels and modes (Fase 4): ACP's session config options
//! (`configOptions`, categories `model`, `thought_level`, `mode`) as the app's models (each
//! thinking level a model variant) and agents (each mode an agent), and the user's picks sent to
//! the agent (`session/set_config_option`) before a prompt goes, so a prompt always runs with
//! what the composer showed.
//!
//! The catalog is learned from any `session/new` answer and a short probe (`session/new` in the
//! home folder, deleted at once) when none is known yet; it is kept in the map so the next start
//! has it at once. An agent that can't delete sessions (omp) keeps the probe in its history: it
//! is closed and never listed (`Bridge::probes`).

use serde_json::{Value, json};

use crate::bridge::{Bridge, Wait};
use crate::http::{Reply, Response};
use crate::link::Link;
use crate::rpc::{Outcome, Purpose};

/// How long `/api/model` and `/api/agent` wait for a first catalog, and a pick for the agent.
const CATALOG_WAIT: std::time::Duration = std::time::Duration::from_secs(8);
const SYNC_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The agent's choices, from one `configOptions` list.
#[derive(Debug, Clone)]
pub struct Catalog {
    /// `(value, name, takes images)`.
    pub models: Vec<(String, String, bool)>,
    pub efforts: Vec<String>,
    /// The agent's speeds (`speed`, e.g. `standard`, `fast`); the first is a model's own.
    pub speeds: Vec<String>,
    /// `(value, name, description)`.
    pub modes: Vec<(String, String, String)>,
    /// The option ids to set each with.
    ids: Picks,
    /// What a new session runs with when nobody picks (the agent's own defaults, from a
    /// `session/new` answer): the app's pickers start there, so an untouched composer never moves
    /// the user off the model their plan pays for.
    pub defaults: Picks,
    /// The list as the agent gave it (kept in the map).
    pub raw: Value,
}

fn option<'a>(options: &'a Value, category: &str) -> Option<&'a Value> {
    options.as_array()?.iter().find(|o| o["category"] == category || o["id"] == category)
}

/// A select option's choices, groups flattened.
fn choices(option: &Value) -> Vec<&Value> {
    option["options"].as_array().into_iter().flatten().flat_map(|o| o["options"].as_array().map_or_else(|| vec![o], |inner| inner.iter().collect())).collect()
}

impl Catalog {
    pub fn of(options: &Value) -> Option<Catalog> {
        let model = option(options, "model")?;
        let models = choices(model)
            .into_iter()
            .filter_map(|c| Some((c["value"].as_str()?.to_owned(), c["name"].as_str().unwrap_or("").to_owned(), c["_meta"]["cognition.ai/supportsImages"] != false)))
            .collect();
        let effort = option(options, "thought_level");
        let efforts = effort.map(|o| choices(o).into_iter().filter_map(|c| c["value"].as_str().map(str::to_owned)).collect()).unwrap_or_default();
        let mode = option(options, "mode");
        let modes = mode
            .map(|o| choices(o).into_iter().filter_map(|c| Some((c["value"].as_str()?.to_owned(), c["name"].as_str().unwrap_or("").to_owned(), c["description"].as_str().unwrap_or("").to_owned()))).collect())
            .unwrap_or_default();
        let speed = option(options, "speed");
        let speeds = speed.map(|o| choices(o).into_iter().filter_map(|c| c["value"].as_str().map(str::to_owned)).collect()).unwrap_or_default();
        let id = |o: Option<&Value>| o.and_then(|o| o["id"].as_str()).map(str::to_owned);
        let ids = Picks { model: id(Some(model)), effort: id(effort), speed: id(speed), mode: id(mode) };
        Some(Catalog { models, efforts, speeds, modes, ids, defaults: Picks::read(options), raw: options.clone() })
    }
}

impl Catalog {
    /// The app's agent id for mode `value`. The app shows an agent's id capitalized
    /// (`crates/session-view/src/pickers/host.rs:178`), so Devin's known modes go by permission
    /// modes' names ([`permission_id`]); any other by its own name (`Code` → `code`).
    pub fn agent_id(&self, value: &str) -> String {
        if let Some(id) = permission_id(value) {
            return id.to_owned();
        }
        self.modes.iter().find(|(v, _, _)| v == value).map_or_else(|| value.to_owned(), |(_, name, _)| slug(name))
    }

    /// The app's model id for `model` at `speed`: the model's own at its first (standard) speed.
    pub fn model_id(&self, model: &str, speed: Option<&str>) -> String {
        match speed.filter(|s| self.speeds.first().is_some_and(|first| first != s)) {
            Some(speed) => format!("{model}{AT}{speed}"),
            None => model.to_owned(),
        }
    }

    /// An app model id as `(model, speed)`: `x@fast` → `(x, fast)`, `x` → `(x, standard)`.
    fn split_model<'a>(&'a self, id: &'a str) -> (&'a str, Option<&'a str>) {
        match id.split_once(AT) {
            Some((model, speed)) if self.speeds.iter().any(|s| s == speed) => (model, Some(speed)),
            _ => (id, self.speeds.first().map(String::as_str)),
        }
    }

    /// The mode an app agent id names: its id now, the slug of its name (what earlier picks
    /// saved), or the mode value itself.
    pub(crate) fn mode_of(&self, agent: &str) -> Option<&str> {
        self.modes.iter().find(|(v, name, _)| v == agent || slug(name) == agent || self.agent_id(v) == agent).map(|(v, _, _)| v.as_str())
    }
}

/// Fork-only: Devin's modes shown as permission modes, as Claude Code's menu names them (the
/// user's ask): `accept-edits` ("Code": edits go ahead, commands ask) is Accept edits, `smart`
/// (the model approves what it judges safe) Auto, then Ask, Plan and Bypass permissions. Devin has
/// no mode that asks before every edit, so there is no Manual.
fn permission_id(value: &str) -> Option<&'static str> {
    Some(match value {
        "accept-edits" => "accept edits",
        "smart" => "auto",
        "ask" => "ask",
        "plan" => "plan",
        "bypass" => "bypass permissions",
        _ => return None,
    })
}

fn slug(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

/// Which catalog answer a read waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogView {
    Models,
    Agents,
    /// `/api/config`: the default model document.
    Config,
}

/// The catalog when known (a free function: callers hold other parts of the bridge mutably).
pub fn known(state: &CatalogState) -> Option<&Catalog> {
    match state {
        CatalogState::Known(c) => Some(c),
        _ => None,
    }
}

/// Where the catalog stands: not known, being probed (request `rpc`), probed in vain (a
/// one-session agent: not probed again, the first `session/new` tells it), known.
#[derive(Debug)]
pub enum CatalogState {
    Unknown,
    Probing { rpc: u64 },
    Unprobed,
    Known(Box<Catalog>),
}

/// One value per kind of choice (`None`: not known, or nothing asked).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picks {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub speed: Option<String>,
    pub mode: Option<String>,
}

/// The separator of a model id at a speed other than its own (`swe-2-1-medium@fast`): the app
/// lists a model's speeds as models of their own, each naming the one it is a speed of
/// (`crates/session-view/src/pickers/speed.rs`, `experimental.speed`).
const AT: char = '@';

impl Picks {
    /// The current values in a `configOptions` list.
    pub fn read(options: &Value) -> Picks {
        let current = |category: &str| option(options, category).and_then(|o| o["currentValue"].as_str()).map(str::to_owned);
        Picks { model: current("model"), effort: current("thought_level"), speed: current("speed"), mode: current("mode") }
    }

    /// As the bridge's map keeps a session's (`bridge.rs`).
    pub fn to_json(&self) -> Value {
        json!({ "model": self.model, "effort": self.effort, "speed": self.speed, "mode": self.mode })
    }

    pub fn from_json(v: &Value) -> Picks {
        let get = |k: &str| v[k].as_str().map(str::to_owned);
        Picks { model: get("model"), effort: get("effort"), speed: get("speed"), mode: get("mode") }
    }

    /// Takes in what `other` knows.
    fn merge(&mut self, other: Picks) {
        self.model = other.model.or(self.model.take());
        self.effort = other.effort.or(self.effort.take());
        self.speed = other.speed.or(self.speed.take());
        self.mode = other.mode.or(self.mode.take());
    }
}

/// Whether a session's picks are with the agent (state machine 13). One
/// `session/set_config_option` at a time (model, then thinking level, then mode): each answer
/// carries the options as they stand after it, so no older snapshot overwrites a newer pick, and
/// a model's own thinking levels are known before one is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sync {
    Synced,
    Sending,
}

/// A session's choices: what the agent runs with, and what the user picked.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub current: Picks,
    pub wanted: Picks,
    pub sync: Sync,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig { current: Picks::default(), wanted: Picks::default(), sync: Sync::Synced }
    }
}

impl SessionConfig {
    /// The next `(config id, value)` the agent doesn't run with yet: model, thinking level, mode.
    fn needed(&self, ids: &Picks) -> Option<(String, String)> {
        let pairs = [
            (&ids.model, &self.wanted.model, &self.current.model),
            (&ids.effort, &self.wanted.effort, &self.current.effort),
            (&ids.speed, &self.wanted.speed, &self.current.speed),
            (&ids.mode, &self.wanted.mode, &self.current.mode),
        ];
        pairs.into_iter().find_map(|(id, want, now)| Some((id.clone()?, want.clone().filter(|w| Some(w) != now.as_ref())?)))
    }

    /// The agent refused option `id`: that pick is dropped (the others stand).
    fn drop_wish(&mut self, ids: &Picks, id: &str) {
        if ids.model.as_deref() == Some(id) {
            self.wanted.model = None;
        } else if ids.effort.as_deref() == Some(id) {
            self.wanted.effort = None;
        } else if ids.speed.as_deref() == Some(id) {
            self.wanted.speed = None;
        } else if ids.mode.as_deref() == Some(id) {
            self.wanted.mode = None;
        }
    }

    /// The composer's view: `(agent, model)` as a session record or step names them.
    /// What the agent hasn't said for this session yet (one not loaded since a restart) is the
    /// agent's default, never the agent's own name, which names no mode or model.
    pub fn shown(&self, name: &str, catalog: Option<&Catalog>) -> (String, Value) {
        let or_default = |now: &Option<String>, pick: fn(&Picks) -> &Option<String>| now.clone().or_else(|| catalog.and_then(|c| pick(&c.defaults).clone()));
        let (mode, model) = (or_default(&self.current.mode, |p| &p.mode), or_default(&self.current.model, |p| &p.model));
        let (speed, effort) = (or_default(&self.current.speed, |p| &p.speed), or_default(&self.current.effort, |p| &p.effort));
        let agent = mode.as_deref().map_or_else(|| name.to_owned(), |m| catalog.map_or_else(|| m.to_owned(), |c| c.agent_id(m)));
        let id = match (&model, catalog) {
            (Some(model), Some(c)) => c.model_id(model, speed.as_deref()),
            (Some(model), None) => model.clone(),
            (None, _) => name.to_owned(),
        };
        let model = json!({ "id": id, "providerID": name, "variant": effort.unwrap_or_else(|| "default".into()) });
        (agent, model)
    }
}

impl Bridge {
    /// Whether the agent's modes are followed: unknown yet, or its options have some. pi has none
    /// and still sends `current_mode_update` (its thinking level) after every pick.
    pub fn follows_modes(&self) -> bool {
        self.catalog().is_none_or(|c| !c.modes.is_empty())
    }

    fn catalog(&self) -> Option<&Catalog> {
        known(&self.catalog)
    }

    /// Learns the catalog from a `configOptions` list: `fresh` for a new session's (its current
    /// values are the agent's defaults); an update's current values are that session's picks, so
    /// the defaults known before stay.
    pub fn learn_catalog(&mut self, options: &Value, fresh: bool) {
        if let Some(mut c) = Catalog::of(options) {
            if !fresh && let Some(old) = self.catalog() {
                c.defaults = old.defaults.clone();
            }
            let changed = self.catalog().is_none_or(|old| old.raw != c.raw || old.defaults != c.defaults);
            self.catalog = CatalogState::Known(Box::new(c));
            if changed {
                self.save_map();
            }
        }
    }

    /// The agent is Ready and no catalog is known: a throwaway session tells it.
    pub fn probe_catalog(&mut self) {
        // A one-session agent probes when its turn to open comes (`single`): after its first list,
        // never beside a create or a load.
        if matches!(self.catalog, CatalogState::Unknown) && !self.opening_blocked() {
            self.one_session_for("");
            let rpc = self.request("session/new", json!({ "cwd": self.cwd, "mcpServers": [] }), Purpose::Probe, Some(std::time::Duration::from_secs(30)));
            self.catalog = CatalogState::Probing { rpc };
        }
    }

    pub fn on_probed(&mut self, rpc: u64, outcome: Outcome) {
        if !matches!(self.catalog, CatalogState::Probing { rpc: sent } if sent == rpc) {
            return;
        }
        // A one-session agent's probe that failed isn't tried again (each try waits its turn to open).
        self.catalog = if self.one_session { CatalogState::Unprobed } else { CatalogState::Unknown };
        if let Outcome::Answered(Ok(v)) = outcome {
            self.learn_catalog(&v["configOptions"], true);
            // The probe was never a conversation: it goes from the agent's history at once.
            if let Some(acp) = v["sessionId"].as_str() {
                if self.caps.delete {
                    self.request("session/delete", json!({ "sessionId": acp }), Purpose::Forget, Some(std::time::Duration::from_secs(10)));
                } else {
                    self.request("session/close", json!({ "sessionId": acp }), Purpose::Forget, Some(std::time::Duration::from_secs(10)));
                    self.probes.insert(acp.to_owned());
                    // A listing read between the probe's making and its answer has it: gone again.
                    match self.by_acp.get(acp).cloned() {
                        Some(sid) => self.forget(&sid),
                        None => self.save_map_now(),
                    }
                }
            }
        }
        self.pump_opens();
    }

    /// The agent says what session `sid` runs with (a `session/new` or `session/set_config_option`
    /// answer, a `config_option_update`, a `current_mode_update`).
    pub fn config_seen(&mut self, sid: &str, picks: Picks) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let before = s.config.current.clone();
        s.config.current.merge(picks);
        // Kept in the map, so a session reopened after a restart shows its mode and model at once.
        if s.config.current != before {
            self.save_map();
        }
    }

    /// `POST /api/session` or `…/model` / `…/agent`: the user's pick for `sid`, kept when it names
    /// one of the agent's choices.
    pub fn want(&mut self, sid: &str, body: &Value) {
        let Some(c) = self.catalog().cloned() else { return };
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let picked = body["model"]["id"].as_str().or_else(|| body["modelID"].as_str()).map(|id| c.split_model(id));
        if let Some((m, speed)) = picked.filter(|(m, _)| c.models.iter().any(|(v, _, _)| v == m)) {
            s.config.wanted.model = Some(m.to_owned());
            s.config.wanted.speed = speed.map(str::to_owned);
        }
        if let Some(e) = body["model"]["variant"].as_str().filter(|e| c.efforts.iter().any(|v| v == e)) {
            s.config.wanted.effort = Some(e.to_owned());
        }
        if let Some(mode) = body["agent"].as_str().and_then(|a| c.mode_of(a)) {
            s.config.wanted.mode = Some(mode.to_owned());
        }
    }

    /// `POST …/model` and `…/agent`: kept, and with a live session sent now; answered once the
    /// agent has it, so the prompt the app sends next runs with it.
    pub fn choose(&mut self, sid: &str, body: &Value, reply: Reply) {
        if !self.sessions.contains_key(sid) {
            reply.send(Response::error(404, "Session not found")).ok();
            return;
        }
        self.want(sid, body);
        if self.sync_config(sid) {
            reply.send(Response::Empty(204)).ok();
        } else {
            self.defer(Wait::Sync { sid: sid.to_owned() }, reply, SYNC_WAIT);
        }
    }

    /// Sends the picks the agent doesn't run with yet; true when there is nothing to wait for
    /// (all sent, or the session isn't live: its picks go when it is, before its next prompt).
    pub fn sync_config(&mut self, sid: &str) -> bool {
        let Some(ids) = self.catalog().map(|c| c.ids.clone()) else { return true };
        let Some(s) = self.sessions.get(sid) else { return true };
        if s.config.sync == Sync::Sending {
            return false;
        }
        let (Link::Active { acp }, true) = (&s.link, self.agent.ready()) else { return true };
        let acp = acp.clone();
        let Some((id, value)) = s.config.needed(&ids) else { return true };
        if let Some(s) = self.sessions.get_mut(sid) {
            s.config.sync = Sync::Sending;
        }
        let params = json!({ "sessionId": acp, "configId": id, "value": value });
        self.request("session/set_config_option", params, Purpose::Config { sid: sid.to_owned(), id }, Some(std::time::Duration::from_secs(15)));
        false
    }

    pub fn on_config_set(&mut self, sid: &str, id: &str, outcome: Outcome) {
        let ids = self.catalog().map(|c| c.ids.clone()).unwrap_or_default();
        let Some(s) = self.sessions.get_mut(sid) else { return };
        match &outcome {
            Outcome::Answered(Ok(v)) => s.config.current.merge(Picks::read(&v["configOptions"])),
            // A value the agent refuses (a thinking level the model hasn't, say) isn't tried
            // again; the other picks still go.
            other => {
                eprintln!("acp-bridge: setting {id} failed: {other:?}");
                s.config.drop_wish(&ids, id);
            }
        }
        s.config.sync = Sync::Synced;
        // The next pick, or, all sent, the prompt that waited for them.
        if self.sync_config(sid) {
            self.pump(sid);
        }
    }

    pub fn sync_answer(&self, sid: &str, late: bool) -> Option<Response> {
        let synced = self.sessions.get(sid).is_none_or(|s| s.config.sync == Sync::Synced);
        (synced || late).then_some(Response::Empty(204))
    }

    // ---- The catalog as OpenCode's models and agents --------------------------------------------

    /// `GET /api/model`, `/api/agent` and `/api/config`: answered from the catalog once known
    /// (8 s at most), so a first start's pickers open on the agent's own choices and default.
    pub fn catalog_route(&mut self, view: CatalogView, dir: Option<String>, reply: Reply) {
        if self.catalog().is_some() || !(self.agent.ready() || self.agent.pending()) {
            reply.send(Response::ok(self.catalog_answer(view, dir.as_deref()))).ok();
        } else {
            self.defer(Wait::Catalog { view, dir }, reply, CATALOG_WAIT);
        }
    }

    pub fn catalog_answer(&self, view: CatalogView, dir: Option<&str>) -> Value {
        let agents = match view {
            CatalogView::Config => return self.config_documents(),
            CatalogView::Agents => true,
            CatalogView::Models => false,
        };
        let data = match (self.catalog(), agents) {
            // No catalog yet, or one without modes (pi): the agent itself, so the app's picker has
            // one to show rather than falling back to OpenCode's `build`.
            (None, true) => json!([agent_entry(&self.name, &self.title, &format!("{} over the Agent Client Protocol", self.title))]),
            (Some(c), true) if c.modes.is_empty() => json!([agent_entry(&self.name, &self.title, &format!("{} over the Agent Client Protocol", self.title))]),
            (None, false) => json!([model_entry(&self.name, &self.name, &self.title, true, &[])]),
            // The default first: what an untouched picker shows.
            (Some(c), true) => {
                let first = |(v, _, _): &&(String, String, String)| c.defaults.mode.as_deref() != Some(v.as_str());
                let mut modes: Vec<_> = c.modes.iter().collect();
                modes.sort_by_key(first);
                Value::Array(modes.into_iter().map(|(v, n, d)| {
                    let id = c.agent_id(v);
                    let name = permission_id(v).map_or_else(|| n.clone(), |_| opencode_capitalize(&id));
                    agent_entry(&id, &name, d)
                }).collect())
            }
            (Some(c), false) => {
                let first = |(v, _, _): &&(String, String, bool)| c.defaults.model.as_deref() != Some(v.as_str());
                let mut models: Vec<_> = c.models.iter().collect();
                models.sort_by_key(first);
                // Each model at each speed past its own, as a model naming the one it is a speed of.
                let entries = models.into_iter().flat_map(|(v, n, img)| {
                    let mut out = vec![model_entry(&self.name, v, n, *img, &c.efforts)];
                    for speed in c.speeds.iter().skip(1) {
                        let mut faster = model_entry(&self.name, &format!("{v}{AT}{speed}"), n, *img, &c.efforts);
                        faster["experimental"] = json!({ "speed": { "base": v, "id": speed, "faster": true } });
                        out.push(faster);
                    }
                    out
                });
                Value::Array(entries.collect())
            }
        };
        json!({ "location": { "directory": dir.unwrap_or(&self.cwd) }, "data": data })
    }

    /// `GET /api/config`: never the user's OpenCode config (it can hold credentials); one document
    /// naming the agent's default model, as `opencode.json`'s `model` would, so the app's pickers
    /// start on it (`crates/session-view/src/pickers/mod.rs:409-420`).
    pub fn config_documents(&self) -> Value {
        match self.catalog().and_then(|c| Some(c.model_id(c.defaults.model.as_deref()?, c.defaults.speed.as_deref()))) {
            Some(model) => json!([{ "type": "document", "path": "", "info": { "model": format!("{}/{model}", self.name) } }]),
            None => json!([]),
        }
    }
}

/// `Accept edits` from `accept edits`, as the app capitalizes an agent's id.
fn opencode_capitalize(id: &str) -> String {
    let mut chars = id.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

fn agent_entry(id: &str, name: &str, description: &str) -> Value {
    json!({ "id": id, "name": name, "description": description, "mode": "primary", "hidden": false, "permissions": [], "request": { "settings": {}, "headers": {}, "body": {} } })
}

fn model_entry(provider: &str, id: &str, name: &str, images: bool, efforts: &[String]) -> Value {
    let input = if images { json!(["text", "image"]) } else { json!(["text"]) };
    json!({
        "id": id, "modelID": id, "providerID": provider, "type": "chat", "name": name,
        "compatibility": {}, "package": "acp", "settings": {},
        "capabilities": { "tools": true, "input": input, "output": ["text"], "temperature": false },
        "variants": efforts, "time": { "released": 0 },
        "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }],
        "status": "active", "enabled": true, "limit": { "context": crate::payload::CONTEXT, "output": 32_768 },
    })
}