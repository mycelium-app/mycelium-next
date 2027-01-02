# Files: how a folder follows a chat

What moves with a chat besides its messages. Proposed, except where marked agreed. It applies to groups whose chats may move. [Chats](chats.md) covers who runs a chat and when it moves.

## What Mycelium does today

| Mycelium | Runtime |
|---|---|
| Checks the folder every 2 seconds and sends a copy when it changed | Keep |
| Copies changed and new files without touching the folder or what is staged | Keep |
| Sends uncommitted work as one patch, and unpushed commits as a bundle. Above 64 MB, copying pauses | Replace with Git's own transfer, which sends only what is missing |
| The other machine clones the project from its forge, so it needs a forge login | The folder comes from a control plane node's copy, so no forge login is needed to continue |
| Applies the work to the person's own checkout, and refuses if that has changes | Always use a folder that belongs to the chat |
| Works only for a Git repository on a branch, with at least one commit | Work for any folder |
| Names the ignored files it leaves behind | Keep, and tell the agent |
| Changes left on a returning machine go on their own branch, with a button to bring them in | Keep the branch. The button belongs to the platform |

## One mechanism

**Every copy is a Git commit on a hidden reference,** `refs/runtime/<chat>`. The person's branches, staging and history do not change.

- **In a repository:** the commit sits on top of the current one and holds changed, new and deleted files.
- **In any other folder:** Runtime keeps the Git data outside the folder, so nothing is added to it. Throwaway chats use this too.
- **When:** after each command or edit the agent finishes, and within 2 seconds of any other change.
- **Matched to the chat:** each copy names the last log entry it belongs to, so messages and files are restored to the same moment.
- **Where to:** the control plane nodes that hold the chat's log, over the mesh. The first copy sends the repository, and later ones only what changed.
- **Deleted with the chat.**

Tried on 28 December 2026 with one small repository: changed, new and deleted files came back on another checkout, and the original folder and its staging were untouched. Whether a change was staged is not kept.

## On the new machine

1. Runtime makes a folder for the chat from the newest copy. It never uses the person's own checkout there (agreed).
2. It is on the same branch name and commit, with the uncommitted work still uncommitted. A remote is set up as before, and pushing uses the machine's own login.
3. The agent is told the new folder, which ignored files are missing, and which commands stopped.

- **Moving back:** the original folder is used again if nothing in it has changed since. Otherwise the chat gets its own folder there too.
- **Running programs and open ports do not move.**

## Ignored files

Agreed: files that Git ignores, such as `.env`, `node_modules` and build output, are never copied, and there is no setting for it. Most can be made again, and `.env` often holds secrets that should not reach every worker. The agent is told which ones are missing.

In a folder without Git, a `.gitignore` file counts if there is one. Otherwise everything is copied, within the size limit.

## Large files

Agreed: large files, such as videos, are not copied. The details are proposed.

- **Each file has a size limit** of 50 MiB (proposed). A changed or new file above it is left out, everything else is copied, and the chat can still move.
- The agent is told which files were left out. If one is an edited version of a committed file, the new machine has the committed version, and the agent is told that too.
- They stay on the old machine and are never deleted by a move.
- **Large files already committed** come with the repository, because the commit needs them.

## Limits

- **Total size:** many small files can still add up, such as in a whole home folder. Above 1 GiB (proposed) no copy is sent, the last one that fitted is kept, and the chat waits for its machine.
- **Repositories inside the folder,** also submodules that are checked out, come along as copies of their own: with their uncommitted work, the branches with commits that no remote has, and what was stashed. So do those branches and stashes of the folder's own repository. Other branches, tags and what is staged as such do not. A machine with a version before 0.14.9 refuses a copy with a repository inside, rather than leave it out.
- **Not covered yet:** Git LFS files, repositories with only part of their history and folders on network drives. A chat in one of these does not move by itself until each is tested.

## Tools

The `git` program, not a Rust library. Agents need it on each machine anyway, and Mycelium's code for this already uses it. `nono`'s undo snapshots and `iroh-blobs` are not needed.

## Tests

- Changed, staged, deleted, renamed, executable and linked files come back the same.
- Repositories inside the folder, inside each other and as submodules arrive with their uncommitted and unpushed work.
- A repository in the middle of a merge or rebase. Moving by itself waits until it is finished.
- A machine lost while sending a copy leaves the last complete one.
- Two chats in one folder do not mix their copies.
