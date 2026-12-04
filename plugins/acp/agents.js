// The agents the ACP plugin runs (a fork-only plugin: the official app has no ACP), shared by its
// app half (`app.js`, which starts each one's bridge) and its window half (`init.js`, each one's
// row in Settings › Servers).
//
// `id` is the agent's server entry (`acp:<id>` in the app's server list and settings: Devin's
// never changes), `command` what its bridge starts (`opencode-desktop --acp-bridge -- <command>`;
// the bridge keeps its files under the command's name). Its shown name and Settings detail are
// the locale keys `agent.<id>` and `row.detail.<id>`. An agent that isn't installed is left out
// quietly (`machine.js`, `absent`).
//
// omp: `docs/acp-contract.md` "§ omp". It signs in only in its own terminal (`/login`); the
// bridge shows omp's own words when a prompt finds no model.

const agents = [
    { id: "devin", command: ["devin", "acp"] },
    { id: "omp", command: ["omp", "acp"] },
];

module.exports = agents;