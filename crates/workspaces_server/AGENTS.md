# workspaces_server

- **Owns:** what Workspaces does without a window: its records, Git, files and
  terminals of chats, assistants, schedules, goals, workflows, and the tools of
  agents, also those for the chat's desktop.
- **Refuses:** showing anything, and running an agent itself.
- **May use:** `workspaces_protocol`, `runtime_protocol` and `runtime_client`.
- Every program that works in a chat's folder is prepared by Runtime, also `git`.
  Files are opened one folder at a time without following links.
- An import from Mycelium takes only what `mycelium.rs` can turn into records, says what it
  left out, and never changes a record or a file that is here already.
- It can stop at any moment. Goals, schedules and workflows look at the records
  and the chats, do what is missing, and can do it twice.
- Goals and workflows run on the machine of the chat, and schedules wherever the
  claim succeeds.
- The value of a secret goes into `Key::Environment` only, never into a message, an
  error or a log. A sign-in to Artefacts that an older version kept in
  `Key::Artefacts` is replaced by `true` as soon as it arrives, and never kept, sent
  or logged.
