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

The server keeps instructions for the agents of a whole network, for all groups or for some. Runtime follows them only if a person entered a token for the server. Both addresses get it as `Authorization: Bearer <token>`.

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
