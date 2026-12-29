# memory_server

- **Owns:** every memory of the person and their agents: the records in Runtime's store, finding, checking and forgetting them for agents, and what each window sees.
- **Refuses:** deciding whether a group may call a tool, and asking a person. It answers `AskFirst`, and Runtime does the rest.
- **May use:** `memory_protocol`, `runtime_protocol`, `runtime_client::app`.

## Decisions

- An agent that may not read a memory gets the answer it would get if the memory did not exist. `tests/leaks.rs` compares every tool with a store that lacks the memory. A new tool belongs in its list.
- What anybody does is a plain function from what is known to an `Update`. It is saved, then taken in, and only then answered. When another machine was faster, it is worked out again.
- Each memory is a record in the scope of its group, and those for every group are in the network's. A move is a deletion and a new record in one write.
- A record that this version cannot read is left alone. If that is the one with who may read what, no agent gets an answer.
- All memories are held in memory, with an SQLite search index that is built again at each start. Nothing is written to the disk of the machine.
- Each place has a search index of its own, so neither the order nor the time of a search says anything about groups that the caller may not read.
- Agents read elsewhere what this machine may not use, so an answer names the groups that it had to leave out.
- An agent's change is one write, or it is refused, so it never stops halfway. A person's large change can stop, and doing it again finishes it.
- New memories stop a little before Runtime's limit, so that a full store can still be changed. A machine counts only the groups it may use, so one that lacks a large group can still fill the store.
- An agent that replaces a text names the version it read. If somebody rewrote it since, nothing is changed.
- Words that agents choose for a question, such as a label, are short and on one line, because they become part of a button.
- What an agent wants every group to know stays in its own group until the person answers in the app. A chat in No Group has no such place, so the person is asked at once.
- Forgetting is undone for 30 days, also for memories that were joined into another. The tools that forget are of the kind `delete` all the same, so they start denied.
- A memory counts as used once a day in each chat, so a long chat does not save on every search. An answer to a search does not wait for that.
- A window is sent the difference between what it has and what it may see, in parts, each after it applied the one before.
