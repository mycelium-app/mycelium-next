# memory_protocol

- **Owns:** what a memory is and has to be, what a group's agents may do with the memories of each place, what a person can do in the app, and the messages between `memory_app` and `memory_server`.
- **Refuses:** saving anything, and what agents can do. Both are the server's.
- **May use:** `runtime_protocol`, for its IDs and points in time.
- A chat is stored by its ID only. Its title is Runtime's, and the app asks for it there.
- Names that agents give (subjects, headings, reasons) are text from an agent. They are shown as text, and never as something Mycelium says itself.
- `person::update` is here so that the window shows a change at once, by the same rules by which the server then saves it.
- `connected` and `contract` are what an app outside Runtime, such as Mycelium, and the server say to each other.
- There is one rule for an import, for the window and for apps: a memory is known by the ID it had there or by its own, also when it is forgotten. A newer and different text replaces the one here, unless it is forgotten.
