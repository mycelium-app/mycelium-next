# runtime_mcp

Owns: the MCP servers a chat can use. It connects to them, combines their
tools into one list, holds a call until a person answers, adds the server's
login, signs in, signs calls, records every call, follows the instructions
that a server gives, and carries a person's requests from a window to the
server's web API.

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
  Its hidden arguments shorten waits for tests. Runtime never gives them.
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
- An agent hears `notifications/tools/list_changed` only if its own list differs from
  the one it last read, because Codex and Vibe have to start again to read it. What
  an agent read on an earlier connection is not known, so the first change after that
  always counts. A change while nothing was connected is not noticed.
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
- Every HTTP server has a login store, also with an entered token. While there
  is one, the MCP connection uses it and not the login.
- For a sign-in for all groups the login keeps the network's token as its access
  token, because older nodes send that one to the MCP address. The person's
  token is in a member of its own. Neither is refreshed, so another network
  token is another sign-in.
- A new sign-in is tried against the one it would replace with one `initialize`
  request, and only the status counts. A token response of a sign-in for all
  groups is never repeated in an error.
- A sign-in for one group or from an older window stays as it was. If it
  replaces one for all groups that still works, that one is ended.
- Sign-ins in the ledger are ended under the login lock, against the list that the
  lock gave. Ending takes up to 10 seconds, without redirects. A refresh token is
  revoked first, and the access token if the server refuses that.
- A login that was saved without a revocation endpoint has it looked up when it is
  ended. Without one it remains at the server, whatever it was for.
- A sign-in that was never in use and cannot be ended is given to the ledger with
  `ForgetLogin` and `remains`. A person is told if the ledger does not take that.
- A login taken over under the lock is remembered until the server has connected
  with it.
- Errors never repeat a token or client secret of any login this server has seen.
- If saving a sign-in fails, the lock is taken again to see what the ledger has.
  A sign-in that it does not have is ended. If the lock cannot be taken, nothing
  is ended and the person is asked to check.
- With an entered token every saved sign-in is a new one, because only then is
  the token removed.
- An earlier entry with the token of the login in use is left alone, and ended
  once another login or token has taken its place, or by `EndSignIn`.
  `ForgetLogin` is only sent for a login that was just tried to be ended.
- Nothing but the ledger takes a login away. If the server names another sign-in
  service than the login is from, a person has to sign in again. If it names none,
  as while a proxy answers for it, it counts as unreachable and is tried again.
- Which login is in use is read from the text the ledger holds.
- A sign-in counts as ended only if the server refused the very token in use, with a
  401 or with 4401. Any other reason to need a login proves nothing, so the token is
  tried before a new sign-in replaces it.
- The reply `SignedIn` comes after a `ServerChanged` with the status of the new
  sign-in, or after 10 seconds. `serve.rs` does this wait, because a new list
  without the entered token replaces the server.
- While a token is entered, the status shows no sign-in.
- A list in which only the earlier sign-ins changed keeps the connections.
- An earlier sign-in for the current address is left alone while the server has
  no login and no entered token, because the login is about to come back.
- What a server declares for a person is saved with the login. Before a sign-in
  and after a restart it comes from the description and from the saved login.
- An `api` address that is equal to the MCP address counts as holding it, and
  the extension is not used.
- A channel for a window has its own HTTP client. It follows no redirect,
  retries nothing and never sends the headers that were entered for the MCP
  server.
- The address of a channel is checked as it is written. The name is looked up only
  while connecting, within that time limit, and refused there if it is private.
- A channel is checked when it opens and again after every change. It closes
  when its token or its addresses change, not for the groups, earlier sign-ins
  or the texts a server declares.
- A path is added to the `api` address as text. It is refused if reading the
  result changes it. `//` stays below `api`, so it is allowed.
- A token the server ended is left out of what this node offers at once, and
  saved without it under the login lock. If saving fails, it is tried again at
  the next connection or change of the login.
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
  origin, and that has an entered token or a sign-in for all groups, never one for a
  single group: [the contract](../../docs-agent/mcp-extensions.md).
  Runtime knows no such server by name and no path. A 401 from one that never sent any
  ends it until its settings or its token change.
- After code 4401, or a 401 from a server that sent instructions before, the token
  counts as revoked: the server needs a login until its settings change or a person
  signs in again.
- A router's sign-in is for all groups, and names the network and the machines that
  reach the router, never a public key: [the contract](../../docs-agent/mcp-extensions.md).
  It is refreshed, so its whole token response is kept and chats use that token.
- A 401 for that sign-in is refreshed once and the request is sent again, at the MCP
  address and at the live address. A refresh the server refuses ends the sign-in; one
  that could not be answered is tried again. A token that the ledger already holds in
  its place is used instead, without a second refresh: MCP router ends every other token
  when a new one is first used, so two refreshes at once can end the sign-in. A
  refreshed token that is refused within a minute, on any node, ends the sign-in, so
  that refreshing cannot go on for ever.
- The live connection of a router runs while it has a token, also with mentions off. It
  tells the router the network, the machines that reach it and the groups where a
  mention can start a chat, at once and after each change of them. Code 4401 ends the
  sign-in for the token in use. Code 403 waits for another sign-in or token, with no
  other attempt, and says that mentions need one. So does a sign-in of an older
  Runtime, which names no network: it is never used for that connection.
- A mention is passed on each time it arrives, and accepted only once the ledger holds
  it. One that cannot be read is left alone, with one line that holds none of its words.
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
- A server that stops asking for a login, and no longer names its sign-in service,
  stays unreachable until a person signs out of it.
- A sign-in that waits for the person to allow it is only in memory. After a restart
  it stays at the server. One that the program stops with is ended, but may not be
  recorded if that fails.
- A login that is taken over under the lock while the server waits for a sign-in
  takes effect when the next list arrives or an earlier sign-in is looked at.
- A token response without `access_token` cannot be read, so a `network_token` in it
  is not ended.
- A new sign-in is ready to be used by the server before Runtime saves it. A call or
  the instructions can get a 401 in between, which the saved sign-in then ends.
- The first call after a server starts or stops redirecting to another path is signed
  for the wrong one, and refused by a server that checks. The next one is right.
- An app is told that a person allowed a call only if it answered `AskFirst` to that
  call. If the rule is "ask" as well, the person is asked twice.
- If a server answers a request before its body is complete, and then stops
  reading without closing, the connection stays open until the server closes it.
- `reqwest` adds `Accept: */*` to every request of a window.
- Recorded calls are never removed.
- The newest records can be lost when the machine loses power. Waiting for the
  disk on every call took up to 25 seconds on a busy machine.
- Results and progress reach the agent as the server sent them. A server that
  puts its own login in a result shows it to the agent.
- A call to a tool that does not exist is refused without a record.
- A tool's rule is read before the group's connection opens. A tool denied while
  it opens still runs for that one call.
