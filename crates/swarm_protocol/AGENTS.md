# swarm_protocol

- **Owns:** what Swarm keeps in its store, the messages between its window and its server, and what each action of a person or an agent does to the records.
- **Refuses:** reading or writing the store, talking to Runtime, and the rules for when a round starts and ends. Those are in `swarm_server`.
- **May use:** `runtime_protocol`, and `memory_protocol` for the ID of a memory.
- The window shows an action at once by running the same `act` as the server. Keep it free of anything but its arguments.
- A shipped field is never renamed, and a new one gets a default: machines are not updated at the same moment.
