# runtime_protocol

Owns: types that more than one crate uses: IDs, log and ledger entries, and
the messages between programs. Owned by the lead.

Also owns, behind the `client` feature: the connection to the server's local
socket, which every client shares. Behind `signed_call`: the signature on each
call of a tool, for the side that signs and the side that checks.

Refuses: other behaviour, storage, and any type only one crate uses.

Depends on: no other runtime crate.

- `RawJson` keeps ACP messages byte for byte. It breaks inside internally
  tagged, adjacently tagged, untagged and flattened types, so messages here are
  externally tagged.
- An entry of an unknown kind, or with unknown fields, is stored and forwarded
  unchanged. Never write back an entry that went through `Entry::read`.
- `settings` holds what a person sets, and `usage` what a provider reports. A
  setting rejects unknown fields and a missing policy, so an older machine
  refuses it instead of loosening it. A field added later is skipped while it
  has its default.
- Ledger types arrive with `runtime_ledger`.
- Log entries and commands ignore fields they do not know.
- `git` holds the Git servers of the network with their rules, as the setting `git_tools`. A
  group that a tool does not list is denied everything. The repository of a chat is a log
  entry of its own, so that an older machine does not start the chat without it.
- `bao` holds the OpenBao tools in the same way, as the setting `bao_tools`. They are not in
  `git_tools`, because an older machine could not read that any more. An action there is
  only in a list that was asked for it with `with_bao`.
- `node_looks` holds the icon and colour of each node, as the setting `node_looks`. They are
  not in `Machine`, because an older machine could not read that any more.
- `variables` is the one list of names that an app may not give an agent. A new
  agent or a new variable that Runtime sets goes there.
- `providers` is the one table of what is fixed about a provider of models: its hosts,
  how it takes a key and what a person is offered. A new provider goes there.
- `agents` is the same for agent programs: ID, name, subscription and what is lost
  without usage data. A new agent goes there.
