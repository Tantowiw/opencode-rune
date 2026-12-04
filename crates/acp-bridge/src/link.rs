//! A session's link to the agent (state machine 9, B1 of the Fase 0 review). Every state but
//! `Creating` carries the agent's session id: it exists exactly when the agent has made the session.
//!
//! ```text
//! Creating(AwaitingAgent) --Send--> Creating(Requested) --ok--> Active
//!                                                       --err/agent lost--> (the bridge drops the session)
//! Unloaded | Failed --Want--> Loading(Queued) --Send--> Loading(Requested{replay}) --ok--> Active
//!                                                                                --err/agent lost--> Failed
//! Active --agent lost--> Unloaded
//! Unloaded | Failed --Renew--> Creating(AwaitingAgent)   (a bridge session never prompted: the
//!                                                         agent keeps no such session, so it is made again)
//! ```
//!
//! `Send` carries a request id reserved by the loop ([`crate::rpc::Rpc::reserve`]); a transition
//! that takes it returns the effect asking for the request to be written. An answer only counts
//! for the request the state recorded.

use serde_json::Value;

use crate::replay::Replay;

#[derive(Debug)]
pub enum Creating {
    /// `session/new` waits for the agent to be Ready.
    AwaitingAgent,
    Requested { rpc: u64 },
}

#[derive(Debug)]
pub enum Loading {
    /// Waiting its turn: loads run one at a time.
    Queued,
    /// `session/load` sent; `replay` collects the history the agent streams back first.
    Requested { rpc: u64, replay: Replay },
}

#[derive(Debug)]
pub enum Link {
    /// Made by the app (`POST /api/session`), not yet by the agent.
    Creating(Creating),
    /// Known (from the map or `session/list`) but not loaded into this agent process.
    Unloaded { acp: String },
    Loading { acp: String, phase: Loading },
    /// Live in the agent: prompts go straight to it.
    Active { acp: String },
    /// The last load failed (a new `Want` tries again).
    Failed { acp: String, message: String },
}

pub enum LinkEvent<'a> {
    /// The loop may send this link's request as `rpc` (the agent is Ready, and for a load, it's
    /// this session's turn). `since`: when the session began, the replay's clock for an agent
    /// whose history carries no times (omp).
    Send { rpc: u64, since: i64 },
    /// A prompt or an explicit open needs the session loaded.
    Want,
    /// A replayed update of the load in flight.
    Replayed { update: &'a Value, agent: &'a str },
    /// `session/new` answered: the agent's session id, or why not.
    Created { rpc: u64, result: Result<String, String> },
    /// `session/load` answered.
    Loaded { rpc: u64, result: Result<(), String> },
    AgentLost { why: String },
    /// The bridge's own session was never prompted: the agent doesn't keep those across its
    /// restarts (`session/load` answers "Session not found"), so it is made anew.
    Renew,
}

#[derive(Debug)]
pub enum LinkEffect {
    None,
    SendNew { rpc: u64 },
    SendLoad { rpc: u64, acp: String },
    /// Put the session in the load queue.
    Enqueue,
    Created { acp: String },
    /// The session never came to be: the loop drops it and answers its create with an error.
    CreateFailed { message: String },
    /// The old agent session id is dropped; `session/new` goes out when the agent is Ready.
    Renew { old: String },
    /// The replay, as page messages.
    Ready { replay: Vec<Value> },
    LoadFailed { message: String },
}

pub fn step(link: &mut Link, event: LinkEvent) -> LinkEffect {
    let state = std::mem::replace(link, Link::Creating(Creating::AwaitingAgent));
    let (next, effect) = match (state, event) {
        (Link::Creating(Creating::AwaitingAgent), LinkEvent::Send { rpc, .. }) => (Link::Creating(Creating::Requested { rpc }), LinkEffect::SendNew { rpc }),
        (Link::Creating(Creating::Requested { rpc: sent }), LinkEvent::Created { rpc, result }) if sent == rpc => match result {
            Ok(acp) => (Link::Active { acp: acp.clone() }, LinkEffect::Created { acp }),
            Err(message) => (Link::Creating(Creating::AwaitingAgent), LinkEffect::CreateFailed { message }),
        },
        (Link::Creating(_), LinkEvent::AgentLost { why }) => (Link::Creating(Creating::AwaitingAgent), LinkEffect::CreateFailed { message: why }),
        (Link::Unloaded { acp } | Link::Failed { acp, .. }, LinkEvent::Want) => (Link::Loading { acp, phase: Loading::Queued }, LinkEffect::Enqueue),
        (Link::Loading { acp, phase: Loading::Queued }, LinkEvent::Send { rpc, since }) => {
            let effect = LinkEffect::SendLoad { rpc, acp: acp.clone() };
            (Link::Loading { acp, phase: Loading::Requested { rpc, replay: Replay::since(since) } }, effect)
        }
        (Link::Loading { acp, phase: Loading::Requested { rpc, mut replay } }, LinkEvent::Replayed { update, agent }) => {
            replay.push(update, agent, &acp);
            (Link::Loading { acp, phase: Loading::Requested { rpc, replay } }, LinkEffect::None)
        }
        (Link::Loading { acp, phase: Loading::Requested { rpc: sent, replay } }, LinkEvent::Loaded { rpc, result }) if sent == rpc => match result {
            Ok(()) => (Link::Active { acp }, LinkEffect::Ready { replay: replay.finish() }),
            Err(message) => (Link::Failed { acp, message: message.clone() }, LinkEffect::LoadFailed { message }),
        },
        (Link::Loading { acp, .. }, LinkEvent::AgentLost { why }) => (Link::Failed { acp, message: why.clone() }, LinkEffect::LoadFailed { message: why }),
        (Link::Active { acp }, LinkEvent::AgentLost { .. }) => (Link::Unloaded { acp }, LinkEffect::None),
        (Link::Unloaded { acp } | Link::Failed { acp, .. }, LinkEvent::Renew) => (Link::Creating(Creating::AwaitingAgent), LinkEffect::Renew { old: acp }),
        (state, _) => (state, LinkEffect::None),
    };
    *link = next;
    effect
}

impl Link {
    /// The agent's session id, once the agent has made the session.
    pub fn acp(&self) -> Option<&str> {
        match self {
            Link::Creating(_) => None,
            Link::Unloaded { acp } | Link::Loading { acp, .. } | Link::Active { acp } | Link::Failed { acp, .. } => Some(acp),
        }
    }
}
