//! What an agent offers (`GET /api/model`, `/api/agent` of its bridge) and how it is running
//! (`GET /acp/status`, `GET /api/session/active`): the answer to `list_agents`, and what a
//! delegation's model, effort and mode are checked against.

use std::time::Duration;

use serde_json::{Value, json};

use crate::client::{Endpoint, Failure};
use crate::roles;

/// A bridge answers a catalog read within 8 s of its agent starting; the call may wait for that.
const READ: Duration = Duration::from_secs(20);

pub struct Model {
    pub id: String,
    pub name: String,
    /// The thinking levels. The bridge lists one set for all models: whether a model takes a level
    /// is the agent's to say, which a delegation finds out when it verifies what it asked for.
    pub efforts: Vec<String>,
}

pub struct Catalog {
    pub models: Vec<Model>,
    /// `(id, name)` of each mode; empty for an agent with none (pi).
    pub modes: Vec<(String, String)>,
    /// The first of each: the bridge lists the agent's own default first.
    pub default_model: Option<String>,
    pub default_mode: Option<String>,
}

/// Reads the catalog of the bridge behind `endpoint` (`agent` is its id, for telling an agent with no
/// modes from one with several).
pub fn fetch(endpoint: &Endpoint, agent: &str, directory: Option<&str>) -> Result<Catalog, Failure> {
    let query = directory.map_or_else(String::new, |d| format!("?location[directory]={}", crate::client::encode(d)));
    let models = endpoint.get(&format!("/api/model{query}"), READ)?;
    let agents = endpoint.get(&format!("/api/agent{query}"), READ)?;
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_owned();
    let models: Vec<Model> = models["data"]
        .as_array()
        .into_iter()
        .flatten()
        // Each speed past a model's own is listed as a model of its own (`x@fast`): they are picks too.
        .map(|m| Model { id: text(m, "id"), name: text(m, "name"), efforts: m["variants"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect() })
        .collect();
    let modes: Vec<(String, String)> = agents["data"].as_array().into_iter().flatten().map(|a| (text(a, "id"), text(a, "name"))).filter(|(id, _)| !id.is_empty()).collect();
    // An agent without modes lists itself as the one agent: that is no mode to pick.
    let modes = if modes.len() == 1 && modes[0].0 == agent { Vec::new() } else { modes };
    Ok(Catalog { default_model: models.first().map(|m| m.id.clone()), default_mode: modes.first().map(|m| m.0.clone()), models, modes })
}

impl Catalog {
    /// The same lists as plain ids, for [`roles`].
    pub fn for_roles(&self, info: &Value) -> roles::Catalog {
        let mut efforts: Vec<String> = Vec::new();
        for e in self.models.iter().flat_map(|m| m.efforts.iter()) {
            if !efforts.contains(e) {
                efforts.push(e.clone());
            }
        }
        let policy = &info["acp"]["delegate"];
        roles::Catalog {
            models: self.models.iter().map(|m| m.id.clone()).collect(),
            efforts,
            modes: self.modes.iter().map(|m| m.0.clone()).collect(),
            allowed_modes: policy["allowed_modes"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
            modeless_allowed: policy["modeless_allowed"].as_bool().unwrap_or(false),
            policy_file: policy["policy_file"].as_str().unwrap_or("delegate-policy.json").to_owned(),
        }
    }
}

/// One `list_agents` entry.
pub fn entry(endpoint: &Endpoint, info: &Value) -> Value {
    let status = endpoint.get("/acp/status", READ).unwrap_or(Value::Null);
    let busy = endpoint.get("/api/session/active", READ).ok().and_then(|v| v["data"].as_object().map(|o| o.len())).unwrap_or(0);
    let mut out = json!({
        "agent": endpoint.name, "title": endpoint.title, "state": status["state"], "one_session": info["acp"]["one_session"].as_bool().unwrap_or(endpoint.one_session),
        "busy": busy > 0, "running_sessions": busy,
    });
    if let Some(message) = status["message"].as_str() {
        out["message"] = message.into();
    }
    match fetch(endpoint, &endpoint.name, None) {
        Ok(c) => {
            // A model at Devin's fast speed is listed as `<id>@fast`: here it is a flag on the model, and
            // the thinking levels are said once when every model has the same.
            let fast = |m: &Model| c.models.iter().any(|o| o.id == format!("{}@fast", m.id));
            let same = c.models.iter().all(|m| m.efforts == c.models[0].efforts);
            if same && let Some(first) = c.models.first() {
                out["efforts"] = json!(first.efforts);
            }
            out["models"] = c
                .models
                .iter()
                .filter(|m| !m.id.ends_with("@fast"))
                .map(|m| {
                    let mut v = json!({ "id": m.id, "name": m.name });
                    if fast(m) {
                        v["fast"] = true.into();
                    }
                    if !same {
                        v["efforts"] = json!(m.efforts);
                    }
                    v
                })
                .collect();
            out["default_model"] = json!(c.default_model);
            // Only the modes the user's delegation policy allows are offered (the bridge refuses the rest).
            let allowed = info["acp"]["delegate"]["allowed_modes"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>());
            out["modes"] = c.modes.iter().filter(|(id, _)| allowed.as_ref().is_none_or(|a| a.contains(&id.as_str()))).map(|(id, name)| json!({ "id": id, "name": name })).collect();
            let default_ok = c.default_mode.as_deref().is_some_and(|d| allowed.as_ref().is_none_or(|a| a.contains(&d)));
            out["default_mode"] = json!(c.default_mode.as_deref().filter(|_| default_ok));
            let delegable = allowed.is_some() || info["acp"]["delegate"]["modeless_allowed"] == true;
            out["delegation"] = json!({ "allowed": delegable, "policy_file": info["acp"]["delegate"]["policy_file"] });
            if !delegable {
                out["delegation"]["why"] = "this agent has no permission modes (it never asks before it writes or runs a command): allow it in the policy file (allow_modeless) to delegate to it".into();
            } else if !default_ok && !c.modes.is_empty() {
                out["delegation"]["why"] = "the agent's default mode is above the policy's ceiling: pass one of modes".into();
            }
        }
        Err(f) => out["catalog_error"] = f.message().into(),
    }
    out
}
