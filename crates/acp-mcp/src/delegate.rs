//! The `delegate` tool (`docs/acp-delegate-plan.md` §3, §3b, §4): one explicit state machine, its
//! effects (HTTP to the bridge, git) run by [`Run::perform`] and their outcomes fed back as events. Each
//! phase carries what it needs, so there is no state outside it.
//!
//! ```text
//! Validating -Validated(plan)-> Preparing -Prepared(job)-> Creating -Created-> Marking -Marked-> Configuring
//! Configuring -Configured-> Verifying -Verified(no mismatch | not strict)-> Prompting -Prompted-> Watching
//! Verifying -Verified(mismatch, strict)-> Failed        any -Failed(why)-> Failed
//! ```
//!
//! The session is marked right after it is made (before its picks), because the bridge lets the
//! delegate token drive only marked sessions. A failure after the session exists leaves it, marked and
//! unprompted, in the app: this token cannot delete a session, so the error says which. A worktree made
//! for it that nothing used is removed again.

use std::path::Path;
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::catalog::{self, Catalog};
use crate::client::{Failure, encode};
use crate::events::Cancel;
use crate::git::{self, Base, Worktree};
use crate::roles;
use crate::session::{self, Handle, Record};
use crate::status;
use crate::{Hub, ids};

const CREATE: Duration = Duration::from_secs(40);
const PICK: Duration = Duration::from_secs(30);
const QUICK: Duration = Duration::from_secs(15);
/// Setting a delegation up (create, picks, mark, prompt) gets at least this long, whatever `wait_seconds`
/// says of the wait for the answer.
const SETUP: Duration = Duration::from_secs(45);
/// How much of the task a record keeps (for a review to hand on).
const TASK_KEPT: usize = 8000;

/// A `delegate` call's arguments.
#[derive(Clone)]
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
    /// A review's disposable worktree (the session works in it) and what it records of the review.
    pub sandbox: Option<Worktree>,
    pub review: Option<Value>,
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
        sandbox: None,
        review: None,
    })
}

/// What a request came to once its role was looked up and its picks checked.
#[derive(Clone)]
struct Plan {
    agent: String,
    role: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    max_runtime: Option<u64>,
    title: String,
    /// Work in a worktree of its own.
    new_worktree: bool,
}

/// A plan with where the work starts and where it happens.
#[derive(Clone)]
struct Job {
    plan: Plan,
    base: Base,
    worktree: Option<Worktree>,
    /// The folder the session works in (the worktree's, when it has one).
    directory: String,
}

#[derive(Clone)]
enum Phase {
    Validating,
    Preparing,
    Creating(Job),
    Marking(Job),
    Configuring(Job),
    Verifying(Job),
    Prompting(Job),
    Watching,
    Failed,
}

enum Event {
    Validated(Plan),
    Prepared(Job),
    Created,
    Marked,
    Configured,
    /// What the session runs with against what was asked: the first difference, if any.
    Verified { mismatch: Option<String> },
    Prompted,
    Failed(String),
}

enum Effect {
    Validate,
    Prepare(Plan),
    Create(Job),
    Mark(Job),
    Configure(Job),
    Verify(Job),
    Prompt(Job),
    Watch,
    /// Ends it: `session` says a session may exist; `job` the work it had made; `discard` that its
    /// worktree was never used (the prompt did not go) and is given back.
    Abort { why: String, session: bool, job: Option<Job>, discard: bool },
}

impl Phase {
    /// Whether a session may exist in this phase, the job it has, and whether its worktree is still
    /// unused (not once the prompt may have gone).
    fn exposure(&self) -> (bool, Option<Job>, bool) {
        match self {
            Phase::Creating(j) | Phase::Marking(j) | Phase::Configuring(j) | Phase::Verifying(j) => (true, Some(j.clone()), true),
            Phase::Prompting(j) => (true, Some(j.clone()), false),
            Phase::Validating | Phase::Preparing | Phase::Watching | Phase::Failed => (false, None, false),
        }
    }
}

