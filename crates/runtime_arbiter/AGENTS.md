# runtime_arbiter

Owns: the program that gives a network its third vote on a small server, how it
joins, and its folder.

Refuses: reading the ledger. It never gets the key. How it votes, when it leads
and what it tidies is `Voter` in `runtime_ledger`.

Depends on: `runtime_ledger`, `runtime_mesh`, `runtime_protocol` and
`runtime_update`.

- Before it is added to the voters it connects to the machine it joined, and to
  the voters that machine names. After that it learns the voters from the
  ledger's membership.
- Nobody tells it that it was removed. It loses touch, and says so.
- Joining is saved only once the other machine has let the arbiter in, so a
  join that fails can be repeated.
- It cannot read settings. The ledger's leader, a voter, tells it the relays, and it
  saves them before it uses them. Until then it uses those of its join code and the
  public ones. Once told, public relays are used only if the network allows them, and
  then without those of the join code: it would wait at an old relay that still runs,
  while the other machines meet at the public ones. Without public relays, those of the
  join code follow the told ones, as a way back.
- `Relays` refuses a field that it does not know. An older arbiter would then keep the
  relays that it has, so whoever adds a field has to keep telling it without that field.
  Relays that it cannot read in its own file count as never told.
- It exits when its storage fails, and the service manager starts it again.
- It remembers the version that a person ordered until the leader says that its turn has come,
  but not after a restart. A later order replaces it, and no order goes back to an older version.
- It updates only when the leader says so, also to a version that failed before. A new
  version counts as working once it votes with a leader, so one that cannot reach the
  network is undone.
