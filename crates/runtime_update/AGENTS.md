# runtime_update

Owns: replacing a Runtime that was installed without Nix by a newer version on
one machine, and going back if that one does not answer. Also fetching the
agents and helpers that a version needs.

Refuses: deciding when a machine updates, and which machine is next. The leader
of the ledger does that, in `runtime_server`.

Depends on: `runtime_protocol`.

## Promises

- Until the helper changes `current`, a failed update changes nothing: a version
  is only moved to `versions` once it is complete and has answered `--version`.
- `update.lock` is held from `prepare` until the helper ends. The helper gets
  the lock as its standard input, so it lasts as long as the helper, also when
  the service that started it is gone.
- The helper is the old version's program, because the new one may not work.
- Going back does not depend on saving the failure: the disk may be full.
- Only the holder of the lock writes `update.json`. It keeps the last attempt.
  A lost download puts back what it said before.
- A program answers by writing its version to `started/<program>`. The helper
  deletes that file before the restart, so an old answer never counts.
- `tools/<name>.contents.json` holds the checksum of every file of a tool. A tool
  that differs from it is downloaded again, not shared with the next version.
- An old version stays while a process uses its folder: agents go on through
  updates.

`docs-agent/updates.md` has the folders, the addresses and the form of
`tools.json`.
