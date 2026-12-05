//! `worktree_remove` (`docs/acp-delegate-plan.md` §3b): gives a delegation's worktree back, and only a
//! worktree that is safe to lose. Nothing is ever merged or removed automatically; this tool refuses when
//! the worktree has uncommitted changes, its branch is not merged into the repository's `HEAD`, or its
//! session is still running. It removes only worktrees this server makes (under `<repo>.worktrees/`, on a
//! `delegate/` branch or detached).

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::git::{self, Worktree};
use crate::session;
use crate::Hub;

pub fn worktree_remove(hub: &Arc<Hub>, args: &Value) -> Result<Value, String> {
    let (wt, running) = match (args["session_id"].as_str(), args["path"].as_str()) {
        (Some(sid), _) => {
            let handle = session::find(hub, sid)?;
            let wt = handle.record.worktree.clone().ok_or_else(|| format!("{sid} has no worktree (it worked in the folder itself)"))?;
            let running = session::look(hub, &handle).is_ok_and(|(_, t)| !t.state.done());
            (wt, running)
        }
        (None, Some(path)) => (describe(path)?, false),
        (None, None) => return Err("session_id or path is required".to_owned()),
    };
    if running {
        return Err("its session is still running: stop it (or wait) first".to_owned());
    }
    if !Path::new(&wt.path).exists() {
        return Err(format!("{} is already gone (git worktree prune clears the record)", wt.path));
    }
    if !git::is_ours(&wt.parent, &wt.path) {
        return Err(format!("{} is not a worktree this server made (it must be under {}.worktrees/ on a delegate/ branch or detached)", wt.path, wt.parent));
    }
    if !git::clean(&wt.path) {
        return Err(format!("{} has uncommitted changes: commit or discard them yourself first (nothing was removed)", wt.path));
    }
    if let Some(branch) = &wt.branch
        && !git::merged(&wt.parent, branch)
    {
        return Err(format!("branch {branch} is not merged into the HEAD of {}: merge it (or cherry-pick) first, or ask the user (nothing was removed)", wt.parent));
    }
    git::remove(&wt)?;
    Ok(json!({ "removed": true, "path": wt.path, "branch": wt.branch }))
}

/// A worktree named by its path alone: its repository and branch asked of git.
fn describe(path: &str) -> Result<Worktree, String> {
    if !Path::new(path).is_absolute() {
        return Err("path must be absolute".to_owned());
    }
    let common = git::ok(path, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).map(|s| s.trim().to_owned()).ok_or_else(|| format!("{path} is not a git worktree"))?;
    let parent = Path::new(&common).parent().map(|p| p.to_string_lossy().into_owned()).ok_or("no repository for that path")?;
    let branch = git::ok(path, &["rev-parse", "--abbrev-ref", "HEAD"]).map(|s| s.trim().to_owned()).filter(|b| !b.is_empty() && b != "HEAD");
    let canonical = Path::new(path).canonicalize().map_or_else(|_| path.to_owned(), |p| p.to_string_lossy().into_owned());
    Ok(Worktree { path: canonical, branch, parent })
}
