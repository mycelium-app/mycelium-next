# runtime_harness

Owns: speaking ACP version 2 to one agent process, and everything that is
specific to one agent program.

Refuses: choosing a harness, account or machine, access rules, storing a chat,
and sandbox rules.

Depends on: `runtime_keeper` (client half) and `runtime_protocol`.

- `Conversation` is a fold over the keeper's journal: what we sent and what the
  agent said, in one order. It does no input or output. Whatever it needs to
  know after a restart must come from a journal record, never from memory.
- A message counts as sent when it comes back from the journal.
- Our request IDs are text that says what was asked, such as `prompt:<id>`, so
  an answer explains itself.
- The official library's connection layer is not used. It drops the original
  bytes and cannot pick up a request that an earlier process sent. Only its
  message types are used.
- Not logged: `initialize`, sign-in and provider messages, usage readings, and
  our `session/new` and `session/resume`. They carry tokens or account details.
- `setup` holds each agent's own names for a provider, a model and web search.
  `tests/providers.rs` checks them against a stand-in for a provider.
- A login folder holds one account. Only `login` reads the login in
  it, and nothing copies or logs it. Vibe is kept off the system keyring there, which all its folders share, and
  OpenCode 2 gets its own state, or its sign-in would reach another folder's service.
- `Spec::needs` says what a sandbox has to open. An agent replaces its login file when
  it renews the login, so the whole login folder is open, with the sessions and
  settings that the agent keeps in it.
- With `Spec::hidden_login` a chat has a folder of its own and never sees the login. `login`
  reads the current token for whoever fills it into the requests, writes placeholders that
  never end, and lets the agent renew its login outside the chat. It knows the files of
  Codex 0.180.0, Vibe 3.2.7 and OpenCode 2.3.0 from their source. After an update of one,
  compare them. It never reads through a link, because agents of chats could once change
  what is in a login folder. No error in `login` may say what a file holds. An OpenCode sign-in other than a key or ChatGPT is refused.
  A sandbox reads tokens where nothing can be changed, so OpenCode's database has to be
  readable there too. A Codex account whose workspace has another address than `chatgpt.com`
  gets no login there, and probably does not work. OpenCode skips an import with an ID that it has, and keeps its older login chosen, so its
  placeholders are signed out before others come. Vibe takes a stored sign-in only with its
  own client ID, issuer and audience, so a placeholder keeps those of the real one. `move_login` takes only the login to a new
  folder: `wellknown` entries and what else a login of OpenCode holds can change settings.
- With `Spec::shared_login`, Claude Code keeps only its logins in a folder that chats share,
  and the rest in `login`. Anthropic does not document the variable for it. After an update
  of Claude Code, run `nix build -f nix/trials claude`: chats still load no settings,
  skills, agents, rules, commands, hooks, instructions or MCP servers from that folder, and
  two that renew the login at once still both go on. It does not try plugins.
- `.claude.json` in `Spec::login` keeps the name of a Claude account, and another can be
  signed in by the next start. So `forget_account` takes that name out before each start.
- OpenCode 2 takes no port for its server, and a sandbox opens one port. `choose_port.js`
  sets it, through a variable of Bun's that Bun does not document. If a new OpenCode
  does not start in a sandbox, run `sandboxed_opencode` with it first.
- A chat's agent can leave programs in its login folder. So `inspect`, the sign-in
  command and `SessionFiles` take the `wrapper` and `port` of a `Spec` too. Ask
  `needs` and `variables` of a `Spec` with the same login, folder and port.
- An app's variables reach a wrapper only with `GIVEN_PREFIX` before their names, because a
  sandbox program starts outside the sandbox and `LD_PRELOAD` or `PATH` would count there.
  `runtime_sandbox` gives them their names inside. A name that could move a login, send it
  elsewhere or change a setting is refused: `runtime_protocol::variables` lists them for
  each agent.
- `sign_in` runs an agent's own sign-in in a pseudo-terminal of 120 by 40. It finds the
  page of Claude Code, Codex and Vibe. `vibe --setup` shows three screens first and has
  no option to skip them, so `sign_in` presses Enter once at each that it knows by its
  text. At any other screen it fails after a minute without a page. For OpenCode there
  is only output. OpenCode 2
  is run with `--standalone`, or it leaves a service behind that outlives the sign-in.
  Version 1 cannot be signed out without questions. After an update of an agent, run
  `the_page_to_sign_in_is_found` in `tests/real.rs`, with and without a sandbox.
- Nothing in `sign_in` is logged, and no error repeats what an agent wrote there.
- `installed_version` asks the agent through the adapter that a chat starts. `codex-acp --version`
  gives the adapter's own version, so it is asked with `cli -V`.
- Saving settings is strict. `usable` tells harmless settings, which are left out, from
  restricting ones, which keep the agent from starting. Who adds a setting decides which it
  is (`HARMLESS`, or `harmless` in the JSON), in doubt restricting. Who adds the first
  harmless setting after `HarnessSettings::harmless` came also has to make the saving side
  write its name there, or older machines will not start that agent. A setting that
  Runtime sets itself is left out, also when a newer version lets people set it. Who makes
  such a setting available has to give it a way to stop older versions, such as a new name.
- `settings` holds what a person can set, and `setup` turns it into each agent's own
  names. `src/settings/*.json` were read and sorted by hand, from the version that each
  names. `set_by_runtime` marks what Runtime decides, and all that would open the
  sandbox, move a login or a session, or change where model requests go. When an agent
  gets a new setting, add it only after deciding that.
