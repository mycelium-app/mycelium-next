# Apps on Runtime

What an app such as Workspaces, Swarm or Memories can use, and what it has to do. Agreed: a store for each app that Runtime does not read, internal MCP servers with allow, ask and deny for each group, and a signature on each call. The details are proposed.

Runtime never depends on an app. Everything here works for any app, and none of it names one.

## Parts

| Crate | Job |
|---|---|
| `<app>_protocol` | Records in the store, and messages between window and server |
| `<app>_server` | Runs on every machine. The only part that uses the store, and the app's MCP server |
| `<app>_app` | The window, on the machine where the person is |

- The window connects to Runtime with `runtime_client`, as every client does. It shows chats, sends prompts and answers approvals with the ordinary commands.
- The window reaches its own server, on this or another machine, through Runtime. An app opens no port and no socket of its own.
- The wire types are in `runtime_protocol::app`. A server uses them through `runtime_client::app`.

## Starting a server

An installed app has one file, `crates/<app>_server/app.json`:

```json
{ "app": "swarm", "name": "Swarm", "server": "swarm_server" }
```

- `app` is 1 to 32 lower-case letters, digits and `_`, and starts with a letter. It names the store and the tools, and never changes.
- `name` is what people see.
- `server` is a program beside `runtime_server`, or an absolute path.
- `opens_desktops` says whether its server may open the desktop of a chat. Without it, the server may not.
- Runtime reads these files from `share/mycelium-runtime/apps` beside its `bin` folder, or from `--apps` or `MYCELIUM_RUNTIME_APPS`. The package takes every app that has an `app.json`: its server, its window `<app>_app` and a menu entry for the window.

Runtime then runs the server:

- On every control plane node and worker, and on a machine without a network. Not on an arbiter or a viewer.
- Without arguments. The same program may have other arguments for people and programs, such as `memory_server connect`, which talks to Runtime as a client at its socket.
- `MYCELIUM_APP_DATA_DIR` names a folder only for this app on this machine, closed to other users. It is not copied or backed up.
- With `MYCELIUM_RUNTIME_RUNTIME_DIR` naming the folder this Runtime uses, so that `runtime_folder()` finds it from the server too.
- With standard input and output as its connection. Standard error goes to `server.log` in that folder. A server prints nothing else to standard output.
- Again when it ends: after 1 second, then twice as long each time, up to 60 seconds. A run of 60 seconds starts the count again.
- Until Runtime stops. It closes the input and sends SIGTERM, and SIGKILL after 10 seconds. It then ends every process that the server left running.

A server restarts with Runtime, and can be stopped at any moment. After each start it works out from the store and its chats what is left to do.

## Talking to Runtime

One JSON value per line, `FromClient` and `FromServer`, as on the socket. Runtime knows which app it is, because it started the program.

1. The server sends `Hello` with `VERSION`. Runtime answers `Hello`.
2. Runtime sends `Event::Started`, and again whenever the network changes:

```rust
pub struct Started {
    pub app: AppId,
    /// `None` while this machine is in no network. Then there is no store and no MCP.
    pub network: Option<NetworkIdentity>,
}

pub struct NetworkIdentity {
    pub id: String,
    pub machine: MachineId,
    /// The public Ed25519 key that signs calls, as a JWK.
    pub key: RawJson,
}
```

Commands are `Command::App(app::Command)`, answers `Reply::App(app::Reply)`, and events `FromServer::App(app::Event)`.

**Ordinary commands a server can use:** starting, listing, following, prompting, stopping, moving, archiving and deleting chats, their tags, route and options, and reading machines, settings, accounts, routes and models.

Apps follow the network with `FollowNetwork` and read it with `ReadSettings`: the ID, name and `machines` of each group are there.

