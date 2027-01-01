# Crates

Rust, prefixed `runtime_`. Agreed: the prefix, a minimal keeper, SSH and VNC as optional modules, and quorum as part of the ledger. The rest is proposed. A crate is created when its first code is written.

## Programs

| Crate | Job | Depends on |
|---|---|---|
| `runtime_server` | Runs on every machine. Its role, control plane or worker, decides which parts are active. Passes messages between the libraries | All libraries, `proxy` for its messages, `sandbox` and `runtime_worker_vnc`, and `arbiter` in tests |
| `runtime_arbiter` | Votes and stores the encrypted ledger, on a small server of its own | `ledger`, `mesh`, `protocol`, `update` |
| `runtime_keeper` | Starts one process, holds its input and output, journals them, allows reconnecting | None of ours |
| `runtime_sandbox` | Applies group policies to agent commands and isolates each chat desktop | None of ours |
| `runtime_proxy` | Runs beside the agent. Passes provider requests to a control plane node, which adds the key | `protocol` |
| `runtime_connect` | The local command that Zed and other apps start | `protocol` |
| `runtime_app` | Optional. Small desktop app for configuration, built with GPUI | `protocol`, `ui_appearance`, `runtime_client` |
| `runtime_mcp` | Optional. MCP access and auditing | `protocol` |
| `runtime_worker_ssh` | Optional. SSH | `protocol` |
| `runtime_worker_vnc` | Optional. Shares a chat desktop and controls who can send input | `protocol` |

## Tests and apps

| Crate | Job | Depends on |
|---|---|---|
| `acp_mock` | A pretend agent that speaks ACP version 2 and follows a script. For integration tests only | None of ours |
| `chats_app` | A simple chat app in GPUI, built once the basics of Runtime work. It proves that Runtime can be used from outside | `runtime_protocol`, `ui_appearance`, `runtime_client`, `ui_chat` |
| `phone_android` | What both apps for Android share: one login, the service that stays connected, and the build of both apps | `gpui_android`, `runtime_client`, `protocol`, `runtime_viewer`, `ui_appearance`, `ui_chat` |
| `chats_android` | Chats as an app for Android | `chats_app`, `phone_android`, `gpui_android`, `protocol` |
| `workspaces_android` | Workspaces as an app for Android | `workspaces_app`, `phone_android`, `gpui_android` |
| `gpui_android` | What GPUI needs from Android to draw a window and take touches | None of ours |
| `runtime_viewer` | A phone's place in a network without a Runtime of its own | `runtime_client`, `runtime_mesh`, `protocol` |
| `ui_appearance` | The appearance settings that apps share: options, the saved choice, theme and form | None of ours |
| `runtime_client` | How an app reaches the server on its own machine: connects, starts it when needed, and sends commands | `protocol` |

- `acp_mock` can stream slowly, stop halfway, crash, ignore a cancel, ask for permission, report a usage limit, and resume a session. It needs no login and costs nothing.
- `chats_app` has no private route into Runtime. Anything it cannot do through the ordinary commands is a gap in Runtime.
- **Later, and not designed.** Runtime depends on none of these:
  - `chats_app` needs only Runtime, with a route that was made in `runtime_app`.

## Apps on Runtime

What they can use is in [apps](apps.md).

| Crate | Job | Depends on |
|---|---|---|
| `ui_chat` | The view of a chat, shared by `chats_app` and `workspaces_app` | `protocol`, `runtime_client`, `ui_appearance` |
| `artefacts_client` | Read and write artefacts through Runtime | `protocol`, `runtime_client` |
| `ui_artefacts` | Show artefacts in Workspaces | `artefacts_client`, `ui_appearance`, `ui_chat` |
| `workspaces_protocol` | Records and messages of Workspaces | `protocol`, `artefacts_client` |
| `workspaces_server` | Folders, Git, terminals, assistants and schedules, on each machine | `workspaces_protocol`, `protocol`, `runtime_client`, `artefacts_client` |
| `workspaces_app` | Working in folders with agents, and assistants | `workspaces_protocol`, `protocol`, `runtime_client`, `ui_appearance`, `ui_chat`, `artefacts_client`, `ui_artefacts` |
| `swarm_protocol` | Records and messages of Swarm | `protocol`, `memory_protocol` |
| `swarm_server` | Duties, rounds and talks of agents | `swarm_protocol`, `protocol`, `runtime_client`, `memory_protocol` |
| `swarm_app` | Agents, their duties and who talks to whom | `swarm_protocol`, `protocol`, `runtime_client`, `ui_appearance`, `ui_chat`, `memory_protocol` |
| `memory_protocol` | Records and messages of Memories | `protocol` |
| `memory_server` | One store of memories for the agents of every app | `memory_protocol`, `protocol`, `runtime_client` |
| `memory_app` | Memories by subject | `memory_protocol`, `protocol`, `runtime_client`, `ui_appearance` |

