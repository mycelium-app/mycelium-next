# runtime_mcp

Owns: the MCP servers a chat can use. It connects to them, combines their
tools into one list, holds a call until a person answers, adds the server's
login, signs in, signs calls, records every call, and follows the instructions
that a server gives.

Refuses:

- deciding whether a tool is allowed, or remembering an answer for the rest of
  a chat: `runtime_access` and the server
- storing logins: the ledger, through the server
- asking the person directly: the server, with ACP's permission request
- keeping instructions, or giving them to a chat: the server
- starting an app's server, or carrying its channels: the server
- knowing how long a harness waits for a tool: `runtime_harness`, which gives
  the limit when a chat opens

Depends on: `runtime_protocol`.

## Interface

- `runtime_mcp serve --audit <file>` runs beside the server on a control plane
  node. They exchange `runtime_protocol::mcp`, one JSON value per line, over standard
  input and output, so nothing else can reach it. It stops when its input ends.
- `runtime_mcp attach <file>` is the one MCP server each agent gets. It connects
  to a port on 127.0.0.1, because an agent under a policy can open no Unix
  socket. The file holds the port and, on the next line, a token that says which
  chat it is. `attach` sends the token as its first line and shows it nowhere.
  It reads the file before each connection, so a server that restarts writes a
  new port and token there.
- The server vouches for the chat, group and worker of each connection. A
  worker's own claim about them is never passed on.
- Start it without proxy variables. `rmcp` follows them when signing in, and a
  proxy bypasses the address checks.

## Decisions

- Each server has one connection for its list of tools, and one for each group
  that called it. No Group counts as a group. A group's connection opens with
  its first call and closes with its last chat. All of them share the login.
- A server can have any name. People see it as typed, in approvals and recorded
  calls too. Its tools start with a plain name made from it in `tool.rs` and
  nowhere else. A name that is plain as typed is kept. Any other always ends in
  a code made from its server's ID, so no other server ever changes it: an agent
  keeps the names it read at the start. The tool's description then starts with
  the typed name, quoted on one line without anything invisible, because a name
  is not to be read as an instruction. The newer of two servers with the same
  name is `Invalid`.
- Agents are answered without a handshake, so an agent that outlives the
  server keeps its tools.
- Each tool is checked when it is listed, when it is called, and again after a
  person allowed it, when it also has to be the same tool still. No answer, or
  one that cannot be read, is a denial.
- A person can enter the address of a host instead of its MCP server. If the
  address has no MCP server, redirects or refuses the request, the host's
  `/.well-known/oauth-protected-resource` is asked for the right one, which
  counts only on the same origin. Without one it is still tried again, since a
  proxy can answer 404 while a server restarts. Nobody can sign in until an MCP
  server was found.
- People see an address again without anything that can be a key: dots for each
  value after `?`, and the path only if it consists of short plain words. A
  query part such as `abc==` is a value too, since keys can end in padding.
- A login is used only for the address it was given for, not for another one of
  the same host. While another one asks for a login, the first is tried again.
- A server that is unreachable keeps its last known tools in the list, because
  some agents read the list only when they start.
- A call is recorded before its tool runs. If it cannot be recorded, the tool
  does not run. Arguments and results are only in the chat's log.
- A refreshed login is saved in the ledger before it is used. If that fails it
  is kept in memory and saved before the next request.
- Permissions grow only through `StartSignIn` with `more_permissions`, which a
  person has to start.
- An app's server is reached over channels that the server carries, one for the
  list of tools and one for each group. Its tools are named `<app>_<tool>`, and a
  kind that is missing or unknown is passed on as `Unknown`.
- The name of an app's tool ends in a code if the app's ID contains `_` or the tool's
  name contains `__`, because only those can be equal to the name of another tool.
  It has the code whether or not there is such a tool, so installing an app never
  renames what agents know.
- An app can answer that a person has to allow a call first. The person is then
  asked even where the rule allows the tool, and the call is repeated once, with a
  new signature. A person who was asked already is not asked again.
- Only an app is told in the signature that a person allowed the call.
- Calls are signed for the address they arrive at, also after a redirect. Turning
  signing on or off keeps the connections.
- Instructions are followed only on a server that declares their addresses, on its own
  origin, and that has an entered token: [the contract](../../docs-agent/mcp-extensions.md).
  Runtime knows no such server by name and no path. A 401 from one that never sent any
  ends it until its settings change.
- After code 4401, or a 401 from a server that sent instructions before, the token
  counts as revoked: the server needs a login until its settings change.
- Private addresses need the person's confirmation. Link-local and other
  reserved addresses are always refused, also when a name leads to one.

## How long agents wait for a tool

Read in source and documentation on 28 December 2026, not timed.

| Agent | Waits | Progress extends it | Notices new tools |
|---|---|---|---|
| Claude Code 2.1.358 | 30 minutes without a sign of life, through `attach` | Yes | Yes |
| Codex 0.180.0 | 300 seconds. `tool_timeout_sec` | No | No, off by default |
| OpenCode 2.6.7 | 12 hours. `mcp.timeout.execution` | No | Yes |
| Vibe 3.2.9 | 60 seconds. ACP offers no way to change it | No | No |

`answer_within_ms` therefore has to stay under 60 seconds for Vibe and under
300 for Codex, with some seconds left for the tool itself.

## Known limits

- The chats of one group share a connection to each server, so a server that
  keeps state for a connection mixes those chats.
- A tool that a server adds only within one group's connection is not found.
- Only tools are offered, not prompts or resources. A server that asks for more
  input during a call gets no answer.
- Sign-in with a public description file is left out until it has an address.
- A sign-in has to finish on the node that started it.
- The first call after a server starts or stops redirecting to another path is signed
  for the wrong one, and refused by a server that checks. The next one is right.
- An app is told that a person allowed a call only if it answered `AskFirst` to that
  call. If the rule is "ask" as well, the person is asked twice.
- Recorded calls are never removed.
- The newest records can be lost when the machine loses power. Waiting for the
  disk on every call took up to 25 seconds on a busy machine.
- Results and progress reach the agent as the server sent them. A server that
  puts its own login in a result shows it to the agent.
- A call to a tool that does not exist is refused without a record.
- A tool's rule is read before the group's connection opens. A tool denied while
  it opens still runs for that one call.
