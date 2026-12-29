# Chats: owner, saving and moving

What a chat is made of, which machine may run it, when a message counts as saved, and what happens when that machine disappears. Proposed, except where marked agreed. Times are starting points.

## What Mycelium does today

| Question | Mycelium | Keep? |
|---|---|---|
| When is output saved? | The keeper writes each message to disk. The node keeps it until the control plane has saved it | Yes |
| Can a prompt run twice? | Each message has an ID from the device, and a repeat gives the same answer. | Yes |
| What if a prompt is lost on the way? | It is sent again until the node confirms it. The list of unconfirmed prompts is only in memory | Yes, but on disk |
| Can another machine take over? | Yes, from a ready copy of the transcript and working files. Doing it automatically is off by default | Yes |
| Does the old machine stop? | **Only when it reconnects**. Until then its agent keeps running beside the new one | No |
| What happens to its later work? | Uncommitted files go on their own branch. Another node's messages for the chat are refused | Yes, and keep the messages too |

Two more lessons:
- **Two agents once edited one folder** because an agent outlived its keeper. One lock for each chat fixed it.
- **A chat resumed from an old copy** because the node picked a session file by name, not by age. Every copy needs to say how far it goes.

The gap is therefore small: Mycelium copies and moves well, but nothing makes a cut-off machine stop.

## Who may run a chat

One machine owns a chat at a time. The ledger records the owner and a **term**, a number that goes up with each change of owner.

- **A machine renews its right to run once for all its chats,** every 10 seconds, with the control plane node that leads the vote. A renewal lasts 30 seconds and is not written to the ledger.
- **After 20 seconds without a renewal** the machine pauses its agents and their commands. After 30 it stops them.
- **The control plane waits the full 30 seconds** from the last renewal it answered before giving the chat to another machine. A newly elected leader also waits 30 seconds first, because it does not know what the last one promised.
- The machine counts from when it asked, and the control plane from when it answered, so the machine always stops first. Clocks need not agree, only run at about the same speed. Time asleep counts.
- **The keeper does the pausing.** It pauses its process unless it is told to carry on in time, so a crashed `runtime_server` cannot leave an agent running. It still does not know why.
- **Copies, provider requests and MCP calls carry the term.** The control plane refuses an old one. This covers a machine that wakes from sleep and runs for a moment before it notices.
- **"Keep working offline"** (agreed) turns the pause off for one chat. Nothing else can take it over. To give up on a machine that never returns, a person continues the chat elsewhere as a new branch, with a warning that the old one may still be running.

**Using a chat from another machine** (proposed)
- A machine passes prompts, stops, answers and settings of a chat on to its owner, over the mesh. The owner decides and answers.
- The owner checks for itself that the asking machine may open the chat, and never takes a command from a removed one.
- If the owner cannot be reached, the command is refused at once and names the machine. The machine in between keeps no queue, or a prompt could run twice.

## Whether a group's chats move

Agreed: a group can turn this off. The switch is "Move chats when a machine goes offline", and it is on by default. With it off, a chat keeps working while its machine is cut off (agreed). The other details are proposed.

| | On | Off |
|---|---|---|
| The machine loses contact | It pauses, then another allowed machine takes over | It keeps working, because nothing else can take the chat |
| Copies of the folder | Made as the agent works | Not made |
| Copies of the messages | Made | Made, so the chat can still be read |
| Out of usage | Another account or model, on any allowed machine | Another account or model, on the same machine |
| A person moves the chat | Works | Works while its machine is online |

- "Keep working offline" on one chat is the same as off, for that chat alone. There is one mechanism, not two.
- **With it off, a lost machine takes with it** any folder changes that were not pushed.
- A group with one allowed machine has no switch, because its chats have nowhere to go.
- A chat that keeps working still needs a control plane node for models with an API key and for MCP tools. Those wait until it is back in contact. Claude Code and Codex subscriptions carry on.

## When something counts as saved

| What | Saved when | If the machine is lost before that |
|---|---|---|
| A prompt | A control plane node has it on disk. It waits up to a second for a second copy, then runs | The device still has it and asks before sending it again |
| Agent output | A control plane node has it on disk. The worker keeps it until then | It is missing from the chat, and returns as a branch if the machine does |

- Viewers see streamed text before it is saved.
- Waiting for a second copy of everything would slow every chat to the slowest machine, so only prompts wait.
- Every copy states the last entry it holds and its term.

## Moving

**On purpose:** the owner stops the agent, sends its last entries and gives up the chat. The new machine starts at once and nothing is lost. Its last entry says where the chat goes and why (proposed).

**After a machine disappears** (agreed: another allowed machine takes over by itself):
1. The control plane waits until the old owner must have stopped.
2. It records a new owner and term.
3. The new machine starts from the newest copy, and resumes the agent's session file if it matches. Otherwise it starts a new session with a summary.
4. If the last command has no result, the agent is told that it may have run, and to check before running it again.
5. If the old machine returns, its extra messages and file changes are kept as a branch.

`runtime_router` chooses the target. One module in `runtime_server` runs these steps from start to finish and decides nothing itself, and every kind of move uses it.

**The summary** is written by the current model if it still has usage, otherwise by the model that takes over.

## What this cannot prevent

- **An action outside Runtime can happen twice,** such as a push that finished just before the machine was cut off. Step 4 makes this less likely.
- **A model reply already being written** keeps using tokens after a pause.
- **A chat whose group allows one machine** waits for that machine.

## Tests

A simulated network drops, delays and splits links between machines while a test agent writes. Each run checks that:
- no two machines run a chat in the same moment, except after a person continues an offline one
- a saved prompt runs once, however often it is sent
- a saved entry ends up in the chat or in a branch

How files and uncommitted changes follow a chat is in [files](files.md).
