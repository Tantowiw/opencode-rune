//! The `delegate` tool (`docs/acp-delegate-plan.md` §3, §4): one explicit state machine, its
//! effects (HTTP to the bridge, git) run by [`Run::perform`] and their outcomes fed back as events.
//!
//! ```text
//! Validating -Validated-> Preparing -Prepared-> Creating -Created-> Marking -Marked-> Configuring
//! Configuring -Configured-> Verifying -Verified(no mismatch | not strict)-> Prompting -Prompted-> Watching
//! Verifying -Verified(mismatch, strict)-> Failed        any -Failed(why)-> Failed
//! ```
//!
//! The session is marked right after it is made (before its picks), because the bridge lets the
//! delegate token drive only marked sessions. A failure after the session exists leaves it, marked and
//! unprompted, in the app: this token cannot delete a session, and the message says which.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::catalog::{self, Catalog};
use crate::client::{Failure, encode};
use crate::events::Cancel;
use crate::git::{self, Base};
use crate::roles;
use crate::session::{self, Handle, Record};
use crate::status;
use crate::{Hub, ids};

const CREATE: Duration = Duration::from_secs(40);
const PICK: Duration = Duration::from_secs(30);
const QUICK: Duration = Duration::from_secs(15);

/// A `delegate` call's arguments.
pub struct Args {
    pub role: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    pub task: String,
    pub directory: String,
    pub worktree: Option<String>,
    pub title: Option<String>,
    pub strict: bool,
    pub force: bool,
    pub wait: Option<Duration>,
}

fn string(v: &Value, key: &str) -> Result<Option<String>, String> {
    match &v[key] {
        Value::Null => Ok(None),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => Ok(Some(s.trim().to_owned())),
        _ => Err(format!("{key} must be a string")),
    }
}

/// The longest a call may be told to wait: an hour.
pub fn wait_arg(v: &Value) -> Result<Option<Duration>, String> {
    match &v["wait_seconds"] {
        Value::Null => Ok(None),
        n => n.as_f64().filter(|s| *s >= 0.0).map(|s| Some(Duration::from_secs_f64(s.min(3600.0)))).ok_or_else(|| "wait_seconds must be a number of seconds, 0 or more".to_owned()),
    }
}

pub fn parse(v: &Value) -> Result<Args, String> {
    let task = string(v, "task")?.ok_or("task is required: say what to do, which files, how to know it is done, and what not to touch")?;
    let directory = string(v, "directory")?.ok_or("directory is required (an absolute folder)")?;
    Ok(Args {
        role: string(v, "role")?,
        agent: string(v, "agent")?,
        model: string(v, "model")?,
        effort: string(v, "effort")?,
        mode: string(v, "mode")?,
        task,
        directory,
        worktree: string(v, "worktree")?,
        title: string(v, "title")?,
        strict: v["strict"].as_bool().unwrap_or(true),
        force: v["force"].as_bool().unwrap_or(false),
        wait: wait_arg(v)?,
    })
}

/// What a request came to once its role was looked up and its picks checked.
struct Plan {
    agent: String,
    role: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    max_runtime: Option<u64>,
    title: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Validating,
    Preparing,
    Creating,
    Marking,
    Configuring,
    Verifying,
    Prompting,
    Watching,
    Failed,
}

enum Event {
    Validated,
    Prepared,
    Created,
    Marked,
    Configured,
    /// What the session runs with against what was asked: the first difference, if any.
    Verified { mismatch: Option<String> },
    Prompted,
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
enum Effect {
    Validate,
    Prepare,
    Create,
    Mark,
    Configure,
    Verify,
    Prompt,
    Watch,
    Abort(String),
}

fn step(phase: &mut Phase, event: Event, strict: bool) -> Effect {
    let (next, effect) = match (&*phase, event) {
        (_, Event::Failed(why)) => (Phase::Failed, Effect::Abort(why)),
        (Phase::Validating, Event::Validated) => (Phase::Preparing, Effect::Prepare),
        (Phase::Preparing, Event::Prepared) => (Phase::Creating, Effect::Create),
        (Phase::Creating, Event::Created) => (Phase::Marking, Effect::Mark),
        (Phase::Marking, Event::Marked) => (Phase::Configuring, Effect::Configure),
        (Phase::Configuring, Event::Configured) => (Phase::Verifying, Effect::Verify),
        (Phase::Verifying, Event::Verified { mismatch: None }) => (Phase::Prompting, Effect::Prompt),
        (Phase::Verifying, Event::Verified { mismatch: Some(why) }) if strict => (Phase::Failed, Effect::Abort(why)),
        (Phase::Verifying, Event::Verified { mismatch: Some(_) }) => (Phase::Prompting, Effect::Prompt),
        (Phase::Prompting, Event::Prompted) => (Phase::Watching, Effect::Watch),
        (_, _) => (Phase::Failed, Effect::Abort("internal error: a step ran out of order".to_owned())),
    };
    *phase = next;
    effect
}

struct Run<'a> {
    hub: &'a Arc<Hub>,
    args: &'a Args,
    plan: Option<Plan>,
    sid: String,
    prompt_id: String,
    base: Base,
    started_ms: i64,
    /// What the session runs with differently from what was asked (kept when not strict).
    warnings: Vec<String>,
}

