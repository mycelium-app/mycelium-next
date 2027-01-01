# runtime_viewer

Owns: a phone's place in a network without a Runtime of its own. It reads the
QR code of a computer, joins, follows which machines and relays there are, carries an app's connection to a
control plane node, and takes the notices that other machines send.

Refuses: storing chats, deciding what a viewer may do, which is
`runtime_server`'s, and anything of Android.

Depends on: `runtime_client`, `runtime_mesh` and `runtime_protocol`.

- The app's connection is the one a desktop app has over the socket, on a
  stream named `viewer`. If its node goes away, the next one takes it.
- Another app on the phone uses the same connection. It runs a `Guest`, whose
  streams the `Phone` carries to a node byte for byte, so the two apps may have
  different versions. To go on alone it takes a `MemberCopy`, and starts its own
  `Phone` only once the other has ended: one key never has two connections.
- While nobody uses the app it rests: it has no connections and waits at a
  relay until a machine of the network calls. It then connects only to that one.
- It counts as removed only when a control plane node says so, by a state of the
  ledger that is newer than its own. Silence, an older node and one that is
  behind never count.
- The file with its place holds its key. Whoever has it is this machine.
- The questions `welcome`, `settings`, `viewer` and `notice` are those of
  `runtime_server`. A change there has to be made here too.
