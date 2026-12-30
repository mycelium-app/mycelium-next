# runtime_client

- **Owns:** the connection of an app to the Runtime on this computer: starting it, connecting again, noticing another version, and hearing from the browser after a sign-in. The desktop of a chat, on a connection of its own. In `channel`, a window's channel to the server of its app, opened again whenever it is lost. In `app`, what an app's server uses: its connection, its store, an agent's last answer, opening files in a chat's folder without following links, reading what it imports from Mycelium, MCP for its tools, which runs only calls that Runtime signed, and a Runtime in memory for tests.
- **Refuses:** knowing what the commands and messages mean, except those of `runtime_protocol::app` and the messages of an agent to the person, and anything about how an app looks.
- **May use:** `runtime_protocol`.
