//! The tools as MCP lists them.

use serde_json::{Value, json};

const WAIT: &str = "How long to wait, in seconds, before answering with where things stand (the server's default when left out). A running session is not stopped by a wait that ends.";

pub fn tools() -> Value {
    json!([
        {
            "name": "list_agents",
            "description": "The agents available to delegate to: whether each is running, busy, runs one session at a time, and its models (with thinking levels) and modes. Needs OpenCode (Rune) running.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "roles",
            "description": "The roles you can delegate as (implementer, reviewer, explorer, ...): which agent, model, effort and mode each means, where it came from, and whether it checks out against what is running. Read only: the user edits roles.",
            "inputSchema": { "type": "object", "properties": { "directory": { "type": "string", "description": "A project folder: its .opencode/agent-roles.json may restrict roles." } } },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "delegate",
            "description": "Hands a task to an agent in a new session that shows in OpenCode (Rune) with a \"⇢\" title; its permission requests wait for the user there. Give a role, or agent with optional model, effort and mode. The task must stand alone: what to do, which files, how to know it is done, what not to touch. Returns the Status when the turn ends, or running after wait_seconds: then call wait. Never edit the same files while it runs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "The full instructions for the agent." },
                    "directory": { "type": "string", "description": "Absolute path of the folder to work in." },
                    "role": { "type": "string", "description": "A role from the roles tool. Left out with no agent: the default role." },
                    "agent": { "type": "string", "description": "An agent id from list_agents (devin, omp, pi). Instead of a role." },
                    "model": { "type": "string", "description": "A model id from list_agents; null or left out is the agent's own default." },
                    "effort": { "type": "string", "description": "A thinking level of that model." },
                    "mode": { "type": "string", "description": "A mode of the agent (Devin: accept edits, auto, ask, plan, bypass permissions; omp: default, plan)." },
                    "worktree": { "type": "string", "enum": ["current"], "description": "Where to work: current is the folder itself (new is not available yet)." },
                    "title": { "type": "string", "description": "A short title for the session." },
                    "strict": { "type": "boolean", "description": "Default true: a model, effort or mode the session does not end up running with is an error and nothing is sent. false runs anyway and says so in warnings." },
                    "force": { "type": "boolean", "description": "For an agent that runs one session at a time (pi) and is busy: open the session anyway, stopping what runs." },
                    "wait_seconds": { "type": "number", "description": WAIT }
                },
                "required": ["task", "directory"]
            }
        },
        {
            "name": "wait",
            "description": "Waits for delegated sessions: returns as soon as one finishes or changes state (running, queued, needs_permission, idle, failed, stopped), or after wait_seconds. Pass only the sessions you are still waiting for: a finished one returns at once.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_ids": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 16 },
                    "wait_seconds": { "type": "number", "description": WAIT }
                },
                "required": ["session_ids"]
            }
        },
        {
            "name": "result",
            "description": "A delegated session's outcome in full: the agent's final answer (cut at 16000 characters; offset continues), the git diff since the work started, and the tools it ran.",
            "inputSchema": {
                "type": "object",
                "properties": { "session_id": { "type": "string" }, "offset": { "type": "number", "description": "Character offset into the reply, to read on after a truncated one." } },
                "required": ["session_id"]
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "stop",
            "description": "Stops a delegated session's running turn. The session stays in the app.",
            "inputSchema": { "type": "object", "properties": { "session_id": { "type": "string" } }, "required": ["session_id"] },
            "annotations": { "destructiveHint": false }
        }
    ])
}
