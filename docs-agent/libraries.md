# Libraries

What already exists for each crate. Versions and licences are from crates.io on 28 December 2026. "Read" means the interface was checked in the published source. Nothing has been run. Only `openraft` is agreed; the rest is proposed.

## Summary

| Crate | Use | What we still write |
|---|---|---|
| `runtime_ledger` | `openraft` 0.10.2 (agreed), `rusqlite` 0.44.0 | Storage, connections, cleanup, encryption of entries |
| `runtime_log` | `rusqlite` 0.44.0 | Copying a chat's log from its one owner |
| `runtime_index` | `rusqlite` 0.44.0, whose bundled SQLite 3.55.0 has FTS5 | What of a log is text, and safe queries |
| `runtime_access` | Nothing | All of it: a small table of groups against things |
| `runtime_router` | Nothing | All of it |
| `runtime_harness` | `agent-client-protocol` 5.10.0 | Settings and sign-in for each harness |
| `runtime_mesh` | `iroh` 1.7.0, `iroh-relay` 1.7.0, `iroh-mdns-address-lookup` 0.6.1. `x25519-dalek`, `hkdf` and `sha2` for the pictures | The swappable layer in front |
| `runtime_protocol` | `serde`, `schemars` 1.2.3 | The types |
| `runtime_keeper` | None. `process-wrap` misses children that leave the process group | Holding the process, journal and reconnecting |
| `runtime_sandbox` | `nono` 0.84.0 | Turning our rules into its rules |
| `runtime_proxy` | `hyper`. `nono-proxy` was tested and hides replies that were cut off | Sending requests to a control plane node |
| `runtime_mcp` | `rmcp` 3.17.0 | Rules for each group, auditing, storing logins in the ledger |
| `runtime_backup` | The `restic` program 0.20.0 | Choosing what to save, the schedule, restoring |
| `runtime_app` | `gpui-kit` 1.1.0, which pins `gpui` 0.3.0 and `gpui-component` 1.1.0 | The screens |
| `runtime_worker_ssh`, `runtime_worker_vnc` | The machine's own SSH and VNC servers | Passing the connection through the mesh |

The Rust libraries are MIT, Apache 2.0 or both. `restic` is BSD 2-Clause.

## Ledger and log: storage

**SQLite through `rusqlite`, for all three.** One storage engine for the ledger, the log and the index. It is mature, can be inspected with ordinary tools, can overwrite deleted data (`secure_delete`), which removed secrets need, and has text search (FTS5) for the index.

- `redb` 5.0.1 and `fjall` 3.1.13 are pure Rust alternatives. Neither offers anything we need that SQLite lacks.

**Copying chat logs: write our own.** The ledger already decides the single owner of each chat, so copying is "send me everything after entry 812".

