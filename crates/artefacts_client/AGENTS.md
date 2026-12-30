# artefacts_client

- **Owns:** using a Mycelium Artefacts service as the person through a person channel of Mycelium Runtime: its requests, reading artefacts, pages and comments, hearing that something changed, and the addresses that the browser opens.
- **Refuses:** knowing how any of it looks, signing in, and holding a token.
- **May use:** `runtime_protocol`, and `runtime_client::Connection` to send on the channel.
