//! The agent's session list (`session/list` without `cwd`, decision R8) and `GET /api/session`.
//!
//! ```text
//! NotFetched --Want--> Fetching --last page--> Fetched{at} --Want (≥ 30 s later)--> Refreshing --last page--> Fetched
//! ```
//!
//! A one-session agent (pi-acp, `single`) answers a `session/list` without `cwd` with the last
//! opened session's folder only, once any is open (decision D7): its first read is whole (before any
//! session is open), and a refresh reads each known folder in turn (`cwd`). Tombstones go only after
//! a whole read.
//!
//! Each page request carries an id reserved by the loop, so the machine records it in the same
//! transition; an answer only counts for the page in flight. `GET /api/session` waits only for the
//! first read; a refresh answers from the list it already has.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::http::{Request, Response};
use crate::ids;
use crate::link::Link;
use crate::rpc::{Outcome, Purpose};
use crate::session::{Session, Transcript};

/// `SESSION_INDEX_LIMIT` (`crates/opencode-kit/src/client/worker.rs:31`).
pub const LIST_LIMIT: usize = 500;
/// Re-read the agent's list at most this often.
const LIST_FRESH: Duration = Duration::from_secs(30);

pub enum ListState {
    NotFetched,
    /// The first read: page request `rpc` in flight, `found` sessions merged so far.
    Fetching { rpc: u64, found: usize },
    Fetched { at: Instant },
    /// A re-read while the last list stands: of folder `cwd` (every folder when `None`), with
    /// `rest` still to read.
    Refreshing { rpc: u64, found: usize, cwd: Option<String>, rest: Vec<String> },
}

pub enum ListEvent {
    /// A list is wanted at `now`; `rpc` is free for its first page. A refresh reads `dirs` one by
    /// one (all at once when empty).
    Want { now: Instant, rpc: u64, dirs: Vec<String> },
    /// A page merged `merged` sessions; `next` names the next page and `rpc` is free for it.
    Page { rpc: u64, answered: u64, next: Option<String>, merged: usize, now: Instant },
    Failed { answered: u64, now: Instant },
}

#[derive(Debug, PartialEq, Eq)]
pub enum ListEffect {
    None,
    /// Send page request `rpc` (`cursor`: the agent's `nextCursor`) for folder `cwd` (all when `None`).
    Request { rpc: u64, cursor: Option<String>, cwd: Option<String> },
    /// The list is complete: save the map.
    Done,
}

pub fn step(state: &mut ListState, event: ListEvent) -> ListEffect {
    let (next, effect) = match (&*state, event) {
        (ListState::NotFetched, ListEvent::Want { rpc, .. }) => (ListState::Fetching { rpc, found: 0 }, ListEffect::Request { rpc, cursor: None, cwd: None }),
        (ListState::Fetched { at }, ListEvent::Want { now, rpc, mut dirs }) if now.duration_since(*at) >= LIST_FRESH => {
            let cwd = (!dirs.is_empty()).then(|| dirs.remove(0));
            (ListState::Refreshing { rpc, found: 0, cwd: cwd.clone(), rest: dirs }, ListEffect::Request { rpc, cursor: None, cwd })
        }
        (ListState::Fetching { rpc: sent, found }, ListEvent::Page { rpc, answered, next, merged, now }) if *sent == answered => {
            let found = found + merged;
            match next.filter(|_| found < LIST_LIMIT) {
                Some(cursor) => (ListState::Fetching { rpc, found }, ListEffect::Request { rpc, cursor: Some(cursor), cwd: None }),
                None => (ListState::Fetched { at: now }, ListEffect::Done),
            }
        }
        (ListState::Refreshing { rpc: sent, found, cwd, rest }, ListEvent::Page { rpc, answered, next, merged, now }) if *sent == answered => {
            let found = found + merged;
            let (cwd, mut rest) = (cwd.clone(), rest.clone());
            match next.filter(|_| found < LIST_LIMIT) {
                Some(cursor) => (ListState::Refreshing { rpc, found, cwd: cwd.clone(), rest }, ListEffect::Request { rpc, cursor: Some(cursor), cwd }),
                // The next folder, while the limit has room.
                None if !rest.is_empty() && found < LIST_LIMIT => {
                    let cwd = Some(rest.remove(0));
                    (ListState::Refreshing { rpc, found, cwd: cwd.clone(), rest }, ListEffect::Request { rpc, cursor: None, cwd })
                }
                None => (ListState::Fetched { at: now }, ListEffect::Done),
            }
        }
        // A first list that failed (the agent asked for a sign-in, say) isn't a list: the next
        // want (after the sign-in) fetches again at once.
        (ListState::Fetching { rpc: sent, .. }, ListEvent::Failed { answered, .. }) if *sent == answered => (ListState::NotFetched, ListEffect::Done),
        (ListState::Refreshing { rpc: sent, .. }, ListEvent::Failed { answered, now }) if *sent == answered => (ListState::Fetched { at: now }, ListEffect::Done),
        _ => return ListEffect::None,
    };
    *state = next;
    effect
}

