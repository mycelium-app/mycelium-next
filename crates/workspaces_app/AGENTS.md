# workspaces_app

- **Owns:** the window of Mycelium Workspaces: the lists of workspaces and
  assistants, and what stands beside a chat.
- **Refuses:** reading files, running programs and deciding what may be done. The
  server of Workspaces does all three, on the machine that has the folder.
- **May use:** `runtime_client`, `runtime_protocol`, `ui_appearance`, `ui_chat`,
  `ui_artefacts`, `workspaces_protocol`, and `artefacts_client` to ask Artefacts
  through a channel of Runtime, which holds the sign-in.
- A change shows at once in `records.rs`, and is taken back if the server refuses it.
- `gpui-kit` pins the matching `gpui` and `gpui-component`. Update them only through it.
