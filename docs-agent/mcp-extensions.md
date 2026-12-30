# What an MCP server can offer Runtime beyond tools

Any MCP server can offer these. Runtime knows none by name, and tries no address that a server did not declare.

## Declaring

A server declares an extension in its capabilities, as [MCP provides for](https://modelcontextprotocol.io/extensions/overview): in the answer to `initialize`, and to `server/discover` from version 2026-07-28 on. Runtime names the extensions it supports in its own capabilities.

```json
{
  "capabilities": {
    "tools": {},
    "extensions": {
      "mycelium/instructions": {
        "addresses": {
          "groups": "/given/groups",
          "live": "/given/live"
        }
      }
    }
  }
}
```

These rules hold for every extension with the prefix `mycelium/`:

- `addresses` holds the server's addresses by name. Each extension says which names it needs. Others are ignored.
- An address is a whole `http` or `https` address, or a path that starts with `/`. A path counts from the origin of the MCP address that was entered in Runtime.
- Every address has the origin of that MCP address: the same scheme, host and port. It holds no username or password.
- If one needed address is missing or on another origin, Runtime uses none of that extension. It says why in the list of definitions it left out.
- Runtime reads the declaration again each time it connects. A server that stops declaring an extension is not asked for it any more.
- Private and reserved addresses follow the same rules as the server itself.

## Before a sign-in

Runtime cannot read the capabilities of a server that first needs a sign-in. Such a server can name its extensions in the description that [RFC 9728](https://www.rfc-editor.org/rfc/rfc9728) defines, at `/.well-known/oauth-protected-resource` followed by the path of the MCP address, or without that path:

```json
{
  "resource": "https://notes.example.com/mcp",
  "mycelium/extensions": ["mycelium/instructions"]
}
```

Runtime uses this only to ask the person for the right sign-in. It takes no address from it.

## `mycelium/instructions`

The server keeps instructions for the agents of a whole network, for all groups or for some. Runtime follows them only if a person entered a token for the server, or signed in to it for the whole network. Both addresses get it as `Authorization: Bearer <token>`.

**`groups`** takes `PUT` with the groups of the network, at the start and after each change. The list replaces the one before. An ID is never used for another group. Any status from 200 to 299 accepts it. After another one Runtime sends it again, waiting longer each time, up to 60 seconds.

```json
{ "groups": [{ "id": "0c1f4c1e-6f0a-4a53-9d5e-0a4f7f3b2c11", "name": "Work" }] }
```

**`live`** opens a WebSocket. The server sends all instructions as one text message when it opens, and again after each change:

```json
{
  "instructions": [
    { "groups": null, "text": "Be brief." },
    { "groups": ["0c1f4c1e-6f0a-4a53-9d5e-0a4f7f3b2c11"], "text": "Use the tide table." }
  ]
}
```

- `groups` is null for every chat, also in No Group. It must be there. Unknown groups and other members are ignored.
- Several texts for one group are joined in order. An empty text means none.
- Each message replaces the one before.
- The server sends something at least every 3 minutes, such as a ping. Otherwise Runtime opens the socket again.
- Runtime keeps the last message, and uses it while the server cannot be reached.

**A token that stopped working:** the server closes the socket with code 4401, or answers 401 at either address or at its MCP address. If it sent instructions before, the server then needs a login until its settings change. Chats keep the last instructions.

**Signed calls:** a server that sent instructions gets each tool call signed with its chat and group, in `params._meta["mycelium/call"]`.

## `mycelium/person`

Draft: agreed in outline, not built. The values can still change.

A person signs in to the server once for a whole network. Chats then use its tools, and the person uses it as themselves in Mycelium's windows, through an app that knows its web API. Runtime passes on the app's requests and the answers, and acts on nothing in them but the status 401.

In this section, "the server" is the MCP server with the web API on the same origin, "the window" is an app's window on any machine of the network, and "Runtime" is `runtime_mcp` on a control plane node, the only place that has the tokens.

### What the server declares

In the description that can be read before a sign-in, beside the names of the extensions:

```json
{
  "resource": "https://notes.example.com/mcp",
  "mycelium/extensions": ["mycelium/instructions", "mycelium/person"],
  "mycelium/person": {
    "api": "com.example.notes",
    "client_id": "runtime",
    "deletes_matches": true,
    "removed_at": "Settings, Connected apps"
  }
}
```

| Member | Needed | Meaning |
|---|---|---|
| `api` | Yes | The name of its web API: 1 to 100 ASCII letters, digits, dots and hyphens. An app looks for the name of the API it was written for. Runtime tells it to windows and never acts on it |
| `client_id` | No | The client that Runtime signs in as for a whole network. Without it Runtime registers itself, as for any other sign-in |
| `deletes_matches` | No | `true` if the server deletes the matched groups when the connection ends. Runtime then says so before a person removes the server |
| `removed_at` | No | Where a person removes the connection on the server, such as "Settings, Connected apps". One line of at most 100 characters, shown as plain text |

Runtime reads this description each time it connects, not only before a sign-in. In the capabilities:

```json
{
  "mycelium/person": {
    "addresses": {
      "api": "/api",
      "live": "/api/live",
      "match_groups": "/settings/groups"
    }
  }
}
```

| Address | Needed | Meaning |
|---|---|---|
| `api` | Yes | Every request of a person goes below it. It has no query and no fragment, a `/` at its end does not count, and the MCP address is not below it |
| `live` | No | Where live changes come from. Without it an app cannot follow them |
| `match_groups` | No | The page where a person chooses which of the server's groups belongs to each group of the network. It opens in a browser, and gets no token |

If only an optional address is on another origin, Runtime leaves out that address and still uses the extension. It says so in the list of definitions it left out.

### Signing in

This is the server's OAuth sign-in with an authorization code and PKCE (`S256`), with these additions. They are used only for all groups. A sign-in for one group stays as it is, and is for chats only.

`StartSignIn` says whether the sign-in is for all groups or for one. Runtime saves that with the login and shows it in the server's status. Asking for more permissions is for the same groups. It is empty for a login from an older version.

| Parameter of the authorization request | Value |
|---|---|
| `network` | The ID of the network |
| `public_key` | The `x` of the Ed25519 key with which the network signs calls |

- The return address is `http://127.0.0.1:4790/callback`. The browser can run on another computer than Runtime, so a person can also paste the address it ended on.
- The server asks the person once, and names both uses.

The answer to the exchange of the code has two tokens:

| Member | Acts as | Runtime sends it only to |
|---|---|---|
| `access_token` | The person | `api` and `live` |
| `network_token` | The agents of all groups | The MCP address, and the addresses of `mycelium/instructions` |

- If one of them is missing, the sign-in failed and Runtime saves neither.
- The server refuses each token where the other one belongs.
- Neither side puts a token into an address, a log or an error. The code is only in the return address, as OAuth needs it, works once and for at most 10 minutes, and goes into no log or error either.
- Neither expires by time. Runtime ignores `expires_in` and `refresh_token`.
- Signing in again with the same `network` replaces both tokens and the key, and keeps the matched groups. It also takes over a connection that the same person made by hand for that network.
- If another person signs in with the same `network`, the server gives them a connection of their own. It does not refuse them, and it neither changes nor shows them the connection of the first person or its matched groups.
- Runtime has one sign-in for each server, and the newest counts. Every window that may use it then acts as the person who signed in last, and chats use that person's matched groups.
- Runtime keeps both in the ledger's secrets, each in a field of its own. No reply, event, log or error has one, and no window, app server or tool gets one.
- If the server also declares `mycelium/instructions`, Runtime sends it the groups of the network.
- A window offers `match_groups` as soon as the person is signed in. After a sign-in it does not, if the matched groups were kept. The reply to `FinishSignIn` or `ReplaceSignIn` says that.

**Replacing the sign-in of another person.** The server ends the old tokens when the same person signs in again. After the exchange and before saving, Runtime therefore tries its old login once:

| Old login | What Runtime does |
|---|---|
| None, or known to have ended | Saves the new sign-in |
| For one group, or from an older version, which knew no other | Saves the new sign-in and ends the old one. The window said before that it is replaced |
| For all groups, or a token entered by hand: the server answers 401 | Saves the new sign-in. The matched groups were kept |
| The same, with any other answer | Asks |
| The same, without an answer | Tries once more, and asks if it still does not know |

A person with several connections made by hand can get the question about themselves. This limit is known. To ask:

- `FinishSignIn` answers `AsksToReplace { attempt }`. `attempt` is an ID without a meaning, and not made from a token. Runtime holds the new tokens in memory only, and keeps using the old ones.
- `ReplaceSignIn { server, attempt, replace }` is the person's answer. With `true` Runtime saves the new sign-in and ends the old one. With `false` it ends the new one.
- A window that closes sends `false`. No answer for 10 minutes, or a restart of Runtime, counts as `false` too. After a restart Runtime no longer has the new tokens, so that connection stays at the server.
- If another sign-in to this server starts in the meantime, Runtime ends the new tokens it holds, as with `false`.
- An `attempt` that Runtime does not hold changes nothing, and gets `InvalidRequest`. The person then signs in again.

An agent in a sandbox reaches neither token nor the channel below. An agent without a sandbox runs as the same user as Runtime, so it can do what a person's window can. This limit is accepted.

### Ending the sign-in

**The server ends it** by answering 401, or by closing a socket with code 4401. This ends only the token that was sent there: not the other one, and not a newer one that Runtime has saved since. The server never uses 401 for a request that the person may not make: that is 403.

- If the person's token ended, Runtime saves the sign-in without it. Every control plane node then closes its channels to this server, and windows show that the person has to sign in again.
- If the network's token ended, chats need a login, as under `mycelium/instructions`.
- One new sign-in renews both.

**Runtime ends it** when a person removes the server from Runtime or replaces the sign-in.

| What the person does | Order |
|---|---|
| Removes the server | The window sends `EndSignIn { server }`, shows a failure, and removes the server in either case. If the removal is then refused, the server stays, signed out |
| Signs in again | The new sign-in is saved, then Runtime ends the old one, whoever signed in |
| Changes the address, or enters a token | The new address or token works, then Runtime ends the old sign-in. Until then the old one is only kept to be ended |

- The server's OAuth description names a `revocation_endpoint`, as [RFC 7009](https://www.rfc-editor.org/rfc/rfc7009) defines, on the origin of its `token_endpoint`. Runtime saves it at the sign-in, and sends it one of the two tokens with the `client_id`. The server ends both. A token that a new sign-in already replaced ends nothing.
- Runtime tries once, for up to 10 seconds. After a crash it can try a second time, which does no harm. If that fails, the connection stays at the server until a person removes it there. Runtime then forgets the tokens in either case. A person reads that it failed, with `removed_at` if the server declares it: from the answer to `EndSignIn`, or from `old_sign_in_remains`.
- Until that attempt, Runtime keeps an old sign-in with its address in a secret of its own, also over a restart, and sends it only to the old server. `EndSignIn` ends those too.
- Runtime ends only its own sign-in. The connection of a token that a person entered by hand stays, with its matched groups.

`old_sign_in_remains { origin, removed_at }` describes the old server. It is in the status of every server, because after a new address the server may not have this extension. It stays until a person closes the notice, which sends `CloseSignInNotice { server }` and needs the right to change settings. It holds no token.

### Who may use it

Only a window on a machine that can change settings. The control plane node checks this in its own settings, by the key of the machine, and does not rely on what the machine says. App servers, tools and the connections of agents are refused.

Windows on every machine can read these values in the status of each server with this extension:

| Value | Meaning |
|---|---|
| `api` | The name above |
| `origin` | To open the server in a browser |
| `state` | `NotSignedIn`, `SignedIn` or `Expired`, for the person who signed in last. Chats have a state of their own |
| `match_groups`, `deletes_matches`, `removed_at` | As declared, or null |

Runtime saves the declared addresses and values beside the tokens, and uses the last known ones while the server cannot be reached.

### The channel

A person's requests go through a channel between the window and Runtime, small ones too. It follows the rules in [apps](apps.md): messages arrive in order, each has at most 1 MiB, and the channel closes if more than 4 MiB waits for a slow reader. `Send`, `CloseChannel`, `Message` and `ChannelClosed` are the same. A channel is for one server.

`OpenPersonChannel { server }` answers `ChannelOpened { channel }`, or an error:

| Error | When |
|---|---|
| `NotAllowed` | The machine cannot change settings, or an app server asked |
| `InvalidRequest` | The server does not offer the extension, or the person is not signed in |
| `Unavailable` | No control plane node can be reached, Runtime does not know the server's addresses yet, or that node has 16 channels open for this machine or 64 for all. One for each server and window is enough |

From the window:

| Message | Meaning |
|---|---|
| `Request { id, method, path, content_type, length }` | Starts a request. `length` is the size of its body in bytes, 0 without one |
| `Body { id, bytes }` | The next part of its body, in base64 |
| `Received { id }` | The window has used one part of the answer, or one `Changed` |
| `Follow { id }` | Opens `live` |
| `Cancel { id }` | Ends a request, or stops following |

From Runtime:

| Message | Meaning |
|---|---|
| `Answer { id, status, content_type, length }` | What the server answered. `length` is null if the server did not say it |
| `Body { id, bytes }` | The next part of the answer, in base64 |
| `Received { id }` | One part of the request's body was taken for sending. Only `Answer` says that the server has it |
| `Following { id }` | The socket is open |
| `Changed { id, text }` | One text message of the socket, unchanged |
| `Finished { id }` | The answer is complete |
| `Failed { id, reason, message }` | It ended early. `message` can be shown to a person |

The window chooses each `id`: a whole number, higher than every one before it on the channel. A `Request` or `Follow` with one that is not higher closes the channel. Nothing follows `Finished` or `Failed` for that `id`. Runtime ignores messages for an `id` that has ended, because they can cross on the way.

**Requests**

- `method` is `GET`, `POST`, `PUT`, `PATCH` or `DELETE`. Another one is refused.
- `path` starts with `/`, is added to `api`, can have a query, and has at most 8 KiB.
- The app sends `path` as it goes to the server, with everything encoded that an address needs encoded, also `'` in the query. Runtime refuses one that the WHATWG rules for addresses would change, which covers `.` and `..`, backslashes, spaces, tabs and line breaks.
- Runtime also refuses a fragment, and `%2F` and `%5C` before the `?`. The query can have those two, for example in the name of a file. The whole address has to be on the server's origin and below `api`. The server decodes a path once only.
- Runtime adds the token. The window sets no header but the content type.
- Runtime follows no redirect. Of the headers of an answer, the window gets the content type and the length, so neither the address of a redirect nor the name of a file. Runtime asks for no compression, and the server uses none.
- Every status but 401 reaches the window as an `Answer`.
- Runtime sends no request twice. If the connection is lost after a request was sent, the server may have done it, so an app repeats only a `GET` by itself.

**Bodies in parts**

- A part has 1 byte to 128 KiB before base64.
- In each direction, at most 2 parts of one request are on the way without `Received`. The receiver confirms a part only after passing it on or using it. This does not cover what the HTTP library and the system hold.
- At most 8 requests run at once on a channel. `Follow` does not count, and there is one at most.
- `runtime_mcp` therefore never holds more than 2 parts of a body in one direction, and its queue for a channel has a fixed limit.
- If the window sends more parts than that, or more or less than `length`, the channel closes.
- The server can answer before the body is complete, for example with 413. After `Answer`, Runtime ignores further parts and confirms none, and the window stops sending. This breaks no rule. The server reads on or closes cleanly, so that its answer is not lost.
- `length` becomes the `Content-Length` of the request. If the window cancels or the channel closes before the end, Runtime closes that connection to the server. The server saves nothing of a body that did not arrive whole, and the upload starts again from the first byte.
- Runtime sets no limit on the size of a body. The server and the app do.

**Live changes**

- `live` is a WebSocket. The server sends text messages of at most 64 KiB. Runtime leaves out binary ones, and the window can send nothing on it.
- Runtime sends a ping after 30 seconds without a message, and gives up after 30 more without an answer.
- After `Following`, the window reads the current state. Nothing that was missed is repeated.
- The window confirms each `Changed` with `Received`. At most 1 MiB of them, as sent, can be unconfirmed. Beyond that only the `Follow` ends, with `TooSlow`, and uploads go on.
- If the server answers 403 or 404 in place of opening the socket, the window gets that `Answer` and `Finished`. If the server closes the socket normally, it gets `Unreachable`.
- After `Failed` the window follows again on the same channel, waiting longer each time, up to 60 seconds.

**Reasons of `Failed`**

| Reason | When |
|---|---|
| `Unreachable` | No connection to the server within 10 seconds, or it was lost |
| `TooSlow` | The server took or sent nothing for 30 seconds, without the time in which Runtime waited for the window. To start its answer it has 90 seconds after a request without a body, and 15 minutes after one with a body. Also when the window confirms no part, or sends no part of a body that it began, for 2 minutes |
| `BadAnswer` | The server broke a rule above, such as a message that is too long or an answer with compression |
| `Refused` | The request breaks a rule above, or too many run at once. Nothing was sent |
| `Cancelled` | The window cancelled it |

**Closing**

A channel stays open while only the MCP connection of the server is lost. It closes and everything on it ends, without a `Failed` for each request, when:

- the machine may no longer change settings, or is removed from the network, as soon as the control plane node knows it
- the person's sign-in ends or is replaced
- the server is removed, gets another address, or no longer declares the extension
- the window closes it or is gone
- the control plane node or its `runtime_mcp` stops, or the connection to it is lost.

Messages that were already on their way can arrive before `ChannelClosed`, also when the machine has lost the right. The reason in `ChannelClosed` can be shown to a person. If the window may still use the server, it opens a new channel and reads the current state, waiting longer each time, up to 60 seconds. The new one can lead to another control plane node, so nothing of the old one goes on.

Runtime writes no path, body or token to a log or to the record of MCP calls.

### Versions

- An older Runtime refuses `OpenPersonChannel`. The window then says that Mycelium Runtime has to be updated.
- An older control plane node uses the network's token for chats as before, and cannot serve windows. The network's token is saved where older versions keep their only one, and the person's in a new field, so an older node never sends the person's token to the MCP address. Update the control plane first.
- Runtime and windows ignore members and messages they do not know.
