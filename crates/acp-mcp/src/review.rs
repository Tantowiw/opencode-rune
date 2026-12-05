//! `review` (`docs/acp-delegate-plan.md` §3c): a second agent reads what a delegation did.
//!
//! No mode is proven read-only (`docs/acp-contract.md` §16.1 b), so the reviewer never runs in the
//! implementer's tree. It runs in a **disposable detached worktree** at the implementer's commit, or,
//! when that work is not committed, at a snapshot commit of the whole tree (`git::snapshot`: made in a
//! temporary index, so the tree, its index and its stash stay as they were). The state of both trees
//! (`HEAD` and a hash of each uncommitted file) is noted before the review; any Status of the review
//! compares them again and says `reviewer_modified`. A disposable worktree that stayed clean is removed
//! once the review is over ([`settle`]); a modified one is kept for the user to look at.
//!
//! The reviewer is an ordinary delegation (`delegate::run`): its role, mode and model are checked as any
//! other's, against the user's delegation policy too.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::delegate::{self, Args};
use crate::events::Cancel;
use crate::git;
use crate::session::{self, Record};
use crate::Hub;

/// Most of the diff handed to the reviewer, in bytes.
const DIFF_LIMIT: usize = 120_000;

pub fn review(hub: &Arc<Hub>, args: &Value, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<Value, String> {
    let sid = args["target_session"].as_str().ok_or("target_session is required")?;
    let target = session::find(hub, sid)?;
    let (_, turn) = session::look(hub, &target)?;
    if !turn.state.done() {
        return Err(format!("{sid} is {}: review it when its turn is over (wait for it)", turn.state.word()));
    }
    let record = &target.record;
    let top = git::top(&record.directory).ok_or("review needs a git repository: there is no diff to hand over otherwise")?;
    let before_target = git::fingerprint(&record.directory);
    // The reviewer sees the tree as it is: uncommitted work through a snapshot commit.
    let dirty = !git::uncommitted(&top).is_empty();
    let commit = if dirty { git::snapshot(&record.directory) } else { git::head(&top) }.ok_or("could not make a commit of the work to review it (the repository has no commit?)")?;
    let name = git::slug("review", &crate::ids::message().chars().rev().take(6).collect::<String>().to_lowercase());
    let wt = git::add_detached(&top, &name, &commit)?;
    let files = git::changes(&record.directory, &record.base);
    let (diff, cut, omitted) = git::diff(&record.directory, &record.base, &files, DIFF_LIMIT);
    let focus = args["focus"].as_str().filter(|f| !f.trim().is_empty()).unwrap_or("A general review: does it do what the task says, what is missing or wrong, what is risky, what is untested.");
    let task = format!(
        "You are reviewing work another agent did. You are in a throwaway copy of the repository at the state it left: change nothing, create nothing, run nothing that writes. Read the files you need.\n\n## The task it was given\n{}\n\n## What it changed (git diff against where it started){}\n```diff\n{diff}\n```\n\n## Focus\n{focus}\n\nReply with findings, the most serious first: for each the file and line, what is wrong and why, and what to do. Say plainly if there is nothing to report.",
        if record.task.is_empty() { "(not recorded)" } else { &record.task },
        match (cut, omitted) {
            (true, _) => " — cut: the diff is longer than shown, read the files".to_owned(),
            (false, n) if n > 0 => format!(" — {n} more files than shown, read them"),
            _ => String::new(),
        }
    );
    let state = json!({ "target": sid, "target_dir": record.directory, "snapshot": dirty, "before": { "target": before_target, "disposable": git::fingerprint(&wt.path) } });
    let role = args["role"].as_str().filter(|r| !r.is_empty()).unwrap_or("reviewer").to_owned();
    let call = Args {
        role: Some(role),
        agent: None,
        model: None,
        effort: None,
        mode: None,
        task,
        directory: wt.path.clone(),
        worktree: None,
        title: Some(format!("review of {}", target.record.role.as_deref().unwrap_or("delegation"))),
        strict: true,
        force: false,
        wait: delegate::wait_arg(args)?,
        sandbox: Some(wt.clone()),
        review: Some(state),
    };
    match delegate::run(hub, &call, cancel, progress) {
        Ok(mut status) => {
            status["reviewing"] = sid.into();
            if dirty {
                status["review_note"] = "The work was not committed: the reviewer read a snapshot of the whole tree (uncommitted and untracked files included).".into();
            }
            Ok(status)
        }
        Err(abort) => {
            // No session was made: the copy is not needed.
            if abort.session.is_none() {
                git::remove(&wt).ok();
            }
            Err(abort.message())
        }
    }
}

/// For a review: whether either tree changed since before it (and the disposable one is given back
/// when it stayed clean). `None` for a delegation that is not a review.
pub fn settle(r: &Record) -> Option<bool> {
    let review = r.review.as_ref()?;
    let mut modified = review["target_dir"].as_str().is_some_and(|dir| git::fingerprint(dir) != review["before"]["target"]);
    if let Some(w) = r.worktree.as_ref().filter(|w| Path::new(&w.path).exists()) {
        if git::fingerprint(&w.path) == review["before"]["disposable"] {
            git::remove(w).ok();
        } else {
            modified = true;
        }
    }
    Some(modified)
}
