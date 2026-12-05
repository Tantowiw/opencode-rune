//! The event watcher (`docs/acp-delegate-plan.md` §4): one `GET /api/event` per bridge, however
//! many sessions are delegated (a bridge takes 64 connections), turned into wake-ups. A waiter
//! never trusts the stream for the truth: an event only says "look again", and the answer is
//! always read from the bridge (`status`). Per bridge:
//!
//! ```text
//! Connecting{n} --Connected--> Live                 Live --Lost--> Backoff{1}   (waiters wake)
//! Connecting{n} --Lost--> Backoff{n+1}              Backoff{n} --Retry--> Connecting{n}
//! ```

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::discover::Discovery;

/// The bridge sends a heartbeat every 15 s: a stream silent for longer is dead.
const SILENCE: Duration = Duration::from_secs(45);

/// Asks a call to stop waiting (`notifications/cancelled`). It never stops the agent's turn.
#[derive(Default)]
pub struct Cancel(std::sync::atomic::AtomicBool);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[derive(Default)]
struct Inner {
    /// Counts every event worth looking again for; a waiter sleeps until it moves.
    generation: u64,
    watching: BTreeSet<String>,
}

/// Where watchers leave their wake-ups and waiters sleep.
#[derive(Default)]
pub struct Board {
    inner: Mutex<Inner>,
    changed: Condvar,
}

impl Board {
    pub fn generation(&self) -> u64 {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).generation
    }

    fn wake(&self) {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).generation += 1;
        self.changed.notify_all();
    }

    /// Sleeps until something happened after generation `seen`, `timeout` passes or the call is
    /// cancelled; the generation then.
    pub fn sleep_after(&self, seen: u64, timeout: Duration, cancel: &Cancel) -> u64 {
        let end = Instant::now() + timeout;
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        while inner.generation == seen && !cancel.cancelled() {
            let Some(left) = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { break };
            // Short sleeps, so a cancel is noticed.
            let (guard, _) = self.changed.wait_timeout(inner, left.min(Duration::from_millis(500))).unwrap_or_else(PoisonError::into_inner);
            inner = guard;
        }
        inner.generation
    }

    /// Starts watching `agent`'s bridge, once.
    pub fn watch(self: &Arc<Self>, discovery: &Arc<Discovery>, agent: &str) {
        if !self.inner.lock().unwrap_or_else(PoisonError::into_inner).watching.insert(agent.to_owned()) {
            return;
        }
        let (board, discovery, agent) = (self.clone(), discovery.clone(), agent.to_owned());
        let spawned = std::thread::Builder::new().name(format!("acp-mcp-watch-{agent}")).spawn(move || run(&board, &discovery, &agent));
        if spawned.is_err() {
            eprintln!("acp-mcp: could not start a watcher");
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Watch {
    Connecting { n: u32 },
    Live,
    Backoff { n: u32 },
}

enum WatchEvent {
    Connected,
    Lost,
    Retry,
}

#[derive(Debug, PartialEq, Eq)]
enum WatchEffect {
    None,
    /// Waiters look again.
    Wake,
    /// Open the stream.
    Connect,
    /// Wait this long, then `Retry` (waking waiters first when the stream was live: they look again).
    Sleep { delay: Duration, wake: bool },
}

fn step(watch: &mut Watch, event: WatchEvent) -> WatchEffect {
    let delay = |n: u32| Duration::from_secs((1u64 << n.saturating_sub(1).min(4)).min(15));
    let (next, effect) = match (&*watch, event) {
        (Watch::Connecting { .. }, WatchEvent::Connected) => (Watch::Live, WatchEffect::Wake),
        (Watch::Connecting { n }, WatchEvent::Lost) => (Watch::Backoff { n: n + 1 }, WatchEffect::Sleep { delay: delay(n + 1), wake: false }),
        (Watch::Live, WatchEvent::Lost) => (Watch::Backoff { n: 1 }, WatchEffect::Sleep { delay: delay(1), wake: true }),
        (Watch::Backoff { n }, WatchEvent::Retry) => (Watch::Connecting { n: *n }, WatchEffect::Connect),
        // Any other pair leaves the state as it is.
        _ => return WatchEffect::None,
    };
    *watch = next;
    effect
}

/// Whether an event is one a waiter should look again for.
fn relevant(event: &Value) -> bool {
    event["type"].as_str().is_some_and(|t| t.starts_with("session.execution.") || t.starts_with("permission.") || t.starts_with("session.inbox.") || t == "session.deleted")
}

fn run(board: &Board, discovery: &Discovery, agent: &str) {
    let mut watch = Watch::Backoff { n: 0 };
    let mut effect = step(&mut watch, WatchEvent::Retry);
    loop {
        effect = match effect {
            WatchEffect::Connect => match connect(discovery, agent) {
                Some(reader) => {
                    if step(&mut watch, WatchEvent::Connected) == WatchEffect::Wake {
                        board.wake();
                    }
                    read_events(board, reader);
                    step(&mut watch, WatchEvent::Lost)
                }
                None => step(&mut watch, WatchEvent::Lost),
            },
            WatchEffect::Sleep { delay, wake } => {
                if wake {
                    board.wake();
                }
                std::thread::sleep(delay);
                step(&mut watch, WatchEvent::Retry)
            }
            // Not reached (the table gives these only where the loop does not look); never a spin.
            WatchEffect::Wake | WatchEffect::None => {
                std::thread::sleep(Duration::from_secs(1));
                step(&mut watch, WatchEvent::Retry)
            }
        };
    }
}

fn connect(discovery: &Discovery, agent: &str) -> Option<BufReader<Box<dyn std::io::Read + Send + Sync>>> {
    let endpoint = discovery.refresh(agent)?;
    // No time for the whole stream (it lasts); `SILENCE` for each read, which the heartbeat keeps from running out.
    let request = endpoint.agent().get(&endpoint.url("/api/event")).config().timeout_global(None).timeout_recv_response(Some(Duration::from_secs(10))).timeout_per_read(Some(SILENCE)).build().header("authorization", endpoint.authorization());
    let response = request.call().ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let reader: Box<dyn std::io::Read + Send + Sync> = Box::new(response.into_body().into_reader());
    Some(BufReader::new(reader))
}

fn read_events(board: &Board, reader: BufReader<Box<dyn std::io::Read + Send + Sync>>) {
    for line in reader.lines() {
        let Ok(line) = line else { return };
        let Some(data) = line.strip_prefix("data:") else { continue };
        if serde_json::from_str::<Value>(data.trim()).is_ok_and(|event| relevant(&event)) {
            board.wake();
        }
    }
}
