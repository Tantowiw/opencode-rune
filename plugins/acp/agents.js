// The agents the ACP plugin runs (a fork-only plugin: the official app has no ACP): its app half
// (`app.js`) starts each one's bridge and lists its server entry; its window half (`init.js`)
// draws the row of whichever entry the source lists, by id.
//
// `id` is the agent's server entry (`acp:<id>` in the app's server list and settings: Devin's
// never changes), `command` what its bridge starts (`opencode-desktop --acp-bridge --title <name>
// -- <command>`; the bridge keeps its files under the command's name). Its shown name and Settings detail are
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