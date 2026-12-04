//! Files and version control for the app's file viewer, file search and Review changes
//! (Fase 2.5): `GET /api/fs/{list,read/…,find}` and `GET /api/vcs{,/status,/diff,/branch}`, read
//! from the user's own disk and `git`, in the shapes recorded from OpenCode 2.3.2
//! (`docs/acp-contract.md`). They touch no session state, so they are served on the HTTP
//! connection's own thread, never the event loop: a slow disk or a big repository must not stall
//! a session. Also the per-turn diffs (`GET /api/session/:id/diff`), worked out from a turn's
//! stored edits on a thread of their own.
//!
//! The bridge runs on the user's machine, behind its password: these read what the user's own
//! file manager and `git` would.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::http::{Request, Response};

/// Most entries `fs/list` and `fs/find` look at, and files `vcs/diff` makes patches for.
const LIST_LIMIT: usize = 5000;
const WALK_LIMIT: usize = 20_000;
const UNTRACKED_PATCHES: usize = 200;
/// Largest file `fs/read` sends.
const READ_LIMIT: u64 = 256 * 1024 * 1024;
/// Folders a walk (outside git) never goes into.
const SKIP: [&str; 6] = [".git", "node_modules", "target", ".venv", "dist", "build"];

/// The answer to a files route, or `None` when `req` is not one.
pub fn serve(home: &str, req: &Request) -> Option<Response> {
    if req.method != "GET" {
        return None;
    }
    let segs: Vec<&str> = req.segments.iter().map(String::as_str).collect();
    let dir = req.directory().map_or_else(|| home.to_owned(), str::to_owned);
    Some(match segs.as_slice() {
        ["api", "fs", "list"] => fs_list(home, &dir, req.q("path")),
        ["api", "fs", "read", rest @ ..] if !rest.is_empty() => fs_read(home, &dir, &rest.join("/")),
        ["api", "fs", "find"] => fs_find(&dir, req.q("query").unwrap_or(""), req.q("type"), req.q("limit").and_then(|l| l.parse().ok()).unwrap_or(200)),
        ["api", "vcs"] => located(&dir, vcs(&dir)),
        ["api", "vcs", "status"] => located(&dir, Value::Array(changes(&dir, Mode::Working, false).into_iter().map(Change::summary).collect())),
        ["api", "vcs", "diff"] => {
            let mode = if req.q("mode") == Some("branch") { Mode::Branch } else { Mode::Working };
            located(&dir, Value::Array(changes(&dir, mode, req.q("untracked") == Some("folders")).into_iter().map(Change::full).collect()))
        }
        ["api", "vcs", "branch"] => located(&dir, branches(&dir, req.q("search").unwrap_or(""), req.q("limit").and_then(|l| l.parse().ok()).unwrap_or(50))),
        _ => return None,
    })
}

fn located(dir: &str, data: Value) -> Response {
    Response::ok(json!({ "location": { "directory": dir }, "data": data }))
}

/// `path` as the app sends it (absolute, `~`/`~/…`, or relative to `base`) made absolute.
fn resolve(home: &str, base: &str, path: &str) -> PathBuf {
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') => format!("{home}{rest}"),
        _ => path.to_owned(),
    };
    if Path::new(&path).is_absolute() { PathBuf::from(path) } else { Path::new(base).join(path) }
}

/// `GET /api/fs/list`: one folder's entries, folders (and links to folders) ending in `/`. Paths
/// are relative to the location folder, as OpenCode's server gives them (the file tree builds on
/// them, `features/files/src/data.rs:139-160`); an entry outside it (the remote folder picker
/// browsing anywhere) is absolute, which the picker resolves either way
/// (`crates/opencode-kit/src/servers/fs.rs:87`).
pub fn fs_list(home: &str, base: &str, path: Option<&str>) -> Response {
    let target = path.filter(|p| !p.is_empty()).map_or_else(|| PathBuf::from(base), |p| resolve(home, base, p));
    let Ok(read) = std::fs::read_dir(&target) else { return Response::error(404, "Not a folder") };
    let data: Vec<Value> = read
        .flatten()
        .take(LIST_LIMIT)
        .filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            let dir = kind.is_dir() || (kind.is_symlink() && std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()));
            let full = entry.path();
            let mut path = full.strip_prefix(base).ok().and_then(Path::to_str).filter(|p| !p.is_empty()).or_else(|| full.to_str())?.to_owned();
            if dir {
                path.push('/');
            }
            Some(json!({ "path": path, "type": if dir { "directory" } else { "file" } }))
        })
        .collect();
    Response::ok(json!({ "location": { "directory": base }, "data": data }))
}

