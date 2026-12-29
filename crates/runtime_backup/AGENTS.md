# runtime_backup

Owns: running the `restic` program, what a repository's address and login mean to
it, when the next backup is due, and which snapshots a restore needs.

Refuses: reading the ledger, a log or any other live file (`runtime_server` gives
it a folder with consistent copies), keeping secrets (`runtime_ledger`), and
deciding who may change a backup (`runtime_access`).

Depends on: `runtime_protocol`.

- Secrets reach `restic` in its environment or on its standard input, never in its
  arguments. Of the server's own environment, whatever would change where `restic`
  goes or how it signs in is left out.
- `restic` tries an unreachable storage again for many minutes. A `Repository` that
  is only being opened gives up at the third try, so that a person gets an answer.
- A snapshot's tags say which machine and which network it is from. `restic`'s host
  is the machine's name, for people who read the repository without Runtime.
- A network gets a new `series` when its backup is set up and when it is restored.
  Snapshots of an earlier series are never mixed into a later one.
- `restic` locks the repository while old snapshots are removed, so only one machine
  does that at a time. The others wait.
- Backups start at the same times on every machine: whole intervals after midnight
  UTC.
- Tests need `restic` in the path, and only use repositories in temporary folders.
