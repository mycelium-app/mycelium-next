# runtime_router

Owns: which account has usage left, which harness, account and machine a chat
runs on, and when it hands over.

Refuses: what a group allows (`runtime_access` filters the steps and machines
first), how a harness reports usage (`runtime_harness`), carrying out a move
(`runtime_server`), storage and the clock. The time is passed in.

Depends on: `runtime_protocol`.

## Interface

- `Usage` takes every reading and refusal, in any order, and is kept in memory.
- `Router::choose` places a chat that is about to start a turn.
- `Router::review` is asked after each step of a running turn, and after each
  reading or refusal.
- `Router::state_of` says how usable one choice of a route is, for a person to
  read. It gives the state on the machine where it is best.
- `Wait` says what stands in the way of each option, and when to ask again. A
  wait without a time ends when a machine, login or setting changes.

## Settled

- **A refusal wins over every reading** until its time passes or usage is seen
  to fall by 5 points. A reading that merely disagrees with a refusal is what
  made chats bounce. Usage that falls early is what made them wait for nothing.
- "Fall" is judged on the window that was fullest around the refusal, so a
  5-hour reset does not settle a weekly refusal. It is settled once, when the
  reading arrives.
- A refusal or full window with no usable reset time is tried again an hour
  after it was first seen, and then only if nothing else fits.
- A rate limit of up to five minutes is waited out on the same account.
- An account near its limit is used only when no other fits, up to 99.5%.
  A chat leaves one early only for an account with more left.
- A chat stays on its account for an hour after it was last active, even if an
  earlier step of the route has room again. After that the route's order counts.
- A chat limited to one machine is a request with only that machine. It waits while
  the machine is offline, and changes only its account there.
- In a shared step, the chat's own machine comes first, then the account with
  the most usage left for each chat on it, then the machine with fewest chats.
- The largest recent step is the largest rise between two readings that are
  kept, so it includes other chats on the account.
- A model can be missing for an account everywhere, or only for its login on one
  machine. A signed-out login or a refused API key says so first, whatever models the
  account had.
- To a person, a refused API key counts as signed out, a rate limit as used up, a
  deleted account as a choice that
  is no longer offered, and a harness that cannot use the account as no machine.
