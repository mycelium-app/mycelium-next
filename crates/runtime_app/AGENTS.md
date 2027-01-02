# runtime_app

- **Owns:** the settings window: the network, accounts, groups, policies, routes, harnesses, MCP servers, and Git servers and OpenBao (Tools).
- **Refuses:** chatting, any private route into Runtime, and keeping any setting itself. It shows what the ledger holds and sends changes to it.
- **May use:** `runtime_client`, `runtime_protocol`, `ui_appearance`.
- `gpui-kit` pins the matching `gpui` and `gpui-component`. Update them only through it.
- Colours come from `ui_appearance::palette(cx)`, read on every render, so that a new choice shows at once. The sizes of the boards are in `theme.rs`, and grow with the person's text size.