impl ListState {
    /// Whether a list stands (`GET /api/session` can answer at once).
    pub fn listed(&self) -> bool {
        matches!(self, ListState::Fetched { .. } | ListState::Refreshing { .. })
    }

    fn found(&self) -> usize {
        match self {
            ListState::Fetching { found, .. } | ListState::Refreshing { found, .. } => *found,
            ListState::NotFetched | ListState::Fetched { .. } => 0,
        }
    }
}

/// What `GET /api/session` asks for (the app's calls: `archived=true` for the inbox's archive,
/// `search=` for the switcher, `directory=` for a project's page, `limit=`).
pub struct Query {
    archived: bool,
    search: Option<String>,
    directory: Option<String>,
    limit: usize,
}

impl Query {
    pub fn of(req: &Request) -> Query {
        Query {
            archived: req.q("archived") == Some("true"),
            search: req.q("search").map(str::to_lowercase).filter(|s| !s.is_empty()),
            directory: req.q("directory").filter(|d| !d.is_empty()).map(str::to_owned),
            limit: req.q("limit").and_then(|l| l.parse().ok()).unwrap_or(LIST_LIMIT).clamp(1, LIST_LIMIT),
        }
    }
}

impl Bridge {
    /// Reads the agent's list when it was never read or has gone stale.
    pub fn want_list(&mut self, now: Instant) {
        if !self.agent.ready() {
            return;
        }
        let rpc = self.rpc.reserve();
        // A one-session agent's refresh: each folder its sessions are in, as the agent recorded it.
        // Both as given and canonical (the agent may have recorded either), and every known project.
        let dirs: Vec<String> = if self.one_session {
            let given: Vec<String> = self.sessions.values().map(|s| s.meta.directory.clone()).filter(|d| !d.is_empty()).collect();
            let mut set: std::collections::BTreeSet<String> = self.projects.keys().cloned().collect();
            for dir in given {
                set.insert(self.canonical(&dir));
                set.insert(dir);
            }
            set.into_iter().collect()
        } else {
            Vec::new()
        };
        let effect = step(&mut self.list, ListEvent::Want { now, rpc, dirs });
        self.list_effect(effect);
    }

    fn list_effect(&mut self, effect: ListEffect) {
        match effect {
            ListEffect::None => {}
            ListEffect::Request { rpc, cursor, cwd } => {
                if cursor.is_none() && cwd.is_none() {
                    self.list_seen.clear();
                }
                let mut params = cursor.map_or_else(|| json!({}), |c| json!({ "cursor": c }));
                if let Some(cwd) = cwd {
                    params["cwd"] = cwd.into();
                }
                self.request_as(rpc, "session/list", params, Purpose::List, Some(Duration::from_secs(30)));
            }
            ListEffect::Done => {
                self.save_map();
                // A one-session agent opens nothing until its first list is read (`single`).
                self.pump_opens();
            }
        }
    }