## Libraries

| Crate | Job | Depends on |
|---|---|---|
| `runtime_ledger` | Facts and secrets the control plane nodes agree on, voting, chat ownership, catching up and cleanup | `protocol` |
| `runtime_log` | Each chat's log and session files, and syncing copies | `protocol` |
| `runtime_index` | Finds text in the chats a machine holds, for people and for agents | `protocol` |
| `runtime_access` | Answers "may this group do this?" from the rules in the ledger | `protocol` |
| `runtime_router` | Picks harness, provider, account and machine together, and decides when to hand over | `protocol` |
| `runtime_harness` | Speaks ACP to each agent, signs in to it, and maps global settings onto it. Contains everything specific to one agent | `keeper` (client half), `protocol` |
| `runtime_import` | Optional. Reads chats of Mycelium into Runtime's log entries | `harness`, `protocol`, and `log` in tests |
| `runtime_mesh` | Our connection layer, with iroh behind it | `protocol` |
| `runtime_notify` | Shows notifications on the desktop of this machine, and says what a person clicked | None of ours |
| `runtime_backup` | Optional. Backs up a control plane node to a restic repository, and restores from one. See [backup](backup.md) | `protocol` |
| `runtime_update` | Replaces a Runtime that was installed without Nix by a newer version, and goes back if that one does not answer. See [updates](updates.md) | `protocol` |
| `runtime_protocol` | Shared types: IDs, log and ledger entries, messages between programs | None of ours |

Existing libraries for each crate: [libraries.md](libraries.md).

## Rules

- Libraries do not depend on one another, except `harness` on the keeper's client and `import` on `harness`. The server connects them.
- `ledger`, `log` and `index` never open a connection. They say what to send, and the server sends it, so lost and delayed messages can be tested without a network.
- `router` only receives options that `access` has already allowed.
- `keeper` has its own small protocol, so changing `protocol` never means replacing a running keeper.
- `iroh` is used only in `mesh`.

## `runtime_app`

- **Covers:** nodes and their roles, logins, groups and access rules, policies, providers and secrets, routing presets, harness settings, backup, and which modules each worker runs.
- **Does not cover:** chatting. That belongs to platforms built on Runtime.
- **No private route.** It uses the same commands as every other client, through the server on the same machine. Anything the app can set, another client can set.
- **It never holds configuration itself.** It shows what the ledger holds and sends changes to it. A saved secret can be replaced but not shown.
- **Machines without a screen** are managed from the app on another machine. Joining the mesh for the first time needs a command, because the app cannot reach that machine yet.
- `runtime_app` and `chats_app` share one client for talking to the server, `runtime_client`.

**Drawing the network map** (proposed)
- Mycelium's Swarm graph is written in Kotlin with Compose, so a GPUI app cannot use its code directly.
- Its layout step is about 300 lines of plain calculation on boxes and links, with no drawing in it. That part can be ported to Rust, with its tests. The drawing is rewritten in GPUI.
- It starts as a module inside `runtime_app` that knows only boxes and links, not nodes or relays. The policy page draws its command rules with it too.
- **`ui_appearance` and `ui_chat` are the only `ui_*` crates.** Another one is split out when two Rust interfaces need it.

**GPUI**, checked on 28 December 2026:
- The official crate is at 0.3.0 (9 December 2026), Apache 2.0. The release before it was 14 months older, and the library is moving to [its own repository](https://github.com/zed-industries/gpui), so expect breaking changes.
- `gpui-component` 1.1.0 (Apache 2.0) provides ready-made controls. It requires exactly GPUI 0.3.0.
- Screen reader support exists but [has known gaps](https://github.com/zed-industries/gpui/issues/679). Each control needs its role and name set by us.
