# swarm_app

- **Owns:** the window of Swarm: its agents with their duties and rounds, the map, the
  history, talks, usage and groups.
- **Refuses:** what an action does, which is `swarm_protocol`, and how a conversation
  looks, which is `ui_chat`.
- **May use:** `memory_protocol`, `runtime_client`, `runtime_protocol`, `swarm_protocol`, `ui_appearance`,
  `ui_chat`.
- Everything an action changes shows at once. `Swarm` takes it back if the server
  refuses it, and offers to try again.
- What agents know comes from the server of Memories, on a channel that is open only
  while it shows. Swarm reads it, and changes it nowhere.
- All times are UTC, and say so.
