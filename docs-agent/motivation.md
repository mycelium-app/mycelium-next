# Motivation and solutions

The README says what Mycelium Runtime is. This file records why it exists, what it is for, and how each need is met. Runtime is a standalone module: chat interfaces, workspaces and swarms are built on top of it. Items marked **Open** are undecided. Configuration values are left out on purpose.

Example machines: **atlas** and **orion** are always-available computers, **willow** is a remote VM, and there is one Android phone.

## 1. Work never stops

**Problem:** work halts when an account runs out of usage or a machine goes offline. Moving a chat to another provider can resend its whole history at full price.

**Needs**
- Pick a suitable machine, account and model automatically, fall through to others, and balance load.
- Move a chat to any allowed worker and resume at once.
- Hand over before a usage limit is reached.
- Move between models without resending the full history.

**Solution**
- Each chat is an append-only log, independent of the agent and machine running it.
- Same agent, another machine: the agent's session file is copied beside the log and resumed.
- Different agent or provider: a summary written from the log starts a new session.
- A quorum of control plane nodes, with an arbiter to break ties, decides which machine owns a chat. Only the owner adds to the log.
- Another allowed machine takes over by itself when the owner disappears. See [chats](chats.md).
- Files and uncommitted changes are copied as the agent works. See [files](files.md).
- A chat pauses when its machine loses contact with the voters. A group can turn this off, and so can "Keep working offline" on one chat. The chat then keeps working where it is, and nothing else can take it over until the machine is back.

## 2. Reading is always fast

**Problem:** every chat is read from one database, so one slow machine holds up every device.

**Needs**
- Stream only the latest part of a chat to a device.
- Stream directly from the worker where possible.
- Keep active chats in sync between control plane nodes, and drop them when inactive.
- Archive old chats to a separate searchable service, and bring them back when opened.
- Deleting a chat removes it from every machine, including ones that were offline.

**Solution**
- Each control plane node reads from its own copy of the log, and catches up when it starts.
- A viewer can follow any machine that has a copy, and switch to another if that one goes away.
- A small shared ledger records deleted chats, so a returning machine cannot bring one back.

## 3. Peer-to-peer

**Problem:** all traffic passes through one control plane, which every machine depends on and has to trust. In Runtime, several nodes share that job and any of them can do it.

**Needs**

| Role | Example | Holds |
|---|---|---|
| Control plane node | atlas, orion | The ledger, all secrets, and full copies of the chats it is allowed to hold. Votes. Can also run agents |
| Arbiter | small server | The ledger, encrypted so that it cannot read it. Votes, but runs no agents and holds no chats |
| Worker node | willow | Only the chats it is running. Does not vote or hold synced secrets. Reaches providers and MCP through a control plane node |
| Viewer | Android phone | Only what it is showing |

- ACP, SSH and VNC share one mesh.
- The peer-to-peer library can be swapped.
- Self-hosted relays, with public relays as a fallback.

**Solution**
- A small connection layer of our own, with iroh as the first library behind it.
- Machines are identified by key, not address.
- Public relays are used only when none of our own answer. Relays cannot read the traffic.
- **Open:** running API-only agents on Android.

## 4. Groups and access

**Problem:** routes and machines cannot be limited by group, and every model is offered everywhere.

**Needs**
- A group sets which MCP tools, routing presets and machines its chats can use. Example: a private group limited to end-to-end encrypted providers and one trusted machine.
- A group sets who can read its transcripts.
- People choose from the presets their group allows, not from every model.

**Solution**
- Every chat belongs to one group, or to **No Group**, from creation. It cannot be moved to another.
- A rule is always allow, ask or deny. Asking uses ACP's own permission message, so any ACP app can show it. Where a group has a policy, the sandbox enforces it.
- Transcripts are closed to other groups by default. Each group can open its own to chosen groups, or to No Group.
- No Group therefore reads no group's transcripts unless that group allows it.
- Chats in a group can read that group's own transcripts by default. No Group's chats cannot read each other's unless allowed.
- Each group has an icon and a colour.
- Transcripts are copied only to machines the group allows.
- A worker acts only on instructions from a control plane node whose key it knows.
- Access rules come before availability: a chat waits if nothing its group allows is available.
- Runtime owns groups and access rules. Memories need the same rules, and belong to a later module (`mycelium_memories`).

## 5. Control over every harness

**Problem:** each agent has its own settings, compaction and tools, and nothing controls them together.

**Needs**
- Set harness behaviour once and apply it to every agent and profile.
- Trigger compaction ourselves, so it works the same for every agent.
- Provide our own file and command tools where possible.
- Give plain chats limited, sandboxed abilities.

**Solution**
- ACP version 2 is the only agent protocol. API models run through an ACP agent, with OpenCode as the default and a translator while it speaks version 1.
- Global settings are mapped to each agent's own settings.
- Compaction and handover are one mechanism: summarise the log, then start a new session.
- Agents and plain chats run in a sandbox only when their group has a policy. The default is no policy.
- **Open:** which agents allow their own compaction and file tools to be turned off.

## 6. Modules

**Problem:** SSH, VNC and MCP access cannot be turned off for a machine, so each machine exposes more than it needs.

**Needs**
- Built-in SSH, VNC and MCP access, switched on per worker.
- Better auditing of MCP calls.

**Solution**
- Each module is a separate process, off by default.
- MCP calls are recorded by group and worker.

## 7. Use from other apps

**Problem:** chats can only be used from Mycelium's own apps.

**Needs**
- Open and continue chats from Zed or another harness.

**Solution**
- A local command speaks ACP to the app and connects over the mesh to the chat's owner.
- **Open:** whether Zed shows turns started elsewhere.

## Known limits

- Each machine signs in to each account separately, because agents' refresh tokens are single use.
- A running command cannot move. After a crash, the next machine checks what was finished.
- Changing agent relies on a summary, so some detail is lost.
- An action outside our own tools, such as a push, can happen twice after a takeover.
