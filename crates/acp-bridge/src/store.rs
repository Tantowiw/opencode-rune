//! The bridge's files (decision R3, `docs/acp-contract.md` §9.6): under the data folder the app
//! passes in (`<app data>/acp-bridge/<agent>/`, folders created 0700, files 0600):
//!
//! - `bridge.lock`: held (an advisory file lock) for the bridge's life, so two bridges never share
//!   the folder.
//! - `sessions.json`: the session map (`ses_… ↔` the agent's session id, with each session's
//!   metadata) and the projects asked for, written whole and atomically (temporary file + rename).
//! - `<ses_id>.jsonl`: a transcript the bridge owns, one operation per line: `{"msg": {…}}`
//!   writes a message (the last write of an id wins), `{"drop": [ids]}` hides messages (a rewind).
//!
//! The agent's own history (`session/load`) loses diffs and tool inputs on replay
//! (`docs/acp-contract.md` K14), so for sessions the bridge ran these files are the record.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub struct Disk {
    dir: PathBuf,
    /// Held open with its lock for the bridge's life.
    _lock: File,
}

impl Disk {
    /// Opens (creating) the folder and takes its lock; an error when another bridge holds it.
    pub fn open(dir: &Path) -> std::io::Result<Disk> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        restrict(dir, 0o700)?;
        let lock = create(&dir.join("bridge.lock"), true)?;
        lock.try_lock().map_err(|_| std::io::Error::other("another bridge is using this folder"))?;
        Ok(Disk { dir: dir.to_owned(), _lock: lock })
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
    /// bridge has no file for it (then the transcript is unknown, never empty).
    pub fn load_transcript(&self, sid: &str) -> Option<Vec<Value>> {
        let file = File::open(self.transcript(sid)?).ok()?;
        let mut reader = BufReader::new(file);
        // Messages in first-write order, the last write of each id winning (`None`: dropped).
        let mut messages: Vec<Option<Value>> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {}
                // An unreadable stretch ends the file as far as it can be read.
                Err(_) => break,
            }
            // A torn or damaged line (a crash mid-write) is skipped, and reading goes on.
            let Ok(op) = serde_json::from_slice::<Value>(&line) else { continue };
            if let Some(msg) = op.get("msg").filter(|m| m["id"].is_string()) {
                let id = msg["id"].as_str().unwrap_or("").to_owned();
                match index.get(&id) {
                    Some(&i) => messages[i] = Some(msg.clone()),
                    None => {
                        index.insert(id, messages.len());
                        messages.push(Some(msg.clone()));
                    }
                }
            } else if let Some(ids) = op["drop"].as_array() {
                for id in ids.iter().filter_map(Value::as_str) {
                    if let Some(i) = index.remove(id) {
                        messages[i] = None;
                    }
                }
            }
        }
        Some(messages.into_iter().flatten().collect())
    }

    /// Appends operations to `sid`'s transcript.
    pub fn append(&self, sid: &str, ops: &[Value]) -> std::io::Result<()> {
        let path = self.transcript(sid).ok_or_else(|| std::io::Error::other("invalid session id"))?;
        let mut file = create(&path, true)?;
        let mut bytes = Vec::new();
        // A torn last line (no newline) would swallow the next operation.
        if file.seek(SeekFrom::End(0))? > 0 {
            let mut last = [0u8; 1];
            let mut reader = File::open(&path)?;
            reader.seek(SeekFrom::End(-1))?;
            reader.read_exact(&mut last)?;
            if last[0] != b'\n' {
                bytes.push(b'\n');
            }
        }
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
        valid_id(sid).then(|| self.dir.join(format!("{sid}.jsonl")))
    }
}

/// A session id the bridge accepts: `ses_` and up to 60 letters and digits.
pub fn valid_id(sid: &str) -> bool {
    sid.strip_prefix("ses_").is_some_and(|rest| !rest.is_empty() && rest.len() <= 60 && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn create(path: &Path, append: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).write(true).read(true);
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