fn step(phase: &mut Phase, event: Event, strict: bool) -> Effect {
    let old = std::mem::replace(phase, Phase::Failed);
    let (next, effect) = match (old.clone(), event) {
        (old, Event::Failed(why)) => {
            let (session, job, discard) = old.exposure();
            (Phase::Failed, Effect::Abort { why, session, job, discard })
        }
        (Phase::Validating, Event::Validated(plan)) => (Phase::Preparing, Effect::Prepare(plan)),
        (Phase::Preparing, Event::Prepared(job)) => (Phase::Creating(job.clone()), Effect::Create(job)),
        (Phase::Creating(job), Event::Created) => (Phase::Marking(job.clone()), Effect::Mark(job)),
        (Phase::Marking(job), Event::Marked) => (Phase::Configuring(job.clone()), Effect::Configure(job)),
        (Phase::Configuring(job), Event::Configured) => (Phase::Verifying(job.clone()), Effect::Verify(job)),
        (Phase::Verifying(job), Event::Verified { mismatch: None }) => (Phase::Prompting(job.clone()), Effect::Prompt(job)),
        (Phase::Verifying(job), Event::Verified { mismatch: Some(why) }) => {
            if strict {
                (Phase::Failed, Effect::Abort { why, session: true, job: Some(job), discard: true })
            } else {
                (Phase::Prompting(job.clone()), Effect::Prompt(job))
            }
        }
        (Phase::Prompting(_), Event::Prompted) => (Phase::Watching, Effect::Watch),
        (_, _) => (Phase::Failed, Effect::Abort { why: "internal error: a step ran out of order".to_owned(), session: false, job: None, discard: false }),
    };
    *phase = next;
    effect
}

/// A delegation that did not go through: why, whether a session may exist, and its id.
pub struct Abort {
    pub why: String,
    pub session: Option<String>,
    pub worktree: Option<Worktree>,
}

impl Abort {
    pub fn message(&self) -> String {
        let mut out = self.why.clone();
        if let Some(sid) = &self.session {
            out.push_str(&format!(" (session {sid} was made and left unprompted)"));
        }
        if let Some(w) = &self.worktree {
            out.push_str(&format!(" (worktree {} was made and is left)", w.path));
        }
        out
    }

    fn plain(why: impl Into<String>) -> Abort {
        Abort { why: why.into(), session: None, worktree: None }
    }
}

struct Run<'a> {
    hub: &'a Arc<Hub>,
    args: &'a Args,
    cancel: &'a Cancel,
    sid: String,
    prompt_id: String,
    started_ms: i64,
    setup_deadline: Instant,
    /// What the session runs with differently from what was asked (kept when not strict).
    warnings: Vec<String>,
    /// Held while a role with `max_parallel` is being checked and started.
    gate: Option<MutexGuard<'a, ()>>,
}

