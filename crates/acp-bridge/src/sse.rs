//! `/api/event` subscribers (state machine 10 in `docs/acp-plan.md` §6).
//!
//! Wire format as recorded from OpenCode 2.3.2 (`docs/acp-contract.md` §2): `data: <json>` frames
//! separated by blank lines, `server.connected` first, then the comment `: heartbeat` at once and
//! every 15 s. A subscriber's connection thread drains a bounded channel; one that falls
//! [`BACKLOG`] frames behind is a slow consumer and is closed (the app reconnects and re-reads).

use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::endpoint::Scope;

const BACKLOG: usize = 8192;
const HEARTBEAT: Duration = Duration::from_secs(15);
pub const HEARTBEAT_FRAME: &[u8] = b": heartbeat\n\n";

enum SubState {
    /// Channel made; the greeting not yet queued.
    Connecting,
    /// Greeted; `last` is when a frame was last queued.
    Open { last: Instant },
    /// Disconnected or too slow: removed at the next sweep.
    Closed,
}

enum SubEvent {
    Greeted(Instant),
    Sent(Instant),
    Failed,
    Tick(Instant),
}

#[derive(PartialEq, Eq)]
enum SubEffect {
    None,
    Heartbeat,
}

fn step(state: &mut SubState, event: SubEvent) -> SubEffect {
    match (&*state, event) {
        (SubState::Closed, _) => SubEffect::None,
        (_, SubEvent::Failed) => {
            *state = SubState::Closed;
            SubEffect::None
        }
        (SubState::Connecting, SubEvent::Greeted(now)) | (SubState::Open { .. }, SubEvent::Sent(now)) => {
            *state = SubState::Open { last: now };
            SubEffect::None
        }
        (SubState::Open { last }, SubEvent::Tick(now)) if now.duration_since(*last) >= HEARTBEAT => SubEffect::Heartbeat,
        _ => SubEffect::None,
    }
}

struct Subscriber {
    tx: SyncSender<Vec<u8>>,
    state: SubState,
    /// A delegate hears only what `broadcast` is given as its hint: `{type, sessionID}` of delegations.
    scope: Scope,
}

impl Subscriber {
    fn push(&mut self, frame: Vec<u8>, now: Instant) {
        let event = match self.tx.try_send(frame) {
            Ok(()) => SubEvent::Sent(now),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => SubEvent::Failed,
        };
        step(&mut self.state, event);
    }
}

#[derive(Default)]
pub struct Hub {
    subs: Vec<Subscriber>,
}

impl Hub {
    /// A new subscriber: the receiver its connection streams from, greeted with
    /// `server.connected` and the first heartbeat.
    pub fn subscribe(&mut self, now: Instant, scope: Scope) -> Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::sync_channel(BACKLOG);
        let mut sub = Subscriber { tx, state: SubState::Connecting, scope };
        let connected = frame(&json!({ "id": crate::ids::ascending("evt"), "type": "server.connected", "data": {} }));
        let greeted = sub.tx.try_send(connected).is_ok() && sub.tx.try_send(HEARTBEAT_FRAME.to_vec()).is_ok();
        step(&mut sub.state, if greeted { SubEvent::Greeted(now) } else { SubEvent::Failed });
        self.subs.push(sub);
        self.sweep();
        rx
    }

    /// Sends one event envelope to every full subscriber, and `hint` (the event with no payload, `None`
    /// when it is not about a delegation) to every delegate.
    pub fn broadcast(&mut self, envelope: &Value, hint: Option<&Value>, now: Instant) {
        let (full, short) = (frame(envelope), hint.map(frame));
        for sub in &mut self.subs {
            match (sub.scope, &short) {
                (Scope::Full, _) => sub.push(full.clone(), now),
                (Scope::Delegate, Some(short)) => sub.push(short.clone(), now),
                (Scope::Delegate, None) => {}
            }
        }
        self.sweep();
    }

    /// Heartbeats for subscribers quiet for 15 s.
    pub fn tick(&mut self, now: Instant) {
        for sub in &mut self.subs {
            if step(&mut sub.state, SubEvent::Tick(now)) == SubEffect::Heartbeat {
                sub.push(HEARTBEAT_FRAME.to_vec(), now);
            }
        }
        self.sweep();
    }

    fn sweep(&mut self) {
        self.subs.retain(|s| !matches!(s.state, SubState::Closed));
    }
}

fn frame(envelope: &Value) -> Vec<u8> {
    let mut out = b"data: ".to_vec();
    out.extend(serde_json::to_vec(envelope).unwrap_or_default());
    out.extend_from_slice(b"\n\n");
    out
}
