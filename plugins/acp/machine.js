// One ACP agent's server entry (a fork-only plugin: the official app has no ACP), as plain data.
// The entry runs the app's own binary as the agent's bridge (`opencode-desktop --acp-bridge`,
// `crates/acp-bridge`) and follows the bridge's `/acp/status`. Every completion carries the
// attempt that started it, so a stale one changes nothing. `step` changes the state and returns
// the effects; the controller (`app.js`) runs them.
//
//   stopped | failed | absent --start--> starting --up(ready)--> ready
//                                                 --up(auth)---> auth --signIn--> signingIn --signedIn(ok)--> ready
//                                                 --up(absent)-> absent (the agent isn't installed: quiet)
//                                                 --failed-----> failed                    --signedIn(err)--> auth
//   ready <--status(ready)-- auth;  ready --status(auth)--> auth
//   ready | auth | signingIn --exited--> starting (again, at most RESTARTS times in a row) | failed
//   starting --exited--> failed

const machine = {};

// How many times in a row a bridge that was up starts again by itself after it ends.
const RESTARTS = 2;

machine.create = function create() {
    return { attempt: 0, kind: "stopped", url: "", password: "", message: "", restarts: 0 };
};

// The agent's command couldn't run at all (not installed): nothing to report, nothing to list.
function absent(message) {
    return typeof message === "string" && /could not start/.test(message);
}

function failed(s, message) {
    s.kind = "failed";
    s.url = "";
    s.password = "";
    s.message = message || "";
}

// One event; the effects to run.
machine.step = function step(s, e) {
    const current = e.attempt === undefined || e.attempt === s.attempt;
    switch (e.type) {
        case "start":
            if (s.kind !== "stopped" && s.kind !== "failed" && s.kind !== "absent") {
                return [];
            }
            s.attempt += 1;
            s.kind = "starting";
            s.message = "";
            s.restarts = 0;
            return [{ type: "spawn", attempt: s.attempt, delay: 0 }];
        case "up":
            // The bridge answers and its agent has settled: ready, or it wants a sign-in.
            if (!current || s.kind !== "starting") {
                return [];
            }
            s.url = e.url;
            s.password = e.password;
            if (e.state === "ready") {
                s.kind = "ready";
                s.restarts = 0;
            } else if (e.state === "auth") {
                s.kind = "auth";
                s.message = e.message || "";
                s.restarts = 0;
            } else if (absent(e.message)) {
                s.kind = "absent";
                s.url = "";
                s.password = "";
                s.message = e.message;
                return [{ type: "kill", attempt: s.attempt }];
            } else {
                failed(s, e.message);
                return [{ type: "kill", attempt: s.attempt }];
            }
            return [{ type: "watch", attempt: s.attempt }];
        case "failed":
            if (!current || s.kind === "stopped" || s.kind === "failed") {
                return [];
            }
            failed(s, e.message);
            return [{ type: "kill", attempt: s.attempt }];
        case "status":
            // What the bridge says later: an agent can ask for a sign-in after it was ready.
            if (!current) {
                return [];
            }
            if (s.kind === "ready" && e.state === "auth") {
                s.kind = "auth";
                s.message = e.message || "";
            } else if (s.kind === "auth" && e.state === "ready") {
                s.kind = "ready";
                s.message = "";
            } else if ((s.kind === "ready" || s.kind === "auth") && e.state === "failed") {
                failed(s, e.message);
                return [{ type: "kill", attempt: s.attempt }];
            }
            return [];
        case "signIn":
            if (s.kind !== "auth") {
                return [];
            }
            s.kind = "signingIn";
            return [{ type: "authenticate", attempt: s.attempt }];
        case "signedIn":
            if (!current || s.kind !== "signingIn") {
                return [];
            }
            if (e.ok) {
                s.kind = "ready";
                s.message = "";
            } else {
                s.kind = "auth";
                s.message = e.message || "";
            }
            return [];
        case "exited":
            if (!current || s.kind === "stopped" || s.kind === "failed" || s.kind === "absent") {
                return [];
            }
            // A bridge that was up and ended starts again (after a pause), a few times in a row.
            if ((s.kind === "ready" || s.kind === "auth" || s.kind === "signingIn") && s.restarts < RESTARTS) {
                s.restarts += 1;
                s.attempt += 1;
                s.kind = "starting";
                s.url = "";
                s.password = "";
                s.message = e.message || "";
                return [{ type: "spawn", attempt: s.attempt, delay: 2 * s.restarts }];
            }
            failed(s, e.message);
            return [];
        case "dispose":
            // The plugin goes away: let the bridge go.
            if (s.kind === "stopped") {
                return [];
            }
            s.kind = "stopped";
            return [{ type: "kill", attempt: s.attempt }];
        default:
            return [];
    }
};

// The server entry the source lists (`ServerEntry`): reachable only when ready; listed when the
// user can do something with it (use it, or sign in).
machine.entry = function entry(s, id, name, label) {
    const state =
        s.kind === "ready" ? "ready" : s.kind === "auth" || s.kind === "signingIn" ? "auth" : s.kind === "starting" ? "starting" : s.kind === "failed" ? "failed" : "stopped";
    const out = { id, name, label, state, listed: state === "ready" || state === "auth" };
    if (state === "ready") {
        out.http = { url: s.url, password: s.password };
    }
    return out;
};

module.exports = machine;