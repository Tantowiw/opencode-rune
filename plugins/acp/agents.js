// The agents the ACP plugin runs (a fork-only plugin: the official app has no ACP): its app half
// (`app.js`) starts each one's bridge and lists its server entry; its window half (`init.js`)
// draws the row of whichever entry the source lists, by id.
//
// `id` is the agent's server entry (`acp:<id>` in the app's server list and settings: Devin's
// never changes, and it is also the agent's id in the bridge: its data folder and its provider in
// the API), `command` what its bridge starts (`opencode-desktop --acp-bridge --name <id> --title
// <name> [--one-session] -- <command>`). Its shown name and Settings detail are the locale keys
// `agent.<id>` and `row.detail.<id>`. An agent that isn't installed is left out quietly
// (`machine.js`, `absent`). `oneSession`: the agent keeps one session live at a time
// (`crates/acp-bridge/src/single.rs`).
//
// omp: `docs/acp-contract.md` "§ omp". It signs in only in its own terminal (`/login`); the
// bridge shows omp's own words when a prompt finds no model.
//
// Pi: `docs/acp-contract.md` §14, through the `pi-acp` adapter (installed by the user:
// `npm i -g pi-acp`), which runs `pi --mode rpc` and stops every other session's pi when one opens.

const agents = [
    { id: "devin", command: ["devin", "acp"] },
    { id: "omp", command: ["omp", "acp"] },
    { id: "pi", command: ["pi-acp"], oneSession: true },
];

module.exports = agents;