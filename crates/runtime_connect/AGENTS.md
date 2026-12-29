# runtime_connect

Owns: the program that Zed and other apps start as their agent. It speaks ACP
to the app on stdin and stdout, and `runtime_protocol`'s commands to the server.
An ACP session is a chat, with the same ID.

Refuses: decisions, storage, and any route into Runtime other than the ordinary
commands. A command that is missing is a change to ask the lead for.

Depends on: `runtime_protocol`.

- `app.rs`: JSON-RPC lines. `link.rs`: the connection to the server, and
  reconnecting. `session.rs`: what the app sees of one chat. `v1.rs`: turns ACP
  version 2 into version 1. `bridge.rs`: passes messages between them.
- Version 2 messages keep their bytes. Only session IDs and request IDs change.
  A subagent keeps the session ID its harness gave it.
- Zed speaks version 1, unless its `acp-beta` flag is on (checked in its source,
  25 December 2026).
- A chat is always read from its first entry, also when the app does not want
  the history, because subagents and open requests are only in the log.
- When the server replaces entries, the whole log is read again. The app sees the
  entries it has not seen, and its own prompts that were lost are sent again.
- Facts come from Runtime's own events. Raw ACP is read only to show it, and to
  find requests and their answers.
- After 30 seconds without a server, commands that the app waits for fail with a
  sentence that says how to start it. The link keeps trying, and holds answers,
  stops and withdrawals until the server is back.
- An answer that did not reach the agent is asked for again after 2 seconds.
- Runtime answers an agent's own permission requests, so the app never sees them.
  Runtime's own requests and the agent's questions go to the app.
- Why a chat is paused is told once per pause, as an ACP notice, or as an agent
  message to a version 1 app that does not support notices. An app that opens the
  chat during the pause is told too.
- Whether a chat failed is read from its entries, by the same rule as
  `runtime_log`. Status messages can arrive out of step with them.

## Differences from ACP

- What an app already showed of entries that were replaced stays on its screen.
  ACP has no way to take it back.
- `session/close` takes back the app's waiting prompts and leaves the turn
  running, because other apps may have the chat open.
- MCP servers that the app sends are ignored. Groups decide which servers a
  chat gets.
- An app that answers a request with an error leaves it open, because another
  app may still answer it.
- Version 1: terminal output appears when the command ends, a diff is shown as a
  text block, and a changed message is not sent again after it was streamed.

## Known limit

- If the answer to a chat's first follow is lost, and the server replaces entries
  during that same outage, the app can see old and new entries mixed.
