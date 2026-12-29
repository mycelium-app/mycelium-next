# runtime_arbiter

Owns: the program that gives a network its third vote on a small server, how it
joins, and its folder.

Refuses: reading the ledger. It never gets the key. How it votes, when it leads
and what it tidies is `Voter` in `runtime_ledger`.

Depends on: `runtime_ledger`, `runtime_mesh` and `runtime_protocol`.

- Before it is added to the voters it connects to the machine it joined, and to
  the voters that machine names. After that it learns the voters from the
  ledger's membership.
- Nobody tells it that it was removed. It loses touch, and says so.
- Joining is saved only once the other machine has let the arbiter in, so a
  join that fails can be repeated.
- It cannot read settings, so it keeps the relays from its join code.
- It exits when its storage fails, and the service manager starts it again.
