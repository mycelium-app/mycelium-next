#!/usr/bin/env node
// acp_mock, which answers a prompt about herons with 4,000 messages of five parts each.
// network.rs fills in the names between the @ signs. Expects Node 22.
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";

const MESSAGES = 4000;
const mock = spawn("@MOCK@", ["--script", "@HOME@/script.json", "--sessions", "@HOME@/sessions"], {
  stdio: ["pipe", "pipe", "inherit"],
});
let counting;

const say = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);

const count = (sessionId) => {
  for (let n = 1; n <= MESSAGES; n++) {
    const parts = [
      `**Count ${n} of ${MESSAGES}.** `,
      "At the north pond ",
      `${(n * 7) % 23} herons stood `,
      "in the shallow water, ",
      "and the wind came from the west.",
    ];
    for (const text of parts) {
      const content = { type: "text", text };
      const update = { sessionUpdate: "agent_message_chunk", messageId: `h${n}`, content };
      say({ jsonrpc: "2.0", method: "session/update", params: { sessionId, update } });
    }
  }
};

createInterface({ input: process.stdin })
  .on("line", (line) => {
    const message = JSON.parse(line);
    if (message.method === "session/prompt" && line.includes("herons")) {
      counting = message.params.sessionId;
    }

    mock.stdin.write(`${line}\n`);
  })
  .on("close", () => mock.stdin.end());

createInterface({ input: mock.stdout }).on("line", (line) => {
  const message = JSON.parse(line);
  if (counting && message.params?.update?.sessionUpdate === "agent_message") {
    count(counting);
    counting = undefined;
    return;
  }

  say(message);
});
mock.on("exit", (code) => process.exit(code ?? 1));