- Before a release, compare each file in `src/settings` with the newest version of its agent
  that a chat can start. The newest adapter on npm decides it for two of them:
  `@agentclientprotocol/claude-agent-acp` through the `@anthropic-ai/claude-agent-sdk` that it
  pins (0.3.355 brings Claude Code 2.1.355), and `@agentclientprotocol/codex-acp` through its
  `@openai/codex`. OpenCode and Vibe speak ACP themselves, so their own newest version counts.
  Vibe is `mistral-vibe` on PyPI. OpenCode 2 is only in the GitHub releases of
  `anomalyco/opencode`, with tags such as `v2.7.0`: the npm package `opencode-ai` has
  version 1, and the tags `cli-rs-` are previews.
  Claude Code's program sends the schema of its whole settings file to the model for
  `-p /update-config`. Run it with an empty home, a made-up key and a pretend API server on
  this machine, and compare the schema with `settings` and `left_out` in `claude.json`:
  together they name every setting. `left_out` says why a person cannot set the others.
- OpenCode 2.7.0 lets a chat plan prompts and commands for later, and any OpenCode with the same
  database runs them, under its own policy and outside of any turn. A chat can also write into
  the session of another chat. So every start of OpenCode gets `opencode_apart_from_others`,
  also one that only lists or exports sessions.
- Codex and Vibe can go on working after their turn ends: Codex with goals, Vibe with goals and
  `/loop`. Runtime switches both off, because it neither shows nor stops such turns. So `goals`
  of Codex and `max_goal_token_budget` of Vibe cannot be set: they would have no effect. A Vibe
  chat may have timers from Runtime 0.6 or older, so Runtime clears them each time it opens one
  again.
- A tool that Runtime denies OpenCode goes into `permission` and `policies`: `deny_opencode`.
  An agent file outranks the first. OpenCode 1 does not know `tool.use` of the second. After
  an update, run `no_agent_file_gives_opencode_a_tool_back`.
- OpenCode has one switch for the settings and the instructions of a project. Runtime turns
  both off and names the instruction files itself: `opencode_folder`. A relative path in the
  person's own `instructions` would then mean `~/.config/opencode`, so it is completed too.
  `Spec::ignores_folder_settings` says whether a chat misses something because of that.
- Claude Code runs what another chat of the same folder planned, and takes messages from other
  chats. So `claude_settings` refuses those messages, and turns planned prompts off.
- Claude Code applies the `env` of a settings file over its own environment. So what Runtime
  decides with a variable goes into the settings of the session too, which outrank the files of
  the person and the folder: `claude_variables`. It stays in the environment as well, because
  claude-agent-acp reads some of it there and sends the settings only after the start. It can
  also put the settings on the command line, so a key never goes into them. For the key of a
  provider, `CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST` keeps the files from replacing it.
- A main setting that an agent cannot do is not in `main_fields`. After an update of an
  agent, run the `obeys_its_settings` tests in `tests/providers.rs`: they compare the
  tools and instructions that reach the model.
- Claude Code reads the instruction files of a folder only together with the settings in
  it. For instructions without settings the folder is also an added one, which it reads
  itself inside the sandbox. That leaves out `CLAUDE.local.md`, the files of the folders
  above, and `AGENTS.md`, which `setup` reads if there is no `CLAUDE.md`. Claude Code's
  old chats are deleted only in a login folder that Runtime was given, never in the
  person's own.
- `Agent::summarise` runs a turn of its own in the agent's session. `Conversation` keeps
  that turn out of the chat's events, refuses every permission in it and cancels every
  question. An agent that never asks for permission is only told to use no tools.
  It is asked only between turns, because an agent may add a prompt to a running one.
- Runtime shortens long chats, not the agent. `Agent::is_shortening_due` goes by the
  `usage_update` that an agent sends. `setup` turns the own compaction of Claude Code and
  OpenCode off. Codex and Vibe have no such setting: Codex is only given its highest
  thresholds, and Vibe keeps its own. If shortening made no difference, a tenth of the
  context has to be added before the next try, or a long summary would repeat for ever.
- What a summary is for goes into the journal, in `_meta` of our `session/cancel` and
  `session/prompt`. So a turn that was cut short goes on after a restart, too.
- That a turn goes on elsewhere is in the journal too, as another mark of `session/cancel`.
  Claude Code gets no such cancel if its session is resumed, because the session would tell
  the model to wait for the person. After an update of an agent, compare what it tells the
  model after a cancel and after SIGTERM.
- No agent has a code for a context that is full. `NoSummary::ContextFull` goes by words in
  the error. An agent that says it in others counts as failed, and its chat stays full.
- An agent that did not announce images gets a short text for each one. All four real
  agents announce them whatever the model is, so a model without images shows only when
  the agent or its provider refuses. A refused first prompt can then be given again, and
  goes without the earlier images. The server does that from its log, because only the log
  says whether a person stopped the prompt.
- `inspect` asks an agent about its login and models over plain pipes, without
  a keeper and without a chat. An agent that cannot list options is given an
  empty session for it.
- `SessionFiles` copies an agent's own files of one session. An agent can write
  in those folders, so no link in them is followed. OpenCode is run for its part
  without the settings and plugins of the home and the chat's folder. Version 2
  can still load some from its own data, so do not use it for a chat with a policy.
- `stored_sessions` reads what a person's own agents keep, for an import. No login, model
  or setting of the person is used, and their files stay as they are. claude-agent-acp 0.120.1
  reads them in place. codex-acp 2.18.0 writes logs and plugins beside its sessions when it
  only starts, and Vibe 3.2.9 and OpenCode 2.3.0 open a session to read it, so these three
  get a copy. OpenCode 2 keeps its logins in the same database, so they are deleted from
  the copy before OpenCode starts. After an update of an agent, run the four tests in
  `tests/providers.rs` whose names end in `sessions_are_read_without_a_change`.