/// Runs `delegate`: the Status of the new session when its turn ends, or after `wait_seconds`.
pub fn delegate(hub: &Arc<Hub>, args: &Value, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<Value, String> {
    let args = parse(args)?;
    let deadline = Instant::now() + args.wait.unwrap_or(hub.wait);
    let mut run = Run { hub, args: &args, plan: None, sid: ids::session(), prompt_id: ids::message(), base: Base::default(), started_ms: ids::now_ms(), warnings: Vec::new() };
    let mut phase = Phase::Validating;
    let mut effect = Effect::Validate;
    loop {
        let event = match effect {
            Effect::Abort(why) => return Err(why),
            Effect::Watch => break,
            other => run.perform(&other),
        };
        effect = step(&mut phase, event, args.strict);
    }
    let Some(plan) = run.plan.take() else { return Err("internal error: no plan".to_owned()) };
    let record = Record {
        agent: plan.agent.clone(),
        role: plan.role.clone(),
        directory: args.directory.clone(),
        prompt_id: run.prompt_id.clone(),
        base: run.base.clone(),
        started_ms: run.started_ms,
        max_runtime_minutes: plan.max_runtime,
        requested: json!({ "model": plan.model, "effort": plan.effort, "mode": plan.mode }),
    };
    let handle = Handle { sid: run.sid.clone(), record };
    hub.started.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(handle.clone());
    let waited = session::wait_for(hub, std::slice::from_ref(&handle), deadline, cancel, progress);
    let mut status = match waited.looks.into_iter().next() {
        Some(Ok((facts, turn))) => session::status_json(&handle, &facts, &turn),
        Some(Err(why)) => return Err(why),
        None => return Err("internal error: nothing was looked at".to_owned()),
    };
    if !run.warnings.is_empty() {
        status["warnings"] = run.warnings.clone().into();
    }
    if handle.record.base.git && handle.record.base.was_dirty() && args.worktree.as_deref().unwrap_or("current") == "current" {
        status["note"] = "The folder had uncommitted changes when the work started; they are not counted as the delegate's changes unless it edited those files again.".into();
    }
    Ok(status)
}

impl Run<'_> {
    fn perform(&mut self, effect: &Effect) -> Event {
        let outcome = match effect {
            Effect::Validate => self.validate().map(|()| Event::Validated),
            Effect::Prepare => {
                self.base = git::capture(&self.args.directory);
                Ok(Event::Prepared)
            }
            Effect::Create => self.create().map(|()| Event::Created),
            Effect::Mark => self.mark().map(|()| Event::Marked),
            Effect::Configure => self.configure().map(|()| Event::Configured),
            Effect::Verify => self.verify().map(|mismatch| Event::Verified { mismatch }),
            Effect::Prompt => self.prompt().map(|()| Event::Prompted),
            Effect::Watch | Effect::Abort(_) => Err("internal error".to_owned()),
        };
        outcome.unwrap_or_else(Event::Failed)
    }

    fn agent(&self) -> String {
        self.plan.as_ref().map(|p| p.agent.clone()).unwrap_or_default()
    }

    /// A call to the bridge, its failure in words; the session left over said when it exists.
    fn call<T>(&self, what: &str, call: impl Fn(&crate::client::Endpoint) -> Result<T, Failure>) -> Result<T, String> {
        let agent = self.agent();
        self.hub.discovery.call(&agent, call).map_err(|f| {
            let why = session::explain(self.hub, &agent, &f);
            let left = if self.plan.is_some() && what != "create" { format!(" (session {} was made and left unprompted)", self.sid) } else { String::new() };
            format!("{what}: {why}{left}")
        })
    }

    fn validate(&mut self) -> Result<(), String> {
        let a = self.args;
        if !Path::new(&a.directory).is_absolute() || !Path::new(&a.directory).is_dir() {
            return Err(format!("directory must be an absolute path to an existing folder, not {}", a.directory));
        }
        let explicit = a.agent.is_some() || a.model.is_some() || a.effort.is_some() || a.mode.is_some();
        if a.role.is_some() && explicit {
            return Err("give a role, or agent with model, effort and mode, not both".to_owned());
        }
        let wanted = self.pick_role(explicit)?;
        let worktree = a.worktree.clone().or_else(|| wanted.as_ref().map(|r| r.worktree.clone())).unwrap_or_else(|| "current".to_owned());
        match worktree.as_str() {
            "current" => {}
            "new" => return Err("worktree: new is not available yet; pass worktree: \"current\" to work in the folder itself".to_owned()),
            other => return Err(format!("worktree must be current or new, not {other}")),
        }
        let (agent, role, model, effort, mode, max_runtime, max_parallel) = match wanted {
            Some(r) => (r.agent.clone(), Some(r.name.clone()), r.model.clone(), r.effort.clone(), r.mode.clone(), r.max_runtime_minutes, r.max_parallel),
            None => (a.agent.clone().ok_or("agent is required when no role is given")?, None, a.model.clone(), a.effort.clone(), a.mode.clone(), None, None),
        };
        let (endpoint, info) = self.hub.discovery.connect(&agent)?;
        if info["acp"]["one_session"].as_bool().unwrap_or(endpoint.one_session) && !a.force {
            let busy = endpoint.get("/api/session/active", QUICK).ok().and_then(|v| v["data"].as_object().map(|o| o.len())).unwrap_or(0);
            if busy > 0 {
                return Err(format!(
                    "{} runs one session at a time and {busy} is running: opening another would stop it (it may be yours). Wait for it, or pass force: true.",
                    endpoint.title
                ));
            }
        }
        let catalog = catalog::fetch(&endpoint, &agent, Some(&a.directory)).map_err(|f| session::explain(self.hub, &agent, &f))?;
        let model = model.map(|m| check_model(&catalog, &agent, &m)).transpose()?;
        // The thinking levels the bridge lists are those of the model it saw last, not of the one asked
        // for: a level it does not list may still be right, so it is not refused here. The verification
        // after the pick is the check (a level the session does not end up with stops the delegation).
        let mode = mode.map(|m| check_mode(&catalog, &agent, &m)).transpose()?;
        if let (Some(role), Some(max)) = (&role, max_parallel) {
            let running = self.running_in(role);
            if running >= max {
                return Err(format!("role {role} already has {running} running (max_parallel {max}): wait for one to finish"));
            }
        }
        let title = a.title.clone().unwrap_or_else(|| a.task.lines().next().unwrap_or("").to_owned());
        self.plan = Some(Plan { agent, role, model, effort, mode, max_runtime, title: status::cut(title.trim(), 80) });
        Ok(())
    }

    /// The role asked for (or the default one), valid against what is running.
    fn pick_role(&self, explicit: bool) -> Result<Option<roles::Role>, String> {
        if explicit {
            return Ok(None);
        }
        let path = self.hub.roles_path.clone().or_else(roles::default_path).ok_or("no home folder to read agent-roles.json from")?;
        let all = roles::load(&path, Some(&self.args.directory));
        let name = self.args.role.clone().or_else(|| all.default_role.clone()).ok_or("name a role, or an agent: the roles file has no default_role")?;
        let Some(role) = all.roles.iter().find(|r| r.name == name) else {
            let known: Vec<&str> = all.roles.iter().map(|r| r.name.as_str()).collect();
            return Err(format!("no role {name}; roles: {}", known.join(", ")));
        };
        if !role.enabled {
            return Err(format!("role {name} is switched off for this project"));
        }
        Ok(Some(role.clone()))
    }

    /// Delegations of this server for `role` whose turn is not over.
    fn running_in(&self, role: &str) -> u64 {
        let started = self.hub.started.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        started.iter().filter(|h| h.record.role.as_deref() == Some(role)).filter(|h| session::look(self.hub, h).is_ok_and(|(_, t)| !t.state.done())).count() as u64
    }

    fn create(&mut self) -> Result<(), String> {
        let body = json!({ "id": self.sid, "location": { "directory": self.args.directory } });
        // A `session/new` that is slow answers 503; the same id again is the same session.
        let mut last = String::new();
        for attempt in 0..3 {
            match self.call("create", |e| e.post("/api/session", &body, CREATE)) {
                Ok(_) => return Ok(()),
                Err(why) if why.contains("503") && attempt < 2 => {
                    last = why;
                    std::thread::sleep(Duration::from_secs(2));
                }
                Err(why) => return Err(why),
            }
        }
        Err(last)
    }

    fn mark(&mut self) -> Result<(), String> {
        let Some(plan) = &self.plan else { return Err("internal error: no plan".to_owned()) };
        let record = Record {
            agent: plan.agent.clone(),
            role: plan.role.clone(),
            directory: self.args.directory.clone(),
            prompt_id: self.prompt_id.clone(),
            base: self.base.clone(),
            started_ms: self.started_ms,
            max_runtime_minutes: plan.max_runtime,
            requested: json!({ "model": plan.model, "effort": plan.effort, "mode": plan.mode }),
        };
        let body = json!({ "sid": self.sid, "title": plan.title, "record": record.to_json() });
        self.call("mark", |e| e.post("/acp/delegate/mark", &body, QUICK)).map(|_| ())
    }

    /// The model, effort and mode asked for, set in one call (nothing is sent when none was asked).
    fn configure(&mut self) -> Result<(), String> {
        let Some(plan) = &self.plan else { return Err("internal error: no plan".to_owned()) };
        let mut body = json!({});
        if plan.model.is_some() || plan.effort.is_some() {
            body["model"] = json!({});
            if let Some(m) = &plan.model {
                body["model"]["id"] = m.clone().into();
            }
            if let Some(e) = &plan.effort {
                body["model"]["variant"] = e.clone().into();
            }
        }
        if let Some(mode) = &plan.mode {
            body["agent"] = mode.clone().into();
        }
        if body.as_object().is_some_and(serde_json::Map::is_empty) {
            return Ok(());
        }
        let path = format!("/api/session/{}/model", encode(&self.sid));
        self.call("pick", |e| e.post(&path, &body, PICK)).map(|_| ())
    }

    /// The bridge drops a pick it does not know, one the agent refuses, and any before it has the
    /// agent's catalog without a word: what the session runs with is read back and compared.
    fn verify(&mut self) -> Result<Option<String>, String> {
        let path = format!("/api/session/{}", encode(&self.sid));
        let info = self.call("verify", |e| e.get(&path, QUICK))?["data"].clone();
        let Some(plan) = &self.plan else { return Err("internal error: no plan".to_owned()) };
        let effective = status::effective(&info);
        let checks = [("model", &plan.model, &effective["model"]), ("effort", &plan.effort, &effective["effort"]), ("mode", &plan.mode, &effective["mode"])];
        let mismatches: Vec<String> =
            checks.iter().filter_map(|(what, asked, got)| asked.as_deref().filter(|a| got.as_str() != Some(*a)).map(|a| format!("{what}: asked for {a}, the session runs {}", got.as_str().unwrap_or("something unknown")))).collect();
        if mismatches.is_empty() {
            return Ok(None);
        }
        let why = format!("{} (session {} was made and left unprompted; pass strict: false to run anyway)", mismatches.join("; "), self.sid);
        self.warnings = mismatches;
        Ok(Some(why))
    }

    fn prompt(&mut self) -> Result<(), String> {
        let path = format!("/api/session/{}/prompt", encode(&self.sid));
        let body = json!({ "id": self.prompt_id, "text": self.args.task });
        self.call("prompt", |e| e.post(&path, &body, QUICK)).map(|_| ())
    }
}

/// The catalog's id for the model asked for, or the models there are.
fn check_model(c: &Catalog, agent: &str, asked: &str) -> Result<String, String> {
    roles::resolve_model(&c.for_roles(), agent, asked).ok_or_else(|| {
        let known: Vec<&str> = c.models.iter().map(|m| m.id.as_str()).take(12).collect();
        format!("model {asked} is not one of {agent}'s (first {}: {}; list_agents has them all)", known.len(), known.join(", "))
    })
}

fn check_mode(c: &Catalog, agent: &str, asked: &str) -> Result<String, String> {
    roles::resolve_mode(&c.for_roles(), asked).ok_or_else(|| {
        if c.modes.is_empty() {
            format!("{agent} has no modes; leave mode out")
        } else {
            format!("mode {asked} is not one of {agent}'s: {}", c.modes.iter().map(|m| m.0.as_str()).collect::<Vec<_>>().join(", "))
        }
    })
}
