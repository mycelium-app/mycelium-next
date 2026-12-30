# swarm_server

- **Owns:** when a round starts, which machine starts it, what it is told, how it ended, the tools of agents, clearing old records away, and turning agents of Mycelium into agents of Swarm.
- **Refuses:** approving anything, choosing an account or model, and keeping a chat's messages. Runtime does these.
- **May use:** `swarm_protocol`, `runtime_protocol`, `runtime_client`, and `memory_protocol` for the ID of a memory.
- `rounds` decides and `server` carries out. `rounds` takes a `Book` and gives changes, so test a rule there and not through a server.
- A server runs on every machine and can end at any moment. Every change expects the version it was decided on, and every start is safe to repeat.