/// `GET /api/fs/read/<path>`: the file's bytes (`application/octet-stream`, as the server sends
/// them), or OpenCode's `FileNotFoundError`.
fn fs_read(home: &str, base: &str, path: &str) -> Response {
    let file = resolve(home, base, path);
    let missing = || Response::Json(404, json!({ "_tag": "FileNotFoundError", "type": "FileNotFoundError", "path": path, "message": format!("File not found: {path}") }));
    match std::fs::metadata(&file) {
        Ok(m) if m.is_file() && m.len() <= READ_LIMIT => std::fs::read(&file).map_or_else(|_| missing(), Response::Bytes),
        Ok(m) if m.is_file() => Response::error(413, "File too large"),
        _ => missing(),
    }
}

/// `GET /api/fs/find`: files (and, unless `type=file`, folders) matching `query`, best first,
/// paths relative to `dir`. Git's file list when `dir` is in a repository (ignored files stay
/// out), else a bounded walk.
fn fs_find(dir: &str, query: &str, kind: Option<&str>, limit: usize) -> Response {
    let files = git_files(dir).unwrap_or_else(|| walk(dir));
    let mut entries: Vec<(String, bool)> = files.iter().map(|f| (f.clone(), false)).collect();
    if kind != Some("file") {
        let folders: BTreeSet<String> = files.iter().flat_map(|f| f.match_indices('/').map(|(i, _)| f[..=i].to_owned()).collect::<Vec<_>>()).collect();
        entries.extend(folders.into_iter().map(|d| (d, true)));
    }
    let q = query.to_lowercase();
    let mut scored: Vec<(u8, usize, &String, bool)> = entries.iter().filter_map(|(path, folder)| score(path, &q).map(|s| (s, path.len(), path, *folder))).collect();
    scored.sort();
    let data: Vec<Value> = scored.into_iter().take(limit.clamp(1, LIST_LIMIT)).map(|(_, _, path, folder)| json!({ "path": path, "type": if folder { "directory" } else { "file" } })).collect();
    located(dir, Value::Array(data))
}

/// How well `path` matches `q` (lower is better), `None` when it doesn't: the name starts with it,
/// the name has it, the path has it, the path has its letters in order.
fn score(path: &str, q: &str) -> Option<u8> {
    if q.is_empty() {
        return Some(0);
    }
    let lower = path.to_lowercase();
    let name = lower.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if name.starts_with(q) {
        Some(0)
    } else if name.contains(q) {
        Some(1)
    } else if lower.contains(q) {
        Some(2)
    } else {
        let mut chars = lower.chars();
        q.chars().all(|c| chars.any(|p| p == c)).then_some(3)
    }
}