- [`p2panda`](https://github.com/p2panda/p2panda) 0.8.3 is the closest library: signed append-only logs over iroh, with cleanup of old entries. It solves the harder case where writers do not trust each other and nobody assigns an owner. It would bring its own identities, storage and connections beside ours.
- `iroh-docs` 0.101.0 merges edits from several writers, which a chat log never has.

## Access and router

- **Access:** `cedar-policy` 4.16.0 and `casbin` 3.0.0 are policy languages. Our rules are "this group may use this thing", which is a lookup. Reconsider Cedar if rules gain conditions such as time or cost.
- **Router:** no library chooses harness, provider, account and machine together. Existing account switchers are separate proxies, mostly for one machine. [`teamclaude`](https://github.com/KarpelesLab/teamclaude) has a rule worth taking: switch when a quota is used up, not on a short rate limit.
- **Reading limits:** no Rust library was found. ACP has an unstable [`quota/status`](https://agentclientprotocol.com/rfds/quotas-and-limits) method, and both versions of the Rust library include it. Prefer it. [CodexBar](https://github.com/steipete/CodexBar) (MIT) shows how to read limits from agents that do not support it yet.

## Harness

`agent-client-protocol` is the official Rust library. Read.

- **Version 2 is a preview.** It has been [available in preview](https://agentclientprotocol.com/updates) since 20 November 2026, and is behind the library's `unstable_protocol_v2` setting. The library says it may change in any minor release, so pin the exact version.
- It includes unstable `providers/set`, which gives an agent a provider address and headers. That could replace settings written for each harness, once harnesses support it.
- `agent-client-protocol-conductor` chains extensions between one client and one agent. It does not run several agents or move chats.
- [Claw Orchestrator](https://github.com/Enderfga/claw-orchestrator) is the closest whole product. It hands work to another agent after a usage limit. Its page does not describe moving chats between machines, and no licence was seen.

## Sandbox and relay

**[`nono`](https://github.com/nolabs-ai/nono)** is a sandbox for agents, for Linux and macOS, that needs no root. Read.

- `nono` limits files and processes. Rules for single commands are only in the `nono` program (`nono-cli`), so `runtime_sandbox` starts that program instead of linking the library. See "Policies" in [coherence](coherence.md).
- `nono-proxy` allows or blocks each host, adds credentials to requests, streams replies and records an audit.
- `nono-proxy` does most of what `runtime_proxy` is for. The key must stay on the control plane, so there are two ways to use it: run it on the control plane node, or on the worker with that node as its upstream. Test both.
- It has not reached 1.0, and its interface may change. No independent security audit was found. We use it behind our own interface so it can be replaced.

Alternatives: Codex's sandbox is also Rust, but OpenAI does not publish it as a library. Anthropic's `sandbox-runtime` is TypeScript. `landlock` 0.4.8 and `seccompiler` 0.5.0 are the building blocks if we must write our own, but Landlock cannot limit access by host name.

## Keeper

No library was found that keeps a program running with plain input and output, records it and lets a client reconnect. `shpool`, `abduco`, `dtach` and `zmx` are built around terminals. The keeper stays our own and small. `process-wrap` starts and stops a whole group of processes.

## MCP

`rmcp` is the official Rust library. Read. It covers the sign-in design:

- finding the login server, client metadata documents, and dynamic registration
- refreshing tokens, and asking for more permissions
- a replaceable credential store, so logins can live in the ledger

[`agentgateway`](https://agentgateway.dev/docs/standalone/latest/) 1.8.1 (Apache 2.0) already has rules for each tool and auditing. It is a separate program, not a library on crates.io, with its own configuration beside the ledger. A [third-party guide](https://github.com/rvennam/agentgateway-auth-patterns) lists per-user logins to MCP servers as a paid feature. Use it as a reference for rules.

## Protocol

JSON through `serde`, with `schemars` producing a schema for clients in other languages. ACP messages are already JSON, and machines on different versions can ignore fields they do not know. Policies and access rules are the exception: a machine that does not know a field in one refuses it. `postcard` 1.2.0 is smaller, but does not carry field names, so adding a field breaks older machines.

## Secrets at rest

- `chacha20poly1305` 0.11.0 encrypts each value, with one key shared by the control plane nodes. The arbiter never receives it.
- `age` 0.13.0 passes that key to a new control plane node, encrypted for that node.
- `keyring` 4.2.0 stores a node's own key where the system has a keychain. Servers often do not, so they use a file only Runtime can read.

## Backup

**Use the official `restic` program**, at a version Runtime pins and installs, and read its JSON output. It covers S3-compatible storage, SFTP, its own REST server, B2, Azure, Google Cloud, Swift, a local folder, and anything rclone supports.

- `rustic_core` 0.15.0 and `rustic_backend` 0.9.0 (27 December 2026, MIT or Apache 2.0) write the same repository format in Rust, with no extra program. Their README says they are in an early development stage and the interface may change.
- A backup has to be trusted more than it has to be small, so the official program comes first. The format is the same, so changing later keeps existing repositories.

## A pretend agent for tests

**Write `acp_mock`, and try `acp-cassette` beside it.** The two answer different questions.

- [`acp-cassette`](https://crates.io/crates/acp-cassette) 0.1.0 (19 December 2026, MIT) records a real ACP session and plays it back as an agent. That tests against what harnesses really send. It is new, with few users. It is built on an official library version that has a version 2 preview, but recording version 2 is untested. Recordings remove logins as they are written, and still need checking for private details before they are committed.
- It cannot invent what was never recorded, such as a crash halfway through a turn. `acp_mock` is small and scripted for that.
- `openquiver-acp` has a pretend agent, but inside its own client.

## SSH and VNC

Pass the connection through the mesh to the SSH or VNC server already on the worker. Both modules become the same small forwarder. `russh` 0.67.1 and `rustvncserver` 2.2.1 are for writing our own servers, needed only if workers must work without one.

## App

[`agentpool-rs`](https://github.com/phil65/agentpool-rs) 0.2.0 (MIT) is a desktop chat client for ACP version 2 built with GPUI. It is a reference for `chats_app`, mainly for drawing messages and tool calls. It connects straight to agents, so it is not a base to build on.

`gpui-component` 1.1.0 requires exactly `gpui` 0.3.0, so the two are compatible. They have to be updated together.

## Decide later

- **Updates:** `axoupdater` 0.10.3 or `self_update` 1.4.0, once we know how Runtime is packaged.
- **Network failure tests:** `turmoil` 0.7.2 simulates machines and lost connections. `ledger` and `log` open no connections, so their own tests may not need it.

## Test before relying on them

1. `openraft` with an arbiter: restart, remove and cut off each node.
2. `nono` around each harness, on Linux and macOS, with a rule for `git`, `ssh` and `gh`.
3. `nono-proxy` with a streamed reply through a control plane node.
4. `agent-client-protocol` version 2 with each harness.
5. `restic`: back up two nodes to one repository, lose both, and restore.
