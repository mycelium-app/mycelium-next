# runtime_server

Owns: the program that runs on every machine, the socket clients use, the task
that runs each chat, and the order in which the libraries are called.

Refuses: rules. Which agent and machine is `runtime_router`, who may do what is
`runtime_access`, who owns a chat is `runtime_ledger`, what an agent's messages
mean is `runtime_harness`.

Depends on: all libraries.

- One task owns each chat. Nothing else writes its log or talks to its agent.
- A command is answered after its entry is on disk.
- Followers read the log, never a queue in memory, so a slow client cannot miss
  an entry or hold up a chat.
- The new owner of a chat takes the reason of a move from `ChatLeaving` only if
  it is the newest entry and names this machine. Otherwise the old machine was
  lost.
- Only the machine that runs a chat decides what to tell about it, in `notices.rs`, and
  `notifications.rs` asks one machine after another to show it. It stops after a lost
  answer, so a person is not told twice.
- `phones.rs` holds what each phone is to show and what it shows, and `notifications.rs` has one
  task for each phone that something is new for. It ends once the phone is up to date.
- A phone is a machine with the role Viewer that opens the stream `viewer` on a control plane
  node, and then speaks the socket's protocol. `may_phone_ask` in `connection.rs` lists what it
  may do, and a new command has to say it there. `reader.rs` says for whom chats are read:
  what a phone sees is what both the phone and the node may open. It may use every app and
  desktop on every machine, so the app's server and the machine with the desktop hear which
  phone asks and through which node. It is never a window at that node. Once it is removed,
  the node closes everything that it has open, because an older machine does not know it.
- A click on a button of a notification goes the way of an answer from a window.
- Each notification gets a key that no later one of this machine reuses. A click
  that was on its way when a replacement was shown therefore answers nothing, and
  leaves the replacement remembered.
- A command for a chat that runs elsewhere is passed on to its owner, which
  checks for itself that the asking machine may open the chat. The machine in
  between keeps nothing, and refuses if the owner cannot be reached.
- A machine that leaves its network stops its agents, writes down which chats it
  had, and only then deletes the network's folder. A server that finds the
  decision to leave when it starts finishes it. Those chats can be read and
  deleted, and count as not in any network, unless one has them in its ledger.
- Before each turn, `routing.rs` asks the router where a chat with a route runs.
  A provider's refusal leaves the end of the turn out of the log: the agent
  stops, and the turn goes on elsewhere or the chat is paused. What a refused
  agent did is saved in one piece once it is gone, so a crash repeats it.
- A move that the router wants is tried on the folder first, before the agent is ended.
  If it fails, the router chooses among the other machines and this one for thirty
  seconds. A chat whose folder is gone does not move, because it could never arrive.
- Before an agent takes a chat over that cannot resume its session, the running one sums it
  up, unless a person chose the next model for that. Its turn is cut short, and the text
  is saved as `SummaryWritten` together with the end of the agent, so a crash repeats
  both. Without that text the next agent gets a shortened transcript.
- A chat that became too long is shortened the same way, for the reason `Compaction`:
  between two turns, and before an idle agent is stopped. A turn is cut short after a step
  only when its context is 95 per cent full, and goes on in the new session, without a
  summary from the shortened transcript. Prompts wait in the log
  meanwhile. If no summary is written, `ChatNotShortened` says why and the session goes
  on, unless its context is full: then the shortened transcript is the summary. Commands
  that the agent left running in the background end with it.
- What an agent wrote before its machine learnt of a new owner is kept in the log as a
  branch, with `Log::append_late`.
- Every machine reports its agents, usage and running accounts to each control
  plane node every ten seconds and after a change, and hears the others' in the
  answer. A machine without a report for thirty seconds counts as offline.
- Each subscription account has a login folder of its own on each machine,
  `logins/<account>` in the data folder. A person signs in there, and Runtime never
  reads the login. Without one, the harness's own login counts for the account, but
  only if the network has no second account of that harness.
- `agents/<chat>/login-<harness>` names the login that the chat's newest agent used,
  because its session is kept there. A change of login takes the session along.
- A machine does not start an agent that has a setting its version does not know and that
  restricts it. The router tries other machines, then the chat is paused until the setting
  is removed. An agent that runs goes on. Harmless settings are left out and named once.
- Chats with a policy have a login of their own, `logins/<account>-…-sandboxed`, or
  `logins/<harness>-…-sandboxed` without an account, because an agent may change what
  is in it. Programs that Runtime starts on such a folder run in a sandbox too, and
  so does the sign-in command. A chat that gets or loses a policy changes login and
  starts from a summary.