/// Runs `delegate`: the Status of the new session when its turn ends, or after `wait_seconds`.
pub fn delegate(hub: &Arc<Hub>, args: &Value, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<Value, String> {
    run(hub, &parse(args)?, cancel, progress).map_err(|a| a.message())
}

/// The same for parsed arguments (a review's too).
pub fn run(hub: &Arc<Hub>, args: &Args, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<Value, Abort> {
    let budget = args.wait.unwrap_or(hub.wait);
    let deadline = Instant::now() + budget;
    let mut run = Run {
        hub,
        args,
        cancel,
        sid: ids::session(),
        prompt_id: ids::message(),
        started_ms: ids::now_ms(),
        setup_deadline: Instant::now() + budget.max(SETUP),
        warnings: Vec::new(),
        gate: None,
    };
    let mut phase = Phase::Validating;
    let mut effect = Effect::Validate;
    let mut job: Option<Job> = None;
    loop {
        let event = match effect {
            Effect::Abort { why, session, job: unused, discard } => {
                // A worktree made for this delegation that nothing used goes back; one the prompt may have
                // reached is named, not removed.
                let worktree = unused.and_then(|j| j.worktree).filter(|_| args.sandbox.is_none());
                let left = match worktree {
                    Some(w) if discard => {
                        git::discard(&w);
                        None
                    }
                    other => other,
                };
                return Err(Abort { why, session: session.then(|| run.sid.clone()), worktree: left });
            }
            Effect::Watch => break,
            Effect::Prepare(ref plan) => {
                let made = run.prepare(plan);
                if let Ok(j) = &made {
                    job = Some(j.clone());
                }
                made.map_or_else(Event::Failed, Event::Prepared)
            }
            other => run.perform(&other),
        };
        effect = step(&mut phase, event, args.strict);
    }
    // The prompt is with the bridge: the slot is taken, the next delegation may check its own.
    run.gate = None;
    let Some(job) = job else { return Err(Abort::plain("internal error: no job")) };
    let record = Record {
        agent: job.plan.agent.clone(),
        role: job.plan.role.clone(),
        directory: job.directory.clone(),
        prompt_id: run.prompt_id.clone(),
        base: job.base.clone(),
        started_ms: run.started_ms,
        max_runtime_minutes: job.plan.max_runtime,
        requested: json!({ "model": job.plan.model, "effort": job.plan.effort, "mode": job.plan.mode }),
        task: args.task.chars().take(TASK_KEPT).collect(),
        worktree: job.worktree.clone(),
        review: args.review.clone(),
    };
    let handle = Handle { sid: run.sid.clone(), record };
    hub.remember(&handle);
    let waited = session::wait_for(hub, std::slice::from_ref(&handle), deadline, cancel, progress);
    let mut status = match waited.looks.into_iter().next() {
        Some(Ok((facts, turn))) => session::status_json(&handle, &facts, &turn),
        Some(Err(why)) => return Err(Abort { why, session: Some(run.sid.clone()), worktree: None }),
        None => return Err(Abort::plain("internal error: nothing was looked at")),
    };
    if !run.warnings.is_empty() {
        status["warnings"] = run.warnings.clone().into();
    }
    if let Some(w) = job.worktree.as_ref().filter(|_| args.sandbox.is_none()) {
        status["worktree_note"] = format!(
            "The work is in a worktree on branch {} based on HEAD: uncommitted changes and ignored files (.env, node_modules, target/) are not in it, so a build starts cold. The delegate's changes are only on that branch once committed: unless the task told it to commit, commit them in the worktree yourself. Nothing is merged for you: review it, then merge the branch in {} (git merge, or cherry-pick), then worktree_remove (it refuses while the worktree is dirty or the branch unmerged).",
            w.branch.as_deref().unwrap_or("(detached)"),
            w.parent
        )
        .into();
    }
    Ok(status)
}

impl<'a> Run<'a> {
    /// The time left to set up, for one call (at least a second, so a call is never made with none).
    fn left(&self, cap: Duration) -> Result<Duration, String> {
        let left = self.setup_deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("ran out of time setting the delegation up".to_owned());
        }
        Ok(cap.min(left).max(Duration::from_secs(1)))
    }

    fn perform(&mut self, effect: &Effect) -> Event {
        let outcome = match effect {
            Effect::Validate => self.validate().map(Event::Validated),
            Effect::Create(job) => self.create(job).map(|()| Event::Created),
            Effect::Mark(job) => self.mark(job).map(|()| Event::Marked),
            Effect::Configure(job) => self.configure(&job.plan).map(|()| Event::Configured),
            Effect::Verify(job) => self.verify(&job.plan).map(|mismatch| Event::Verified { mismatch }),
            Effect::Prompt(job) => self.prompt(job).map(|()| Event::Prompted),
            Effect::Prepare(_) | Effect::Watch | Effect::Abort { .. } => Err("internal error".to_owned()),
        };
        outcome.unwrap_or_else(Event::Failed)
    }

    /// A call to `agent`'s bridge within the time left to set up; its failure in words.
    fn call<T>(&self, agent: &str, what: &str, cap: Duration, call: impl Fn(&crate::client::Endpoint, Duration) -> Result<T, Failure>) -> Result<T, String> {
        let timeout = self.left(cap)?;
        self.hub.discovery.call(agent, |e| call(e, timeout)).map_err(|f| format!("{what}: {}", session::explain(self.hub, agent, &f)))
    }

    fn validate(&mut self) -> Result<Plan, String> {
        let a = self.args;
        let hub = self.hub;
        if !Path::new(&a.directory).is_absolute() || !Path::new(&a.directory).is_dir() {
            return Err(format!("directory must be an absolute path to an existing folder, not {}", a.directory));
        }
        let explicit = a.agent.is_some() || a.model.is_some() || a.effort.is_some() || a.mode.is_some();
        if a.role.is_some() && explicit {
            return Err("give a role, or agent with model, effort and mode, not both".to_owned());
        }
        let path = hub.roles_path.clone().or_else(roles::default_path).ok_or("no home folder to read agent-roles.json from")?;
        let all = roles::load(&path, Some(&a.directory));
        let wanted = if explicit { None } else { Some(pick_role(&all, a.role.as_deref())?) };
        // A role switched off for this project is no way in by naming its agent either.
        if let Some(agent) = a.agent.as_deref().filter(|_| wanted.is_none())
            && let Some(off) = all.disabled(agent)
        {
            return Err(format!("role {} (which uses {agent}) is switched off for this project, so {agent} is not to be delegated to here", off.name));
        }
        let worktree = if a.sandbox.is_some() { "current".to_owned() } else { a.worktree.clone().or_else(|| wanted.as_ref().map(|r| r.worktree.clone())).unwrap_or_else(|| "current".to_owned()) };
        let new_worktree = match worktree.as_str() {
            "current" => false,
            "new" => true,
            other => return Err(format!("worktree must be current or new, not {other}")),
        };
        let (agent, role, model, effort, mode, max_runtime, max_parallel) = match wanted {
            Some(r) => (r.agent.clone(), Some(r.name.clone()), r.model.clone(), r.effort.clone(), r.mode.clone(), r.max_runtime_minutes, r.max_parallel),
            None => (a.agent.clone().ok_or("agent is required when no role is given")?, None, a.model.clone(), a.effort.clone(), a.mode.clone(), None, None),
        };
        // One delegation at a time checks a role's room and takes it (until its prompt is sent).
        if max_parallel.is_some() {
            self.gate = Some(hub.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        }
        let (endpoint, info) = hub.discovery.connect(&agent)?;
        let policy = &info["acp"]["delegate"];
        let allowed: Option<Vec<&str>> = policy["allowed_modes"].as_array().map(|m| m.iter().filter_map(Value::as_str).collect());
        let file = policy["policy_file"].as_str().unwrap_or("delegate-policy.json");
        if allowed.is_none() && policy["modeless_allowed"] != true {
            return Err(format!("{} has no permission modes (it never asks before it writes or runs a command), so the user's delegation policy refuses it. The user can allow it in {file} (allow_modeless).", endpoint.title));
        }
        if info["acp"]["one_session"].as_bool().unwrap_or(endpoint.one_session) && !a.force {
            // Fails closed: when the running sessions cannot be read, another is not opened under one.
            let active = hub.discovery.call(&agent, |e| e.get("/api/session/active", QUICK)).map_err(|f| format!("{} runs one session at a time and its running sessions could not be read ({}): not opening another. Pass force: true to open it anyway.", endpoint.title, f.message()))?;
            let busy = active["data"].as_object().map_or(0, serde_json::Map::len);
            if busy > 0 {
                return Err(format!("{} runs one session at a time and {busy} is running: opening another would stop it (it may be yours). Wait for it, or pass force: true.", endpoint.title));
            }
        }
        let catalog = catalog::fetch(&endpoint, &agent, Some(&a.directory)).map_err(|f| session::explain(hub, &agent, &f))?;
        let model = model.map(|m| check_model(&catalog, &agent, &m)).transpose()?;
        // The thinking levels the bridge lists are those of the model it saw last, not of the one asked
        // for: a level it does not list may still be right, so it is not refused here. The verification
        // after the pick is the check (a level the session does not end up with stops the delegation).
        let mode = mode.map(|m| check_mode(&catalog, &agent, &m)).transpose()?;
        if let (Some(allowed), Some(mode)) = (&allowed, &mode)
            && !allowed.contains(&mode.as_str())
        {
            return Err(format!("mode {mode} is above the user's delegation policy for {agent} (allowed: {}). The user can raise the ceiling in {file}.", allowed.join(", ")));
        }
        if let (Some(allowed), None, Some(default)) = (&allowed, &mode, &catalog.default_mode)
            && !allowed.contains(&default.as_str())
        {
            return Err(format!("{agent}'s default mode ({default}) is above the user's delegation policy: pass mode, one of {}. The ceiling is in {file}.", allowed.join(", ")));
        }
        if let (Some(role), Some(max)) = (&role, max_parallel) {
            let running = self.running_in(&agent, role)?;
            if running >= max {
                return Err(format!("role {role} already has {running} running (max_parallel {max}): wait for one to finish"));
            }
        }
        let title = a.title.clone().unwrap_or_else(|| a.task.lines().next().unwrap_or("").to_owned());
        Ok(Plan { agent, role, model, effort, mode, max_runtime, title: status::cut(title.trim(), 80), new_worktree })
    }

    /// Delegations of `role` that are running now, by the bridge's own list (so after a restart of this
    /// server too).
    fn running_in(&self, agent: &str, role: &str) -> Result<u64, String> {
        let list = self.hub.discovery.call(agent, |e| e.get("/acp/delegate", QUICK)).map_err(|f| format!("could not count the {role} delegations: {}", f.message()))?;
        let active = self.hub.discovery.call(agent, |e| e.get("/api/session/active", QUICK)).map_err(|f| format!("could not count the {role} delegations: {}", f.message()))?;
        let running = active["data"].as_object();
        Ok(list["data"].as_array().into_iter().flatten().filter(|d| d["record"]["role"] == role).filter(|d| d["session_id"].as_str().is_some_and(|s| running.is_some_and(|r| r.contains_key(s)))).count() as u64)
    }

    /// Where the work starts: in the folder, or in a worktree made for it, or in the review's.
    fn prepare(&mut self, plan: &Plan) -> Result<Job, String> {
        let a = self.args;
        let (worktree, directory) = match (&a.sandbox, plan.new_worktree) {
            (Some(w), _) => (Some(w.clone()), w.path.clone()),
            (None, true) => {
                let name = git::slug(&plan.title, &self.prompt_id.chars().rev().take(6).collect::<String>().to_lowercase());
                let wt = git::add_branch(&a.directory, &name)?;
                // The same place in the worktree as asked for in the repository.
                let inside = Path::new(&a.directory).strip_prefix(&wt.parent).ok().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
                let dir = inside.map_or_else(|| wt.path.clone(), |p| Path::new(&wt.path).join(p).to_string_lossy().into_owned());
                (Some(wt), dir)
            }
            (None, false) => (None, a.directory.clone()),
        };
        Ok(Job { plan: plan.clone(), base: git::capture(&directory), worktree, directory })
    }

    fn create(&mut self, job: &Job) -> Result<(), String> {
        let body = json!({ "id": self.sid, "location": { "directory": job.directory } });
        // A `session/new` that is slow answers 503; the same id again is the same session.
        let mut last = String::new();
        for attempt in 0..3 {
            let timeout = self.left(CREATE)?;
            match self.hub.discovery.call(&job.plan.agent, |e| e.post("/api/session", &body, timeout)) {
                Ok(_) => return Ok(()),
                Err(Failure::Http { status: 503, message }) if attempt < 2 => {
                    last = message;
                    std::thread::sleep(Duration::from_secs(2));
                }
                Err(f) => return Err(format!("create: {}", session::explain(self.hub, &job.plan.agent, &f))),
            }
        }
        Err(format!("create: the bridge said 503: {last}"))
    }

    fn record(&self, job: &Job) -> Record {
        Record {
            agent: job.plan.agent.clone(),
            role: job.plan.role.clone(),
            directory: job.directory.clone(),
            prompt_id: self.prompt_id.clone(),
            base: job.base.clone(),
            started_ms: self.started_ms,
            max_runtime_minutes: job.plan.max_runtime,
            requested: json!({ "model": job.plan.model, "effort": job.plan.effort, "mode": job.plan.mode }),
            task: self.args.task.chars().take(TASK_KEPT).collect(),
            worktree: job.worktree.clone(),
            review: self.args.review.clone(),
        }
    }

    fn mark(&mut self, job: &Job) -> Result<(), String> {
        let body = json!({ "sid": self.sid, "title": job.plan.title, "record": self.record(job).to_json() });
        self.call(&job.plan.agent, "mark", QUICK, |e, t| e.post("/acp/delegate/mark", &body, t)).map(|_| ())
    }

    /// The model, effort and mode asked for, set in one call (nothing is sent when none was asked).
    fn configure(&mut self, plan: &Plan) -> Result<(), String> {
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
        self.call(&plan.agent, "pick", PICK, |e, t| e.post(&path, &body, t)).map(|_| ())
    }

    /// The bridge drops a pick it does not know, one the agent refuses, and any before it has the
    /// agent's catalog without a word: what the session runs with is read back and compared.
    fn verify(&mut self, plan: &Plan) -> Result<Option<String>, String> {
        let path = format!("/api/session/{}", encode(&self.sid));
        let info = self.call(&plan.agent, "verify", QUICK, |e, t| e.get(&path, t))?["data"].clone();
        let effective = status::effective(&info);
        let checks = [("model", &plan.model, &effective["model"]), ("effort", &plan.effort, &effective["effort"]), ("mode", &plan.mode, &effective["mode"])];
        let mismatches: Vec<String> =
            checks.iter().filter_map(|(what, asked, got)| asked.as_deref().filter(|a| got.as_str() != Some(*a)).map(|a| format!("{what}: asked for {a}, the session runs {}", got.as_str().unwrap_or("something unknown")))).collect();
        if mismatches.is_empty() {
            return Ok(None);
        }
        let why = format!("{} (pass strict: false to run anyway)", mismatches.join("; "));
        self.warnings = mismatches;
        Ok(Some(why))
    }

    fn prompt(&mut self, job: &Job) -> Result<(), String> {
        // A cancelled call ends before the task is sent: the session stays empty.
        if self.cancel.cancelled() {
            return Err("cancelled before the task was sent".to_owned());
        }
        let path = format!("/api/session/{}/prompt", encode(&self.sid));
        let body = json!({ "id": self.prompt_id, "text": self.args.task });
        self.hub.set_prompt(&self.sid, &self.prompt_id);
        self.call(&job.plan.agent, "prompt", QUICK, |e, t| e.post(&path, &body, t)).map(|_| ())
    }
}

/// The role asked for (or the default one), switched on for this project.
fn pick_role<'r>(all: &'r roles::Roles, asked: Option<&str>) -> Result<&'r roles::Role, String> {
    let name = asked.map(str::to_owned).or_else(|| all.default_role.clone()).ok_or("name a role, or an agent: the roles file has no default_role")?;
    let Some(role) = all.roles.iter().find(|r| r.name == name) else {
        let known: Vec<&str> = all.roles.iter().map(|r| r.name.as_str()).collect();
        return Err(format!("no role {name}; roles: {}", known.join(", ")));
    };
    if !role.enabled {
        return Err(format!("role {name} is switched off for this project"));
    }
    Ok(role)
}

/// The catalog's id for the model asked for, or the models there are.
fn check_model(c: &Catalog, agent: &str, asked: &str) -> Result<String, String> {
    roles::resolve_model(&c.for_roles(&Value::Null), agent, asked).ok_or_else(|| {
        let known: Vec<&str> = c.models.iter().map(|m| m.id.as_str()).take(12).collect();
        format!("model {asked} is not one of {agent}'s (first {}: {}; list_agents has them all)", known.len(), known.join(", "))
    })
}

fn check_mode(c: &Catalog, agent: &str, asked: &str) -> Result<String, String> {
    roles::resolve_mode(&c.for_roles(&Value::Null), asked).ok_or_else(|| {
        if c.modes.is_empty() {
            format!("{agent} has no modes; leave mode out")
        } else {
            format!("mode {asked} is not one of {agent}'s: {}", c.modes.iter().map(|m| m.0.as_str()).collect::<Vec<_>>().join(", "))
        }
    })
}
