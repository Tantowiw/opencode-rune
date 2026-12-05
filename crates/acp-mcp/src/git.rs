//! What git says about the work (`docs/acp-delegate-plan.md` §3, §3b, §3c, M1). The agent's own
//! per-turn diff misses what a shell command changed, so `changed_files` and the diff come from git,
//! against where the work started: the `HEAD` and the uncommitted files (a hash each) of that moment.
//! A file that was uncommitted then and is byte for byte the same now is the user's, not the
//! delegate's, and stays out; one that was uncommitted then and is back at `HEAD` now *was* changed
//! (reverted) and is reported. Also the worktrees a delegation works in, and the snapshot a review
//! reads.
//!
//! Every command runs with `GIT_LITERAL_PATHSPECS=1` (a file name is a name, never a pattern) and
//! `GIT_OPTIONAL_LOCKS=0`. This runs in this process, never through the bridge: git reads the repository's
//! own config, and the delegate token must not be a way to make the bridge run it.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

/// `git hash-object` of nothing: the tree of a repository with no commit yet.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// Most uncommitted files remembered at the start, and files a diff is made for.
pub const FILES: usize = 200;
/// A hash is kept to this many hex digits (the record of a dirty tree stays small).
const HASH: usize = 12;

/// Where a delegation started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Base {
    pub git: bool,
    pub head: Option<String>,
    /// Uncommitted files at the start (root-relative) and a hash of each ("deleted" when gone).
    pub dirty: BTreeMap<String, String>,
    /// More uncommitted files than were remembered: the comparison is then less exact.
    pub more: bool,
}

impl Base {
    pub fn to_json(&self) -> Value {
        json!({ "git": self.git, "head": self.head, "dirty": self.dirty, "more": self.more })
    }

    pub fn from_json(v: &Value) -> Base {
        Base {
            git: v["git"].as_bool().unwrap_or(false),
            head: v["head"].as_str().map(str::to_owned),
            dirty: v["dirty"].as_object().into_iter().flatten().filter_map(|(k, h)| Some((k.clone(), h.as_str()?.to_owned()))).collect(),
            more: v["more"].as_bool().unwrap_or(false),
        }
    }

    /// Whether the folder started with uncommitted changes (a diff then holds the user's too).
    pub fn was_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }
}

/// One file the delegation changed.
pub struct Changed {
    pub path: String,
    pub status: &'static str,
    /// Git did not know it at `HEAD`'s index: it is shown whole, as a new file.
    pub untracked: bool,
}

pub fn run(dir: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_OPTIONAL_LOCKS", "0").env("GIT_LITERAL_PATHSPECS", "1").output().ok()?;
    // `diff --no-index` exits 1 when the files differ.
    matches!(out.status.code(), Some(0 | 1)).then_some(out.stdout)
}

