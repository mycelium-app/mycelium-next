# ui_chat

- **Owns:** what every app that shows chats shares: the chats of an app and their
  transcripts, unsent messages, and the view of the open chat with its approvals and
  message box.
- **Refuses:** lists, windows and anything one app has alone. An app adds its own parts
  through `view::Host`.
- **May use:** `runtime_client`, `runtime_protocol`, `ui_appearance`.
- `gpui-kit` pins the matching `gpui` and `gpui-component`. Update them only through it.