**Refused for a server:** changing settings or secrets, networks and joining, signing in, backup, `AnswerAgent`, and choosing a chat's machine, sandbox or limits with `SetPlace`, `SetLimits`, `StartChat.place` or `StartChat.limits`. Importing chats, checking accounts and logins, and listing relays, MCP servers or harness settings are refused too. Only a person does these, in a window. A tool can therefore not approve its own call, or leave the sandbox.

**When `VERSION` goes up.** Two programs talk only if both have the same number, so each change of `runtime_protocol` either keeps the number and works with every program that has it, or raises it.

Raise it when a program with today's number would:

- get something it cannot read without having asked for it: a new kind of `FromServer` or `app::Event`, or a new value in an enum inside one. A client ends the connection at a line it cannot read.
- get an answer it cannot read to a command that it knows, such as a new value in an enum of the reply
- have to send a field that it does not know, or miss one that was removed or renamed
- understand a message in another way than it is meant, also if it can read it
- ignore a new field that limits, denies or protects something

Keep it for:

- a new command, with its own reply. A Runtime that does not know it answers with an error, and the app says that Runtime has to be updated.
- a new optional field with a default, if a program that ignores it does nothing that the sender would not accept
- a new kind of entry in a chat's log. An older program can still read the chat, but cannot go on with it until it is updated.

One release raises the number at most once. The commit that raises it says which change made it necessary.

`ChatSummary.machine` is new: the machine that runs the chat and has its folder. It is `None` in no network, where that is always this machine. `ChatSummary.path` is new too: where that folder is now, also after a move.

**Tokens.** `TurnEnded.tokens` is new: everything a turn used. It is `None` for an agent that does not report it. Show that as not reported, never as 0.

**Instructions and secrets of a chat.** `StartChat.inputs` names up to two records of the app, which Runtime reads each time it starts the chat's agent:

- `instructions`: a JSON string that the agent follows in the whole chat.
- `environment`: a JSON object of environment variables. The agent and its commands can read them, and no client can. A command that has its own rule in the policy gets only the ones that the rule names. The chat does not start with a variable that Runtime or the sandbox sets, or that could move or show the agent's login: `PATH`, `HOME`, those for proxies and certificates, those that load code into a program such as `LD_PRELOAD` and `NODE_OPTIONS`, and those of the agent itself. The error names the variable and never its value.

To change either, write the record. It counts from the next turn. These are the only values Runtime reads, and only for this. The records belong in the chat's group.

**Terminal and programs in a chat.** `PrepareTerminal { chat, command }` answers with a program, its arguments, its complete environment and its folder. `command: None` is the person's shell. The app's server runs exactly that on the chat's machine, in a terminal of its own or with pipes. It puts the chat's policy around the command, or nothing if the chat has none. Run every program that works in a chat's folder this way, also `git`: an agent can write hooks and filters into the repository, and Git would run them outside the sandbox. Ask again for each run, never build the command yourself, and end the terminals of a chat whose policy changes.

A command under a policy asks as an agent does. If the policy asks about other sites, the question is Runtime's ordinary approval card in that chat, also while no turn runs and no agent has started. "Allow for this chat" then covers the chat's agent and its commands alike. If nobody answers in time, or the policy refuses the site, the filter answers `CONNECT` with 403. SSH does not go through this filter: under a policy that limits sites it reaches only what the policy's rule for the command `ssh` lists, and nobody is asked. Show what `ssh` prints.

**Importing from Mycelium.** A person signs in to Mycelium on the import page of the settings. The app's window then asks its server to import, and the server sends `Mycelium { channel, question }`, with the channel of that window. Runtime refuses it for a window on another machine, for another server and for the tools of agents.

