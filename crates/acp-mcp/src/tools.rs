//! The tools: `list_agents`, `roles`, `delegate` (`delegate`), `wait`, `follow_up`, `result`, `review`
//! (`review`), `stop` and `worktree_remove` (`worktrees`). A tool
//! gets what it needs from the [`Hub`], reports through `progress` (sent only when the client asked
//! for it), and ends when its `cancel` is set (a wait ends; the agent's turn goes on).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::client::encode;
use crate::events::Cancel;
use crate::session::{self, Handle};
use crate::status::{self, State};
use crate::{Hub, catalog, delegate, git, ids, review, roles, worktrees};
use std::sync::Arc;

/// The reply `result` carries at most, in characters; `offset` reads on.
const REPLY_LIMIT: usize = 16_000;
/// The diff `result` carries at most, in bytes.
const DIFF_LIMIT: usize = 200_000;
/// How long `stop` waits for the turn to end.
const STOP: Duration = Duration::from_secs(15);

pub fn known(name: &str) -> bool {
    matches!(name, "list_agents" | "roles" | "delegate" | "wait" | "follow_up" | "result" | "review" | "stop" | "worktree_remove")
}

/// A session id as the bridge makes them: `ses_` and letters and digits.
pub fn valid_sid(sid: &str) -> bool {
    sid.strip_prefix("ses_").is_some_and(|rest| !rest.is_empty() && rest.len() <= 60 && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

pub fn call(hub: &Arc<Hub>, name: &str, args: &Value, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<Value, String> {
    match name {
        "list_agents" => list_agents(hub),
        "roles" => roles_tool(hub, args),
        "delegate" => delegate::delegate(hub, args, cancel, progress),
        "wait" => wait(hub, args, cancel, progress),
        "follow_up" => follow_up(hub, args, cancel, progress),
        "result" => result(hub, args),
        "review" => review::review(hub, args, cancel, progress),
        "stop" => stop(hub, args, cancel, progress),
        "worktree_remove" => worktrees::worktree_remove(hub, args),
        other => Err(format!("unknown tool {other}")),
    }
}

fn list_agents(hub: &Arc<Hub>) -> Result<Value, String> {
    let live = hub.discovery.live();
    if live.is_empty() {
        return Err(hub.discovery.none_found(None));
    }
    let entries: Vec<Value> = std::thread::scope(|scope| {
        let reads: Vec<_> = live.iter().map(|(endpoint, info)| scope.spawn(move || catalog::entry(endpoint, info))).collect();
        reads.into_iter().filter_map(|r| r.join().ok()).collect()
    });
    Ok(Value::Array(entries))
}

fn roles_tool(hub: &Arc<Hub>, args: &Value) -> Result<Value, String> {
    let path = hub.roles_path.clone().or_else(roles::default_path).ok_or("no home folder to read agent-roles.json from")?;
    let directory = args["directory"].as_str().filter(|d| !d.is_empty());
    let loaded = roles::load(&path, directory);
    // Each agent a role names is asked once what it offers (none when it is not running).
    let mut agents: Vec<&str> = loaded.roles.iter().map(|r| r.agent.as_str()).collect();
    agents.sort_unstable();
    agents.dedup();
    let catalogs: Vec<(&str, Option<roles::Catalog>)> = agents
        .into_iter()
        .map(|agent| {
            let found = hub.discovery.connect(agent).ok().and_then(|(endpoint, info)| catalog::fetch(&endpoint, agent, directory).ok().map(|c| c.for_roles(&info)));
            (agent, found)
        })
        .collect();
    let list: Vec<Value> = loaded
        .roles
        .iter()
        .map(|r| {
            let catalog = catalogs.iter().find(|(a, _)| *a == r.agent).and_then(|(_, c)| c.as_ref());
            r.to_json(&roles::problems(r, catalog))
        })
        .collect();
    Ok(json!({ "path": loaded.path, "exists": loaded.exists, "default_role": loaded.default_role, "problems": loaded.problems, "roles": list }))
}

fn handles(hub: &Hub, ids: &[String]) -> Result<Vec<Handle>, String> {
    ids.iter().map(|id| session::find(hub, id)).collect()
}

fn wait(hub: &Arc<Hub>, args: &Value, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<Value, String> {
    let ids: Vec<String> = args["session_ids"].as_array().ok_or("session_ids must be a list of session ids")?.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    if ids.is_empty() || ids.len() > 16 {
        return Err("session_ids takes 1 to 16 session ids".to_owned());
    }
    let handles = handles(hub, &ids)?;
    let deadline = Instant::now() + delegate::wait_arg(args)?.unwrap_or(hub.wait);
    let waited = session::wait_for(hub, &handles, deadline, cancel, progress);
    let statuses: Vec<Value> = handles
        .iter()
        .zip(waited.looks)
        .map(|(h, look)| match look {
            Ok((facts, turn)) => session::status_json(h, &facts, &turn),
            Err(why) => json!({ "session_id": h.sid, "agent": h.record.agent, "state": "unreachable", "error": why }),
        })
        .collect();
    Ok(Value::Array(statuses))
}

/// Sends a delegated session another message: it goes after the turn that runs (`queued` until it
/// starts), and the Status is of the new turn.
fn follow_up(hub: &Arc<Hub>, args: &Value, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<Value, String> {
    let handle = session_arg(hub, args)?;
    let message = args["message"].as_str().map(str::trim).filter(|m| !m.is_empty()).ok_or("message is required")?;
    let deadline = Instant::now() + delegate::wait_arg(args)?.unwrap_or(hub.wait);
    let prompt = ids::message();
    let path = format!("/api/session/{}/prompt", encode(&handle.sid));
    let body = json!({ "id": prompt, "text": message });
    hub.discovery.call(&handle.record.agent, |e| e.post(&path, &body, Duration::from_secs(20))).map_err(|f| session::explain(hub, &handle.record.agent, &f))?;
    // From here on the session's turn is the new prompt's.
    hub.set_prompt(&handle.sid, &prompt);
    let waited = session::wait_for(hub, std::slice::from_ref(&handle), deadline, cancel, progress);
    match waited.looks.into_iter().next() {
        Some(Ok((facts, turn))) => Ok(session::status_json(&handle, &facts, &turn)),
        Some(Err(why)) => Err(why),
        None => Err("internal error: nothing was looked at".to_owned()),
    }
}

fn session_arg(hub: &Hub, args: &Value) -> Result<Handle, String> {
    let sid = args["session_id"].as_str().ok_or("session_id is required")?;
    session::find(hub, sid)
}

fn result(hub: &Arc<Hub>, args: &Value) -> Result<Value, String> {
    let handle = session_arg(hub, args)?;
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let (facts, turn) = session::look(hub, &handle)?;
    let mut out = session::status_json(&handle, &facts, &turn);
    if !turn.state.done() {
        out["note"] = "The turn has not ended: this is where it stands, with no answer yet.".into();
        return Ok(out);
    }
    let (reply, more) = status::slice(&turn.reply, offset, REPLY_LIMIT);
    out["reply"] = reply.into();
    out["offset"] = offset.into();
    if more {
        out["reply_truncated"] = true.into();
        out["next_offset"] = (offset + REPLY_LIMIT).into();
    }
    out["tools"] = Value::Array(turn.tools.iter().take(200).cloned().collect());
    let record = &handle.record;
    if record.base.git {
        let files = git::changes(&record.directory, &record.base);
        let (diff, cut, omitted) = git::diff(&record.directory, &record.base, &files, DIFF_LIMIT);
        out["diff"] = diff.into();
        if cut {
            out["diff_truncated"] = true.into();
        }
        if omitted > 0 {
            out["diff_files_omitted"] = omitted.into();
        }
    } else {
        // Not a git folder: the agent's own per-turn diff is all there is (it misses shell changes).
        let path = format!("/api/session/{}/diff?from={}", encode(&handle.sid), encode(&record.prompt_id));
        if let Ok(v) = hub.discovery.call(&record.agent, |e| e.get(&path, Duration::from_secs(30))) {
            let patches: Vec<&str> = v["data"].as_array().into_iter().flatten().filter_map(|c| c["patch"].as_str()).collect();
            out["changed_files"] = v["data"].as_array().into_iter().flatten().map(|c| json!({ "path": c["file"], "status": c["status"] })).collect();
            out["diff"] = patches.join("\n").into();
            out["diff_source"] = "the agent's edit tools only: this folder is not a git repository, so changes made by shell commands are not seen".into();
        }
    }
    Ok(out)
}

fn stop(hub: &Arc<Hub>, args: &Value, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<Value, String> {
    let handle = session_arg(hub, args)?;
    let path = format!("/api/session/{}/interrupt", encode(&handle.sid));
    let said = hub.discovery.call(&handle.record.agent, |e| e.post(&path, &json!({}), Duration::from_secs(15))).map_err(|f| session::explain(hub, &handle.record.agent, &f))?;
    let waited = session::wait_for(hub, std::slice::from_ref(&handle), Instant::now() + STOP, cancel, progress);
    match waited.looks.into_iter().next() {
        Some(Ok((facts, turn))) => {
            let mut out = session::status_json(&handle, &facts, &turn);
            out["interrupted"] = said["interrupted"].clone();
            if turn.state == State::Running {
                out["note"] = "The agent has not ended the turn yet; it was asked to stop.".into();
            }
            Ok(out)
        }
        Some(Err(why)) => Err(why),
        None => Err("internal error: nothing was looked at".to_owned()),
    }
}
