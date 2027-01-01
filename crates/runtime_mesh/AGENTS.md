# runtime_mesh

Owns: connections between machines by key, named streams with a priority, the
way a new machine is recognised, and the choice of relays. `iroh` is used only
here.

Refuses: knowing what a stream carries, deciding who may join or do something,
and storing the list of machines. The caller hands over the whole list with
`Mesh::set_network`, and again after every change.

Depends on: `runtime_protocol`.

- `mesh.rs` holds every rule about who is connected. `iroh.rs` and `memory.rs`
  only make connections, so tests on `MemoryNetwork` check the same rules.
- Any machine on the list may dial. If both dial at once, the lower key picks
  the connection and the higher key follows.
- A loss is reported within about five seconds. A closed connection is
  reported at once.
- A stream belongs to one connection. After a reconnect the caller opens it
  again and decides what to repeat.
- A machine that is turned away hears that it was removed, and by which state of
  the ledger, if the caller named it with `Mesh::set_removed`. Any other hears
  nothing.
- On the local network, a machine with an open invitation also announces itself
  under a name of its own. All machines under one name share a fixed number of
  announcements, so in a crowd a single one may not be heard for over 10 s.
- A machine waits at the first of our own relays that lets it sign in and
  answers iroh's probes at `/ping`, and looks for others at all of them. iroh would pick the nearest, so it is only
  told of that one. Public relays are used only while none of our own answers.
- Changing the relays closes no connection. The new list may travel over a
  relay that is no longer on it, and a machine that has not seen the list yet
  can only be found at the old ones.
- A relay sends to the newest sign-in of a key. So checking a relay takes its
  packets from a connection through it for that moment, and they are repeated.
- A phone whose app is closed has no connections, because iroh sends something
  on each at least every five seconds. It waits at a relay with `wait_for_call`.
  The other machines list it in `Network::called` and reach it with `Mesh::call`.
- The pictures and how they are calculated come from Matrix's specification.
  Never change the list, its order or the text that is hashed: older machines
  would show different pictures.
