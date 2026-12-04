//! A session's link to the agent (state machine 9, B1 of the Fase 0 review).
//!
//! ```text
//! Creating(AwaitingAgent) --Send--> Creating(Requested) --ok--> Active
//!                                                       --err/agent lost--> Failed (the bridge drops the session)
//! Unloaded | Failed --Want--> Loading(Queued) --Send--> Loading(Requested{replay}) --ok--> Active
//!                                                                                --err/agent lost--> Failed
//! Active --agent lost--> Unloaded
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
    Unloaded,
    Loading(Loading),
    /// Live in the agent: prompts go straight to it.
    Active,
    /// The last load failed (a new `Want` tries again).
    Failed { message: String },
}

pub enum LinkEvent<'a> {
    /// The loop may send this link's request as `rpc` (the agent is Ready, and for a load, it's
    /// this session's turn).
    Send { rpc: u64 },
    /// A prompt or an explicit open needs the session loaded.
    Want,
    /// A replayed update of the load in flight.
    Replayed { update: &'a Value, agent: &'a str, acp: &'a str },
    /// `session/new` answered: the agent's session id, or why not.
    Created { rpc: u64, result: Result<String, String> },
    /// `session/load` answered.
    Loaded { rpc: u64, result: Result<(), String> },
    AgentLost { why: String },
}

#[derive(Debug)]
pub enum LinkEffect {
    None,
    SendNew { rpc: u64 },
    SendLoad { rpc: u64 },
    /// Put the session in the load queue.
    Enqueue,
    Created { acp: String },
    /// The session never came to be: the loop drops it and answers its create with an error.
    CreateFailed { message: String },
    /// The replay, as page messages.
    Ready { replay: Vec<Value> },
    LoadFailed { message: String },
}

pub fn step(link: &mut Link, event: LinkEvent) -> LinkEffect {
    let state = std::mem::replace(link, Link::Unloaded);
    let (next, effect) = match (state, event) {
        (Link::Creating(Creating::AwaitingAgent), LinkEvent::Send { rpc }) => (Link::Creating(Creating::Requested { rpc }), LinkEffect::SendNew { rpc }),
        (Link::Creating(Creating::Requested { rpc: sent }), LinkEvent::Created { rpc, result }) if sent == rpc => match result {
            Ok(acp) => (Link::Active, LinkEffect::Created { acp }),
            Err(message) => (Link::Failed { message: message.clone() }, LinkEffect::CreateFailed { message }),
        },
        (Link::Creating(_), LinkEvent::AgentLost { why }) => (Link::Failed { message: why.clone() }, LinkEffect::CreateFailed { message: why }),
        (Link::Unloaded | Link::Failed { .. }, LinkEvent::Want) => (Link::Loading(Loading::Queued), LinkEffect::Enqueue),
        (Link::Loading(Loading::Queued), LinkEvent::Send { rpc }) => (Link::Loading(Loading::Requested { rpc, replay: Replay::default() }), LinkEffect::SendLoad { rpc }),
        (Link::Loading(Loading::Requested { rpc, mut replay }), LinkEvent::Replayed { update, agent, acp }) => {
            replay.push(update, agent, acp);
            (Link::Loading(Loading::Requested { rpc, replay }), LinkEffect::None)
        }
        (Link::Loading(Loading::Requested { rpc: sent, replay }), LinkEvent::Loaded { rpc, result }) if sent == rpc => match result {
            Ok(()) => (Link::Active, LinkEffect::Ready { replay: replay.finish() }),
            Err(message) => (Link::Failed { message: message.clone() }, LinkEffect::LoadFailed { message }),
        },
        (Link::Loading(_), LinkEvent::AgentLost { why }) => (Link::Failed { message: why.clone() }, LinkEffect::LoadFailed { message: why }),
        (Link::Active, LinkEvent::AgentLost { .. }) => (Link::Unloaded, LinkEffect::None),
        (state, _) => (state, LinkEffect::None),
    };
    *link = next;
    effect
}
