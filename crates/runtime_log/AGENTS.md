# runtime_log

Owns: each chat's append-only log on this machine's disk, its session files,
and what a chat's entries say about it: status, queue, tags, session, open
requests, limits, place, inputs, allowed tools, a pause and an interrupted turn.
Works out what to send so that copies on other machines catch up.

Refuses: opening a connection (`runtime_server`), deciding who owns a chat or
which chats are deleted (`runtime_ledger`), who may read one
(`runtime_access`), and reading ACP for anything but the status and what goes on across the
start of a part.

Depends on: `runtime_protocol`.

## How it works

- **A chat is a tree of terms.** Each owner's entries form one run that starts
  after an entry of an earlier term. The main line leads to the newest term.
  What an old owner wrote past the takeover stays where it is and is a branch.
  Entries are never moved, changed or removed, except when the chat is deleted.
- **Copying needs no state about the other side.** A machine says what it
  holds, `missing` answers with the next batch, and `receive` saves what fits
  and says again what it holds. Lost, late, repeated and reordered messages
  need no special case, and copies agree once each has every entry. Session
  files work the same way, in pieces named by their content.
- **The main line decides which session copy counts,** not its name or when it
  arrived. A copy that includes entries of a branch is kept but not returned.
- **`receive` creates chats.** The caller asks the ledger first and lets nothing
  delete the chat before `receive` returns, or a deleted chat comes back.
- **The ledger decides which term is current.** `receive` refuses a sender that
  is behind it or ahead of it.
- **A new owner starts with `take_over`,** which fails if entries arrived after
  it read the chat. An old owner saves what its agent still wrote with
  `append_late`, which puts it on its branch, and does so before it takes the
  chat over again: there is one bookmark, and it does not name a term.
- **A session copy counts as soon as its pieces and its entries are here,** in
  either order. Until then it gives way to a newer copy, never to an older one.
- **A `Mark` (position and term) identifies an entry on every machine.** A
  position alone does not.
- **`ChatState::apply` is the only place that says what entries mean.** The
  copy in `chats.state` is written in the same transaction as the entries and
  can always be worked out again. `support::TestLog::state` compares the two
  in every test that uses it.
- **A turn that the agent started by itself** has no prompt until one joins it, and
  `Turn::started` names it. If its agent goes away it is over, not interrupted.
- **Queued prompts do not make a chat Working.** After a stop they stay queued
  while nothing runs.
- **A question is what a person must answer:** any request from Runtime, and
  any from the agent except `session/request_permission`, which Runtime answers
  itself. An answer names only the request's ID. `runtime_server` gives
  Runtime's requests IDs that no agent uses. Without an agent only
  Runtime's requests count, because a command of an app can ask then too. An
  agent that starts or goes closes every request, so `runtime_server` logs the
  ones that still wait again.
- **A pause ends** when an agent starts or accepts a prompt, or when a turn ends
  or a prompt is withdrawn and no queued or interrupted prompt waits any more.
  A pause written while nothing waits counts, because its writer knows why.
- **A move leaves the agent behind.** `chat_moved` ends the turn like an exit
  does, clears a failure and keeps the session to resume.
- **An entry that cannot be read is kept and skipped.** `first_unreadable`
  says so, and a machine must not take over such a chat.
- **A bookmark is not part of the log.** `append` saves it with the entries so
  that `runtime_server` can continue reading a keeper's journal after a crash.
  Opaque, one for each chat, and never copied to another machine.
- **A client reads a chat from its newest part,** `newest_part`, and then `earlier_part`.
  Each comes with the older entries that still count for a reader that has everything after
  them: choices, waiting prompts, and every entry of a message, tool call or question that
  goes on. `part.rs` finds the choices by kind, without data, and reads the messages of one
  agent process only. `tests/parts.rs` compares each boundary with reading everything. When
  `Transcript` in `ui_chat` starts to remember something else, add it in both.
- **One `Log` for each database at a time,** held by a lock file. Followers
  only hear of what is written through their own `Log`.
- **The title comes from here too,** because the chat list needs it without
  reading each history. Together with status, requests, tool calls and
  which message a text belongs to, that is all this crate reads from ACP.
- **Every write is one transaction with a sync to the disk.** Callers that
  stream should append in batches.

## Changing it

- `tests/published` holds logs as older versions wrote them. They must open and
  give the same state, so never edit them. One rule has changed since: an
  agent's permission request no longer counts as open.
- A migration that has shipped is never edited, only followed by another one
  in `src/migrations` and `MIGRATIONS`.
- Raise `STATE_VERSION` when the same entries would give another `ChatState`:
  a changed rule in `apply` or `acp.rs`, a changed field, a new kind of
  entry, or a new field in `LimitChoices` or `PlaceChoice`, which refuse fields
  they do not know. Stored states are then worked out again on the next start.
  `tests/kept_states.rs` fails until you do, and says what to add. It does not
  notice a new limit that is left out when it is unset.
- A `chat_created` entry that an older version cannot read keeps that version
  from copying the chat at all.
- A field added to `Entry` itself, beside `data`, needs a column here first.
  Until then it would be lost, unlike new fields inside `data`.