- `Read { reading, from }` gives a document or a file in parts of at most 512 KiB, in base64. Start with `from: 0`, then send the number of bytes you have, until it is `total`. One reading at a time for each channel. Runtime forgets it after the last part.
- `Assistants` has `groups`, `machines`, `assistants`, `schedules` and `projects`. `Duties` has `groups`, `machines`, `duties` and `projects`. The lists are those of Mycelium's setup export. Each machine also has `runtime_machine`, the ID of the one machine here with the same name or host name, or null.
- `MakeGroup { group }` makes a group of Mycelium here under its ID. A group that is here already stays as it is.
- One sign-in serves every import: chats, rules, assistants and duties. It ends half an hour after it was last used, when a person gives it up, when Mycelium refuses it, and when Runtime stops. A running import is never cut off.
- `SignedOut` and `MyceliumIsTooOld` are answers, not errors: lead the person to the import page, or say that Mycelium has to be updated.

**Opening a chat.** `chats_app --chat <ChatId>` opens that chat in a window. Use it for a link to a chat. `runtime_app policies <PolicyId>` opens one policy in the settings, and `runtime_app policies` all of them. `runtime_app mcp <McpServerId>` and `runtime_app mcp` do the same for MCP servers, and `runtime_app tools <GitToolId>` and `runtime_app tools` for Git servers.

## Store

Small records that all machines agree on: a name, a schedule, a duty, a memory. Each app sees only its own.

```rust
pub struct Address {
    pub scope: Scope,
    pub key: String,
}

pub enum Scope {
    /// Every machine of the network that runs the app's server can read it.
    Network,
    /// Every control plane node, and the workers that may run the group. `None` is No Group.
    Group(Option<GroupId>),
}

pub struct Record {
    pub address: Address,
    pub value: RawJson,
    /// Goes up with every write, and is never used again, also not after a deletion.
    pub version: u64,
}
```

The same key in two scopes is two records. Runtime never reads a value.

| Command | Answer |
|---|---|
| `Read { address }` | `Record(Option<Record>)` |
| `List { scope: Option<Scope>, prefix, after: Option<Address>, limit }` | `Records { records, has_more }`, ordered by address. No scope means every scope this machine may read. `limit` is at most 500 |
| `Write { changes }` | `Written { version }`. All of the changes are made, or none |
| `Follow { scope: Option<Scope>, prefix }` | `Done`, after every record that matches was sent as `Event::Record` |
| `Unfollow { scope, prefix }` | `Done` |

```rust
pub struct Change {
    pub address: Address,
    /// `None` deletes the record.
    pub value: Option<RawJson>,
    pub expects: Expects,
}

pub enum Expects {
    Anything,
    /// There is no record yet.
    Nothing,
    /// The record still has this version.
    Version(u64),
}
```

**Following** sends `Event::Record(Record)` for a new or changed record, and `Event::RecordGone { address, version }` for a deleted one, or one this machine may no longer read. Only the newest state counts: two quick writes can arrive as one. A machine that loses a group gets `RecordGone` with the version it already has, and `Record` with that same version when it gets the group back. Take both also at an equal version. `Event::StoreInReach(bool)` tells whether changes still arrive. On a machine that is cut off when the server starts, `StoreInReach(false)` follows `Started`.

**Limits**

| What | Limit |
|---|---|
| Key | 1 to 200 bytes, no control characters. Use `/` between parts |
| Value | 64 KiB |
| One `Write` | 1 to 100 changes and 256 KiB, each address once |
| One app | 20,000 records and 16 MiB |
| All apps together | 100,000 records and 64 MiB. Each app counts as one more record. Above that, a store can only shrink |
| One server | Follows at most 100 scopes and prefixes |

Sizes count the key and the value. A page of `List` also ends after about 4 MiB, with `has_more`.

Every write waits for two voting machines to save it. Store what a person or an agent decided. Progress, logs, messages, files and anything that changes every few seconds stay out.

**Errors.** `CommandError` as for every command, with these reasons:

| Reason | Meaning | What to do |
|---|---|---|
| `changed` (new) | `expects` does not hold. Nothing was written | Read again and decide again |
| `too_large` (new) | A limit above. The message names it | Tell the person |
| `not_allowed` | This machine may not use the group, or the connection is not a server's | Do not repeat it |
| `invalid_request` | The key or the request is malformed, an address is there twice, or the group does not exist | A mistake in the app |
| `unavailable` | No network, or too few voting machines are reachable. Nothing was written | Show it, and try later |
| `unsure` (new) | Nobody knows yet whether the write was made. An app built for Mycelium Runtime 0.14.7 or older reads it as `unknown`, and a Runtime of such a version answers `unavailable` instead | Show that it may have been saved. Read again before you write again |

**After a lost answer** the write may have happened. Runtime asks another control plane node itself, and does not make the same write twice. If no node can tell, the answer is `unsure`. Read the record before you write again: if it holds what you wrote, it was yours. It can also still be saved about a minute later, or later than that on a slow disk. A repeat with `Version` is safe, because it then answers `changed`. So is one with `Nothing`, unless another machine deletes the record. One with `Anything` can replace what another machine wrote in between.

**Cut off.** A control plane node reads its last copy. A worker holds no ledger: it reads what its server followed, until Runtime restarts. Nobody can write.

**One machine for one job.** A server runs on every machine, so each run of a schedule or duty has to be claimed. Write a record for that run, such as `runs/<schedule>/<time>`, with `Expects::Nothing`. The machine whose write succeeds does it. A claim holds the machine and a time after which another may take over, with `Expects::Version`. Start a chat with the `ChatId` from the claim, so that a repeat does not start a second one.

**Groups.** Put everything that belongs to a group in that group's scope. Removing a group removes its records. A chat's record does not go with the chat: the app deletes it.

**Secrets.** The store is encrypted on disk and between machines, and the arbiter cannot read it. Every control plane node can. Never show a stored secret again, and never put one in a message to an agent, a log or an error.

**Versions.** Machines are not updated at the same moment. Give a new field a default. Leave a record alone if you cannot read it, and never write over it.

## Window and server

A channel is a two-way line of JSON messages between a window and its app's server.

| Command | Answer |
|---|---|
| `OpenChannel { app, machine }` | `ChannelOpened { channel }`. `machine: None` is this one |
| `Send { channel, message }` | `Done` |
| `CloseChannel { channel }` | `Done`. Only the other end receives `ChannelClosed` |

Both ends receive `Event::Message { channel, message }` and `Event::ChannelClosed { channel, reason: Option<String> }`. The server also receives, before the first message:

```rust
Event::ChannelOpened { channel: ChannelId, by: OpenedBy }

pub enum OpenedBy {
    /// A window on this machine. `None` is this one, in no network.
    Window(Option<MachineId>),
    /// The same app's server on this machine.
    Server(MachineId),
    /// Runtime, for the tools of agents.
    Mcp,
}
```

- A server can open a channel to its own app on another machine, such as the one that has a chat's folder. It cannot reach another app's.
- Messages arrive in order. A channel closes when either end or the connection between the machines is lost, and does not reopen by itself. The window opens it again and asks for the current state.
- `Unavailable`: the machine is offline, or the app does not run there.
- A message is at most 1 MiB. Bytes, such as of a terminal or a file, are base64. Each message counts as at least 1 KiB of what waits. If more than 4 MiB waits for a slow reader, the channel closes, so send a large file in parts and wait for the other side to confirm each.
- **Check the machine.** Before a server sends or does anything about a group, the machine in `OpenedBy` has to be allowed to open it: a control plane node and a viewer may open every group, and a worker only those whose `machines` list it. The rule is the same for No Group. `Runtime::may_open` in the library answers it.
- **Opening is not running.** Unticking a machine for a group only means that it runs no agents of it. A server on a control plane node therefore knows groups that it may not run. Before it takes on work that starts a chat on its own machine, ask `Runtime::may_run`, and leave the work to another machine if the answer is no.

## Tools for agents

Each server is an MCP server. Nothing has to be registered: Runtime opens a channel with `OpenedBy::Mcp` and speaks MCP on it, one message for each JSON-RPC message.

