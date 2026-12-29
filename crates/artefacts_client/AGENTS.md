# artefacts_client

- **Owns:** talking to a Mycelium Artefacts service as the person: the address, signing in through the browser, reading artefacts, pages and comments, and hearing that something changed.
- **Refuses:** knowing how any of it looks, and keeping the token.
- **May use:** `runtime_protocol` for secrets, and `runtime_client::browser` to hear from the browser.
