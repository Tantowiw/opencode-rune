//! The bridge's files (decision R3, `docs/acp-contract.md` §9.6): under the data folder the app
//! passes in (`<app data>/acp-bridge/<agent>/`, folder 0700, files 0600):
//!
//! - `sessions.json`: the session map (`ses_… ↔` the agent's session id, with each session's
//!   metadata) and the projects asked for, written whole and atomically (temporary file + rename).
//! - `<ses_id>.jsonl`: a transcript the bridge owns, one operation per line: `{"msg": {…}}`
//!   writes a message (the last write of an id wins), `{"drop": [ids]}` hides messages (a rewind).
//!
//! The agent's own history (`session/load`) loses diffs and tool inputs on replay
//! (`docs/acp-contract.md` K14), so for sessions the bridge ran these files are the record.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub struct Disk {
    dir: PathBuf,
}

impl Disk {
    pub fn open(dir: &Path) -> std::io::Result<Disk> {
        fs::create_dir_all(dir)?;
        restrict(dir, 0o700)?;
        Ok(Disk { dir: dir.to_owned() })
    }

    /// The saved map, or an empty one.
    pub fn load_map(&self) -> Value {
        fs::read(self.dir.join("sessions.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}))
    }

    pub fn save_map(&self, map: &Value) -> std::io::Result<()> {
        let tmp = self.dir.join("sessions.json.tmp");
        let mut file = create(&tmp, false)?;
        file.write_all(&serde_json::to_vec_pretty(map).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, self.dir.join("sessions.json"))
    }

    /// The transcript of `sid` with every operation applied, in file order; `None` when the
    /// bridge has no file for it.
    pub fn load_transcript(&self, sid: &str) -> Option<Vec<Value>> {
        let file = File::open(self.transcript(sid)?).ok()?;
        let mut messages: Vec<Value> = Vec::new();
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else { break };
            // A torn last line (a crash mid-write) is skipped.
            let Ok(op) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(msg) = op.get("msg").filter(|m| m["id"].is_string()) {
                match messages.iter_mut().find(|m| m["id"] == msg["id"]) {
                    Some(slot) => *slot = msg.clone(),
                    None => messages.push(msg.clone()),
                }
            } else if let Some(ids) = op["drop"].as_array() {
                messages.retain(|m| !ids.contains(&m["id"]));
            }
        }
        Some(messages)
    }

    /// Appends operations to `sid`'s transcript.
    pub fn append(&self, sid: &str, ops: &[Value]) -> std::io::Result<()> {
        let path = self.transcript(sid).ok_or_else(|| std::io::Error::other("invalid session id"))?;
        let mut file = create(&path, true)?;
        let mut bytes = Vec::new();
        for op in ops {
            bytes.extend(serde_json::to_vec(op).map_err(std::io::Error::other)?);
            bytes.push(b'\n');
        }
        file.write_all(&bytes)?;
        file.flush()
    }

    pub fn remove_transcript(&self, sid: &str) {
        if let Some(path) = self.transcript(sid) {
            fs::remove_file(path).ok();
        }
    }

    /// The file of `sid`, refusing anything that isn't a plain id (no path tricks).
    fn transcript(&self, sid: &str) -> Option<PathBuf> {
        let plain = !sid.is_empty() && sid.len() <= 64 && sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        plain.then(|| self.dir.join(format!("{sid}.jsonl")))
    }
}

fn create(path: &Path, append: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).write(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn restrict(_: &Path, _: u32) -> std::io::Result<()> {
    Ok(())
}
