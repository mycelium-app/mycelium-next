# memory_app

- **Owns:** the window of Memories: reading, searching, editing and forgetting them, the questions about them, who may read what, and which apps are connected.
- **Refuses:** keeping anything, also the token of an import, and any rule about memories. `memory_protocol` has the rules and `memory_server` the memories.
- **May use:** `memory_protocol`, `runtime_client`, `runtime_protocol`, `ui_appearance`.

## Decisions

- What the person does shows at once: requests that wait for the server are played over what it saved, by `memory_protocol::person`. A refused one goes away again, with an error that offers to try again.
- One request is sent at a time, and the next with its answer, so a long import never fills the channel.
- After a lost channel the window keeps what it showed, takes everything in anew, and repeats what was not answered.
- The titles of chats are Runtime's. A chat that is gone has no link.
- Memories are text that agents wrote. Only code between backticks looks different. Nothing in them is a link or a control.
- An import from Mycelium runs in the window. The token stays in the thread that reads, never in a log, a message or the server. A memory remembers the ID it had there, so importing again adds only what is new or has a newer text.
- While an app is connected it brings its memories over itself, so the window offers no import.
- Every model may read what is kept here. So a memory that Mycelium shows only to private or zero data retention models is counted while reading, and its text is dropped there.
- A memory has one place. Those that several groups may read in Mycelium get a row of their own in the import, and the person picks one place.
- A memory of a group that this computer may not use is not known here, so importing it into another place makes a second one, with an ID of its own.
- Points in time are in UTC, because agents on several machines wrote them.
- Below 640 px the list is in front of the page. Below 940 px the open memory is, too.
- The pictures of subjects follow from their names, so every window shows the same one.
