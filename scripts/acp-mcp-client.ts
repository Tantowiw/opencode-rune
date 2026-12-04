// A hand-driven MCP client for `opencode-desktop --acp-mcp` (docs/acp-delegate-plan.md §6). It
// asserts nothing: it starts the server, calls the tools you name in order, and prints what each
// answered (and how long it took), so a delegation can be watched by eye next to the app.
//
//   bun scripts/acp-mcp-client.ts list_agents
//   bun scripts/acp-mcp-client.ts 'delegate={"agent":"devin","mode":"ask","task":"Reply: pong","directory":"/abs/folder","wait_seconds":60}'
//   bun scripts/acp-mcp-client.ts 'wait={"session_ids":["ses_..."]}' 'result={"session_id":"ses_..."}'
//
// Each argument is `tool` or `tool=<json arguments>`. The server binary is `$ACP_MCP_BIN` (default
// target/dev-fast/opencode-desktop); `RUNE_DIRS_ROOT` and `ACP_MCP_WAIT_SECONDS` pass through, so an
// isolated app (RUNE_DIRS_ROOT=<dir>) is found by the same variable.

import { spawn } from "bun";

const bin = process.env.ACP_MCP_BIN ?? "target/dev-fast/opencode-desktop";
const calls = process.argv.slice(2).map((a) => {
  const at = a.indexOf("=");
  return at < 0 ? { name: a, args: {} } : { name: a.slice(0, at), args: JSON.parse(a.slice(at + 1)) };
});
if (calls.length === 0) {
  console.error("usage: bun scripts/acp-mcp-client.ts <tool>[=<json>]...");
  process.exit(2);
}

const server = spawn({ cmd: [bin, "--acp-mcp"], stdin: "pipe", stdout: "pipe", stderr: "inherit" });
const waiting = new Map<number, (message: any) => void>();
(async () => {
  const decoder = new TextDecoder();
  let buffer = "";
  for await (const chunk of server.stdout) {
    buffer += decoder.decode(chunk);
    for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
      const line = buffer.slice(0, end);
      buffer = buffer.slice(end + 1);
      const message = JSON.parse(line);
      waiting.get(message.id)?.(message);
      waiting.delete(message.id);
    }
  }
})();

let next = 1;
const send = (message: object) => {
  server.stdin.write(JSON.stringify(message) + "\n");
  server.stdin.flush();
};
const request = (method: string, params: object) =>
  new Promise<any>((resolve) => {
    const id = next++;
    waiting.set(id, resolve);
    send({ jsonrpc: "2.0", id, method, params });
  });

await request("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "acp-mcp-client", version: "0" } });
send({ jsonrpc: "2.0", method: "notifications/initialized" });
for (const call of calls) {
  const started = Date.now();
  const answer = await request("tools/call", { name: call.name, arguments: call.args });
  const text: string = answer.result?.content?.[0]?.text ?? JSON.stringify(answer);
  let shown = text;
  try {
    shown = JSON.stringify(JSON.parse(text), null, 2);
  } catch {}
  console.log(`== ${call.name} (${Date.now() - started} ms)${answer.result?.isError ? " ERROR" : ""}\n${shown}`);
}
server.stdin.end();
