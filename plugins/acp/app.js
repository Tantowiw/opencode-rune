// The ACP plugin's app half: once per process. It runs each agent in `agents.js` (Devin CLI, omp, Pi)
// behind the app's own ACP bridge (`opencode-desktop --acp-bridge`, `crates/acp-bridge`,
// `docs/acp-plan.md`) and lists them as the `acp` server source, so each shows as a server the app
// talks to as it does to OpenCode's. Fork-only: the official app has no ACP.
//
// Each agent has a runner of its own: its entry's state machine (`machine.js`), its bridge and
// its dispatch queue. One agent failing, or not being installed, leaves the others as they are.
//
// The bridge learns its password from its stdin's first line and keeps stdin open
// (`keepStdin`): when this half goes away, or the app ends in any way, stdin closes and the
// bridge closes its sessions and ends (`crates/acp-bridge/src/admin.rs`).

const plugin = require("@opencode/plugin");
const machine = require("./machine");
const agents = require("./agents");

// How long the bridge may take to answer `/api/info`, and its agent to settle (Devin's
// `initialize` waits on its MCP servers).
const HEALTH_TIMEOUT = 20;
const SETTLE_TIMEOUT = 90;
// How often a running bridge's status is read (an agent can ask for a sign-in later).
const WATCH_EVERY = 10;
// The host gives `connect` 120 s (`crates/opencode-servers/src/plugin_server.rs`).
const CONNECT_TIMEOUT = 115;
const TAIL = 8;
// How long a bridge whose stdin was closed may take to close its sessions before it is killed.
const LET_GO = 4;

