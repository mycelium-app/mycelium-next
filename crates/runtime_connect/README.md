# runtime_connect

Use the chats of Mycelium Runtime from Zed, or any other app that speaks the
Agent Client Protocol.

In Zed, add this to `settings.json`, then pick **Mycelium Runtime** when you
start a thread:

```json
{
  "agent_servers": {
    "Mycelium Runtime": {
      "type": "custom",
      "command": "runtime_connect",
      "args": []
    }
  }
}
```

Runtime has to be running on the same computer. A chat carries on when the app
is closed, and can be opened again there or in another app.
