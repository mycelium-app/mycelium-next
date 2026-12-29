# Backup

Agreed: Runtime can back up to a restic repository. A person sets the repository, the encryption key, how often, and how many snapshots to keep. The crate is `runtime_backup`. The page shows the snapshots first, with the settings in a dialog. Everything below is proposed.

## What is saved

- The ledger: settings, provider keys and MCP logins, with the shared key that opens them.
- The chat logs and folder copies that the control plane node holds.
- Not saved: harness logins, which stay on each machine, and files Runtime never copies. See [files](files.md).
- A chat that no control plane node may hold is not in the backup. The Backup page names the groups this affects.

Anyone with both the repository and the encryption key can read every provider key.

## How it runs

- Each control plane node backs up what it holds, into the same repository under its own name. The nodes do not hold the same chats, because groups limit where chats may be.
- SQLite databases are copied to a consistent file first. A live database file is never read directly.
- Snapshots kept is a number for each machine. One node at a time removes old ones.
- The storage login and encryption key are secrets in the ledger. They are passed to `restic` without appearing in its command line.
- SFTP uses the SSH login already on each control plane node, as commands do.
- A failed backup never stops a chat. It is shown on the Backup page and tried again.

## The encryption key

- Runtime can generate it or accept one. It can be copied until it is saved. After that it can be replaced but not shown.
- The copy in the ledger is lost with the control plane nodes, so the person must keep one elsewhere. The app says so beside the field.

## Restoring

1. On a new machine, choose "Restore from a backup" and enter the repository, its login and the encryption key.
2. Choose a time. Runtime takes the newest snapshot from each machine up to then.
3. The machine becomes the first control plane node of a new network. The others join again with the picture check, and the old network's keys are refused.

- Restoring while the old network still runs would give two networks running the same chats. The app warns about this.
- Harnesses need signing in to again on the new machine.
- The repository is ordinary restic, so its files can also be read without Runtime.

## Limits

- A deleted chat stays in older snapshots until they are removed. Restoring one brings the chat back.
- Work since the last snapshot is lost if every machine holding it is lost.

## Tests

- Two nodes with different chats are lost, and one new machine restores both sets.
- A backup taken while chats are being written restores without errors.
- The storage is unreachable, then returns.
- The wrong encryption key is refused with a clear message, and nothing is created.
- Only the chosen number of snapshots remains for each machine.
