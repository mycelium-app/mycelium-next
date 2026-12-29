# chats_app

- **Owns:** the list of chats and the window around `ui_chat`, and nothing Runtime should know.
- **Refuses:** any private route into Runtime, and any fact Runtime should tell it. Anything the commands cannot do is a gap to send to the lead.
- **May use:** `runtime_client`, `runtime_protocol`, `ui_appearance`, `ui_chat`.
- `gpui-kit` pins the matching `gpui` and `gpui-component`. Update them only through it.
