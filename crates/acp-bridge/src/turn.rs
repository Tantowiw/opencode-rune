//! One prompt turn (state machine 4) and its streaming block (state machine 5).
//!
//! ```text
//! Idle --Started--> Prompting --first output--> Streaming --Cancel--> Cancelling
//!   ^                    |                          |                    | Ended / deadline Tick
//!   +----- Ended --------+--------- Ended ----------+--------------------+
//! ```
//!
//! Every effect names its assistant message, so the loop never guesses which message a late
//! effect belongs to. An `Ended` only counts for the `session/prompt` request the turn sent. A
//! cancel the agent never answers ends the turn as interrupted at its deadline.

use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Reasoning,
}

impl Kind {
    pub fn part(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Reasoning => "reasoning",
        }
    }
}

/// The open streaming block of the running turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    None,
    Open { kind: Kind, ordinal: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finish {
    Succeeded,
    Interrupted,
    Failed(String),
}

/// A running turn's data, with the tool calls and permission requests that belong to it.
#[derive(Debug)]
pub struct Live {
    pub assistant: String,
    /// The `session/prompt` request this turn waits on.
    pub rpc: u64,
    pub block: Block,
    texts: u32,
    reasonings: u32,
    pub tools: Vec<crate::tools::Tool>,
    pub asks: Vec<crate::permission::Ask>,
    /// Tool input bytes this message may still carry (`tools::MESSAGE_BUDGET`).
    pub budget: usize,
}

#[derive(Debug)]
pub enum Turn {
    Idle,
    /// `session/prompt` sent; nothing back yet.
    Prompting(Live),
    /// The agent is answering.
    Streaming(Live),
    /// `session/cancel` sent; waiting for `stopReason: cancelled` until `deadline`.
    Cancelling { live: Live, deadline: Instant },
}

pub enum TurnEvent {
    Started { assistant: String, rpc: u64 },
    Chunk(Kind),
    /// Output that isn't text (a tool call, a plan): ends the open block.
    Output,
    Cancel { deadline: Instant },
    Tick(Instant),
    Ended { rpc: u64, finish: Finish },
}

#[derive(Debug)]
pub enum TurnEffect {
    FirstToken { assistant: String },
    Open { assistant: String, kind: Kind, ordinal: u32 },
    Delta { assistant: String, kind: Kind, ordinal: u32 },
    Close { assistant: String, kind: Kind, ordinal: u32 },
    SendCancel,
    /// The turn is over: its data for the loop to settle.
    Finished { live: Live, finish: Finish },
}

pub fn step(turn: &mut Turn, event: TurnEvent) -> Vec<TurnEffect> {
    let state = std::mem::replace(turn, Turn::Idle);
    let (next, effects) = match (state, event) {
        (Turn::Idle, TurnEvent::Started { assistant, rpc }) => (Turn::Prompting(Live { assistant, rpc, block: Block::None, texts: 0, reasonings: 0, tools: Vec::new(), asks: Vec::new(), budget: crate::tools::MESSAGE_BUDGET }), Vec::new()),
        (Turn::Prompting(mut live), TurnEvent::Chunk(kind)) => {
            let mut fx = vec![TurnEffect::FirstToken { assistant: live.assistant.clone() }];
            fx.extend(chunk(&mut live, kind));
            (Turn::Streaming(live), fx)
        }
        (Turn::Prompting(live), TurnEvent::Output) => {
            let fx = vec![TurnEffect::FirstToken { assistant: live.assistant.clone() }];
            (Turn::Streaming(live), fx)
        }
        (Turn::Streaming(mut live), TurnEvent::Chunk(kind)) => {
            let fx = chunk(&mut live, kind);
            (Turn::Streaming(live), fx)
        }
        (Turn::Cancelling { mut live, deadline }, TurnEvent::Chunk(kind)) => {
            let fx = chunk(&mut live, kind);
            (Turn::Cancelling { live, deadline }, fx)
        }
        (Turn::Streaming(mut live), TurnEvent::Output) => {
            let fx = close(&mut live);
            (Turn::Streaming(live), fx)
        }
        (Turn::Cancelling { mut live, deadline }, TurnEvent::Output) => {
            let fx = close(&mut live);
            (Turn::Cancelling { live, deadline }, fx)
        }
        (Turn::Prompting(live) | Turn::Streaming(live), TurnEvent::Cancel { deadline }) => (Turn::Cancelling { live, deadline }, vec![TurnEffect::SendCancel]),
        (Turn::Cancelling { mut live, deadline }, TurnEvent::Tick(now)) if now >= deadline => {
            let mut fx = close(&mut live);
            fx.push(TurnEffect::Finished { live, finish: Finish::Interrupted });
            (Turn::Idle, fx)
        }
        (Turn::Prompting(mut live) | Turn::Streaming(mut live), TurnEvent::Ended { rpc, finish }) if live.rpc == rpc => {
            let mut fx = close(&mut live);
            fx.push(TurnEffect::Finished { live, finish });
            (Turn::Idle, fx)
        }
        // A turn that was being cancelled ended interrupted, even when the agent finished it
        // (`end_turn`) before it saw the cancel; a failure is still a failure.
        (Turn::Cancelling { mut live, .. }, TurnEvent::Ended { rpc, finish }) if live.rpc == rpc => {
            let finish = if finish == Finish::Succeeded { Finish::Interrupted } else { finish };
            let mut fx = close(&mut live);
            fx.push(TurnEffect::Finished { live, finish });
            (Turn::Idle, fx)
        }
        (state, _) => (state, Vec::new()),
    };
    *turn = next;
    effects
}

fn chunk(live: &mut Live, kind: Kind) -> Vec<TurnEffect> {
    let assistant = live.assistant.clone();
    if let Block::Open { kind: open, ordinal } = live.block
        && open == kind
    {
        return vec![TurnEffect::Delta { assistant, kind, ordinal }];
    }
    let mut fx = close(live);
    let count = match kind {
        Kind::Text => &mut live.texts,
        Kind::Reasoning => &mut live.reasonings,
    };
    let ordinal = *count;
    *count += 1;
    live.block = Block::Open { kind, ordinal };
    fx.push(TurnEffect::Open { assistant: assistant.clone(), kind, ordinal });
    fx.push(TurnEffect::Delta { assistant, kind, ordinal });
    fx
}

fn close(live: &mut Live) -> Vec<TurnEffect> {
    match std::mem::replace(&mut live.block, Block::None) {
        Block::Open { kind, ordinal } => vec![TurnEffect::Close { assistant: live.assistant.clone(), kind, ordinal }],
        Block::None => Vec::new(),
    }
}

impl Turn {
    pub fn live(&self) -> Option<&Live> {
        match self {
            Turn::Idle => None,
            Turn::Prompting(l) | Turn::Streaming(l) | Turn::Cancelling { live: l, .. } => Some(l),
        }
    }

    pub fn live_mut(&mut self) -> Option<&mut Live> {
        match self {
            Turn::Idle => None,
            Turn::Prompting(l) | Turn::Streaming(l) | Turn::Cancelling { live: l, .. } => Some(l),
        }
    }

    pub fn idle(&self) -> bool {
        matches!(self, Turn::Idle)
    }

    /// Whether a Stop can still cancel it (not already cancelling).
    pub fn stoppable(&self) -> bool {
        matches!(self, Turn::Prompting(_) | Turn::Streaming(_))
    }
}
