# runtime_ledger

Owns: the facts control plane nodes agree on (machines, groups, chats and their
owners, deletions, settings, secrets), voting, the right to run chats, and the
cleanup of deletions and replaced values. Also the stores of apps, which it
keeps and never reads.

Refuses: opening a connection (it hands the server an `Outgoing` to deliver),
deciding whether something is allowed (`runtime_access`), and what a chat
contains (`runtime_log`).

Depends on: `runtime_protocol`.

- `voter` agrees on rows it cannot read. The arbiter is a `Voter` alone. A
  `Ledger` is a `Voter` with the key.
- Every change is worked out from the facts at one log position, and accepted
  only if that is still the last one. So a repeated, late or crossed message
  changes nothing, and a change function must give no edits when its result is
  already there.
- A node only opens the rows a change wrote. Records of apps stay out of
  `Facts`, so that a full store costs a chat nothing. Row values that this
  version cannot read are left alone.
- A record's version is the place in the ledger its write will have, and the
  write only counts there. Each write also leaves an ID, by which a node
  recognises its own after a lost answer.
- Only the leading node renews and takes over, under one lock. A takeover keeps
  the lock until its result is known, even if the caller gave up waiting.
- The arbiter never stands for election by its timer. It tries once each time
  it refuses a vote to a node that is behind it, then hands over.
- A voter that hears no leader asks the machines it knows who the members are,
  because the leader may be one it has never heard of. Only the newest list
  counts.
- Tests run on tokio's paused clock. `openraft` picks its own random election
  timeouts, so a failing seed in `tests/trouble.rs` may need several runs.
- One task writes the file, in the order it was asked. A log entry counts as
  saved, and a vote is given, only once the disk has it. Reading uses another
  connection, and finds entries that are still being written in memory.
- A write that fails is the last one: every later one gets the first error, and
  the voter stops. While a leader waits more than three seconds for its disk, it
  hands over, if most votes are there without it.
- Tests in `src/slow_disk.rs` hold up those writes on the paused clock.
