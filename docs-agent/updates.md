# Installing without Nix, and updates

Agreed: one download that needs no Nix, `install.sh`, updates by itself, and a button for each machine. The rest is proposed.

## What gets installed

| Path | What |
|---|---|
| `~/.local/share/mycelium-runtime/versions/<version>/` | One version: `bin`, `lib`, `share`, `tools` |
| `~/.local/share/mycelium-runtime/current` | Link to the version in use |
| `~/.local/share/mycelium-runtime/update.json` | The version of the last update, and why it failed if it did |
| `~/.local/share/mycelium-runtime/update.lock` | Locked with `flock` while an update or the installer runs |
| `~/.local/share/mycelium-runtime/started/<program>` | The version that last said it works |
| `~/.local/bin/<program>` | Links through `current` |
| `~/.config/systemd/user/mycelium-runtime.service` | Starts `current/bin/runtime_server`, with `KillMode=process` and `Restart=always` |
| `~/.config/systemd/user/mycelium-arbiter.service` | The same for the arbiter, on a machine with that role |

- **The archive** is `mycelium-runtime-<version>-portable-x86_64-linux.tar.xz`, beside `<archive>.sha256`. The release also has a file `latest` that holds the newest version, such as `0.9.0`.
- **Its programs** are the ones that Nix built, with the system's loader and `$ORIGIN/../lib` as the place of their libraries. They need glibc 2.35 or newer, such as in Ubuntu 22.04. It has no windows.
- **`share/mycelium-runtime/portable`** marks it. A program without this file beside its folder was installed through Nix and never replaces itself.
- **Agents and helpers** are in `share/mycelium-runtime/tools.json`, each with its version, address and SHA-256. They are downloaded from their makers and checked before the version is used. Claude Code may not be passed on. Each entry has `name`, `version` and `downloads`, and each download `address`, `sha256`, `form` (`tar`, `zip`, `bzip2` or `file`), `to` and `strip`. They are unpacked into `tools/<name>`. `tools/bin`, with the start scripts for `PATH`, comes in the archive and is never changed. The files of a tool that an earlier version has too are hard links, not downloaded again, if they still have the checksums in `tools/<name>.contents.json`. An arbiter gets no tools.
- **`MYCELIUM_RUNTIME_RELEASES`** replaces `https://github.com/mycelium-app/mycelium-next/releases` for the installer and the programs. Tests use it.

## install.sh

- `curl -fsSL https://raw.githubusercontent.com/mycelium-app/mycelium-next/main/install.sh | sh`, then `sh -s -- join` to join a network too, and `sh -s -- arbiter join` for an arbiter.
- Everything typed is read from `/dev/tty`.
- At the end it names joining as the next step, if the machine is in no network. The commands that it prints work in the same shell: with `~/.local/bin/` in front, if that folder is not in `PATH` yet, as for a new user on Ubuntu.
- It needs no root. Lingering, and the AppArmor profile that bubblewrap needs on Ubuntu 24.04, do: it says why, prints the exact command and goes on. Sandboxed chats say what is missing until then.
- Running it again repairs the installation or brings the newest version, and never joins twice.
- A relay has no install command: Runtime has no relay program.

## One update on one machine

1. Download the archive and compare it with its checksum. A difference is refused, and nothing changes.
2. Unpack it beside the others, fetch its tools, and run `bin/<program> --version`. It has to answer with the new version.
3. Start a helper from the old version that outlives the restart, change `current`, and restart the service. Agents and their turns go on, as they do in an update by hand.
4. The helper waits up to 60 seconds for the new version to answer. If it does not, the helper puts the old link back, restarts the service, and writes the version and the reason into `update.json`.

A machine does not install a version by itself that failed there. A person can try it again. The version before the current one is kept. An older one is deleted once no process runs a program from its folder.

A download that cannot be fetched does not count against the version. The machine says `NotDownloaded` and tries again after an hour. It keeps this in memory only, and a person can try again at once. A wrong checksum, a wrong version and a version that does not answer do count, and so does a full disk.

- **A version answers** by calling `started()` once it serves: the server when its socket listens, the arbiter when it votes with a leader.
- **The arbiter does not try a download again by itself.** After the hour it is `Idle`, and the leader orders the update when its turn comes: only the leader knows whether the vote would be lost.
- **The server and the arbiter do not share one home folder:** they would share `current`.
- **Known limit:** if the machine loses power within those 60 seconds, nobody goes back.

## One after another

- **Every machine** reads `latest` at start and every 6 hours, also when it was installed through Nix, to say that a version is out.
- **The leader of the ledger decides who is next**, so there is one queue: control plane nodes, then the arbiter, then workers and viewers. The leader is the last control plane node. A machine that cannot be next, such as one that has to keep its vote or was installed through Nix, holds back nobody.
- **The next one starts** when the one before is online again with the new version, or has failed. A machine that does not come back holds the queue for 10 minutes. A failure of a version stops automatic updates to it on all machines that do not have it yet.
- **Never while the vote would be lost:** a voter only updates if the others that are online have a majority without it. Where no order can give that, in a network with one or two voters, it updates while all voters are online.
- **The setting `updates`** lists the machines that update by hand. The button is an order for one machine, and goes before the automatic ones. The machine itself remembers the order while it waits, so a new leader does not lose it. A machine in no network updates by itself.
- **Without a leader that asks:** a control plane node, worker or viewer that no leader has asked for a report for 24 hours updates itself, if it knows a newer version that did not fail there. The leader may be offline, or on a version before 0.9.0. The hours count from the start of the program. A machine that is updated by hand, or cannot read the setting, stays. A control plane node only goes if its ledger says that the others keep the vote, or if the vote is lost already. Each one waits 10 minutes longer than the one before it in the settings, and while another one updates. An arbiter always waits for a leader.
- **The arbiter cannot read settings.** The leader tells it with the question `updates_for_arbiter`.

Shared types: `runtime_protocol::updates`, `MachineSummary::updates` and `Command::UpdateMachine`.

## Who builds what

| Part | Crate or folder | Job |
|---|---|---|
| Replacing one version | `runtime_update`, a library that uses only `runtime_protocol` | "One update on one machine", for the server and the arbiter |
| Order | `runtime_server`, `runtime_arbiter` | "One after another" |
| Download | `nix`, `scripts/release`, `install.sh` | The archive, the installer, and the trial in Ubuntu |
| Pages | `runtime_app` | Boards 1.4 and 1.9 to 1.12 |

`runtime_update` offers `Installation`, with `installed`, `newest`, `state`, `prepare`, `switch`, `started` and `fetch_tools`, and the function `finish`. `is_newer` is in `runtime_protocol::version`. The program calls `started` once it serves: that is how a new version answers. `prepare` has an error of its own for a download that could not be fetched, and saves nothing for it.
