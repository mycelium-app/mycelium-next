# runtime_proxy

Owns: passing an agent's model requests to a provider without giving the agent
or its machine the key, reading a provider's list of models, checking a key, and
counting what each account spends.

Refuses: choosing a provider, translating between API formats, deciding who may
use what, and logging what passes through.

Depends on: `runtime_protocol`.

## How a request travels

    agent > proxy on its machine > server > mesh > server > proxy on a control plane node > provider

1. The agent sends its request to `http://127.0.0.1:<port>`, with a pass where
   its key would go (`x-api-key` or `Authorization: Bearer`). The server makes a
   pass for each chat and gives it to the harness.
2. The proxy asks its server about it: a `Question` with the pass, the API
   format and every model the request names.
3. On a control plane node the server answers `Call`, with the account and the
   provider's address and key. The proxy makes the call and counts it.
4. On a worker it answers `PassOn`. The same connection then carries HTTP. The
   server copies the bytes to a control plane node, whose server opens a
   connection to its own proxy, sends `Serve` with the machine and chat it has
   checked, and copies the bytes there. That proxy asks its server too.

A pass is only as good as the server's check: it can be made up.

## Use it

    runtime_proxy --server <server's socket> --listen <its own socket>
                  --spending <private folder that is kept> [--port n]

- It prints its port once it is ready. One runs on each machine, outside the
  server's own process group, so that it outlives the server.
- After a restart the server finds it with `Status` on its socket. To replace
  it, send SIGTERM: it finishes running replies while the new one takes the same
  port and socket.
- Both sockets must be closed to agents: on a control plane node, whoever can
  ask the server can get a key.
- Messages and how to read and write them: `src/messages.rs`.

## Checking a key

`CheckKey` only asks for what is free:

- It reads the list of models with the key, then with a made-up one. The key works
  only if the made-up one is refused.
- OpenRouter shows its list to anyone, so its `/key` is asked instead.
- `Unknown` means that neither says anything, as with a server that takes any key.
- A key can work and still have no credit left.

A provider's own words are never passed on: OpenAI's repeat the key.

## Spending

`ReadKey` says whether an account's key works and what it spent.

- `OfLimit` is what OpenRouter's `/key` says, if the key has a limit there.
- `counted` is there as well, for a spending limit of Runtime's own.
- Otherwise `ThroughRuntime` adds up the calls of this machine since the start of the
  month in UTC. A reply that states its cost, as OpenRouter's and xAI's do, counts as that. The
  others cost their tokens at the prices in the provider's list. Requests without a
  known price are left out, also while the provider does not show its list. If that
  leaves none of them, or the provider has no prices, it is `None` and not 0.
- `credits_left` is what OpenRouter's `/credits` says. It refuses some keys with a 403,
  which says nothing about whether they work. Without an answer it is `None`.
- `works` is what the provider last answered to this key, since the proxy started:
  `false` after a 401. OpenRouter is asked each time.
- The spending folder has a file for each account and month, with a line of token
  counts for each request. It holds no keys and nothing of what was said. Two proxies
  may write to it at once, so a new one can replace an old one. Old months stay.

## What holds

- A reply is passed on as it arrives, and one that is cut off arrives cut off.
- An agent that leaves ends the call to the provider.
- Only the requests in `ENDPOINTS` use a key. Everything else is a 404. A header
  that is not in `PASSED_ON` is left out.
- Redirects are not followed.
- Requests are read whole, up to 64 MB, because the model has to be known before
  the key is used.

## Limits

- An account's `address` includes its version: `https://api.example.com/v1`. One with
  a login, a query or a fragment is refused, because it could hold a key.
- SubQ's list has no prices, and its replies do not state a cost, so what it costs is
  not known (28 December 2026).
- Prices are the ones for short requests. Some models cost more above a size.
- A chat completion that arrives as a stream is counted only if the harness asks for
  its usage, with `stream_options`.
- Each control plane node counts its own calls. A total needs all of them.
- Replies are not compressed on the way from the provider, so that they can be read.
- `src/offered.rs` knows the fields of the lists we have seen. Hugging Face has prices
  for each of its providers, and those are left out.
- A list does not say which efforts a harness offers, so `efforts` is empty.
- The key goes in `Authorization: Bearer`, and in `x-api-key` for Anthropic's
  own address.
- A provider could let a request choose a model in a field we do not know. The
  known ones are in `src/models.rs`.
