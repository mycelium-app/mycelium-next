# runtime_client

- **Owns:** the connection of an app to the Runtime on this computer: starting it, connecting again, noticing another version, and hearing from the browser after a sign-in. The desktop of a chat, on a connection of its own. In `app`, what an app's server uses: its connection, its store, MCP for its tools, which runs only calls that Runtime signed, and a Runtime in memory for tests.
- **Refuses:** knowing what the commands and messages mean, except those of `runtime_protocol::app`, and anything about how an app looks.
- **May use:** `runtime_protocol`.
