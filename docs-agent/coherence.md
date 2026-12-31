# Coherence: where Runtime could go wrong

Decoherence is the build-up of models that each make sense alone but duplicate or contradict one another (https://maevyn.codes/decoherence). This file lists the rules that prevent it, what Runtime leaves out, and the Mycelium features that shaped both.

## Scope

Runtime runs agents, keeps their chats and moves them between machines. It is a standalone module that any application can build on.

A **platform** is an application built on Runtime: a chat interface, a workspace, a swarm. Mycelium's versions of these will be rebuilt on top of Runtime, not ported into it.

| Runtime | Platform |
|---|---|
| Chats, their logs and the prompt queue | Titles, pins, folders, projects |
| Groups and what each may use or read | Issues, schedules, goals, swarm |
| Choosing machine, account and model | Search, activity, memories |
| Harness settings and the sandbox | Detecting leaked secrets and asking the person to rotate them |

## What happened in Mycelium

- **Shared state has many writers.** Several modules set a conversation's status and change its prompt queue.
- **Everything reads the raw log.** Many modules query the events table and know ACP messages.
- **Agent differences spread.** Many modules branch on which agent is running.
- **Usage limits exist several times,** each with thresholds of its own.
- **There are several kinds of move.** Handover to another machine, continuing on another agent, and standby copies are separate mechanisms.

## Agreed

- **ACP messages are never altered.** A leaked secret is for the platform to flag, and the person to rotate.
- **Deleting a chat is eventually consistent across machines.** The ledger entry is removed once every machine has caught up.
- **Runtime has no concept of a project.**
- **A chat stays in the group it was created in.** It cannot be moved.
- **Three choices for a rule:** always allow, ask, or deny. They apply to each group's MCP tools and to policies. Asking uses ACP's own permission message.
- **Signing in belongs to Runtime's settings only.** An app that shows chats says that a login is missing and links there. It holds no sign-in commands, codes or terminals.
- **The keeper is minimal.**
- **Quorum is part of the ledger,** not a crate of its own.

## Rules (proposed)

1. **Each fact has one home.** Everything else holds a copy that can be rebuilt.

   | Fact | Home |
   |---|---|
   | What happened in a chat, and its queue | The chat's log |
   | Status: starting, working, waiting, idle, failed | Calculated from the log by one function, never stored separately |
   | Which group a chat is in | The first entry of its log. The ledger repeats it, and it never changes |
   | Machines, groups, access rules, which chats exist, who owns them, which are deleted | The ledger |
   | Which account has usage left | Router |
   | How an agent differs from the others | Harness |

2. **One way in.** Starting, sending, stopping, moving and deleting go through one set of commands. Every platform, Zed and every phone uses it, with no private route.
3. **One kind of move.** A usage limit, an offline machine, compaction and a person's choice differ only in the reason and the target.
4. **Platforms never read raw ACP to learn a fact.** Runtime publishes events such as "turn ended" and "usage changed". Raw messages are only for displaying the chat.
5. **The log is the authority.** The agent's session file and the keeper's journal are recovery aids. If they disagree with the log, the log wins.
6. **`runtime_server` passes messages and makes no decisions.** Otherwise it ends up holding every rule, as Mycelium's control plane does.
7. **Runtime never depends on a platform.** If it needs something from Mycelium to work, the boundary is wrong.

## Ledger (proposed)

The ledger is a small list of facts that every control plane node holds. An arbiter stores it encrypted. Workers do not hold it. It covers what does not belong to one chat:

- machines, their keys and roles
- groups and access rules
- chats: ID, group, owner and term
- deleted chats

It holds no titles or messages. Secrets are proposed as part of it, see "Secrets".

**Apps can keep small records in it** (agreed). Each app has a part of its own, which Runtime copies and never reads. They follow the same voting, encryption and backup. See [apps](apps.md).

**Quorum is part of the ledger.** The ledger is what the machines agree on, and the quorum is how they agree.

**Deleting a chat**
1. The ledger records the deletion. This needs a quorum.
2. The owner stops the agent.
3. Each machine deletes its copy when it learns of the deletion.
4. A returning machine reads the ledger before it shares any chat, so it cannot bring one back.

A machine that never returns keeps its copy. The archive follows the same rule as any other copy.

**Cleaning up the ledger** (agreed that old entries go once every machine is up to date; the details are proposed)
- Each control plane node and arbiter reports the last ledger entry it has applied, including deleting its copies.
- A deletion entry is removed once every control plane node, and every worker that held the chat, has passed it. A majority is not enough: the one machine that missed it could bring the chat back.
- A machine that is gone for good would block this, so removing a machine from the mesh also stops waiting for it. Its key is refused from then on. To return, it joins as a new machine and shares none of its old chats.
- The ledger also waits for every worker that held a copy of the chat. A worker that never returns stops counting once it is removed from the network. Phones store no chats, so they are not counted.
- Other entries do not wait. Only the latest state matters, so older changes are folded into a snapshot, and a machine that is far behind loads that.
- A chat missing from the ledger is never treated as deleted. Otherwise a lost or damaged ledger would erase every chat.

**Changing access rules** works the same way: a machine that is cut off uses the last rules it saw until it reconnects.

## Tags

An app marks the chats it starts, so that it can list only its own. The need is the operator's; the details are proposed.

- A chat has a set of tags, such as `chat`, `workspace` or `swarm`. The app sets them when it starts the chat, and an app can add or remove them later.
- **Tags, not one "source" field.** A swarm agent can also be open in a workspace, and one field would force a choice.
- Runtime stores tags and filters by them: chats in a list, and the tools that an app offers only to chats with a certain tag. They grant nothing and do not affect access, routing or policies: groups do that. An app refuses a call that is not for the chat by itself.
- Their home is the chat's log. A chat from Zed has no tags unless Zed sets one.
- An agent cannot change its own chat's tags.

## Machine and sandbox of one chat

Agreed: a person can choose the machine and the sandbox of one chat, when it starts and later, and both follow the group until then. An agent can choose neither. The details are proposed.

- **The ledger holds the choice and decides.** The chat's log only shows it, because a worker that was taken over can write the log. The ledger checks the chosen machine at each move.
- **The same goes for the group and the kind of folder** that decide a chat's policy: they come from the ledger, never from the log.
- **"Allow for this chat"** does not go along when a chat moves away from a machine that may not change settings. The next machine asks again.
- A chat moves as soon as its machine is chosen, or when its turn ends. A message sent meanwhile starts on the chosen machine, and can be taken back until then.
- A chat with a chosen machine waits while that machine is offline. Taking the choice back lets it move again.
- A chosen folder alone does not tie a chat to its machine, because folders are copied. See [files](files.md).
- **Who may choose another sandbox:** a person on a machine that can change settings, for any chat, and a person on any other machine only for a chat that runs on that machine and no other. Otherwise an agent on a worker could start a chat without a sandbox on a control plane node, and change the whole network.
- **A sandbox that was chosen on a machine that can change settings** can be replaced or taken back only on such a machine. The ledger records which kind chose it.
- An agent in a sandbox cannot reach Runtime's socket, and an app's server is refused, so no tool can ask for it. The same goes for the limits that a policy lets a chat change.
- A chat without a sandbox can still turn web search off, because the harness does that.

## Archived chats

The operator asked for it; where it is stored is proposed.

- A chat's log says whether it is archived, so every machine agrees. Its messages, folder, session, running turn and waiting prompts stay as they are.
- A new prompt, or a question of its agent, takes the chat back without an entry of its own.
- It is not a tag, because Runtime acts on it.
- A machine with protocol version 5 or older shows the chat in its normal list. It cannot go on with the chat until it is updated, as with every kind of entry it does not know.

## Letting machines and apps in

**Joining** (agreed: compare pictures on both machines, as Matrix does; the details are proposed)
1. The new machine uses the code to find the network. The code gives no access by itself.
2. Both machines exchange keys and show the same seven pictures with their names, calculated from both machines' keys and from keys made for this join only, which each side promises before it sees the other's. Someone in between, or a stranger using a stolen code, produces different ones.
3. The person confirms on both. Only then does the new machine get a role, and a control plane node its secrets.
- The pictures and method are Matrix's published ones, not our own.
- A machine without a screen shows them in the terminal. The first machine of a network has nothing to compare with.
- Runtime ships the pictures itself, because a machine may have no emoji font.
- A phone or a computer that only views chats joins the same way.
- A machine that already has chats keeps them when it joins. They go into the ledger in No Group, and it stays their owner (proposed).
- A control plane node or worker that joins may run No Group's chats at once. Every other group has to be told to allow it (proposed).
- A control plane node can become a worker, and a worker a control plane node, while it runs. Any machine that can change settings can do that. For any other role, a machine is removed and joins again, so that both sides confirm it.
- A new control plane node gets the network's key from another one, and votes once it has the whole ledger.
- A control plane node that becomes a worker keeps its ledger until another one says that its vote is no longer needed. Then it deletes the ledger and the key. If it was off meanwhile, it does so when it is back.
- The last control plane node that has the ledger keeps its role.
- A new role leaves the switch for changing settings as it is. A worker that becomes a control plane node cannot change settings until a person allows it (proposed).

**Leaving** (proposed)
- A removed machine cannot tell removal from being cut off, so a person on it says that it leaves. It stops its agents, then deletes its key and its copy of the ledger.
- Its chats stay on it, but can only be read and deleted. The rules of their groups are gone, so no agent may run in them, and they never go into another ledger, because one of them could be a deleted chat.
- The only control plane node of a network cannot leave, because the settings and secrets would go with it.

**Apps on the same machine** (proposed)
- Zed, `runtime_app` and other apps connect to the Runtime on their own computer. They are not nodes and need no approval.
- That connection is open only to the person's user. A policy blocks it for the agent, and a separate agent user cannot open it.
- An agent without a policy that shares the person's user can use it, as it can everything else that user can. A key for each app would not help, because that agent could read the key.

**Changing settings** (agreed)
- Each machine has a "Can change settings" switch: on for control plane nodes, off for workers. The control plane knows each machine by its key and refuses settings changes from one where the switch is off, so an agent on a worker cannot change the whole network.
- Settings means everything in the ledger that a person sets: groups, policies, routes, harness settings, accounts, MCP servers, machines and their modules, and this switch. Using chats, answering approvals and signing in to a harness on that machine are not affected.
- An agent on a control plane node still could, which is why a separate agent user is recommended there.
- The last machine that has the switch on cannot turn it off. On the others, the app shows settings but cannot change them.
- No internal MCP server can change settings. Runtime's own can suggest access levels, which count once a person applies them (agreed). What a group may do with an internal tool at first depends on its kind, see [apps](apps.md).

**Threat model** (agreed)
- Every control plane device is trusted and encrypted at rest. A stolen one is treated as unreadable.
- Removing a node refuses its key from then on (proposed). It does not list keys and logins to replace.
- A security fallout audit, showing what a removed device could have read, may come later. It is not planned now.

**Two of three voters lost for good** (proposed): the last control plane node still has the ledger. A person confirms on that machine that the others are gone, and it starts a new network from its copy. The other machines join again, and the old network's keys are refused. If both control plane nodes are lost, a new one is restored from a [backup](backup.md).

## Control plane nodes and workers

Agreed: control plane nodes vote and sync all secrets. Workers ask them for what they need.

The quorum needs **three** votes to survive losing one. Agreed: two control plane nodes and one **arbiter** give that.

### Arbiter (proposed details)

An arbiter votes and stores the ledger, but cannot read it. It runs no agents and holds no chats.

- **Why it stores entries, not only votes:** if one control plane node saves a change while the other is off, and then goes off itself, the arbiter has the only reachable copy. Without it, the change would be missing after the takeover.
- **Why it cannot read them:** control plane nodes encrypt every entry with a key the arbiter never gets. It sees entry numbers, sizes, times and which machines are talking.
- **It leads only for a moment** (agreed). Suppose atlas saves a change with the arbiter while orion is off, and then atlas goes off. The arbiter is ahead of orion, so by Raft's rules it refuses orion its vote, and somebody has to pass orion the change. The arbiter leads, sends orion what it lacks, and hands over. It never changes the ledger or starts a takeover.
- **It is trusted to vote honestly.** Someone who controls it learns no secrets, but could back two nodes at once and let both run the same chat.
- **Where:** a small always-on server, away from the other two nodes, so one power or network failure does not take two votes. It can share a machine with one of our network relays.
- **How it is shipped:** its own small program, `runtime_arbiter`, so an exposed server does not carry code for agents, keys or modules.
- With two of the three offline, voting stops, whichever two they are.

### Library for the ledger: `openraft` (agreed)

Do not write our own voting. Checked on 28 December 2026 in documentation and source, not run.

| Option | Fit |
|---|---|
| etcd | Can be [embedded](https://pkg.go.dev/go.etcd.io/etcd/server/v3/embed), but only in a Go program. From Rust it would be a second program to run, and it has no arbiter that cannot read the data |
| [`openraft`](https://github.com/databendlabs/openraft) 0.10.2 (30 November 2026, MIT or Apache 2.0) | **Chosen.** Does the voting and copying only. We supply storage and connections, so entries can travel over iroh and be encrypted before it sees them |
| [`hiqlite`](https://github.com/sebadob/hiqlite) 0.17.0 (30 November 2026, Apache 2.0) | SQLite copied between machines with `openraft`. Less to write, but it brings its own connections, and every copy is a readable database, so the arbiter could read it |
| [`raft`](https://github.com/tikv/raft-rs) 0.7.0 | Last release in March 2023 |

**Leading for a moment:** the arbiter never stands for election by timer. It stands only after refusing its vote to a node that is behind it, and hands over as soon as that node is up to date. A longer election timeout would not do: in `openraft` it also makes the arbiter refuse votes for longer, which delays every takeover (read in source).

Run on 28 December 2026 with simulated time and messages in memory: with any one of three machines stopped, cut off or removed, the other two carry on. When the leader stopped, the next one led after 5.1 seconds. In the case above the arbiter led for about 40 milliseconds. Random loss, delay and repetition of messages is still being tested.

**The arbiter must tidy entries it cannot read.** Each entry is an opaque ID with an encrypted value, so the arbiter can keep only the newest value for each ID. It then learns how often each item changes, but not what the item is.

Chat logs do not go through this. Each has one owner that writes it, so copying it needs no vote.

## Secrets

Agreed: every control plane node holds every secret. Proposed: they are entries in the ledger, because it already syncs to exactly those machines, and a second sync would be a second way to do one job.

- **In transit:** iroh encrypts between the two machines, and relays cannot read it.
- **At rest:** iroh does not cover this. The whole ledger is encrypted on disk with the key that control plane nodes share and the arbiter never gets.
- **Replaced or deleted secrets** are removed from the ledger's history, not only from its latest state.
- **Every control plane node can read every group's secrets,** even for a group that may not run there. Only fully trusted machines get this role.

**Workers do not need API keys.** The harness on the worker talks to `runtime_proxy` on the same machine. That passes the request to a control plane node, which checks the group's access, adds the key and calls the provider.

- The cost is one extra hop. If that control plane node fails during a reply, the request has to be sent again through another.
- MCP tokens and logins work the same way. See "Signing in to MCP servers".
- **Subscriptions are the exception.** A Claude or ChatGPT plan is signed in through the harness on the machine that runs it, so that login is stored on the worker and calls the provider directly.

## Signing in (proposed)

Runtime provides the interface. A platform draws the screens.

| Command | Result |
|---|---|
| List logins | Each machine, harness and account, with its state: signed in, signed out or expired |
| Start a login | Runs the harness's own login on that worker and streams it to the client |
| Send input | Passes on what the person types, such as a code from the browser |
| Cancel, or sign out | Ends the login, or removes it from that machine |

- The person opens the link on any device. The worker does not need a browser.
- The harness stores the login. Runtime never reads, copies or syncs it.
- The login stream is never saved to a log, because it can contain a one-time code.
- `runtime_harness` knows how each harness signs in. The router uses the state, and skips an account that is signed out on a machine.
- When a login expires during a chat, the chat moves to another allowed account, and the platform is told that a login is needed.
- ACP version 2 has login and logout methods. **Open:** which harnesses support them from a remote machine, and which need a terminal.

## Signing in to MCP servers (proposed)

Follows the [MCP authorisation specification](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization), version 2026-07-28.

- **One login per server for the whole network.** Unlike a harness login, it is a secret in the ledger. Workers never receive it: a control plane node adds it to each call, as with API keys.
- **Every group allowed to use the server uses the same login.** To use a different account for another group, add the server a second time under another name.
- **Finding out:** when a server is added, Runtime calls it without a login. A server that needs one answers 401 and says where to sign in. If it does not support sign-in, the person enters a token.
- **Coming back from the browser:** the page returns to an address on the computer running the app. If it was opened on another device, the person pastes the address it ended on.
- **Refreshing:** only one control plane node refreshes a login, and it saves the new one to the ledger before using it. Some services accept each refresh token once, so two nodes refreshing together could sign everyone out.
- **When a login expires for good,** calls to that server fail with a clear reason, chats carry on without it, and the platform is told that a login is needed.
- **More access:** a server can ask for more than was first given. Runtime tells the platform and asks the person. It never widens access on its own.
- **Protection the specification requires:** PKCE, the server's address in each token request, and a check that the reply came from the expected sign-in service.
- **Servers started as local programs** do not use this. They get their credentials from environment variables.

**How a server recognises Runtime,** in the order the specification gives:
1. Client details the person has already entered.
2. A public file describing Runtime, whose web address is the client ID.
3. Automatic registration. Deprecated, but still needed for older servers.
4. Asking the person to register Runtime and enter the client ID.

**Needs a decision:** the second way needs one small public file at a fixed HTTPS address, the same for every installation.

Owner: `runtime_mcp`. Adding the login to calls happens on the control plane node. The official Rust library `rmcp` covers these steps and lets us supply the credential store. See [libraries](libraries.md).

## Model lists (proposed)

Runtime preloads which models each account offers and keeps the lists in the ledger, so a route can be edited while a worker is offline.

| Source | How the list is read |
|---|---|
| Harness with its own login | ACP's [`session/options`](https://agentclientprotocol.com/announcements/session-options-stabilized), which returns models and other settings without opening a chat. Stable since 15 December 2026, in versions 1 and 2 |
| Harness without `session/options` | Open a session, read its options and delete it. OpenCode [was one of these](https://github.com/anomalyco/opencode/issues/65632) in November 2026 |
| API provider | Its own model list. OpenRouter's is public, and includes prices, context size and whether a model can use tools |
| Neither works | The person types a model ID |

- **When it is read:** after signing in or adding a key, after a harness updates, and when the person asks. ACP says clients should not call `session/options` on a timer, because it may start the harness each time.
- **Per account, not per harness:** two accounts on the same harness can have different plans.
- **A list is a snapshot.** When a chat starts, the agent reports the model it is really using, and Runtime checks it against the route.
- **A model that disappears** is skipped by the route and shown as no longer offered. Runtime does not pick a replacement.
- The harness for an API model is chosen in the route, from those that accept the provider's format.
- **Owners:** `runtime_harness` reads lists from harnesses, `runtime_proxy` from API providers, and `runtime_router` uses both.

## Approvals

Agreed: a rule is **always allow**, **ask** or **deny**, for each group's MCP tools and inside policies. This replaces the earlier decision to have no approvals. The details below are proposed.

| Where | What can be set to ask | Who holds the action |
|---|---|---|
| MCP tools of a group | Each tool | `runtime_mcp` |
| Command rules | Each request made with a login | `nono` |
| Listed sites | Any site not on the list | `nono` |

- **How it asks:** Runtime sends ACP's `session/request_permission` to the app that has the chat open. It carries a title, a description, the command or tool call, and the choices. ACP does not require that the agent asked first. Runtime needs no messages, queue or inbox of its own.
- **The agent cannot skip it.** The action waits outside the agent until there is an answer.
- **The answers** are allow, allow for this chat, and deny. A question about an MCP tool also has allow all of that server in this chat. It answers for each of the server's tools that is set to ask, also after the chat moved, unless it left a machine that may not change settings. A tool set to deny stays denied. No answer changes a group or a policy.
- **Nobody to ask, or no answer in time:** denied, and the agent is told why. The time is what the harness allows: 50 seconds for Vibe, 280 for Codex, and an hour for Claude Code and OpenCode.
- **Several rules match:** deny wins, then ask, then always allow. `nono` uses the same order.
- **New MCP tools** a server adds later get the rule the group has for the whole server, which is deny if nobody chose one. A tool's own rule comes first.
- **Who is asking:** ACP has no field that says Runtime asked and not the agent, so the title says so.
- **Moving:** a chat that is waiting for an answer does not move to another machine until it has one.

**The agent's own permission requests.** Runtime answers these at once and nothing waits for a person. Asking about them too would ask twice, and the agent can skip them. Without a policy they are always allowed, but rules about machines, routes, logins and MCP tools still hold, because Runtime enforces those itself.

**Questions to a person** are not approvals. Runtime passes them to whichever client is connected. ACP version 2 lets a client say it cannot answer them.

**Without a policy, an agent can read whatever its user can read.** See "Agent user".

**To test:** how long each harness waits for an MCP tool before it gives up, because that limits the time a person has to answer. Checked so far only in the ACP version 2 schema and `nono`'s documentation.

## Agent user

Agreed: sharing one user between Runtime and its agents is an acceptable risk on some machines. On others, agents run as a separate user, such as `agent`. The details below are proposed.

- **A setting on each machine.** The default is Runtime's own user.
- **What it protects:** Runtime's own files are closed to the agent user. Agents cannot read Runtime's chat logs, or the secrets on a control plane node, even without a policy.
- **What it does not protect:** groups on that machine share the agent user, so their agents can read each other's files, including the transcripts each harness keeps in its own folder. A policy is still needed for that.
- **How it switches:** one `sudo` rule lets Runtime's user start `runtime_keeper` as the agent user, and nothing else. Runtime never runs as root and has no setuid program of its own. The rule works the same on Linux and macOS.
- **Setting it up** needs administrator rights once, to create the user and add the rule. Runtime checks the rule before it saves the setting, and never falls back to its own user.
- **Reconnecting:** the keeper runs as the agent user, so Runtime reaches it through a socket that only the two users can open. Runtime cannot signal the agent directly, so the keeper stops it.
- **The agent user has its own home folder.** Harness logins, Git settings and SSH keys are separate, so each harness signs in again there. It also needs access to the project folders.

## Policies

Agreed: sandbox options and rules for single commands form one thing, a **policy**. A group selects one policy or none, and none is the default. Throwaway chats are isolated to their own folder. The details below are proposed.

**Throwaway chats.** A chat started without a folder gets a new, empty one of its own, deleted with the chat.
- A group selects two policies: one for chats with a folder, none by default, and one for chats without a folder, `Isolated` by default.
- `Isolated` comes with Runtime. The agent sees only the chat's folder, has no internet, local network, ports or Docker, and gets only basic environment variables. Web search stays on, and a chat can turn it off.
- System programs and libraries stay readable, or no command could run.
- **The login of a sandboxed chat** (proposed). A chat with a policy never uses a login folder that a chat without one uses, and never the harness's own login. Its agent can write to that folder, which also holds the harness's settings, so it could add a hook that a later chat runs outside the sandbox.
  - Each account then needs one more sign-in on each machine.
  - Each chat keeps its sessions, settings, skills and plugins in a folder of its own. Codex, OpenCode and Vibe never see the login. Claude Code does, in a folder that all chats of the account share. That folder holds only logins, also those of plugins and MCP servers.
  - Not chosen: opening only the login file. Codex and Claude Code replace that file when they renew the login, so its folder has to be open. Nor a copy of the login for each chat: when one copy of a Claude login is renewed, the others are signed out.

**No policy means no sandbox.** The agent runs as an ordinary program with the access of the account that starts it, and `nono` is not started. A policy is the only way to turn the sandbox on.

A policy has a name and lives in the ledger. Several groups can share it. It has two parts.

**Limits**

| Limit | Choices | Enforced by |
|---|---|---|
| Web search | On, off | The harness's own setting |
| Internet | Any site, listed sites, off. Each listed site is always allowed, read only or denied. Other sites are asked about or denied | The sandbox's proxy |
| Local network | On, off | The sandbox's proxy |
| Files | Whole machine, read only outside the chat's folder, the chat's folder only | The sandbox |
| Changing files | On, off | The sandbox |
| Extra folders | A list, each to read or to change | The sandbox |
| Open ports | On, off | The sandbox |
| Docker and Podman | On, off. Off by default | The sandbox |
| Graphics card | On, off | The sandbox |
| Environment variables | Basic only, a chosen list, all. Basic only by default | The sandbox |
| Memory, processes | A maximum | The sandbox |

**Command rules**

| Rule | Example |
|---|---|
| Who may run a command | `git` can run `ssh`; the agent cannot |
| Which login it may use | `aws` can use the AWS login; `curl` cannot |
| What it may do with that login | `glab` can always read, asks before it posts to `example/site`, and is denied everything else |
| Which files and sites it can reach | `ssh` can reach only `git.example.com` |

- **A rule is a list of what its command may do.** The command starts with almost nothing, and anything the rule does not list is refused.
- **A command without a rule still runs,** within the policy's limits and without a login, because agents need many small tools. The app shows these as "Other commands".
- A rule that lets nobody run a command blocks it. This is weak on its own, because an agent can write a program that does the same. The limits and logins are the protection.
- A set of rules for one tool, such as GitHub, is written once and added to any policy.
- If two sets in one policy cover the same command, Runtime refuses to save and names both. It never merges them, because merging can loosen a rule without anyone noticing.

**Where a command's login comes from**

Agreed: Runtime does not store logins for Git, `glab`, AWS or SSH. A command rule uses the login already on the machine. The details below are proposed.

- **With no policy,** commands use the machine's logins as they do in a terminal. Runtime is not involved.
- **With a policy,** the rule says where the login is, never what it is: the tool's own login, the system keychain, a file, an environment variable, a password manager, or the output of a command such as `glab auth token`.
- `nono` reads the login outside the sandbox and gives the command a placeholder. The real one is added only to requests that go to the address in the rule.
- **AWS:** `nono` signs requests with the machine's AWS login. **SSH:** a rule can open the machine's key agent to `ssh` alone, so `ssh` can use a key without reading it.
- **Each machine signs in for itself.** The app shows which machines have the login. On one that does not, the command fails and says so. The chat still runs.
- **Give each worker its own limited token.** Whoever takes over a worker gets its logins, and only that token then has to be revoked.
- To test: placeholders with `glab`, signing for AWS, and a key agent opened to `ssh` alone.

**What a chat may change**
- Each limit has a value, and optionally a range the chat may choose from. It can never leave that range.
- A chat cannot change command rules.
- To remove restrictions from a whole group, set its policy to none.
- Only a person or a platform makes changes. The agent inside the chat cannot.
- The provider's address always stays reachable. Turning the internet off does not stop the model.

**One rule, one place.** `access` works out the chat's policy from the ledger. `sandbox`, `harness` and `mcp` only apply the answer. A chat's own choices are stored with the chat, so they follow it to another machine.

**Moving.** `router` only offers harnesses and machines that can enforce the chat's policy. If none can, the chat pauses and says which rule is the reason. It never runs with a rule missing.

**When a change applies**

- A change needs the agent to restart. That happens when the current turn ends, unless the person stops the turn. Whether internet changes can avoid the restart depends on the `nono` test.

### Enforcing policies with `nono`

Checked on 28 December 2026 in version 0.84.0's source and [documentation](https://nono.sh/docs/cli/features/tool-sandbox), not run.

- **Runtime owns the policy format.** `runtime_sandbox` translates it into a `nono` profile when an agent starts. Nobody writes `nono` profiles, and replacing `nono` would not change saved policies.
- **Command rules are in the `nono` program, not its library.** `runtime_sandbox` therefore starts the `nono` program, at a version we pin.
- Each command runs in its own sandbox. It does not inherit the agent's access, or the access of the command that started it.
- Running a controlled command by its full path is refused unless the profile allows it. We never allow it.
- `nono` can hold a request and ask a local socket for a decision. Runtime answers that socket. See "Approvals".

**Limits of command rules**
- **A login rule matches the request's method and address, not its content.** Many `gh` commands use GitHub's GraphQL API, which sends every request to one address. "Post only to `org/foo`" therefore cannot be enforced for them. Give Runtime a GitHub token that is itself limited to `org/foo`, so GitHub enforces it.
- **Rules on arguments compare text.** `--force=x` and `--force x` are different to it. Use login and network rules for security, not argument rules.
- **macOS is weaker.** It cannot limit a command to a network port, and a program the agent can overwrite may be swapped before it starts.

### What `nono` offers and what policies use

From the profile schema and authoring guide in version 0.84.0.

| `nono` can | In policies |
|---|---|
| Allow extra folders, to read or to change | Yes |
| Block a file inside an allowed folder, such as `.env` | Test first. The guide says the plain rule has no effect on Linux |
| Block chosen sites, and limit a site to certain requests | Yes, in the list of sites |
| Choose which environment variables the agent sees | Yes. By default `nono` passes all of them, including any that hold keys |
| Block Docker and Podman | Yes, blocked by default. Docker usually runs as root outside the sandbox, so access to it defeats the other limits |
| Let the agent open ports on this machine, for a development server | Yes |
| Allow the graphics card | Yes |
| Limit memory and number of processes, for the agent or one command | Yes |
| Limit a command's running time, or how often a login is used | No. Version 0.84.0 refuses the first and has no setting for the second |
| Allow or block a command by its arguments | No. It compares text and is easy to get around |
| Hide other programs and their messages from the agent | Always on, no setting |
| Ask a person to approve | Yes, for requests made with a login and for sites not on the list |
| Undo file changes | No. Copies of the folder cover it, see [files](files.md) |
| Record the terminal, run scripts before and after, download shared profiles, read system keychains | No. Runtime covers these itself or does not need them |
| Raw macOS sandbox rules | No. They can switch protections off |

### Web search is not a sandbox rule

- Claude and Codex can search on the provider's servers. The worker's sandbox never sees that traffic, so it cannot block it.
- Each harness needs a mapping to its own setting. Codex has `web_search` and Mistral Vibe can disable its search tool. Claude Code and OpenCode need checking.
- With web search off and the internet on, an agent can still open a search site itself. Runtime shows both limits together for this reason.

**Open:** ACP messages are not altered, so an app such as Zed has no control for these limits. A chat there gets its group's values until a platform or `runtime_app` changes them.

## Keeper

The keeper starts one process, holds its input and output, journals them, and lets the server reconnect. It knows nothing about ACP, groups or models.

- **Sandbox:** a wrapper around the agent's command. The keeper runs it without knowing what it is.
- **Relay that hides provider keys:** its own process, also run by a keeper, so a server restart does not cut off a model reply.

## Any harness with any provider

Checked in documentation on 27 December 2026, not tested. "Any harness with any token" mostly holds for API keys and does not hold for subscriptions.

| Harness | Custom provider | Limit |
|---|---|---|
| Claude Code | Yes, through `ANTHROPIC_BASE_URL` | Needs an Anthropic-format endpoint. Anthropic [does not support non-Claude models](https://code.claude.com/docs/en/llm-gateway) through it |
| Codex | Yes, through `model_providers` | Needs an endpoint in OpenAI's Responses format. Chat Completions was [removed](https://dev.to/altrouter/codex-cli-dropped-chat-completions-check-your-gateway-for-v1responses-before-you-edit-configtoml-1m2d), according to third-party guides |
| OpenCode | [Yes](https://opencode.ai/docs/providers/) | Accepts OpenAI-compatible endpoints. The simplest default for API models |
| Vibe | [Yes](https://docs.mistral.ai/vibe/code/cli/configuration) | Accepts several formats. Not confirmed for its ACP mode |

| Subscription | Where it can be used |
|---|---|
| Claude | Claude Code itself. Anthropic [does not allow](https://code.claude.com/docs/en/legal-and-compliance) third-party products to offer Claude login, route requests through plan credentials for their users, or store those credentials |
| ChatGPT | Codex, and [open-source and local tools](https://developers.openai.com/siwc/token-sharing-open-source) such as OpenCode, through OpenAI's own sign-in |

**What follows**
- The router chooses a harness, provider and account together. It cannot treat them as independent choices.
- Agreed: Runtime does not translate between API formats. Each harness lists the formats it accepts, and the router offers only providers that match. OpenCode covers the rest.
- Agreed: each subscription is signed in through the harness's own login, on every machine that uses it. See "Signing in".
- If Runtime is offered to other people, Anthropic's terms need a proper reading first.

**Existing proxies** (read about on 27 December 2026, not run)

[t3-agent-proxy](https://github.com/digitalxero/t3-agent-proxy) (TypeScript, MIT, v0.2.0, a prototype that released T3 Code cannot load) and [CLIProxyAPI](https://github.com/router-for-me/CLIProxyAPI) (MIT) put several accounts behind one endpoint. They cover what `runtime_proxy` does, not moving chats or agreeing between machines.

- **Worth copying:** keeping a chat on one account for a while, so provider caches still help.
- **Not worth copying by default:** holding subscription logins in the proxy. T3 Code [leaves out automatic account switching](https://github.com/pingdotgg/t3code/blob/main/docs/user/faq.md) "to avoid risking provider TOS bans", and Anthropic restricts handling its logins as described above.
- **Codex accounts:** T3 Code [shares one config folder between accounts](https://github.com/pingdotgg/t3code/blob/main/docs/user/providers-codex.md) and gives each its own login folder, so a thread continues on another account. `runtime_harness` can do the same.
- Either proxy can be used as an ordinary provider behind `runtime_proxy`, so neither needs to be built in.

**Plain chats** use the same path as agents, with a system prompt and their group's policy, if it has one. ACP version 2 has a `systemPrompt` setting that an agent may refuse, so each harness needs testing.

## Gaps found in review

An independent review on 28 December 2026 read these documents and every app screen. These are the gaps it found that nothing above answers.

The gaps about who owns a chat, when a message is saved and how a move runs are answered in [chats](chats.md).

**Who is allowed to do what**
- **A control plane node must check which worker and chat a request comes from,** not accept what the worker claims.
- **Addresses typed into the app** make a control plane node send requests to them, so private addresses need care.

**Loss and recovery**
- **Losing access:** when a group stops allowing a machine, the chats already copied there need removing.
- **Mixed versions:** a machine that does not understand a rule in a policy must refuse the chat, not ignore the rule.

## Still to settle

- **Messages sent during a turn:** ACP version 2 [covers this](https://agentclientprotocol.com/rfds/v2/overview). They are inserted or held in order, with an optional key for safe retries. An agent may forget that key, so our own prompt IDs are still needed.
- **Firewall rules and MCP settings:** probably in the ledger with the access rules.
- **One person or several:** whether two people can share a mesh.
- **Mixed versions during an update:** a machine should keep and forward log entries it does not understand, but not take over that chat.
- **Temporary machines,** such as Kubernetes nodes, join as workers.
- **Terminals, desktops and running commands** belong to a machine and end when a chat moves.