module.exports = plugin.defineApp((ctx) => {
    const Process = ctx.GetService("Process");
    const Http = ctx.GetService("Http");
    const System = ctx.GetService("System");
    const Console = ctx.GetService("Console");
    const I18n = ctx.GetService("I18n");

    // Every agent's entry, as the source lists them.
    const runners = [];
    function publish() {
        source.SetEntries(
            runners.map((r) => machine.entry(r.state, r.agent.id, I18n.T(`agent.${r.agent.id}`), I18n.T("label"))),
            true,
        );
    }

    // One agent's runner: its entry's state, its bridge, its effects.
    function runnerFor(agent) {
        const name = I18n.T(`agent.${agent.id}`);

        const state = machine.create();
        let side = null;

        // Effects of nested dispatches wait their turn, so one step's effects run in order.
        const queue = [];
        let draining = false;
        function dispatch(event) {
            queue.push(event);
            if (draining) {
                return;
            }
            draining = true;
            while (queue.length > 0) {
                const event = queue.shift();
                const before = state.kind;
                for (const effect of machine.step(state, event)) {
                    run(effect);
                }
                if (state.kind === "failed" && before !== "failed" && state.message) {
                    Console.Error(`[acp] ${name}: ${state.message}`);
                } else if (state.kind === "absent" && before !== "absent") {
                    Console.Log(`[acp] ${name} is not installed: ${state.message}`);
                } else if (state.kind === "auth" && before === "signingIn" && state.message) {
                    Console.Error(`[acp] ${name}: ${state.message}`);
                } else if (state.kind === "starting" && (before === "ready" || before === "auth" || before === "signingIn")) {
                    Console.Error(`[acp] ${name}: the bridge ended, starting it again: ${state.message}`);
                }
            }
            draining = false;
            publish();
        }

        function auth() {
            return { user: "opencode", password: side ? side.password : "" };
        }

        async function status(url) {
            const answer = await Http.FetchAsync({ url: `${url}/acp/status`, basicAuth: auth(), timeout: 5 });
            return answer.ok && answer.json ? answer.json : null;
        }

        // Starts the bridge, learns its port from its first stdout line, waits for `/api/info`, then
        // for its agent to settle.
        async function spawn(attempt, delay) {
            if (delay > 0) {
                await task.wait(delay);
                if (state.attempt !== attempt || state.kind !== "starting") {
                    return;
                }
            }
            const password = System.RandomId();
            const s = { attempt, password, process: null, url: "", tail: [], rest: { stdout: "", stderr: "" } };
            side = s;
            const process = Process.Spawn({
                program: "opencode-desktop",
                args: ["--acp-bridge", "--name", agent.id, "--title", name, ...(agent.oneSession ? ["--one-session"] : []), "--", ...agent.command],
                stdin: `${password}\n`,
                keepStdin: true,
            });
            s.process = process;
            process.Output.Connect((stream, text) => {
                // A chunk may end mid-line: the rest waits for the next one.
                const lines = (s.rest[stream] + text).split(/\r?\n/);
                s.rest[stream] = lines.pop();
                for (const line of lines) {
                    if (!/\S/.test(line)) {
                        continue;
                    }
                    if (stream === "stdout" && !s.url) {
                        try {
                            const port = JSON.parse(line).port;
                            if (typeof port === "number") {
                                s.url = `http://127.0.0.1:${port}`;
                                continue;
                            }
                        } catch (_) {
                            // Not the port line.
                        }
                    }
                    s.tail.push(line);
                    if (s.tail.length > TAIL) {
                        s.tail.shift();
                    }
                }
            });
            process.Exited.Connect((exit) => {
                const code = exit.code !== null && exit.code !== undefined ? String(exit.code) : "null";
                const output = s.tail.length > 0 ? `\n${s.tail.join("\n")}` : "";
                const why = exit.error ? `\n${exit.error}` : "";
                if (side === s) {
                    side = null;
                }
                dispatch({ type: "exited", attempt, message: I18n.T("error.exited", { code, output: output + why }) });
            });
            const started = System.Now();
            while (side === s && !s.url) {
                if (System.Now() - started >= HEALTH_TIMEOUT * 1000) {
                    dispatch({ type: "failed", attempt, message: I18n.T("error.noPort", { timeout: HEALTH_TIMEOUT }) });
                    return;
                }
                await task.wait(0.1);
            }
            while (side === s) {
                const answer = await Http.FetchAsync({ url: `${s.url}/api/info`, basicAuth: auth(), timeout: 3 });
                if (answer.ok) {
                    break;
                }
                if (System.Now() - started >= HEALTH_TIMEOUT * 1000) {
                    dispatch({ type: "failed", attempt, message: I18n.T("error.healthTimeout", { timeout: HEALTH_TIMEOUT }) });
                    return;
                }
                await task.wait(0.2);
            }
            while (side === s) {
                const now = await status(s.url);
                if (now && now.state !== "starting" && now.state !== "authenticating") {
                    dispatch({ type: "up", attempt, url: s.url, password, state: now.state, message: now.message });
                    return;
                }
                if (System.Now() - started >= SETTLE_TIMEOUT * 1000) {
                    dispatch({ type: "failed", attempt, message: I18n.T("error.settleTimeout", { name, timeout: SETTLE_TIMEOUT }) });
                    return;
                }
                await task.wait(0.5);
            }
        }

        // Reads a running bridge's status now and then while its attempt lasts.
        async function watch(attempt) {
            while (state.attempt === attempt && (state.kind === "ready" || state.kind === "auth" || state.kind === "signingIn")) {
                await task.wait(WATCH_EVERY);
                if (state.attempt !== attempt || !side || state.kind === "signingIn") {
                    continue;
                }
                const now = await status(state.url);
                if (now) {
                    dispatch({ type: "status", attempt, state: now.state, message: now.message });
                }
            }
        }

        // The agent's own sign-in (Devin's opens the browser); answered when it ends.
        async function authenticate(attempt) {
            const answer = await Http.FetchAsync({ url: `${state.url}/acp/authenticate`, method: "POST", basicAuth: auth(), timeout: CONNECT_TIMEOUT });
            const message = answer.ok ? "" : (answer.json && answer.json.message) || answer.error || answer.text;
            dispatch({ type: "signedIn", attempt, ok: answer.ok, message });
        }

        function run(effect) {
            const t = effect.type;
            if (t === "spawn") {
                task.spawn(async () => {
                    await spawn(effect.attempt, effect.delay || 0);
                });
            } else if (t === "watch") {
                task.spawn(async () => {
                    await watch(effect.attempt);
                });
            } else if (t === "authenticate") {
                task.spawn(async () => {
                    await authenticate(effect.attempt);
                });
            } else if (t === "kill") {
                // Closing stdin lets the bridge close its sessions and save its map (it ends on its own);
                // a bridge still running after that is killed.
                const s = side;
                if (s && s.attempt === effect.attempt && s.process) {
                    const process = s.process;
                    process.Write("", true);
                    task.spawn(async () => {
                        await task.wait(LET_GO);
                        if (process.Running()) {
                            process.Kill();
                        }
                    });
                }
            }
        }

        // Home's Authenticate and a signed-out tab's Sign in: start a stopped or failed bridge, or
        // sign in to an agent that asks for it. True once the entry is ready.
        async function connect() {
            if (state.kind === "auth") {
                dispatch({ type: "signIn" });
            } else if (state.kind === "stopped" || state.kind === "failed") {
                dispatch({ type: "start" });
            }
            const started = System.Now();
            while (System.Now() - started < CONNECT_TIMEOUT * 1000) {
                if (state.kind === "ready") {
                    return true;
                }
                if (state.kind === "failed" || state.kind === "auth") {
                    return false;
                }
                await task.wait(0.2);
            }
            return false;
        }

        return { agent, state, connect, dispatch };
    }

    const source = ctx.AddServerSource({
        id: "acp",
        title: I18n.T("source.title"),
        order: 3,
        connect: (id) => {
            const r = runners.find((r) => r.agent.id === id);
            return r ? r.connect() : false;
        },
    });

    // The plugin going away (quit, reload, disable): each bridge is let go first (stdin closed);
    // the host kills what is left as the half disposes.
    ctx.Disposing.Connect(() => {
        for (const r of runners) {
            r.dispatch({ type: "dispose" });
        }
        source.Withdraw();
    });

    for (const agent of agents) {
        runners.push(runnerFor(agent));
    }
    publish();
    for (const r of runners) {
        r.dispatch({ type: "start" });
    }
});