- Runtime calls the server on one of the control plane nodes, whichever serves the agent. If the work is on the chat's machine, that server opens a channel to its own app there.
- Runtime opens several of these channels, and closes and opens them at will. Keep nothing in one.
- Agents see each tool as `<app>_<tool>`, such as `swarm_start_agent`. List it as `start_agent`: lower-case letters, digits and `_`, at most 40 characters.
- Only tools are offered, no prompts or resources. Send `notifications/tools/list_changed` when they change.
- An answer has to come within 45 seconds. For longer work, answer at once with an ID and offer a tool that reads the result.
- Runtime asks the person, records the call and refuses what is denied. A server never shows a question of its own.
- **Asking for one call.** An app with access rules of its own, such as one group of memories, can answer `AskFirst`. Runtime then asks the person on the same card, and repeats the call with `Caller.approved` set. It never loosens a rule: what is denied stays denied. On the wire it is a result with `isError: true` and `_meta["mycelium/ask_first"]: true`. The repeat is signed anew, with the claim `approved: true`. The answer counts for that one call: the card offers no "Allow for this chat", and a tool that a person allowed for the chat under its own rule still asks when it answers `AskFirst`.
- **A line in the chat.** `ToolOutput.note`, such as "Used 2 memories about harbour", goes into the chat's log as `AppNoted`, and every app that shows the chat shows it. At most 200 characters on one line. The agent does not see it. On the wire it is `_meta["mycelium/note"]` of the result.
- **Rules in an app's window.** The levels are in the settings of the group, under `McpServerId::of_app`. A window reads and changes them there with the ordinary commands, and the app keeps no copy.

**Kinds.** Each tool says in its `_meta` what it does. The kind decides what a group may do until a person chooses something else:

```json
{ "name": "start_agent", "_meta": { "mycelium/kind": "start" } }
```

| Kind | For | Start value |
|---|---|---|
| `read` | Reads, changes nothing | Allow |
| `own` | Changes only the calling chat, something it made, or adds something new for its group | Allow |
| `change` | Changes something that others made, and it can be undone | Ask |
| `start` | Starts an agent, a schedule, a duty or a desktop | Ask |
| `share` | Makes something public | Deny |
| `delete` | Deletes for good | Deny |
| `others` | Stops or takes over what another agent does | Deny |

Without a kind, or with an unknown one, a tool is denied. A tool that can do two of these is two tools: `stop_own_agent` and `stop_any_agent`. A person can change each of them for each group.

**Only some chats.** A tool that makes sense only in some chats, such as one whose result only one app shows, names their tags:

```json
{ "name": "set_todos", "_meta": { "mycelium/kind": "own", "mycelium/only_for": ["workspaces"] } }
```

Only a chat with all of these tags is offered the tool. Without the key, every chat is. A definition where it is not a list of tags is left out. Set the tag when the chat starts: a later change counts from the agent's next start. Runtime hides the tool and no policy is involved. The server has to refuse the call itself too, because an older Runtime, or a chat's machine that did not send the tags, offers the tool to every chat.

**Signed calls.** Each `tools/call` carries the signature of `docs/signed-calls.md` in the Mycelium Artefacts repository in `params._meta["mycelium/call"]`, with these values:

| Claim | Value |
|---|---|
| `iss` | `NetworkIdentity.id` |
| `aud` | `mycelium-app:<app>` |
| `group` | The chat's `GroupId`, or `null` |
| `chat` | The `ChatId` |
| `agent` | The chat's title, or the name of its harness |
| `tool` | The name as the server lists it |
| `approved` | `true` if a person allowed this one call after the app answered `AskFirst`. A missing claim means `false` |

`runtime_client::app` checks all of it. A call that fails never reaches the app. The app gets:

```rust
pub struct Caller {
    pub chat: ChatId,
    /// `None` is No Group.
    pub group: Option<GroupId>,
    /// For showing to a person. Never decide by it.
    pub agent: String,
    /// A person allowed this one call after the app answered `AskFirst`.
    pub approved: bool,
}
```

**What an app has to refuse.** Allowing a tool lets the agent use it, and the app still limits what it reaches:

- Only `Caller` says who calls. Never take a chat or group from the arguments as the caller's.
- A call works in the caller's own group. It reads another group's chats only if that group's `readers` lists the caller's group.
- A chat that a tool starts goes into the caller's group. Another group can have fewer limits, and would let the agent out of its own.
- An `own` tool checks that the chat or record belongs to the caller.
- A path from an agent is not checked by the sandbox, because the server runs outside it. Refuse one outside the chat's folder, also through a link: `runtime_client::app::folder::Place` does both.
- `SendPrompt` looks to an agent like a message from the person. Begin the text with who sent it.

## The library

In `runtime_client::app`, so that no app writes the connection, the signature check or MCP framing itself:

```rust
/// Connects over standard input and output. Call it once.
pub async fn connect() -> Result<(Runtime, mpsc::UnboundedReceiver<FromServer>), ConnectError>;

impl Runtime {
    /// Any command, ordinary ones too.
    pub fn request(&self, command: Command) -> impl Future<Output = Result<Reply, RequestError>>;
    pub async fn read(&self, address: Address) -> Result<Option<Record>, RequestError>;
    pub async fn list(&self, scope: Option<Scope>, prefix: &str) -> Result<Vec<Record>, RequestError>;
    pub async fn write(&self, changes: Vec<Change>) -> Result<u64, RequestError>;
    /// Whether windows and servers on that machine may see the group's data.
    pub async fn may_open(&self, machine: Option<&MachineId>, group: Option<GroupId>) -> Result<bool, RequestError>;
    pub async fn may_run(&self, group: Option<GroupId>) -> Result<bool, RequestError>;
    /// Speaks MCP on a channel opened by `OpenedBy::Mcp`, until it closes.
    pub async fn serve_tools(&self, channel: ChannelId, tools: Arc<dyn Tools>);
}

pub trait Tools: Send + Sync {
    fn list(&self) -> Vec<Tool>;
    fn call(&self, caller: Caller, tool: String, arguments: RawJson)
        -> BoxFuture<'_, Result<ToolOutput, ToolError>>;
}

pub struct ToolOutput {
    /// For the agent.
    pub text: String,
    /// One line for the person, shown in the chat.
    pub note: Option<String>,
}

pub enum ToolError {
    /// Repeats the call once a person has allowed it.
    AskFirst,
    /// For the agent to read.
    Failed(String),
}

pub struct Tool {
    pub name: String,
    /// What the person sees on the approval card and in the settings.
    pub title: String,
    pub description: String,
    pub kind: Kind,
    /// JSON Schema of the arguments.
    pub arguments: RawJson,
}
```

The library also gives an app's server two things about chats: `answer::LastAnswer`, an agent's last message from the log, and `folder::Place`, which opens and lists files in a chat's folder without following a link out of it.

`Runtime` can be cloned. An answer arrives also while events wait to be read, so a server can ask between two events. `connect` passes on everything Runtime sends, also `NetworkChanged` and the entries of chats, except the messages of channels that `serve_tools` handles.

**For tests,** the feature `testing` gives `pretend()`: a Runtime in memory with a store, channels and calls from chats that the test names. Two servers on one of them stand for two machines. Tests use it instead of a stand-in of their own. `PrepareTerminal` answers there for a chat with a folder that the test names, without a sandbox, so that a test can run a real shell and real `git`.

## Not covered yet

- **A desktop over VNC.** The Runtime lead builds it after the store and the internal MCP servers. It gets a stream of its own.
- **Search in chats for an app.** People get it first, through `SearchChats`.

Ask the Runtime lead for anything else that is missing here. Do not work around it.