- An agent for which `Harness::can_hide_login` is true never sees that login in a chat. It keeps its settings
  and sessions in `harnesses/<chat>/<harness>-sandboxed`, with placeholders, and so does
  any agent that needs no login. The login is in `logins/<account>-hidden-sandboxed`.
  Earlier versions had it in `<account>-sandboxed`, and the login alone moves from there,
  once. While an agent that sees it still runs, it stays there, and every chat of the account
  uses it there. `runtime_sandbox` asks `runtime_server login-token` for
  the token that belongs in a request. `logins.rs` has the agent renew the login, in the
  sandbox of its login folder, shortly before it ends and as long as a chat uses it.
  If the token has ended, `login-token` waits up to 45 seconds for a new one. One program at a time
  looks after a login folder, by a file lock beside it.
- Claude Code sees its login, because `Harness::can_share_login` is true. Its settings and
  sessions are in `harnesses/<chat>/claude-sandboxed` too, and all chats of the account open
  `logins/<account>-shared-sandboxed/login`, where it keeps only logins. The sign-in runs on
  the folder around that one, which no chat opens, so no chat can leave settings for it. Claude
  Code makes one agent wait while another renews. The login moves from `<account>-sandboxed`
  as above. Each chat copies its own session when its next agent starts.
- The server tries, when it starts, whether the machine allows sandboxes a process
  namespace and limits, and tells every machine what is refused. A check that failed is
  repeated when an agent starts. The chat's log says what is left out, whenever that changes. The process namespace and
  the limits of the built-in policy are then left out. A chat with limits that a person
  chose waits.
- The leader of the ledger decides which machine updates next, in `network/updates.rs`, from
  what each machine tells when it is asked. It remembers only failures and when it gave an
  order, so a new leader starts afresh. What a person ordered is remembered by the machine
  itself, also by an arbiter since 0.14.6. `updates.rs` holds what one machine knows, and hands
  the replacement to `runtime_update`. The server says that it works once its socket is open.
  Only control plane nodes may give another machine an order. A machine that no leader has asked
  for a day decides for itself, in `Place::may_update_alone`.
- An API key stays in the ledger. The chat's agent gets a pass instead, kept in
  `agents/<chat>/pass`, and sends its requests to the `runtime_proxy` of its machine.
  For each request a control plane node checks who runs the chat and which models its
  group's routes name. The steps are in `runtime_proxy/AGENTS.md`.
- The token of a Git server is the secret `git_tool/<id>`, and only its control plane node
  gives it to `runtime_proxy`, for one request at a time. `git_requests.rs` carries the
  requests: a chat's machine asks the person, and a control plane node checks the rules
  again and records what was done in `network/git-actions-<machine>.db`.
- Several tools can have one address. Where the group may use more than one of them for a
  request, a control plane node tries their logins with the first request of Git, and
  remembers the one that the server accepts (`network/git/choice.rs`). The tool that the
  chat's repository was chosen from comes first. The chat's machine applies the rules of
  the chosen tool, and the control plane node applies them again. A machine that does not
  know of choices means the first tool.
- A chat's Git reads `git/<chat>/agent/settings`, which the agent's environment names in
  `include.path`. It has the way to the proxy and a pass that is good for Git only, and is
  written again when the tools change. A clone has a pass of its own, kept in memory,
  because the person who started it has answered what would be asked.
- The token of an OpenBao tool is the secret `bao_tool/<id>`, and takes the same way
  (`bao_requests.rs`, `network/bao.rs`). For each request a control plane node says which
  tool and which action it is, the chat's machine asks the person, and the control plane node
  checks both again. Of several tools at one address the first by name whose token may use the
  path is taken. Every control plane node looks at each token, and only the leader of the
  ledger renews one, once half of its time is over.
- A chat's `bao` has its address, its way to the proxy with the chat's pass for Git, and the
  file with the certificate in its environment. An idle agent is started again when they change.
  A placeholder stands for the token, so that `bao` does not look for the person's own login.
- `cloning.rs` clones a chat's repository into `clones/<chat>` before the first turn and
  then moves it to the chat's folder. A clone that did not end is made again from the start.
- `runtime_proxy` outlives the server, which finds it again on `proxy.sock` in the
  sockets' folder, replaces it if it runs from another program file, and starts a new one
  on the port in `proxy.port`.
- A chat with a policy runs in `runtime_sandbox`. `sandbox.rs` writes its settings
  to `sandbox/<chat>` in the runtime folder, and a policy that differs from the one
  written there restarts the agent before the next turn. Without a network, chats
  follow the No Group that a new network would have, so those without a folder are
  isolated from the start. A machine that cannot
  enforce policies pauses the chat or leaves it to another machine.
- While the control plane has not said which policy a chat has, as when it is just adding
  the chat, no agent starts. A waiting prompt pauses the chat only after ten seconds.
- A chat keeps the folder that its chosen path leads to when it is made. It does not
  run with a policy while that folder, or one that the policy names, is behind a
  link: an agent can put a link in place of any folder inside its own.
