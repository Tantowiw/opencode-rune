// One ACP agent's server entry (a fork-only plugin: the official app has no ACP), as plain data.
// The entry runs the app's own binary as the agent's bridge (`opencode-desktop --acp-bridge`,
// `crates/acp-bridge`) and follows the bridge's `/acp/status`. Every completion carries the
// attempt that started it, so a stale one changes nothing. `step` changes the state and returns
// the effects; the controller (`app.js`) runs them.
//
//   stopped | failed --start--> starting --up(ready)--> ready
//                                        --up(auth)---> auth --signIn--> signingIn --signedIn(ok)--> ready
//                                        --failed-----> failed                    --signedIn(err)--> auth
//   ready <--status(ready)-- auth;  ready --status(auth)--> auth
//   starting | ready | auth | signingIn --exited--> failed

const machine = {};

machine.create = function create() {
    return { attempt: 0, kind: "stopped", url: "", password: "", message: "" };
};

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
            if (s.kind !== "stopped" && s.kind !== "failed") {
                return [];
            }
            s.attempt += 1;
            s.kind = "starting";
            s.message = "";
            return [{ type: "spawn", attempt: s.attempt }];
        case "up":
            // The bridge answers and its agent has settled: ready, or it wants a sign-in.
            if (!current || s.kind !== "starting") {
                return [];
            }
            s.url = e.url;
            s.password = e.password;
            if (e.state === "ready") {
                s.kind = "ready";
            } else if (e.state === "auth") {
                s.kind = "auth";
                s.message = e.message || "";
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
            if (!current || s.kind === "stopped" || s.kind === "failed") {
                return [];
            }
            failed(s, e.message);
            return [];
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