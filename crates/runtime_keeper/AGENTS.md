# runtime_keeper

Owns: starting one process, holding its input and output, the journal,
pausing and stopping it, and reconnecting. Also the client library that
`runtime_harness` uses.

Refuses: anything that needs to know about ACP, JSON contents, groups, models,
keys or sandbox rules. Send those to `runtime_harness`, `runtime_access`,
`runtime_proxy` or `runtime_sandbox`.

Depends on: no other runtime crate.

Changing the keeper is expensive: running processes keep the old version until
they stop. Prefer changing the caller.

## Promises

- One folder holds one process at a time. Its lock is released only when
  everything the last process started is gone.
- An entry is in the journal before a client or the process sees it, and it
  survives a killed keeper. Numbers continue when another process starts in the
  same folder.
- Lines keep every byte. A line has at most 256 MiB.
- The keeper decides nothing: a caller gives it a moment to pause at and a
  moment to stop at, and moves them on.
- The process gets exactly the environment it was given, and
  `RUNTIME_KEEPER_FOLDER`, which finds what a killed keeper left behind.

## Two processes

`runtime_keeper start` is the guard. It starts `runtime_keeper hold`, which does
the work. When either is killed, the other ends everything the process started.
When both are killed at once, the process dies on Linux, and the next keeper of
the folder ends the rest before it does anything else.

## Versions

- Running keepers stay on the old version for hours, so a new client must work
  with every version that was released. A client refuses a newer keeper.
- The keeper speaks first and says its version. That message never changes.
- Adding an optional field, or a message only sent to a keeper known to
  understand it, needs a new version number but no second code path. Anything
  else needs both paths.
- The journal has its own format number. A new keeper reads every old format,
  because it may find a journal that an old keeper left.

## For whoever deploys it

- A service manager must not kill the keepers with the server. With systemd
  that is `KillMode=process`.
- Everything it needs arrives on standard input, so the command line is always
  the same. That leaves room for one `sudo` rule. The socket and the folder are
  open only to the user that runs the keeper for now.

## Settled

- Entries are not forced to disk one by one. On a machine busy with builds one
  forced write took 146 ms, which would hold every line back that long. If the
  machine goes down, the last lines can be missing.
- Each opening of the journal writes to a new file with a range of 2^32 numbers
  of its own, and only the name and start of that file are forced to disk. Older
  files are read as far as they go and never repaired. So a number a client saw
  is never given to another entry, and there is no recovery step to get wrong.
- Lines waiting for a process that does not read are not limited. Each takes
  about 40 bytes of memory. The lines themselves are in the journal, and a full
  disk stops the process and says so.
- A process that closed its input and is then sent a line gets 5 seconds to
  end. Otherwise the line would be lost without anyone knowing.
- `process-wrap` is not used. The standard library starts a process group, and
  a group misses children that leave it, which coding agents do. On Linux the
  keeper follows the whole tree instead.
- macOS compiles in principle and is untested. It has no way to find children
  that left the group, so those survive there.

## Known limits

- When both keeper processes are killed at once, a child of the process that
  also cleared its environment keeps running, and the next keeper cannot find
  it. Cgroups would close this, but they are not always available.
- On macOS a signal can reach a process group whose number was reused in the
  moment after the group ended.
