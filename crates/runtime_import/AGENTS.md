# runtime_import

Owns: turning a chat of Mycelium into the log entries it would have in Runtime,
with the same chat ID, group ID, messages and times, and the same for a session that
an agent keeps on this machine. And turning the rules of Mycelium's tool servers into
the rules of each group, with the same group ID.

Refuses: reading Mycelium itself (`runtime_server` gives it the JSON), reading an
agent's sessions (`runtime_harness`), saving rules and noticing that a person changed
one (`runtime_server`), saving a chat and noticing that its ID is taken (`runtime_log`),
and deciding whether its group exists here (`runtime_server`).

Depends on: `runtime_harness`, for its translator of ACP version 1 and for the
summary, and `runtime_protocol`.

- The input is what Mycelium 0.34.216 serves at `/api/v1/conversations/{id}` and
  `/api/v1/conversations/{id}/events`. Nothing else is a format of ours.
- A row of Mycelium's database is not that JSON. It lacks the group that Mycelium
  works out for a chat, so the chat would look as if it had none. A missing `group_id`
  cannot be refused: it is how the API says that a chat has no group.
- The IDs stay the same because other apps gave access to them. So an imported chat
  never gets a new ID, and never goes to No Group because its group is missing.
- The same input gives the same entries, so `Log::receive` takes a repeated import as
  nothing new. It refuses different entries, but adds what only follows the ones it has:
  a chat that Mycelium archived since would be archived here too. So `runtime_server`
  refuses an ID that is taken before it saves, unless the entries are the same.
- Mycelium numbers a chat's events from 1 without gaps. A gap means that a page is
  missing, and the import is refused.
- The log ends with a summary, because the chat has no session here. Without it the
  next agent would know nothing of the chat.
- What Runtime has no entry for is counted in `left_out`: permission requests, notices,
  changes of model, usage and such. It is never written as an unknown kind of entry,
  because no machine may take over a chat that has one.
- Mycelium's events leave out the raw output of tools, and shorten the results of
  reading, searching and fetching to one line without saying so. Every such call that had
  text counts as a `tool_output` that is left out. Messages that still wait in its queue
  are not events: Mycelium gives only their number, and an older one gives none. That is
  counted as `unknown_queue`, never as an empty queue.
- A session's chat ID is worked out from the agent and the session's ID, so importing it
  again finds the same chat. The agents give no time for each message, so all entries
  have the time of the session's last change. A session that went on is another chat's
  content under the same ID, and `runtime_server` refuses it.
- The rules come from `integrations` and `groups` of what Mycelium 0.34.225 serves at
  `/api/v1/export/setup`, which names every field. An answer that lacks one that decides a
  rule is refused, because the rules would then allow too much.
- A limit on a field makes the rules of the tools that take it stricter. A tool whose
  `fields` are missing or empty counts as one that takes it, because Mycelium also sends an
  empty list if it does not know. So do all tools without a rule of their own.
- No tool may do more here than in Mycelium. Limits on fields, answers that a person edits
  and blocks by kind of model do not exist here, so such a rule is one step stricter: Ask
  instead of Allow, Deny instead of Ask. Several of these are still one step.
- A server that is turned off in Mycelium, or blocked for every kind of model, is denied.
- Runtime has one rule for all tools without their own and does not know whether they write.
  So that rule is the stricter one of Mycelium's for reading and for writing. The same goes
  for the tool `api` of FreeAgent and Paperless, which does both. Routers offer its reading
  calls as `api_read` too, which gets the rules of `api` for reading.
- A tool that names other fields only keeps its rule. Mycelium would still refuse a
  call that has the field although the tool does not name it.
- A server that is missing here is not listed for a group that could not use it. With any
  other reason it is listed, because a server that is here may be allowed.
- An account of a router is found by the name of its service, which is only made to be
  shown. If the router renames a service, its rules are left out until `SERVICES` follows.