- When an agent starts under a policy in a Git worktree whose repository it cannot read,
  the chat says once that Git will fail there. It runs all the same.
- A question of the sandbox or about a tool goes into the log before a person is asked. Whatever
  goes wrong, such as a restart of the server, is a no. What a person allowed for
  the whole chat is read back from the log. Allowing all of an MCP server answers its
  questions only: a denied tool is refused by the control plane node before anyone is asked.
- The author of a tool chooses its title, which can mislead. So a question about a tool, and its
  notification, always have the exact name and all the arguments too. `wording.rs` keeps text that
  nobody sees out of the title, and shows it as a code in the name and the notification.
- On a control plane node, `network/tools.rs` runs `runtime_mcp serve` and answers its
  questions from the ledger. What a person enters for a server is the secret
  `mcp/<id>`, and its login `mcp/<id>/login`, which is kept with the address it was
  given for and used for no other. The ledger's leader decides which node may change
  a login. Calls are recorded in `network/tool-calls-<machine>.db` of the node that
  made them.
- A login that another replaces is kept with its address in `mcp/<id>/earlier_logins` until
  `runtime_mcp` has tried to end it. `network/tools/person.rs` opens the channels on which a
  window uses a server as the person who signed in, and counts them.
- The instructions that people keep in Artefacts are one setting for each server that
  sent some, written only by the ledger's leader, whose `runtime_mcp` alone listens for
  them. A chat gets them from its machine's own copy when an agent starts. They stay when
  Artefacts is disconnected or its address changes, and go with the server. A worker only
  gets those of groups that it may open.
- The network's ID and the key that signs calls come from the ledger's key, so every
  control plane node has the same and a restore keeps them. Calls are signed only for the
  address that sent instructions last.
- The accounts of a router are one setting for each router, `accounts/<id>`, that only
  Runtime writes and no client reads, in `network/accounts.rs`. Every control plane node records
  the list that its `runtime_mcp` gives. An account keeps its access while it is not listed, and
  loses it only with its router. A router has at most 200, and none has another's.
- A control plane node stores a mention in Runtime's own store before it accepts it, in
  `network/mentions.rs`, and the ledger's leader has a chat started for it, as `mentions.rs`
  says. An account can have 50 waiting. Later ones are counted and lost. A mention is remembered
  for 8 days.
- On the chat's machine, `chat_tools.rs` gives each agent `runtime_mcp attach` with a
  socket of its own, `tools/<chat>.sock` in the runtime folder, and carries its
  messages to a control plane node. Rules are checked there for each call, with the
  machine and term that the ledger has. The chat's machine asks the person and
  remembers what was allowed for the whole chat. An agent starts without tools if its
  group has none, and is restarted before the next turn once it has.
- Each control plane node records the calls it served. The list of the network is
  ordered by time, then node, then ID descending, and every node is asked for the same
  most calls, so that a page leaves no holes. A window that does not send
  `CallFilter::pages` gets one node's list, because it could not read the other reply.
  Only a control plane node may ask for one node's part of it, never a window. A machine
  that forwards the question asks on past a node with an older version, and if there is
  no other, shows its calls and names it as `OnlyItsOwn`.
- Each control plane node backs itself up, in `backup.rs`: a copy of the ledger, the logs
  and one file for each chat's folder, put together in `backup` in the data folder and
  removed afterwards. Copies of different chats never share a store: an agent can write a
  commit that names one of another chat's. The ledger is copied last, so that it knows
  every chat the logs have. The settings of backup are the one secret `backup`.
- A failed backup is tried again after ten seconds, then ever later up to ten minutes. It
  shows once for each time that a backup was due.
- `restore.rs` makes a new machine the first of a new network. Its chats count as left
  chats, which cannot run, until the network's folder is complete. A restore that was cut
  off leaves the machine in no network, and can be repeated.
- A chat goes on after a restore only if its folder was in the backup. Others can be read.
- `import.rs` imports chats in the background, one import at a time, and `mycelium.rs` reads
  them from Mycelium as its `docs/CHATS-EXPORT.md` says. The login can only read what is
  imported, or only chats if Mycelium is older. It is only in memory, goes to no address but
  the one the person entered, and serves every import until half an hour after its last use. `import.json` in the data folder holds IDs, titles and counts,
  so that a restart can say how far an import came.
- `import/rules.rs` saves Mycelium's rules for tools, all at once and only for the groups that
  a person chose. A rule that is set here is kept, also a server's rule for its tools. A
  control plane node says which of Mycelium's addresses belong to servers here, so their own
  addresses never reach a worker. A chosen Deny is saved like any other rule.
- `app_imports.rs` lets an app's server read assistants, schedules, projects and duties with
  that login, for a window on this machine. The server names the channel of the window, and
  Runtime knows who opened it, so a tool of an agent cannot read them. The app gets lists
  that Runtime picked, never the login or an address of its choice.
