//! What git says about the work (`docs/acp-delegate-plan.md` §3, M1). The agent's own per-turn
//! diff misses what a shell command changed, so `changed_files` and the diff come from git, against
//! where the work started: the `HEAD` and the uncommitted files (as a hash each) of that moment.
//! A file that was uncommitted then and is byte for byte the same now is the user's, not the
//! delegate's, and stays out.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

/// `git hash-object` of nothing: the tree of a repository with no commit yet.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// Most uncommitted files remembered at the start, and files a diff is made for.
const FILES: usize = 200;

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
}

fn git(dir: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_OPTIONAL_LOCKS", "0").output().ok()?;
    // `diff --no-index` exits 1 when the files differ.
    matches!(out.status.code(), Some(0 | 1)).then_some(out.stdout)
}

fn text(dir: &str, args: &[&str]) -> Option<String> {
    git(dir, args).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// The repository's top folder, when `dir` is in a work tree.
fn top(dir: &str) -> Option<String> {
    text(dir, &["rev-parse", "--show-toplevel"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn nul(bytes: Option<Vec<u8>>) -> Vec<String> {
    bytes.map(|b| String::from_utf8_lossy(&b).split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
}

/// A hash of `path`'s content now (root-relative to `top`), "deleted" when it is gone.
fn hash(top: &str, path: &str) -> String {
    if !Path::new(top).join(path).exists() {
        return "deleted".to_owned();
    }
    text(top, &["hash-object", "--", path]).map_or_else(|| "unknown".to_owned(), |s| s.trim().to_owned())
}

/// The uncommitted paths of the work tree (`status`, renames as their new name).
fn uncommitted(top: &str) -> Vec<String> {
    let fields = nul(git(top, &["status", "--porcelain", "-z", "--untracked-files=all"]));
    let mut out = Vec::new();
    let mut fields = fields.into_iter();
    while let Some(field) = fields.next() {
        let (code, path) = field.split_at(field.len().min(3));
        // A rename or copy names its old path in the next field.
        if code.starts_with(['R', 'C']) {
            fields.next();
        }
        out.push(path.to_owned());
    }
    out
}

/// Notes where the work starts in `dir`.
pub fn capture(dir: &str) -> Base {
    let Some(top) = top(dir) else { return Base::default() };
    let head = text(&top, &["rev-parse", "--verify", "--quiet", "HEAD"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let all = uncommitted(&top);
    let more = all.len() > FILES;
    let dirty = all.into_iter().take(FILES).map(|p| {
        let h = hash(&top, &p);
        (p, h)
    });
    Base { git: true, head, dirty: dirty.collect(), more }
}

/// The files that differ from where the work started, minus the user's uncommitted ones that
/// have not moved.
pub fn changes(dir: &str, base: &Base) -> Vec<Changed> {
    let Some(top) = top(dir) else { return Vec::new() };
    let from = base.head.as_deref().unwrap_or(EMPTY_TREE);
    let mut found: BTreeMap<String, &'static str> = BTreeMap::new();
    let tracked = nul(git(&top, &["diff", "--name-status", "-z", "--no-renames", "--no-ext-diff", from]));
    for pair in tracked.chunks(2) {
        if let [status, path] = pair {
            let word = match status.chars().next() {
                Some('A') => "added",
                Some('D') => "deleted",
                _ => "modified",
            };
            found.insert(path.clone(), word);
        }
    }
    for path in nul(git(&top, &["ls-files", "--others", "--exclude-standard", "--full-name", "-z"])) {
        found.entry(path).or_insert("added");
    }
    found
        .into_iter()
        .filter(|(path, _)| base.dirty.get(path).is_none_or(|before| *before != hash(&top, path)))
        .map(|(path, status)| Changed { path, status })
        .collect()
}

/// The diff of `files` against the start, cut at `limit` bytes on a character boundary; whether
/// it was cut.
pub fn diff(dir: &str, base: &Base, files: &[Changed], limit: usize) -> (String, bool) {
    let Some(top) = top(dir) else { return (String::new(), false) };
    let from = base.head.as_deref().unwrap_or(EMPTY_TREE);
    let mut out = String::new();
    let (known, new): (Vec<&Changed>, Vec<&Changed>) = files.iter().take(FILES).partition(|c| text(&top, &["ls-files", "--error-unmatch", "--", &c.path]).is_some_and(|s| !s.trim().is_empty()));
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
        return (out, false);
    }
    let mut cut = limit;
    while !out.is_char_boundary(cut) {
        cut -= 1;
    }
    out.truncate(cut);
    (out, true)
}
