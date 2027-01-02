# runtime_proxy

Owns: passing an agent's model requests to a provider without giving the agent
or its machine the key, reading a provider's list of models, checking a key, and
counting what each account spends. The same for Git: passing the requests of an
agent's Git to a Git server without giving it the login, checking a token and listing
repositories. And for OpenBao: passing the requests of an agent's `bao` without giving it the
token, and checking and renewing a token.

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

## How a request of Git travels

The way is the same, with these differences:

- Git gets the proxy only for the addresses of the network's Git servers, and opens a
  tunnel with `CONNECT`. The proxy answers in it as the Git server, with a certificate
  of its own, and reads the requests. Any other `CONNECT` is refused.
- One Git command keeps one tunnel. So a tunnel is a session, and once the server
  has let it fetch from a repository, nobody is asked again. A push is asked each time.
- Git LFS opens a connection for each file. Its session is the chat, the repository and
  the direction, until a minute after the last file.
- The commands and options at the start of a push are read before the server is asked,
  and the pack is streamed after that. The proxy on the control plane node reads them
  again, so another machine cannot name other branches than it pushes. What Git and this
  program could read in two ways is refused or written anew.
- A server that waits for a person can take any time. If Git stops meanwhile, the proxy
  closes the question.
- `Ended` tells the server how each call ended. For a push it is read from the report
  that passes by.

The certificate comes from an authority that this machine makes. Name constraints limit
it to the hosts of Git servers, and to nothing for any other kind of address. The key is
in `<its own socket>.git`, and never leaves the machine.

## How a request to OpenBao travels

As one of Git, with these differences:

- The name in the login for the proxy is `bao`, and the authority is another one, in
  `<its own socket>.bao`, for the addresses of OpenBao tools only.
- `src/bao/target.rs` decides what a request is before anybody is asked: one that is never
  passed on, one of the two that `bao` needs to start, or an action. It reads the path once,
  and sends what it read, written anew. If only the mounts of the server tell, the server has
  `LookAtBao` find out.
- Each request is a question of its own. Nothing is remembered for the tunnel.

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

For Git:

- A Git server is asked over HTTPS only, and its certificate is checked. A redirect to
  another host or without encryption is an error. One on the same host goes back to Git,
  which then asks for the new repository.
- Trying a login sends the first request of Git and nothing after it, to the login's own
  server. 401, 403, 404 and a redirect to anything but another name of the repository are
  a refusal. No answer, or any other status, is not.
- Only the requests in `src/git/target.rs` are passed on. The login of a request that
  an agent makes is left out.
- Without a login, 401, 403 and 404 give one and the same answer: a 403 with the text of
  `without_login`, or a 404 if there is none. So a private repository looks like one that
  does not exist.
- Git never gets a 401. It would ask a person for a login, or remove the one it has saved.
- An answer of LFS repeats the login of GitLab. It is taken out, and an answer or an error
  that has it anywhere else is not passed on.
- A refused push gets Git's own report, with the reason for each branch.

For OpenBao:

- It is asked over HTTPS only and its certificate is checked. No redirect is followed, and
  nothing is sent twice.
- Only the headers in `PASSED_ON` go on. One that names a namespace, a wrapped answer or
  another method is refused, and so is a body where none belongs.
- An answer is read whole. One with something in `auth`, `wrap_info` or `access_token`, with the token
  anywhere in it, packed, or in an unreadable form is not passed on. What a token says about
  itself goes without the token and its accessor.
- `bao` sends a request again after a 412, a 429 and a 5xx, so it gets a 424 instead.
- A path is in a `Question`. A query, a body and a token are in no error and no output.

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
- The certificate also counts for the hosts below one of a Git server, such as
  `a.git.example.com`.
- Most harnesses stop Git with all it started. If one stops only `git` itself, its helper
  keeps the connection, so the question stays until it is answered.
- Without `/proc/net/tcp`, as on macOS, the question of a large push stays as well.
- After SIGTERM, a push that stops in the middle of its pack keeps the old program running,
  as a slow reader of a reply does.
- A signed push is refused, because its commands are in another form.
- Git LFS lists the branches of the server before it sends files. Where fetching asks, a
  push with such files asks about that too.
- LFS works if the server keeps the files itself, or if the agent can reach where it
  keeps them. Locks are not passed on.
- GitHub cannot search in what one token reaches, so up to 500 repositories are read for
  each page of a search. GitLab needs three letters to find a part of a name.
