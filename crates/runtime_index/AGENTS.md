# runtime_index

Owns: a file on this machine in which the text of its chats can be searched:
titles, and the messages of people and agents.

Refuses: opening a connection and reading a log (`runtime_server` hands it
entries), and deciding who may search which group (`runtime_access`).

Depends on: `runtime_protocol`.

## What is left out

- Thoughts, tool calls and their output, questions and their answers, files and
  images, notes of apps, and Runtime's own notices and summaries.
- Secrets that Runtime handles are in none of the texts above. A secret that
  somebody writes in a message is indexed like the rest of that message.
- `user_message` updates, because they can hold instructions that Runtime
  added. The words of a person come from `prompt_queued`.

## How it works

- **The file holds nothing of its own.** One that is damaged, or of another
  `VERSION`, is deleted. Damage that shows only during a call returns
  `Error::Damaged`, the next call begins an empty file, and the caller adds
  every chat again.
- **`add` takes a page as `runtime_log` answers it:** the entry it was asked to
  read after, and the one it did read after. If they differ, another owner
  replaced entries that were added, so the chat is removed and read again from
  its start. Only the log can tell: terms in the entries do not show it.
- **A late or repeated page changes nothing,** because it was not asked for
  after the entry that was added last.
- **The extracts of a search are read in one query.** For the start of a word,
  FTS5 gathers every word that begins with it, so a query for each find took
  seconds.
- **The group comes from the caller,** never from the log, which a worker can
  write.
- **One message is one text,** however many pieces it came in, and is found at
  the entry in which it began. Adding many entries in one call writes it once.
  Agents use IDs again after a restart, so a new agent begins new messages.
- **A search is a person's words.** Each becomes a quoted FTS5 string with a
  `*`, so no character has a meaning, and a word finds longer ones that begin
  with it. All words must be in the same message.
- **Newest first, not best first,** because a person looks for a chat they
  remember. At most three of each chat, its title before the rest, or one long
  chat would hide the others.
- **Deleted text is gone when the call returns:** `secure_delete` for the
  tables, FTS5's `secure-delete` for the words, and a journal that is cut to
  nothing.
- **One `Index` for each file,** by SQLite's exclusive lock.

## Changing it

- Raise `VERSION` when the same entries would be indexed or stored differently.
  There are no migrations.

## Known limits

- Languages without spaces between words, such as Chinese and Japanese: only
  the start of each run of characters is found.
- An extract shows the first match and what is near it, not each word of the
  search.