- Copies of an agent's sessions are in `import` in the data folder. An import removes its
  own, and the server removes what is left there when it starts.
- A group that an import makes allows what a group that a person has just made does, but is
  on this machine. With no machine it could not have the chats.
- `copies.rs` copies a chat's folder with the `git` program. It only reads the
  folder's own Git data and never runs a command that data configures.
- Only the ledger's leader tells arbiters the relays, so that a node that is behind cannot
  send old ones. A relays setting that it cannot read is not told.

## Running it

    runtime_server --data-dir folder --runtime-dir folder

- Data: `$XDG_DATA_HOME/mycelium-runtime`, `--data-dir` or
  `MYCELIUM_RUNTIME_DATA_DIR`.
- Sockets: `$XDG_RUNTIME_DIR/mycelium-runtime`, `--runtime-dir` or
  `MYCELIUM_RUNTIME_RUNTIME_DIR`. Clients connect to `server.sock` in it.
- Keeper: `--keeper` or `MYCELIUM_RUNTIME_KEEPER`. Without it, the
  `runtime_keeper` program beside this one.
- Proxy: `--proxy` or `MYCELIUM_RUNTIME_PROXY`. Without it, the `runtime_proxy`
  program beside this one. It starts with the first agent that uses an API key.
- Sandbox: `--sandbox` or `MYCELIUM_RUNTIME_SANDBOX`. Without it, the
  `runtime_sandbox` program beside this one.
- MCP servers: `--mcp` or `MYCELIUM_RUNTIME_MCP`. Without it, the `runtime_mcp`
  program beside this one. Without the program, chats have no tools.
- nono: `--nono` or `MYCELIUM_RUNTIME_NONO`. Without it, the one in `PATH`.
- restic: `--restic` or `MYCELIUM_RUNTIME_RESTIC`. Without it, the one in `PATH`.
- Programs of app windows, started when a person clicks a notification:
  `--app-programs` or `MYCELIUM_RUNTIME_APP_PROGRAMS`. Without it, the folder of
  this program.
- Sway and WayVNC: the first ones in the folders of `MYCELIUM_RUNTIME_DESKTOP_PATH`,
  then in `PATH`. The package names its own there, so agents do not get them.
- Agent for a chat that names none: `--default-harness` or
  `MYCELIUM_RUNTIME_DEFAULT_HARNESS`.
- Both folders must be closed to other users.
- It prints `Listening on` and the socket when clients can connect.
- SIGTERM and SIGINT stop it. Agents keep running in their keepers.
- `apps.rs` runs the server of each installed app and starts it again when it ends. It
  talks over the same `connection.rs` as a client, which refuses it what only a person
  may do. A new command has to say there which of them it is.
- `network/stores.rs` answers an app's store from the ledger. A control plane node checks
  the machine that asks, for each scope. A worker keeps the records that it follows in
  memory, and reads only those while it is cut off.
- `network/channels.rs` connects a window or a server to the server of an app, here or over
  the mesh, and `channels.rs` holds the open ones of a connection. The machine that is
  asked says itself which one asks. A channel that fills up its room is closed, because
  waiting would hold up everything else on that connection.
- `search.rs` keeps the text of this machine's chats in `search.db`, and is the only one
  that adds to it. It adds what is new when a prompt joins or leaves the queue, a title
  changes or no turn is running, never for each piece that an agent says. An index that
  fails is logged and holds up no chat. The group of a chat is the ledger's.
- `own_tools.rs` is Runtime's own MCP server, with the ID of an app called `runtime`,
  which no installed app can have. It is signed for and has rules like the server of an
  app. Its `search_chats` looks only at the groups whose `readers` list the calling
  chat's group, on the control plane node that answers. Its own group is no exception, and
  neither is the chat itself: No Group lists nobody until a person adds it.
  Nothing is asked of other machines.
- While this machine is in another network, a person's search finds the chats of the one it
  left only if they were in No Group: the other groups are unknown there. An agent never
  finds any of them, because each find is checked against the group in the ledger.
- `runtime_mcp` reaches the server of each installed app of its node over such a channel,
  as an MCP server with a fixed ID that is not among the settings. An app that is
  installed gives every group tools, because some are allowed from the start.
- A program of an app in a chat with a policy gets a sandbox folder of its own,
  `app-<id>`. The server's own program locks a file in it and then becomes
  `runtime_sandbox`, so the lock lasts as long as the program. The next one that is
  prepared deletes those that are no longer locked.
- The commands of a chat ask on one socket, `<chat>.sock`, which the chat's task hears
  from the first command on, with or without an agent. Each question waits 10 minutes.
  The log closes all questions when an agent starts or ends, so the task then writes
  those of commands down again, with the same request ID.
