# runtime_access

Owns: whether a group, chat or machine may do something, and which policy a
chat gets. It decides from the settings it is given.

Refuses: storage (`runtime_ledger`), connections (`runtime_mesh`), choosing
between allowed options (`runtime_router`), and applying a policy
(`runtime_sandbox`, `runtime_harness`, `runtime_mcp`).

Depends on: `runtime_protocol`.

## Interface

- `Rules::read` takes settings as the ledger stored them. One that this version
  cannot read refuses everything that needs it, and nothing else.
- `Rules::identify` checks what a machine claims about a chat. It is the only
  way to a `ChatAccess`, which answers what the chat itself may do, so the
  check cannot be forgotten. The machine must be the one the mesh proved.
- Everything else on `Rules` answers for a group or a machine.
- `Rules::may_save` compares the settings before and after a change. A problem
  that was already there does not block an unrelated change.

## Settled

- A tool without a rule of its own gets the group's rule for its server, also when
  the server adds it later. Without either, an app's tool gets the rule its kind starts
  with and any other is denied, so a new server starts as denied.
- The chat's log remembers "allow for this chat", and `ChatAccess::tool` applies
  it. It turns ask into allow, never deny, so a rule changed to deny applies at
  once.
- A choice a chat made that its policy no longer offers is dropped, and the
  policy's own value applies.
- A policy chosen for one chat goes before its group's. A machine that cannot change
  settings may choose or remove one only for a chat that runs nowhere else, and such
  a choice does not leave with the chat. A policy that a machine with that right chose
  is protected: no other machine may replace or remove it, also not for a chat of its
  own. `Rules::may_place` compares the place before and after, and answers whether the
  policy is protected from then on. The ledger keeps that answer.
- A chat with a machine of its own goes there whatever its group says about moving,
  and waits when that machine is lost. If another machine is lost before the chat got
  there, the group's rule for lost machines decides whether it can still go.
- Without a policy a chat may still turn web search off. `Rules::policy` answers no
  sandbox then, so whoever starts the agent reads that choice from the chat itself.
- A machine may host a group's chats, hold copies of them and open them under
  one rule: the group allows it. A viewer may open any chat and host none.
- A chat can always read its own transcript, also in a group whose chats it may not
  read. `ChatAccess::may_read_group` answers for a group as a whole.
- No Group without routes uses the login a harness already has on the machine, as
  a machine without a network does. Any other group without routes refuses its
  chats, so removing its last route never opens it to every login. Once No Group
  has routes, a chat that names none needs a default route.
- A provider request is checked against the group's routes by account and model,
  not against the route the chat is on: a group's rules are the same for all its
  chats. Checking the model keeps a private group off the other models that the
  same key offers. A harness that uses a second model for small jobs has to be
  set to one in the route.