/// Like [`run`], but only a command that succeeded (exit 0).
pub fn ok(dir: &str, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_OPTIONAL_LOCKS", "0").env("GIT_LITERAL_PATHSPECS", "1").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn text(dir: &str, args: &[&str]) -> Option<String> {
    run(dir, args).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// The repository's top folder, when `dir` is in a work tree.
pub fn top(dir: &str) -> Option<String> {
    ok(dir, &["rev-parse", "--show-toplevel"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// `HEAD`'s commit, when there is one.
pub fn head(dir: &str) -> Option<String> {
    ok(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn nul(bytes: Option<Vec<u8>>) -> Vec<String> {
    bytes.map(|b| String::from_utf8_lossy(&b).split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
}

/// A hash of `path`'s content now (root-relative to `top`), "deleted" when it is gone.
fn hash(top: &str, path: &str) -> String {
    if !Path::new(top).join(path).exists() {
        return "deleted".to_owned();
    }
    ok(top, &["hash-object", "--", path]).map_or_else(|| "unknown".to_owned(), |s| s.trim().chars().take(HASH).collect())
}

/// The uncommitted paths of the work tree (`status`, renames as two paths: no rename detection).
pub fn uncommitted(top: &str) -> Vec<String> {
    nul(run(top, &["status", "--porcelain", "-z", "--no-renames", "--untracked-files=all"])).into_iter().filter_map(|f| f.get(3..).map(str::to_owned)).collect()
}

/// Notes where the work starts in `dir`.
pub fn capture(dir: &str) -> Base {
    let Some(top) = top(dir) else { return Base::default() };
    let all = uncommitted(&top);
    let more = all.len() > FILES;
    let dirty = all.into_iter().take(FILES).map(|p| {
        let h = hash(&top, &p);
        (p, h)
    });
    Base { git: true, head: head(&top), dirty: dirty.collect(), more }
}

/// The files that differ from where the work started, minus the user's uncommitted ones that
/// have not moved.
pub fn changes(dir: &str, base: &Base) -> Vec<Changed> {
    let Some(top) = top(dir) else { return Vec::new() };
    let from = base.head.as_deref().unwrap_or(EMPTY_TREE);
    let mut found: BTreeMap<String, (&'static str, bool)> = BTreeMap::new();
    let tracked = nul(run(&top, &["diff", "--name-status", "-z", "--no-renames", "--no-ext-diff", from]));
    for pair in tracked.chunks(2) {
        if let [status, path] = pair {
            let word = match status.chars().next() {
                Some('A') => "added",
                Some('D') => "deleted",
                _ => "modified",
            };
            found.insert(path.clone(), (word, false));
        }
    }
    for path in nul(run(&top, &["ls-files", "--others", "--exclude-standard", "--full-name", "-z"])) {
        found.entry(path).or_insert(("added", true));
    }
    // Uncommitted at the start and different now: changed, even where it is back at `HEAD` (reverted).
    for (path, before) in &base.dirty {
        if !found.contains_key(path) && *before != hash(&top, path) {
            found.insert(path.clone(), ("reverted", false));
        }
    }
    found
        .into_iter()
        .filter(|(path, _)| base.dirty.get(path).is_none_or(|before| *before != hash(&top, path)))
        .map(|(path, (status, untracked))| Changed { path, status, untracked })
        .collect()
}

/// The diff of `files` against the start, cut at `limit` bytes on a character boundary: the text,
/// whether it was cut, and how many files were left out (more than [`FILES`]).
pub fn diff(dir: &str, base: &Base, files: &[Changed], limit: usize) -> (String, bool, usize) {
    let Some(top) = top(dir) else { return (String::new(), false, 0) };
    let from = base.head.as_deref().unwrap_or(EMPTY_TREE);
    let mut out = String::new();
    // A "reverted" file has nothing to diff against: only its hash was kept.
    let shown: Vec<&Changed> = files.iter().filter(|c| c.status != "reverted").collect();
    let omitted = shown.len().saturating_sub(FILES);
    let (new, known): (Vec<&Changed>, Vec<&Changed>) = shown.into_iter().take(FILES).partition(|c| c.untracked);
    if !known.is_empty() {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-renames", from, "--"];
        args.extend(known.iter().map(|c| c.path.as_str()));
        out.push_str(&text(&top, &args).unwrap_or_default());
    }
    for c in new {
        // A file git does not track yet: shown whole, as a new file.
        out.push_str(&text(&top, &["diff", "--no-color", "--no-ext-diff", "--no-index", "--", "/dev/null", &c.path]).unwrap_or_default());
    }
    if out.len() <= limit {
        return (out, false, omitted);
    }
    let mut cut = limit;
    while !out.is_char_boundary(cut) {
        cut -= 1;
    }
    out.truncate(cut);
    (out, true, omitted)
}

/// A state of a work tree to compare before and after (a review must change none): its `HEAD` and the
/// hash of each uncommitted file.
pub fn fingerprint(dir: &str) -> Value {
    let Some(top) = top(dir) else { return json!({ "git": false }) };
    let files: BTreeMap<String, String> = uncommitted(&top).into_iter().take(FILES * 5).map(|p| {
        let h = hash(&top, &p);
        (p, h)
    }).collect();
    json!({ "git": true, "head": head(&top), "files": files })
}

// ---- Worktrees ---------------------------------------------------------------------------------------

/// A worktree made for a delegation.
#[derive(Clone, Debug)]
pub struct Worktree {
    pub path: String,
    /// `None` for a detached one (a review's).
    pub branch: Option<String>,
    /// The repository's top folder it belongs to.
    pub parent: String,
}

impl Worktree {
    pub fn to_json(&self) -> Value {
        json!({ "path": self.path, "branch": self.branch, "parent": self.parent })
    }

    pub fn from_json(v: &Value) -> Option<Worktree> {
        Some(Worktree { path: v["path"].as_str()?.to_owned(), branch: v["branch"].as_str().map(str::to_owned), parent: v["parent"].as_str()?.to_owned() })
    }
}

/// A name for a worktree: lowercase letters, digits and dashes of `title`, at most 40, then `-` and 6
/// random hex digits (`suffix`), so two delegations never meet.
pub fn slug(title: &str, suffix: &str) -> String {
    let mut s: String = title.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    s.truncate(40);
    let s = s.trim_matches('-');
    if s.is_empty() { suffix.to_owned() } else { format!("{s}-{suffix}") }
}

/// `git worktree add -b delegate/<name> <repo>.worktrees/<name> HEAD`: based on `HEAD` (what is not
/// committed is not in it, nor what is ignored: `.env`, `node_modules`, `target/`).
pub fn add_branch(dir: &str, name: &str) -> Result<Worktree, String> {
    let top = top(dir).ok_or("worktree: new needs a git repository")?;
    head(&top).ok_or("worktree: new needs a repository with at least one commit")?;
    let path = format!("{}.worktrees/{name}", top.trim_end_matches('/'));
    let branch = format!("delegate/{name}");
    git_checked(&top, &["worktree", "add", "-b", &branch, &path, "HEAD"])?;
    Ok(Worktree { path: Path::new(&path).canonicalize().map_or(path, |p| p.to_string_lossy().into_owned()), branch: Some(branch), parent: top })
}

/// A detached worktree at `commit` (a review's).
pub fn add_detached(top: &str, name: &str, commit: &str) -> Result<Worktree, String> {
    let path = format!("{}.worktrees/{name}", top.trim_end_matches('/'));
    git_checked(top, &["worktree", "add", "--detach", &path, commit])?;
    Ok(Worktree { path: Path::new(&path).canonicalize().map_or(path, |p| p.to_string_lossy().into_owned()), branch: None, parent: top.to_owned() })
}

fn git_checked(dir: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_LITERAL_PATHSPECS", "1").output().map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("git {}: {}", args.first().copied().unwrap_or(""), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Whether the worktree at `path` is clean.
pub fn clean(path: &str) -> bool {
    run(path, &["status", "--porcelain", "-z", "--no-renames", "--untracked-files=all"]).is_some_and(|b| b.is_empty())
}

/// Whether `branch`'s tip is in `parent`'s current `HEAD` (merged).
pub fn merged(parent: &str, branch: &str) -> bool {
    ok(parent, &["merge-base", "--is-ancestor", branch, "HEAD"]).is_some()
}

/// Whether `path` is a worktree this server made: on a `delegate/` branch or detached, under
/// `<repo>.worktrees/` of `parent`.
pub fn is_ours(parent: &str, path: &str) -> bool {
    let under = format!("{}.worktrees/", parent.trim_end_matches('/'));
    path.starts_with(&under) && ok(parent, &["worktree", "list", "--porcelain"]).is_some_and(|list| list.split("\n\n").any(|block| block.lines().any(|l| l.strip_prefix("worktree ").is_some_and(|p| p == path)) && block.lines().all(|l| l.strip_prefix("branch refs/heads/").is_none_or(|b| b.starts_with("delegate/")))))
}

/// Removes the worktree (and, when it has one, its merged branch).
pub fn remove(wt: &Worktree) -> Result<(), String> {
    git_checked(&wt.parent, &["worktree", "remove", &wt.path])?;
    if let Some(branch) = &wt.branch {
        git_checked(&wt.parent, &["branch", "-d", branch])?;
    }
    Ok(())
}

/// Removes a worktree nobody used (a delegation that failed before its task was sent), with its branch.
pub fn discard(wt: &Worktree) {
    git_checked(&wt.parent, &["worktree", "remove", "--force", &wt.path]).ok();
    if let Some(branch) = &wt.branch {
        git_checked(&wt.parent, &["branch", "-D", branch]).ok();
    }
}

/// A commit with the whole work tree of `dir` in it (uncommitted and untracked files too, nothing
/// ignored), on top of `HEAD`, made in a temporary index so the tree, its index and its stash are
/// left as they were; the commit itself stays unreferenced. `None` when there is nothing to snapshot.
pub fn snapshot(dir: &str) -> Option<String> {
    let top = top(dir)?;
    let head = head(&top)?;
    let index = std::env::temp_dir().join(format!("acp-mcp-index-{}", crate::ids::message()));
    let index = index.to_str()?.to_owned();
    let with_index = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(&top).args(args).env("GIT_INDEX_FILE", &index).env("GIT_LITERAL_PATHSPECS", "1").env("GIT_AUTHOR_NAME", "acp-mcp").env("GIT_AUTHOR_EMAIL", "acp-mcp@localhost").env("GIT_COMMITTER_NAME", "acp-mcp").env("GIT_COMMITTER_EMAIL", "acp-mcp@localhost").output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let commit = with_index(&["read-tree", "HEAD"]).and_then(|_| with_index(&["add", "-A"])).and_then(|_| with_index(&["write-tree"])).and_then(|tree| with_index(&["commit-tree", &tree, "-p", &head, "-m", "acp-mcp review snapshot"]));
    std::fs::remove_file(&index).ok();
    commit
}