    pub fn on_list(&mut self, answered: u64, outcome: Outcome) {
        let now = Instant::now();
        let page = match outcome {
            Outcome::Answered(Ok(v)) => v,
            other => {
                if matches!(&other, Outcome::Answered(Err(e)) if e.auth_required()) {
                    self.auth_needed();
                }
                eprintln!("acp-bridge: session/list: {other:?}");
                let effect = step(&mut self.list, ListEvent::Failed { answered, now });
                return self.list_effect(effect);
            }
        };
        let mut merged = 0;
        let room = LIST_LIMIT.saturating_sub(self.list.found());
        let entries = page["sessions"].as_array().map(Vec::as_slice).unwrap_or_default();
        self.list_seen.extend(entries.iter().filter_map(|e| e["sessionId"].as_str()).map(str::to_owned));
        for entry in entries {
            if merged >= room {
                break;
            }
            // Sessions with nothing said in them aren't conversations to list (R8).
            if entry["_meta"]["cognition.ai/hasUserMessages"] == false {
                continue;
            }
            if self.merge_listed(entry) {
                merged += 1;
            }
        }
        let next = page["nextCursor"].as_str().map(str::to_owned);
        // The agent's whole history was read (its last page, nothing cut at the limit): a
        // tombstone for a session it no longer has can go.
        // Only a read of every folder counts (a one-session agent's first read only: `single`).
        let whole = match &self.list {
            ListState::Fetching { .. } => true,
            ListState::Refreshing { cwd: None, .. } => !self.one_session,
            _ => false,
        };
        let complete = whole && next.is_none() && merged < room;
        let rpc = self.rpc.reserve();
        let effect = step(&mut self.list, ListEvent::Page { rpc, answered, next, merged, now });
        if complete && effect == ListEffect::Done {
            let before = self.deleted.len();
            let seen = std::mem::take(&mut self.list_seen);
            self.deleted.retain(|acp| seen.contains(acp));
            if self.deleted.len() != before {
                self.save_map();
            }
        }
        self.list_effect(effect);
    }

    /// Adds or refreshes one listed session; false when it was skipped.
    fn merge_listed(&mut self, entry: &Value) -> bool {
        let Some(acp) = entry["sessionId"].as_str().filter(|a| !a.is_empty()) else { return false };
        if self.deleted.contains(acp) || self.probes.contains(acp) {
            return false;
        }
        let updated = entry["updatedAt"].as_str().and_then(ids::parse_iso_ms).unwrap_or(0);
        // Devin says when; omp's UUIDv7 id does. Never the last update, which moves (and the
        // `ses_` id made from it with it).
        let created = entry["_meta"]["cognition.ai/createdAt"].as_str().and_then(ids::parse_iso_ms).or_else(|| ids::uuid7_ms(acp)).unwrap_or(updated);
        let title = entry["title"].as_str().unwrap_or("").to_owned();
        let directory = entry["cwd"].as_str().unwrap_or("").to_owned();
        let locked = entry["_meta"]["cognition.ai/isLocked"] == true;
        let sid = self.by_acp.get(acp).cloned().unwrap_or_else(|| ids::session_for(acp, created));
        if let Some(s) = self.sessions.get_mut(&sid) {
            let m = &mut s.meta;
            if !title.is_empty() && (!s.transcript.owned() || m.title.is_empty() || updated > m.updated) {
                m.title = m.titled(&title);
            }
            m.updated = m.updated.max(updated);
            m.locked = locked;
        } else {
            let mut meta = self.meta(&directory);
            (meta.title, meta.created, meta.updated, meta.locked) = (title, created, updated, locked);
            self.by_acp.insert(acp.to_owned(), sid.clone());
            self.sessions.insert(sid.clone(), Session::new(sid.clone(), meta, Link::Unloaded { acp: acp.to_owned() }, Transcript::Absent));
        }
        self.add_project(&directory);
        true
    }

    /// `GET /api/session`: top-level sessions, newest first; `archived=true` the archived ones
    /// (the app's Show archived, Inbox archive), otherwise the rest.
    pub fn session_list(&mut self, query: &Query) -> Response {
        let project = query.directory.clone().map(|d| ids::project_id(&self.canonical(&d)));
        let mut list: Vec<&Session> = self
            .sessions
            .values()
            .filter(|s| s.link.acp().is_some())
            .filter(|s| s.meta.archived.is_some() == query.archived)
            .filter(|s| project.as_ref().is_none_or(|p| s.meta.project == *p))
            .filter(|s| query.search.as_ref().is_none_or(|q| s.meta.title.to_lowercase().contains(q.as_str())))
            .collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.meta.updated));
        let data: Vec<Value> = list.into_iter().take(query.limit).map(|s| s.info(&self.name, crate::config::known(&self.catalog))).collect();
        Response::ok(json!({ "data": data, "cursor": {} }))
    }
}