fn git(dir: &str, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_OPTIONAL_LOCKS", "0").output().ok()?;
    // `git diff --no-index` exits 1 when the files differ.
    matches!(out.status.code(), Some(0 | 1)).then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_files(dir: &str) -> Option<Vec<String>> {
    let out = git(dir, &["ls-files", "--cached", "--others", "--exclude-standard", "-z"])?;
    let mut files: Vec<String> = out.split('\0').filter(|f| !f.is_empty() && Path::new(dir).join(f).exists()).take(WALK_LIMIT).map(str::to_owned).collect();
    files.dedup();
    Some(files)
}

fn walk(dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::from(dir)];
    while let Some(folder) = stack.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if out.len() >= WALK_LIMIT {
                return out;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            match entry.file_type() {
                Ok(t) if t.is_dir() && !SKIP.contains(&name.as_str()) && !name.starts_with('.') => stack.push(path),
                Ok(t) if t.is_file() => {
                    if let Some(rel) = path.strip_prefix(dir).ok().and_then(|p| p.to_str()) {
                        out.push(rel.trim_start_matches('/').to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// `GET /api/vcs`: the provider and branches (`crates/opencode-code-view/src/data/review.rs:432-475`).
fn vcs(dir: &str) -> Value {
    let Some(current) = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) else {
        return json!({ "branch": {} });
    };
    let mut branch = json!({ "current": current });
    if let Some(default) = default_branch(dir) {
        branch["default"] = default.into();
    }
    json!({ "provider": "git", "branch": branch })
}

/// The repository's default branch: `origin/HEAD`'s target, else `main` or `master` when it exists.
fn default_branch(dir: &str) -> Option<String> {
    if let Some(head) = git(dir, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        return Some(head.trim_start_matches("origin/").to_owned());
    }
    ["main", "master"].into_iter().find(|b| git(dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")]).is_some_and(|s| !s.trim().is_empty())).map(str::to_owned)
}

fn branches(dir: &str, search: &str, limit: usize) -> Value {
    let search = search.to_lowercase();
    let out = git(dir, &["branch", "--format=%(refname:short)"]).unwrap_or_default();
    Value::Array(out.lines().filter(|b| !b.is_empty() && b.to_lowercase().contains(&search)).take(limit.max(1)).map(|b| Value::String(b.to_owned())).collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The working tree against `HEAD`.
    Working,
    /// The working tree against where this branch left the default one.
    Branch,
}

/// One changed file (`FileDiff.Info`: `{file, patch, additions, deletions, status}`).
pub struct Change {
    pub file: String,
    pub patch: String,
    pub additions: usize,
    pub deletions: usize,
    pub status: &'static str,
}

impl Change {
    fn summary(self) -> Value {
        json!({ "file": self.file, "additions": self.additions, "deletions": self.deletions, "status": self.status })
    }

    pub fn full(self) -> Value {
        json!({ "file": self.file, "patch": self.patch, "additions": self.additions, "deletions": self.deletions, "status": self.status })
    }
}

/// The working tree's changes: tracked files from `git diff <base>`, then untracked ones (each
/// as a whole new file, or with `folders` an untracked folder as one entry, as the server does).
fn changes(dir: &str, mode: Mode, folders: bool) -> Vec<Change> {
    // No commit yet: everything is new against the empty tree.
    const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    let head = git(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let Some(_) = git(dir, &["rev-parse", "--git-dir"]) else { return Vec::new() };
    let base = match (mode, &head) {
        (_, None) => EMPTY_TREE.to_owned(),
        (Mode::Working, Some(h)) => h.clone(),
        (Mode::Branch, Some(h)) => default_branch(dir)
            .and_then(|d| git(dir, &["merge-base", "HEAD", &d]))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| h.clone()),
    };
    let mut out = split(&git(dir, &["diff", "--no-color", "--no-ext-diff", &base]).unwrap_or_default());
    let mut args = vec!["ls-files", "--others", "--exclude-standard"];
    if folders {
        args.push("--directory");
    }
    let untracked = git(dir, &args).unwrap_or_default();
    for (n, file) in untracked.lines().filter(|f| !f.is_empty()).enumerate() {
        if file.ends_with('/') {
            let patch = format!("Index: {file}\n===================================================================\n--- {file}\t\n+++ {file}\t\n");
            out.push(Change { file: file.to_owned(), patch, additions: 0, deletions: 0, status: "added" });
        } else if n < UNTRACKED_PATCHES {
            let patch = git(dir, &["diff", "--no-color", "--no-ext-diff", "--no-index", "--", "/dev/null", file]).unwrap_or_default();
            out.extend(split(&patch));
        } else {
            out.push(Change { file: file.to_owned(), patch: String::new(), additions: 0, deletions: 0, status: "added" });
        }
    }
    out.sort_by(|a, b| a.file.cmp(&b.file));
    out
}

/// A multi-file `git diff` cut into one change per file.
pub fn split(diff: &str) -> Vec<Change> {
    let mut out = Vec::new();
    for chunk in diff.split("diff --git ").filter(|c| !c.trim().is_empty()) {
        let patch = format!("diff --git {chunk}");
        let status = if chunk.contains("\nnew file mode") {
            "added"
        } else if chunk.contains("\ndeleted file mode") {
            "deleted"
        } else {
            "modified"
        };
        let side = |prefix: &str| chunk.lines().find_map(|l| l.strip_prefix(prefix)).filter(|p| *p != "/dev/null").map(|p| p.split_once('/').map_or(p, |(_, rest)| rest).to_owned());
        let file = side("+++ ").or_else(|| side("--- ")).unwrap_or_else(|| chunk.lines().next().unwrap_or("").rsplit(" b/").next().unwrap_or("").to_owned());
        let body = chunk.lines().skip_while(|l| !l.starts_with("@@"));
        let (mut additions, mut deletions) = (0, 0);
        for line in body {
            if line.starts_with('+') && !line.starts_with("+++") {
                additions += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                deletions += 1;
            }
        }
        out.push(Change { file, patch, additions, deletions, status });
    }
    out
}

/// One file's change from its whole text before and after (`before` `None`: a new file), as
/// `git diff --no-index` would show it, under the file's own name. For a turn's diffs.
pub fn text_change(file: &str, before: Option<&str>, after: &str) -> Option<Change> {
    let tmp = std::env::temp_dir().join(format!("acp-bridge-diff-{}", crate::ids::ascending("tmp")));
    std::fs::create_dir_all(&tmp).ok()?;
    let (old, new) = (tmp.join("old"), tmp.join("new"));
    let written = before.is_none_or(|b| std::fs::write(&old, b).is_ok()) && std::fs::write(&new, after).is_ok();
    let old_arg = if before.is_some() { old.to_string_lossy().into_owned() } else { "/dev/null".to_owned() };
    let diff = written.then(|| git(tmp.to_str()?, &["diff", "--no-color", "--no-ext-diff", "--no-index", "--", &old_arg, &new.to_string_lossy()])).flatten();
    std::fs::remove_dir_all(&tmp).ok();
    let diff = diff?;
    let body: String = diff.lines().skip_while(|l| !l.starts_with("@@")).map(|l| format!("{l}\n")).collect();
    let (head, status) = if before.is_some() { (format!("--- a/{file}\n+++ b/{file}\n"), "modified") } else { (format!("new file mode 100644\n--- /dev/null\n+++ b/{file}\n"), "added") };
    let mut change = split(&format!("diff --git a/{file} b/{file}\n{head}{body}")).into_iter().next()?;
    change.status = status;
    Some(change)
}

impl crate::bridge::Bridge {
    /// `GET /api/session/:id/diff?from=<message>`: the files the turn that `from` starts changed,
    /// from its stored `edit`/`write` parts (a file's text before its first change and after its
    /// last), as `FileDiff.Info` (`apps/desktop/src/session/meta/turn_diffs.rs:76`). The diffs are
    /// made on a thread of their own (`git diff --no-index`), never the event loop.
    pub fn turn_diffs(&mut self, sid: &str, from: Option<&str>, reply: crate::http::Reply) {
        self.ensure_transcript(sid);
        let Some(messages) = self.sessions.get(sid).and_then(|s| s.messages()) else {
            reply.send(Response::error(404, "Session not found")).ok();
            return;
        };
        let mut sorted: Vec<&Value> = messages.iter().collect();
        sorted.sort_by_key(|m| (m["time"]["created"].as_i64().unwrap_or(0), m["id"].as_str().unwrap_or("").to_owned()));
        let start = from.and_then(|id| sorted.iter().position(|m| m["id"] == id)).unwrap_or(0);
        // (file, text before its first change, text after its last), in the order first changed.
        let mut files: Vec<(String, Option<String>, String)> = Vec::new();
        for m in sorted.iter().skip(start + 1).take_while(|m| m["type"] != "user") {
            for part in m["content"].as_array().into_iter().flatten().filter(|p| p["type"] == "tool" && p["state"]["status"] == "completed") {
                let input = &part["state"]["input"];
                let Some(path) = input["path"].as_str() else { continue };
                let (before, after) = match part["name"].as_str() {
                    Some("edit") => (input["oldString"].as_str().map(str::to_owned), input["newString"].as_str()),
                    Some("write") => (None, input["content"].as_str()),
                    _ => continue,
                };
                let Some(after) = after else { continue };
                match files.iter_mut().find(|(f, _, _)| f == path) {
                    Some(entry) => entry.2 = after.to_owned(),
                    None => files.push((path.to_owned(), before, after.to_owned())),
                }
            }
        }
        let spawned = std::thread::Builder::new().name("acp-turn-diff".into()).spawn(move || {
            let data: Vec<Value> = files.iter().filter_map(|(file, before, after)| text_change(file, before.as_deref(), after)).map(Change::full).collect();
            reply.send(Response::ok(json!({ "data": data }))).ok();
        });
        if spawned.is_err() {
            eprintln!("acp-bridge: could not start a diff thread");
        }
    }
}
