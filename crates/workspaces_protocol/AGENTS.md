# workspaces_protocol

- **Owns:** the records Workspaces keeps in Runtime's store, and the messages between
  its window and its server, and the numbers that a desktop has for keys.
- **Refuses:** behaviour, and any type that only one of the two uses.
- **May use:** `runtime_protocol`.
- A new field gets a default, because machines are not updated at the same moment.
- The value of a secret is in `record::Environment` only, and never in a message to a
  window. `Key::Artefacts` says only that a machine had a sign-in to Artefacts of
  its own. A window gets it only as `true`, never the token of an older version.
