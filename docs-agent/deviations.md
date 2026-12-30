# Deviations and odd problems

Where the build differs from the design, and problems that cost time. Kept by the lead. Points the operator agreed are not changed here: a conflict with one becomes a decision for the operator.

## Differences from the documents

| Area | Document says | Built | Why |
|---|---|---|---|
| `runtime_protocol` | `schemars` produces a schema for other languages | Not included yet | Every client so far is Rust and uses the types directly |
| `runtime_protocol` | Types are JSON through `serde` | Messages use serde's externally tagged form only | The other forms cannot carry an ACP message byte for byte |
| `runtime_protocol` | Types only | Also holds the client for the server's socket, behind a `client` feature | `runtime_connect`, `chats_app` and `runtime_app` all need it, and may depend on no other crate of ours |
| Chat groups | The ledger is the home of a chat's group | The first entry of the log holds it, and the ledger repeats it | A chat never changes group, so the copy cannot go stale, and one machine works without a ledger |
| `runtime_harness` | `agent-client-protocol` speaks to agents | Only its message types are used | Its connection layer hides the original bytes and cannot pick up a turn after a restart |
| Log contents | Every ACP message is logged, unaltered | Setup, sign-in and usage messages are not logged, apart from the agent's answer that opens a session. What a version 1 agent says is logged as its version 2 translation | They can carry tokens or account details. A log in two versions would need two readers in every client |
| `runtime_log` | Reads only the status from ACP messages | Reads chat titles too | The chat list needs them without reading each chat's history |
| `runtime_keeper` | `process-wrap` holds the process | The standard library and Linux process handles | A process group misses children that leave it |
| `runtime_keeper` | One keeper for each chat | Two processes, a guard and the keeper | Killing either one still ends the agent |
| `runtime_proxy` | `nono-proxy`, to be tested | A small proxy of our own on `hyper` | A reply that was cut off reached the agent as a normal ending, and requests above 16 MB were refused |
| `runtime_proxy` | A server restart does not cut off a model reply | It does when the provider is reached through another machine. The harness sends the request again | The bytes cross the server's mesh connection. A second connection for the proxy costs more than a repeated request |
| `runtime_sandbox` | Not mentioned: a policy that names something a machine lacks | A rule for a missing program stops the start. A missing folder is left out. A command whose login cannot be read runs without it | Leaving out a folder or a login only narrows access |
| `runtime_sandbox` on macOS | Agents run under a policy | A chat with a policy refuses to start | The sandbox is built and tested on Linux only |
| `runtime_mesh` joining | Pictures are calculated from both machines' keys | From one-time keys as well, with Matrix's promise step. The final confirmation is one byte on the encrypted connection, not Matrix's MAC | With machine keys alone, someone in between could try keys until the pictures match |
| `runtime_mesh` questions | Not mentioned | A length goes in front of each question and answer, up to 256 MiB | A stream dropped halfway looks the same to the reader as a normal end |
| Policies | A command rule can limit running time and how often a login is used | Neither exists, nor a limit on output | `nono` 0.84.0 cannot enforce the first two. The third was left out untested |
| `runtime_arbiter` | Stands for election only after the others have had time to | Stands only after refusing a vote to a node that is behind it | A longer election timeout would delay every takeover |
| `runtime_ledger` | Each node encrypts secrets on disk with a key of its own | One shared key encrypts the whole ledger on every control plane node | The arbiter already needs entries encrypted with a key it lacks, and a second key protects nothing more |
| `chats_app` | `gpui` and `gpui-component` named separately | `gpui-kit` 1.1.0, which pins and re-exports both | They only work in matching versions |
| `chats_app` | Part of every workspace build | Built and tested by `mise run test-app` | It adds about 800 packages and five minutes to a first build |
| `chats_app` sign-in | Guided, with the terminal as fallback | Opens Runtime settings, which guide the sign-in | Sign-ins belong to `runtime_app` |
| `runtime_app` colours | The boards give the lines of the network map a colour of their own, and draw groups as plain coloured icons | The lines use the palette's colour for controls. Groups use the tiles of `ui_appearance` | Both apps share one palette and draw a group the same way |
| `runtime_app` marks in light windows | A light colour for Claude and OpenRouter only | Vibe's mark is darker too | Its own colour is hard to see on white |
| `runtime_app` width | Pages are checked at 360 px too | The settings app needs a window at least 760 px wide; a tiling window manager can make it narrower, and then controls on the right are out of reach | The boards have no layout for a narrow window |
| `chats_app` | Not mentioned: the focus ring | A line on the control's edge instead of the ring of `gpui-component` | Its sidebar cuts the ring off |
| `runtime_connect` | Not mentioned | MCP servers that an app sends with a new chat are ignored | A group decides which tools its chats have |
| `runtime_connect` | Not mentioned | Closing a session in the app leaves its turn running, although ACP says to cancel it | Another app may have the chat open |
| `runtime_connect` | Not mentioned | An app keeps what it was already shown when Runtime takes entries back | ACP has no way to take text back |
| `runtime_mcp` | Four ways to sign in to a server | Three. The public client description file is left out | It needs a public address, which it does not have yet |
| `runtime_mcp` | Not mentioned | Only a server's tools are offered, not its prompts, resources or questions | Tools are what the rules and the audit cover |
| Routes | A screen for how choices share work | Always the account with the most usage left | It is the only option the design shows |
| Groups | Not mentioned: whether a machine the group does not allow can open its chats | It cannot, even a control plane node. A phone can | A group's machine list says where its chats may be |
| Compaction | Runtime triggers it itself, the same for every agent (motivation.md) | Codex and Vibe still compact a session themselves if it fills up before Runtime shortens it | Neither has a setting that turns it off. Claude Code and OpenCode have one, and Runtime uses it |
| Compaction values (proposed) | Not mentioned | A chat is shortened between two turns at 80% of its context, or at 40% once it is idle for 30 minutes. A running turn is cut short after a step at 95%, except on Codex and Vibe. If shortening made no difference, 10% has to be added first, or half of what is left if that is less; in a running turn always 10%. At most 20 earlier images go along | With compaction off, a long turn would fail when the context is full |
| Compaction | Nothing that runs is lost | Commands that an agent left running in the background end with its session. The summary says how to start them again | Agents do not report such commands over ACP |
| Log | Not mentioned | A version from before 28 December 2026 cannot read a chat that says it could not be shortened | It is a new kind of entry, and the kept state has version 4 |
| Earlier images | They go along to the next agent | If OpenCode or Vibe refuses them, the turn fails, and may fail again until the images are gone from its session (not tried) | An agent that speaks ACP version 1 refuses a prompt only after it took it. For Claude Code and Codex the prompt is given again without them |
| Moving by hand | A model writes the summary for a move | A Vibe chat that a person moves to another machine starts from the shortened transcript | The command to move would wait up to two minutes for the summary |
| Relays | The design adds a relay with a join code, and shows its version and what it carries | A relay is added by its address, and shows only whether it can be reached | A relay is never a member of the network, so a code would give it nothing. It cannot read who it carries for |
| Adding a machine | One line to run, with the code in it | The command, and the code to enter when it asks | Other people on that machine can see the arguments of a command |
| Logins on a machine's page | "Add login" | Left out | An account is added on the page of accounts, and its login is signed in from there or from the machine's page |
| This machine's own page | Not mentioned: leaving the network | It has no "Remove node" | Leaving has no design yet |
| Relays | Not mentioned: how to run one | The page to add a relay asks only for its address. The README says how to run one | The steps have no board yet |
| Voting has stopped | A banner on the network page | A banner on every page | Until enough nodes that vote are back, no page can save a change |
| Owners | One owner for each crate | Three owners have two crates each: ledger and arbiter, access and router, sandbox and proxy | Each pair is small or rests on the same library |

## Odd problems

| Where | What happened | What we did |
|---|---|---|
| Vibe 3.2.9 | Speaks ACP version 1 only, and takes several seconds to start, which looks like silence | The version 1 translator covers it |
| Vibe 3.2.7 | `vibe --setup` waits for Enter at three screens before it shows its device code, and has no option to skip them | Runtime presses Enter at each screen that it knows by its text. After a Vibe update that changes these texts, the sign-in fails after a minute until they are updated |
| OpenCode and Vibe | Neither can list its models without a session | Listing them opens an empty session |
| Zed | Uses ACP version 1 unless its `acp-beta` flag is on | `runtime_connect` speaks both |
| `nono` 0.84.0 | Lets an allowed site through when its name leads to a private address, enforces read only on ports 80 and 443 only, and adds access nobody asked for, such as writing to `/tmp` | A filter in `runtime_sandbox` checks the real address and port, and our profile leaves the additions out |
| `nono` 0.84.0 | Waits for its own files to reach the disk, so a start took up to a minute while builds ran, and half a second with those files in memory | `runtime_server` puts the sandbox's private folder in its runtime folder, which is in memory |
| `nono` 0.84.0 | Copies itself, about 37 MB, into the temporary folder at each start, for opening a browser, and removes the copy only if it ends by itself. It has no setting against it | It starts with `TMPDIR=/dev/null` and goes on without the copy. The agent has its own temporary folder |
| Codex adapter | Asks for a chat title with a model of its own choice, `gpt-5.6-luna`, which cannot be changed | The request is refused unless the route allows that model. In a try with a stand-in provider the turn went on without it |
| Claude Code | Lists a provider's model only under its own names, such as "acme-large (opus)" | All of those names lead to the same model |
| Claude Code | Its other model names go to its own models when a settings file has `availableModels` | With a provider of ours it is asked for its model `default` |
| Vibe 3.2.9 | Offers no search tool with a provider of ours, so switching web search off could not be proven for a Mistral login | Its setting is used anyway. It may also replace the list of disabled tools in the person's own Vibe settings (not checked) |
| OpenCode in nixpkgs unstable (28 December 2026, 2.6.7) | Is not in the binary cache, and building it failed because no package download passed its certificate check | The Nix package takes OpenCode from nixos-26.11, where it is prebuilt |
| Vibe 3.2.9 | A session copied to another folder still names the old folder. Claude Code, Codex and OpenCode carry on in the new one (tried with a stand-in provider) | A Vibe chat starts from a summary after a move |
| Tool timeouts | Vibe gives up on a tool after 60 s and Codex after 300 s, and progress messages do not extend either (read in source and documentation, not timed) | A person has about 50 s to answer a tool question in Vibe |
| `cargo` with one `CARGO_TARGET_DIR` for two worktrees | Takes the other worktree's result: a crate that does not compile was "Finished" | Each worktree has its own build folder, and they share `sccache` |
| `iroh` 1.7.0 | Stops measuring relays once a few have answered, so its report cannot show that our own relay is back | The mesh signs in to its own relays to check |
| `iroh` 1.7.0 | Picks the nearest relay and has no order | The mesh gives it one of our relays at a time, and checks every 10 seconds whether an earlier one is back |
| `iroh-relay` 1.7.0 | If its configuration file is missing, it says nothing and starts with plain http on port 80 | Check the path given to `--config-path` |
| `iroh` 1.7.0 | No longer finds machines on the local network by itself | `iroh-mdns-address-lookup` 0.6.1, by the same makers |
| `swarm-discovery` 0.6.6 | All machines under one service name share about two announcements per 0.7 s. Among 20 machines, 2 of 8 joins failed | A machine with an open invitation also announces itself under a name of its own |
| Claude Code and OpenCode 1.19.6 | Gave up on an MCP call that waits for a person, after 30 minutes and after 107 seconds. OpenCode 2.3.0 waits an hour by itself | `runtime_harness` sets a limit of 65 minutes |
| OpenCode 1.19.6 | Opens no session while one of the person's own MCP servers never answers | None. The person has to remove that server |
| `openraft` 0.10.2 | Handing over leadership changes its own metrics, so code that reacts to metrics repeats without end | We wait 4 seconds after each attempt |
| `openraft` 0.10.2 | `shutdown` returns while its storage is still in use and hides a storage error | `runtime_ledger` waits for the file and reports the error |
| `openraft` 0.10.2 | A write on a leader that has lost its majority never returns | `runtime_ledger` gives up on the answer after 10 seconds |
| `rmcp` 3.17.0 | Follows proxy variables when it signs in, which bypasses our address checks | `runtime_server` starts `runtime_mcp` without them |
| `rmcp` 3.17.0 | Refreshes a login again after waiting for the lock, even if another machine has just done so | It uses the newest login, so nothing is lost |
| `gpui-kit` 1.1.0 | Its test driver cannot take pictures on Wayland | `grim` takes them |
| `gpui-component` 1.1.0 | `Window::close_dialog` does not call the `on_close` of the dialog, only Escape and a click outside do | A button that closes a dialog ends what is running itself, as in the import and the sign-in to an MCP server |
| `gpui-component` 1.1.0 and 1.2.0 | A dialog has a name for screen readers only if its title is plain text, and there is no way to set one | A group with the name of the title is around the content. The dialog itself has no name |
| `wtype` on a virtual Wayland screen | The first key after it starts is lost, and `swaymsg` clicks reach no app because the screen has no pointer | Tests of the packaged app use the keyboard and wait first |
| `wayland-client` 0.31 | Built together with a GPUI app, it loads `libwayland-client.so` instead of speaking the protocol itself, also in programs without a window. Tests of one crate alone never see this | The package tells `runtime_sandbox` where the library is. Only the sandbox trial, which uses the package, proves a desktop |
| Claude Code 2.1.358, Codex 0.180.0, OpenCode 2.3.0, Vibe 3.2.7 | A session that is resumed after a cancel can differ from one resumed after SIGTERM. Measured with a pretend model, each case once. With a command running, Claude Code tells the model after a cancel to "STOP what you are doing and wait for the user", and after SIGTERM only that the outcome is unknown. Codex says both times that the user interrupted the turn on purpose. OpenCode says that the command was interrupted, after a cancel "by the user". Vibe says the same both times. With an answer half written, Claude Code keeps it only after a cancel and adds "[Request interrupted by user]"; the other three do the same both times | An agent whose turn goes on elsewhere gets a cancel, except Claude Code when its session is resumed |
| The same four | After a cancel each says what it used if a command was running, within 0.1 seconds. With only a half-written answer, Codex and OpenCode give no count, Vibe gives 0, and Claude Code gives 0 for the turn but the real count for each model | The larger count is taken, and 0 counts as not reported |

## Known limits

- **Policies do not contain an agent that tries to get out.** A review found ways to Runtime's own data that are not all closed.
- **A policy that allows containers** keeps Unix sockets. Docker gives an agent the whole machine anyway.
- **With the whole machine open to changes,** an agent can change your startup files, such as `.bashrc`. What you start then runs outside the sandbox.
- **Under a policy, no program can open a Unix socket of its own,** such as a local Postgres. `tsx` stops with `listen EACCES ... .pipe`, but `node --import tsx file.ts` works. Python's `multiprocessing` fails with `forkserver`, its default on Linux from 3.14, and with `Manager`. Linux 7.1 can allow sockets in the chat's folder later.
- **Moving a chat with a policy to another machine:** a chat in a subfolder of a repository takes only that subfolder along. A Git worktree whose repository is outside its folder is not copied, and the chat says why.
- **The sandbox opens only the tools port it started with.** If another program takes the port while the server restarts, the agent has no tools until the next message.
- **A command that uses the SSH key agent** keeps its Unix sockets, so what runs in it could reach other sockets of the person. The agent itself cannot.
- **Commands with a rule** need the Linux setting `kernel.yama.ptrace_scope` at 0 or 1, the usual values.
- **An agent that starts a program by its full path** runs it with the agent's own access and without the login, so a command rule is not a ban on a program.
- **An MCP server at an `http://` name that cannot be looked up** shows as Invalid and is not tried again by itself.
- **With usage data off, which is the default,** Runtime sets `DISABLE_TELEMETRY` for Claude Code. According to its documentation this also stops its feature flags, so a person loses ultrareview, the advisor tool, channels, file transfers to connectors, and MCP skills, tasks and events. According to a public report on 2.1.358, it then also offers fewer models: Mythos and the previous generations are missing. A chat on such a model waits. Reading an account's models again keeps those that an earlier version saved, so "Add a model" still offers them, and a model that Claude Code has really given up stays in the list until usage data is on. Turning usage data on brings them back. Not tested.
- **A Claude model that was saved or typed** reaches Claude Code through `ANTHROPIC_CUSTOM_MODEL_OPTION`, in place of a person's own value for that chat. If Claude Code lists the model only under a short name, the chat may count it as refused (inferred).
- **OpenCode's free models** run without any variable that ends in `_API_KEY`, so the commands of such a chat do not see those either. Runtime does not check itself that a model is free: OpenCode 2.3.0 lists only free ones with the key `public`, and refused a paid one with "Model unavailable" when tried.
- **`AGENTS.md` read in place of a missing `CLAUDE.md`** does not follow `@imports`.
- **Pasting something that holds both text and an image:** the app gets only the text on Wayland and only the image on X11 (from GPUI). So an image copied with its address pastes as text on Wayland, and on X11 an image wins over real text.
- **A signed-out chat on another machine** keeps saying so after someone signs in there, until the person sends the message again.
- **OpenCode's sign-out** needs a terminal.
- **A sign-out can report a failure although it worked,** if the logout fails late and the login's file stays because it holds something else.
- **OpenCode and usage data:** no switch for it was found, and whether it sends any is not known.
- **Signing in again** to an account that still has a login can report Finished for the older login.
- **A program that a sign-in starts in a session of its own** can stay running after the sign-in ends.
- **With the folder's own settings off,** Claude Code reads neither `CLAUDE.local.md` nor the files of parent folders.
- **A relay that goes silent while in use** can show as online for some seconds.
- **A `nono` planted in a folder that comes earlier in `PATH`** is used from the next start of the server.
- **Which of two builds is newer** is told by the time of the commit that a package was made from (`share/mycelium-runtime/built`), and by the time of the program's file where there is no package. A window opened from a package without that file still offers to put its own older Runtime back, until it is closed.
- **An appearance value from a newer version:** to go back to the default, pick another value first.
- **An accent colour from a newer version** shows as Blue in an older app until you pick another.
- **If the folder of the appearance settings is deleted** while an app is open, the app follows later changes only after a restart.
- **Replacing a token of an MCP server** asks for the server's address again, because it cannot be read back.
- **A rule for a whole MCP server:** nodes on 5fc4b27 or older cannot read a group that has one. Its chats do not run there. While a control plane node is that old, it also refuses to create or move chats of the group, and lets no node join if No Group has such a rule. Update every control plane node before you choose a rule for a whole server.
- **Two people who save the same setting** at the same time: the later one replaces the whole setting, also a Deny that the other had just chosen.
- **A new address for an MCP server** keeps its rules and what was allowed in a chat. With "Always allow" for the whole server, every tool at the new address runs without asking.
- **A token or header entered for an MCP server** is also sent to the address that its host names for the MCP server, on the same host only.
- **Two MCP servers with the same name,** which only an older app can save: the newer one is not used. If the older one is removed, the newer one starts to work, and gets the same tool names if its name is plain as typed.
- **Sandbox on Linux:** an agent can change the permissions and times of any file of the person whose path it knows, Runtime's own included, and can see names and sizes. It cannot read or change their contents. It can so let other accounts on the machine in, if the folders above allow that, or stop Runtime from working. Linux's file rules do not cover this, and refusing `chmod` would break ordinary work. Runtime closes its own two folders to other accounts again when it starts.
- **With the whole machine open to changes,** an agent can also change a program that prints a login, or what it loads. Runtime then runs it outside the sandbox at the next start.
- **Sandbox on kernels before Linux 6.12** (from `nono`'s own check, not tested on a newer one): an agent can stop other programs of the same user, Runtime included. A separate agent user avoids it.
- **Open ports** in a policy also let the agent reach this machine's own services on those ports.
- **A file inside an allowed folder,** such as `.env`, cannot be hidden from the agent on Linux (from documentation, not run).
- **Sandbox rules for sites:** a read-only site is open on port 443 only, and a login needs an address with a name, not a bare IP address. A site named only in a command's rule can also be reached by the agent, without the login, when other sites are asked about or the local network is on.
- **With the whole machine open to an agent,** folders above a hidden one, such as the home folder, can only be opened by name. The agent cannot list them, or add or remove anything directly in them.
- **A question from the sandbox** can stay open for up to a day after the agent stopped waiting, because `nono` does not notice.
- **`runtime_proxy`** reads requests whole, up to 64 MB, and drops headers outside a fixed list. A provider that lets a request choose its model in a field we do not know could get round the limit on models.
- **OpenCode 1.19.6 out of usage:** its command line writes the reason to its own log and keeps waiting. Over ACP a test turn got no message within 40 seconds, probably for the same reason. The chat shows as working until someone stops it, and Runtime does not move it to another account.
- **Real agents tried so far:** Claude Code and Vibe. Each continued a chat after `runtime_server` restarted, and remembered a word from before. OpenCode 2.3.0 from the Nix package answered one message in `chats_app`, with a free model and no login. Codex has not been run, because it is not signed in on the build machine.
- **A control plane node that was off** while another joined and then led refuses that leader until a machine it knows leads (from the code, not tested).
- **Relays:** without one, machines find each other only on the same local network. Each machine chooses its public relay for itself, so one that reaches our relay and one that reaches only a public relay do not meet, unless they share a local network.
- **A refused machine** that knows a machine's key may still learn its network addresses, because `iroh` exchanges them before we can refuse.
- **Every machine stays connected to every other.** That is fine for a handful, and not tried with many.
- **If both keeper processes of a chat are killed at once,** a child of the agent that also cleared its environment stays running, and the next keeper cannot find it. On macOS any child that left the process group does.
- **If the machine goes down,** the agent's last lines can be missing. One forced disk write took 146 ms on the build machine, so entries are not forced to disk one by one.
- **A stop can be lost** if the server and the keeper both die right after a person stops a message the agent has not accepted yet. The message then runs.
- **When a chat's log cannot be written,** such as on a full disk, only the server's own output says so. The chat shows its last status until the next command.
- **Nothing limits restarts** when a turn itself gets the keeper killed, for example by using up the memory. Each restart uses the account again.
- **An idle agent is stopped after 30 minutes** without a new log entry. Whatever it left running in the background, and that logs nothing, ends with it. The server cannot tell that something still runs.
- **Turning "Move chats when a machine goes offline" off and on again** while a chat's machine is gone means that chat no longer moves by itself. A person has to move it.
- **A deleted chat can return empty.** If a device sends "create this chat" again after every machine has forgotten the deletion, the chat starts anew with only the message sent again.
- **`chats_app`** has no screen for the options of a harness itself, and always loads a long chat from its start.
- **Unsent messages in `chats_app`** survive closing the app. Killing it, or a power cut, can lose the last ones if the disk had not taken them yet and Runtime had not either. A slow disk can delay the window from opening, and keeps the process running for a while after the window closes. With two windows open, a discarded message can come back.
- **A new chat deleted elsewhere** just after `chats_app` closed is started again when the app reopens, because Runtime does not remember deleted chats.
- **A message the agent turned away** can disappear from `chats_app` in rare orders of entries, until step 4 adds the reason to the log.
- **Apps on `runtime_connect`** can show old and new entries mixed, if the connection drops just as entries are taken back. If one app answers a permission request with an error, the request stays open for the others.
- **Permission requests an agent makes itself** reach an app for about 30 ms before Runtime's own answer cancels them, so they may flash or notify. Step 4 marks Runtime's own approvals in the log, and `runtime_connect` then passes on only those.
- **In ACP version 1,** Zed shows no stop button when a chat is opened during a turn, because that version cannot say that a turn is running.
- **Tried in Zed 1.33.0** with `acp_mock` as the agent: prompts, tool calls, stop, questions, a killed server and a closed window. Not tried there: ACP version 2, listing older chats and real agents.
- **A chat whose first entry a machine cannot read,** because its version is older, cannot be copied to that machine at all.
- **Copying a chat that went on elsewhere** reads the whole chat while other chats wait to write. How long that takes has not been measured.
- **After entries are replaced** (a machine that was cut off had written them), an app connected through `runtime_connect`, such as Zed, keeps showing the old ones, because ACP cannot take them back. The new entries follow.
- **After a sudden restart** a machine can take about five seconds longer to be let back in.
- **A machine that is offline while the relays change** knows only the old ones. Keep an old relay running until every machine has been online once.
- **A relay's certificate must be publicly trusted:** by its source, `iroh` refuses a self-signed or private one.
- **Anyone who knows a relay's address can use it.** They cannot read what others send through it.
- **Join codes start with `2.`.** Older versions refuse them.
- **The mesh is not tested** with relays over https, a relay behind a reverse proxy, or two real computers.
- **An agent's own words about a failure** are logged with anything that looks like a key replaced by "[hidden]". This goes by the look of the text, so it can miss a key or hide a harmless ID.
- **MCP sign-in** has to finish on the machine that started it.
- **A tool denied while its server is being connected** still runs for that one call, because the rule is read before the connection opens.
- **An address without an MCP server** is still tried again, at most a minute apart, because a proxy can answer 404 while a server restarts.
- **The record of MCP calls** does not wait for the disk, so a power cut can lose the newest entries. Old entries are never removed.
- **Chats of one group share a connection** to each MCP server, so a server that keeps state, such as a browser, can mix them. Groups never share one.
- **Copying a chat's folder with git:** a repository owned by another user is refused. Repositories with Git filters (such as LFS or git-crypt) or SHA-256 names, and folders that Git ignores, are not copied. Of a file's permissions only "executable" is copied, and a separate push address of a remote is dropped without saying so.
- **On a disk that tells upper and lower case apart,** with Git's `core.ignoreCase` on, a new file whose name differs from a tracked one only in case is neither copied nor named as missing.
- **A pipe that takes a file's place** while Git reads a folder can hold the copy up for ten minutes.
- **`Follow` after two rewinds in a row** can leave a client waiting, and one that asks for the newest entries can hear of a rewind that did not happen. No app in this repository is affected.
- **Each start of an agent** reads the chat's whole log, to find the options a person changed. This has not been measured on long chats.
- **The Nix package** was tried on a virtual Wayland screen with a software graphics driver, on a machine that does not run NixOS. A real desktop, a real graphics card and mouse clicks were not tried.
- **A command that runs whatever it is given,** such as `env`, can start other programs through the system's loader. They stay in that command's own sandbox, with its folders, sites and login.
- **A program with files outside the usual system folders** needs them in its rule, such as `/usr/local/go` for Go.
- **A rule for a site's name** does not hold for its bare address when the local network is on.
- **A login that comes from a command** is not compared with what the chat may read.
- **An agent that keeps reading its reply slowly** can hold up the stop of `runtime_proxy` for as long as the reply lasts.
- **A site that breaks a connection** looks to a sandboxed command like one that ended it.
- **The key for a provider** is in the agent's environment. If a harness hands its variables to its commands, a command that prints them puts the key in the chat's log. We do not remove it, because messages are passed on byte for byte. The limit is that the key is a pass for one chat.
- **`CODEX_CONFIG` and `OPENCODE_CONFIG_CONTENT`** in the server's environment are replaced when Runtime sets a provider or turns web search off.
- macOS is not tested. No Mac was available.
- **Ledger file:** only one program can open it, held by a `.lock` file beside it. The same file reached through a symlink is not noticed.
- **Moving a chat:** if moving chats is switched off and on again while a chat's owner is dead, a person has to move that chat.
- **Starting a ledger over:** chats of the other machines keep their old owner until someone moves them.
- **A chat that waited on an agent's permission request** when Runtime was updated to step 4 shows Working instead of Waiting until the server answers the request.
- **Vibe tells models apart by name only.** If a person's own settings have a model of the same name on another provider, choosing it in a running chat leaves our provider. A restart of the agent puts it back.
- **"Ask" for MCP tools** relies on the machine that runs the chat, because it passes on the person's answer. A worker that has been taken over can approve its own calls to such tools. It cannot use a denied one.
- **Signing in to an MCP server** can be finished only on the control plane node where it was started. No real server has been tried, and no real agent has used a tool yet.
- **The list of MCP calls** holds the calls that one control plane node recorded.
- **An MCP server that is a program** runs once on every control plane node.
- **An agent that started without tools** gets them with the next message, when it is started again.
- **A program with a command rule** cannot reach the chat's MCP tools.
- **A removed machine that lies** can keep an arbiter that was away from finding its leader, with a false member list or with a very high term, which openraft saves to disk. If a control plane node was removed while the arbiter was off, that node can also tell it relays until the arbiter has the new member list, and the arbiter saves them.
- **An arbiter that was away** may briefly connect to a machine whose addition was never agreed. Using only agreed lists could leave it unable to find the leader.
- **Moving a chat that has a policy:** the session goes along only if both the old and the new agent have a policy. Otherwise the chat starts from a summary. For OpenCode, the copying runs in the sandbox.
- **Signing in for chats with a policy:** each account needs one more sign-in on each machine, because these chats never use the harness's own login. Claude Code, Codex and Vibe reach their sign-in page or code in the sandbox, but no sign-in has been finished there yet.
- **Chats with a policy share the login folder of their account.** They can read each other's sessions there, also when their policies differ. They can also leave skills, plugins and settings there, which later chats of the account load.
- **With Claude, the commands of a chat can read the login of its account,** and change it, because the agent renews it in that folder.
- **The provider's own site is always open to a chat,** so a command in it can send data there, also with another person's key. This is from the code, not tried.
- **Connectors of a Claude account** are off in chats with a policy. They would give the chat what the person connected there.
- **A chat without a folder that is older than the sandbox** becomes isolated at its next start and goes on from a summary.
- **Policies need Linux and `nono` 0.84.0.** Without them, a chat with a policy pauses and says what is missing. That includes chats without a folder, unless their group says otherwise.
- **A network made before the sandbox** has to be made again: its group settings lack the policy for chats without a folder, and there is no code that reads the old form.
- **A folder named in a policy** has to be given by its own path. If it is a link, or lies behind one, the chat pauses and says where the link leads.
- **A chat with a policy cannot work in a folder that holds Runtime's own files,** such as the home folder. It pauses and says so.
- **A chat has at most 16 connections to its tools** at a time. More wait.
- **If the ledger's leader changes while an MCP login is renewed,** two control plane nodes can renew the same login, and the server may then ask for a new sign-in.
- **An MCP server that repeats part of its own address without the host:** only parts of 8 characters or more are hidden in error texts, since shorter ones such as `mcp` are ordinary words. What a tool returns is passed on unchanged.
- **OpenCode 2 in a sandbox** gets its port through a variable of Bun's that is not documented. Run the test `sandboxed_opencode` before raising its version. Only 2.3.0 is tried.
- **OpenCode under a policy** reaches its own service, OpenAI, Anthropic and Mistral. Another provider needs its site in the policy.
- **Looking for logins while someone signs in** to the same sandboxed login uses one private folder for both. Not tested.
- **A program that an agent starts in a session of its own** can stay running after Runtime looked for the agent's login. It stays in the sandbox.
- **A session over 256 MiB** is not copied (proposed). The chat starts with a summary.
- **On an API provider,** an option that could leave the provider cannot be changed in a running chat. One that the agent first reports after its setup is not caught.
- **A removed arbiter** is not told so, and cannot read which machines were removed. It says "Not voting" once it has heard no leader for 5 seconds.
- **A replaced secret can stay on a voter's disk:** if emptying its write-ahead file fails, it tries again every minute and reports nothing.
- **Not tested in the ledger:** a first copy that takes longer than 5 seconds to send, and the limit of eight answers at once for each machine that the arbiter keeps.
- **A power cut while a moved session is written** can leave part of it, because its folders are not synced to disk. Several Codex files for one session are not told apart.
- **A chat's folder is copied while a turn runs and after it.** What a person changes in the folder of an idle chat is not copied until the next turn.
- **A session is saved only when its agent ends.** If a machine is lost in the middle of a turn, the chat goes on from a summary.
- **A prompt counts as saved after at most 1 second,** even if only the machine it was sent to has it.
- **A group that allows no control plane node** gets no copies and no moves.
- **What a lost machine still wrote** stays on that machine only.
- **Starting a chat in a network** needs a majority of the control plane.
- **An older copy can win a move:** if the machines with the newest copy of a chat's folder go offline before the new owner asks for it, an older copy on another machine is used.
- **A chat that never had an agent** and is taken over from a lost machine continues in a copy of its folder if that machine comes back.
- **Leaving a network** is refused while a running agent cannot be stopped.
- **Two subscriptions of one harness on a machine:** each has its own login folder, and a person signs in there once on each machine. The harness's own login counts for an account only if the network has exactly one subscription of that harness, so adding a second one asks for a sign-in (proposed).
- **A new login folder** starts without the person's own settings, instructions, skills and MCP servers for Claude Code, Codex and Vibe. OpenCode keeps them.
- **OpenCode is never shown as signed out,** because it offers free models without a login. It also uses provider keys from the server's environment, such as `ANTHROPIC_API_KEY`, whichever account is chosen. Programs it runs see the changed `XDG_DATA_HOME`.
- **The line about another version of an agent** can come or go up to 10 minutes after an update of the agent. It is missing if the agent does not tell its version within 20 seconds, or is started by a tool that needs the real home folder. It is never shown if the machine that the app is connected to has an older Runtime, because its list does not say which version it was made for.
- **Vibe's key** is a plain file in the login folder, which only the machine's user can read.
- **The login folder** of a deleted account, or of a network the machine left, stays on disk.
- **A running agent keeps its login** until its next start, also after someone signs in to the account's own folder.
- **An agent that is not installed** has one entry in the list, not one for each account.
- **Not tested with login folders:** two real accounts of one harness, whether Codex accepts the encrypted reasoning of another account, and Vibe on a machine with a keyring.
- **Waiting for a person's answer** to an MCP call is limited to 65 minutes in Claude Code and OpenCode, and Claude Code's limit also counts for the person's own MCP servers. Both waited an hour in a test.
- **A model that a person chose in a running chat** wins over the model of the route, also after the chat changed account because of usage.
- **A new sign-in or a newly installed agent** is noticed within 10 minutes, or at once when an app lists the agents.
- **A server that stops while it hands over a nearly full account** can leave that turn ended as "Stopped". The person has to send the message again.
- **Not tested in moving chats:** a machine that lags behind the ledger during a move, and the 256 MiB limit of a message between machines.
- **Machines of one network on a crowded local network:** without a relay, they can take longer to find each other again after a restart, the more machines there are. They keep trying. Joining is not affected. Not measured.
- **On a very slow disk,** a change to the network, such as letting a machine in, can fail with "Not enough control plane nodes can be reached", although only the disk is slow. Saving it is limited to 10 seconds. On the build machine, 5 of 75 network tests failed this way during other builds, and 0 of 75 with their data in memory.
- **If the old port of `runtime_proxy` is taken** when it starts again, it uses another one after ten seconds. Agents that are running then cannot reach their provider until they are restarted.
- **API accounts:** an app cannot list the models of one yet. No real agent has been tried with a real provider.
- **Removing an account** removes its key in a second change to the ledger. If the server stops or the control plane loses its majority between the two, the key stays in the ledger.
- **A policy cannot name a folder inside Runtime's own data or runtime folder:** the chat pauses.
- **Gradle in an isolated chat** stops with "Could not determine a usable wildcard IP for this machine", because `nono` refuses UDP and Java then cannot list the network interfaces. It works with a policy that sets the internet to any, allows the local network and open ports, and has no command rule with sites or a token login. On Ubuntu and Debian, Java itself also stops with "Error loading java.security file", because its settings are in `/etc/java-<version>-openjdk`, which the policy closes.
- **pnpm keeps its locks in one folder in `/tmp`,** which chats that may change files share with each other and with you. A chat can make other installs wait or fail, or remove a lock that is in use. pnpm follows no link there and writes nothing to a lock.
- **Claude Code's own `settings.json`** can set environment variables, and so can turn usage data on again after Runtime turned it off.
- **Two machines that change the same settings** within a short time: the later change replaces the earlier one without a warning, unless the client says which values its change is `based_on`. A server of an earlier version ignores what its own client says there. That also holds for the first setup of the backup.
- **Moving a chat's folder** packs its Git history one more time first, to find out whether all of it can be read. A chat with a policy that moves back sends its whole history once.
- **A backup does not accept every storage address.** Google Cloud Storage and Swift are refused, and so are unusual `rclone` addresses.
- **A folder that cannot be read whole** is left out of a backup, and the server prints the reason. After a restore, that chat can be read but not continued (not tested).
- **Snapshots of a machine that is gone** stay in the repository until you remove them.
- **Machines on different versions** may not read each other's reports, and then do not know each other's agents and usage until all are updated. That is so between this version and the ones before it.
- **A chat that sees more than its own folder** is started again, up to ten times, if a folder that Runtime just found disappears before `nono` opens it. After that the error says "Cannot open Landlock rule path". Send the message again.
- **A chat that is stopped within a few milliseconds of its agent's start** ends the agent without asking it first, because `nono` 0.84.0 does not pass the request on yet.
- **A chat whose folder was deleted** does not get it back while the chat stays on the same machine. With a chosen folder, the chat says which folder no longer exists, and goes on once you have restored it. A chat without a folder of its own goes on in a new, empty one without saying so. A folder is copied only while its chats can go on at another machine, when a chat moves, or when a backup runs, so with one machine and no backup there is no copy. A copy lies in `copies/<chat>` in Runtime's data folder, as a bare Git repository (`refs/runtime/copy`), and can lack files that were committed in the project's own repository. Runtime has no command to restore it. This is from the code, not tried.
- **A chat keeps the route it started with,** also when it started on its group's default. If that route is deleted or taken from the group, the chat keeps its message and waits until a person chooses another.
- **A route that a person chooses while a turn runs** is not tried by itself if that turn then fails and its agent goes on running. The chat shows the failure, and messages that wait go out on the new route once the person writes again or the agent ends. If the server stops after the agent ended and before the next one starts, the chat can stay failed until the person writes again.
- **A group whose chats with a folder are Isolated** cannot be read by an older machine, and an older `chats_app` shows its chats under No Group. Update every machine first. The same holds for a route with free models, and for a chat that left a model that was not offered.
- **In a Git worktree,** the notice that Git does not work in a chat names the folder that the worktree's `.git` file leads to. An agent can change that file, so the notice can show a path that the agent chose, and whether it exists. It shows no contents.
- **Under a policy that opens only the chat's folder,** Git does not work in a worktree or a subfolder whose repository is outside that folder. Use a folder with its own clone, or a policy that opens the repository. This is from the code, not tried. A chat in a worktree says so when it starts, a chat in a subfolder does not.
- **Git in a chat whose policy closes your own Git settings** gets a file with only your name and email address, because Git stops altogether at settings that it may not read. So commits are not signed there, and Git LFS, aliases and login helpers from your settings do not work.
- **An agent can change the Git settings in its own folder.** Git uses those settings outside the sandbox when you run it there yourself, or when a chat without a policy does. Look at them first if you do not trust what ran there. Runtime itself never runs a program that such settings name.
- **An agent can leave other files in its folder that run something later, outside the sandbox:** hooks in `.claude/settings.json`, `.envrc` for direnv, and tasks of an editor. Look at them before you open the folder with such a program, or start a chat there without a policy.
- **Where a machine has no user namespaces, a chat can see the command lines of the person's other programs.** Do not pass a password or token as an argument.
- **Claude's login can be read in a chat,** also under a policy, because Claude Code renews it in its own folder. The logins of Codex, OpenCode and Vibe stay outside the sandbox of a chat with a policy, and the agent gets a placeholder. Each account keeps two logins per machine: one for chats with a policy, one for the others.
- **After the update from 5fc4b27,** a login moves out of its old folder only when no agent there uses it. Until then, new chats of that account can read it too, and say so. If turns on one account always overlap, it does not move.
- **A chat with a policy on an API key or free models** has a folder of its own for settings and sessions. An older chat takes its session along, except with Vibe, where it goes on from a summary. Anything else the agent kept in the shared folder stays behind.
- **Vibe renews a login only in its last 30 seconds,** so its requests can fail for up to about a minute.
- **A login that ends while the machine sleeps or the server is down:** the first request afterwards waits up to 45 seconds for the renewal. It fails if that takes longer, for example while the network is still off, or if tries had already failed after the login ended: the next one can then be 2 minutes away. Send the message again.
- **While a login that has ended is not renewed,** the requests of a chat that need it wait one after the other, up to 45 seconds each, because `nono` 0.84.0 asks for a login once at a time and does not remember that it got none. Requests to other addresses go on. This is from its source, not measured.
- **Signing out can take about 4 minutes** if the login is being renewed.
- **Starting a sign-in after a login could not be moved** and then cancelling it leaves chats with a policy signed out. Sign in again.
- **While a sign-in is open in an account's old folder** and its last agent there ends, new chats of that account and the list of agents wait until the sign-in is over.
- **Signing out deletes a login that was left in the old folder,** but does not end it at the provider. If one of OpenCode's databases there is broken, all of them are deleted with their sessions, and those chats go on from a summary.
- **OpenCode's Console sign-in** is refused in chats with a policy.
- **OpenCode's automations** are off in everything that Runtime starts. Only a file of the machine's administrator, such as one in `/etc/opencode`, can turn them on again. From the source of 2.7.0, not tried.
- **What OpenCode may do with other sessions:** Runtime denies its agents to write to, stop or move another session, also through `opencode://` addresses. An agent file in the project or the person's home, such as `.opencode/agents/build.md`, can allow this again, and any tool that Runtime switched off. A chat can write such a file itself. The sandbox of the chat that uses the file still holds. From the source of 2.7.0, not tried.
- **Claude Code's scheduled tasks and messages from other sessions** are off in chats. Its `/loop` and timers do not work there either. The settings that turn them off outrank those of the person and the folder, and only the administrator's outrank them. Messages between a chat and its own subagents are not affected. From Claude Code's documentation, not tried.
- **Variables in Claude Code's settings files** no longer replace what Runtime decides: usage data, automatic updates, time limits, subagents, commands in the background, when a chat is shortened, and the model and address of a provider. Runtime gives those in the session's own settings, which only the administrator's outrank. What Runtime leaves open, such as usage data once a person allows it, a settings file can still set. Programs that run outside a chat, such as a login, get only the environment, so a person's own settings file still wins there. From Claude Code's documentation and the code of claude-agent-acp 0.120.1, not tried.
- **Tasks that a chat saves in `.claude/scheduled_tasks.json`** can still run in a Claude Code that a person starts in that folder themselves, outside any sandbox. A command in a chat can write that file. From the documentation, not tried.
- **Chats that share a login folder** can change each other's sessions there with a command, because they can write to its files. So a command can put a message into the session of another chat, which then acts on it under its own policy: through OpenCode's database, or with `codex queue`. From the source of OpenCode 2.7.0 and Codex 0.180.0, not tried.
- **Plugins in the copy for an import:** OpenCode 2 no longer reads `OPENCODE_PURE`. The copy starts with an empty home and without the folder's settings, so only a plugin that the administrator put in `/etc/opencode` loads. It runs as the person, without a sandbox, and can read and change what they can. To stop it, the administrator has to remove it. From the source of 2.3.0 and 2.7.0, not tried.
- **OpenCode's own service** goes on with every session in its database that has an unfinished turn when it starts, and does not check whether another program is still working on it. A person who uses it next to Runtime with the same login can so get a chat's turn a second time, outside its sandbox. Runtime does not start this service. From the source of 2.3.0 and 2.7.0, not tried.
- **A Codex account at another address than `chatgpt.com`,** such as `gov.chatgpt.com`, gets no login there in a chat with a policy, and probably does not work. Not tried.
- **Namespaces and limits depend on the machine.** Without user namespaces, a chat can see which other programs run. Without a systemd user session, it has no limit on memory and processes. The chat says what is missing. If the check itself fails, the next start of an agent repeats it and can take up to 3 minutes longer.
- **A machine that is too busy twice in a row** can count as one without namespaces until the server restarts. The chats say that they run without them.
- **The policy page does not show which machine enforces what.** Only the chat does.
- **The agent of a chat without a policy could reach the chat's desktop past a person who took it over,** because it runs as the same user without a sandbox.
- **An agent whose policy allows containers, or a command that uses the SSH key agent,** could also get past a person who took over the desktop.
- **The desktop of a chat with a policy** does not start on a machine without user namespaces. Each program that Runtime starts there gets one connection to the screen, so a second program from the same terminal gets no window.
- **When a chat is asked to end,** its network filter ends at once. In its last 5 seconds the agent can still write files, but has no network.
- **A chat's folder that is mounted on first use** may be refused the first time. Send the message again. Not tried.
- **The check of a chat's folders** compares what was opened, not the folder under it where it is mounted. To misuse that, a chat would have to rename a folder above Runtime's files, which no policy opens. This is from the code.
- **Copying a folder that is stopped by force** while `bubblewrap` starts can leave one process and its mounts behind.
- **A chat that may change the whole machine** can only read `/sys`. It does not start if a folder beside the data of Runtime holds about 1,000 entries or more, because `nono` then runs out of open files.
- **`Event::ToolAllowed` is never written.** The server reads what a person allowed in a chat from the recorded question and answer, so `State::allowed_tools` stays empty.
- **A chat with an unknown kind of folder** gets Isolated if its group has two different policies. Isolated allows changing files in the chat's folder and web search, up to 8,192 MB of memory and 2,000 processes, also if one of the two policies is stricter there.
- **A worker can answer the approvals of any chat,** as `coherence.md` allows. A worker that has been taken over can approve what another chat asks.
- **A worker cannot lift the machine limit of a chat and keep the chat's own policy,** also if that policy is Isolated. A machine that can change settings can.
- **An agent without a sandbox runs as the person who started Runtime.** It can use the socket as a window does, approvals included, and read Runtime's files with the logins and provider keys in them. Choose a policy for the group if you do not trust its agents.
- **A chat of a worker in a group without a sandbox** can move to a control plane node and runs there without one, because the group's setting decides. Choose a policy for the group if you do not trust the worker.
- **Removing a machine** also removes the choice of it from every chat. A policy that a chat chose with that machine stays only if a machine that can change settings saved it. An Isolated that a worker chose goes, so the chat follows its group, also if the group has no sandbox.
- **A chat without a chosen machine** still waits if its removed machine was still asked to stop, or keeps working offline.
- **A chat last used by an earlier version** continues in a copy of its folder once when another machine takes it over.
- **While control plane nodes have different versions,** an older one drops a chat's own machine and policy when it changes the chat. Update every control plane node before you use them.
- **A deleted record of an app** can appear again for a moment after a failover to a node that is behind.
- **A chat whose copy was not finished before a restart** is copied again only once somebody opens it. The same goes for the copies on a control plane node that joins later.
- **A chat that was imported** keeps a task in the server until the server restarts.
- **An app may hear late that its store is out of reach,** if the leader loses the other nodes.
- **An app gives tools to agents** only if it is installed on the control plane node that serves the chat too.
- **An app on an older version** looks like one that does not answer a channel.
- **The number of channels of one connection** has no limit.
- **After an app's server restarts,** a signed call can be repeated within the same second.
- **`runtime_client`'s `pretend()`** does not close the channel of a slow reader, as Runtime does.
- **A chat cannot move** while the question for one of its commands is open. The question ends after 10 minutes.
- **The terminal type of a command that an app runs** is always `xterm-256color`. Each prepared command leaves a small folder until the next one is prepared, at the earliest after 10 minutes.
- **Vibe and OpenCode get a chat's instructions** before the first prompt of each agent process, with a user message's priority. Each restart adds a copy to the session, the keeper's journal holds the text, and the agent's own chat title is not used.
- **`openraft` 0.10.2 keeps only the place of a snapshot that it builds,** so the ledger builds it without rows and reads them when they are needed. A node that was away for more than a minute or two gets the whole ledger again, which may take up to 300 seconds instead of 60.
- **Runtime settings show the network ID and public key** for a server only once it declares that it offers instructions, or if it sent some before.
- **Instructions of Mycelium Artefacts** need Mycelium Artefacts v0.1.6 or newer. With an older one, chats keep the last saved instructions and get no updates.
- **A change of settings is compared by value, not by version.** If its answer gets lost and somebody sets the old value back within the retry, about 10 seconds for each node asked, the retry applies the change again.
- **A form of the Runtime window** that is opened while an earlier change of the same window has no answer yet is refused if that change fails. What was typed stays.
- **Adding an account** can be refused as changed by somebody else if saving its key failed, taking the account back failed too, and its name is then changed. Close the form, start again, and delete the first account.
- **Only older control plane nodes in reach:** a change that says what it was based on is refused with "Not enough control plane nodes can be reached". Update a control plane node first.
- **A refused API key** of a provider that shows its models to any key stays refused until it is entered again.
- **Fields of a newer version** are kept in the records of Workspaces and Swarm, but not inside their lists, such as the steps of a workflow or what an agent waits for. A to-do list, a flag, a walkthrough, a request for a secret and the sign-in to Artefacts are replaced whole.
- **A removed machine that was never told to stop** can go on running a chat that another machine has taken over.
- **Codex sends a project's `AGENTS.md` to the provider** also with folder instructions off: `codex-acp` 2.13.0 puts it in its request for a title. The chat itself does not get it.
- **A call can ask twice** when the group's rule for an app's tool is Ask and the app answers `AskFirst`: once for the rule, once for the app.
- **An answer to `AskFirst` counts for one call** only once the control plane node and the chat's machine both have this version. Until then "Allow for this chat" also covers the later calls of that tool.
- **A chat that still waits for the control plane to add it** says nothing about it after `runtime_server` restarts.
- **A login for `gh` or `glab` that is only an environment variable** counts for another server than github.com and gitlab.com only if `GH_HOST` or `GITLAB_HOST` names that server too. Without it, Workspaces says that the program is not signed in there, because `gh` would otherwise send the token to any server.
- **With an SSH remote, a GitLab whose website has another host name or a port of its own** counts as not signed in. Stack then shows no pull requests, or that the login is missing.
- **In a merge request on GitLab, a line of a code block that starts with `/`** shows a backslash before it, which keeps GitLab from running the line as a command.
- **An assistant whose chat was deleted** gets another chat when it is next used. Its record then has a form that an earlier version of Workspaces cannot read. A machine with such a version does not show the assistant and cannot message it, and does not treat it as deleted. Update Workspaces there.
- **A search in the chats covers only the machine it is made on.** On a worker it does not find chats that only other machines hold, as the list of chats does not show them there either.
- **A search finds text without spaces,** such as Chinese and Japanese, only by the start of each run of characters.
- **A secret that somebody writes in a message** can be found by a search, like the rest of that message.
- **A search shows at most three finds of one chat,** the newest first and not the best first, and an extract shows only what is near the first match.
- **After a machine joined another network,** a person's search finds its chats from the network it left only if they were in No Group, although the list still shows them all. An agent never finds them.
- **An agent on a worker** searches the chats of the control plane node that answers it, not those of its own machine.
- **An import copies the sessions of Codex, OpenCode and Vibe** before it reads them, because each of them writes beside its sessions when it starts. The copy needs as much free space as the sessions, and 1 GB more. Claude Code is read in place.
- **OpenCode keeps its logins and its sessions in one database,** so the copy for an import holds the logins for a moment, in a folder that only the person can open. They are deleted before OpenCode starts.
- **Sessions of an older OpenCode** were tried with a made-up database only. If ours lists none although there are some, the import says that it cannot read this version.
- **An imported chat of an agent has one time for all its messages,** the time of the session's last use, because the agents do not give the time of each.
- **A session that went on after its import** counts as "Already here and different" when it is imported again.
- **The result of an import names only pictures, files, queued messages and tool outputs.** Other things that are left out, such as how many tokens an answer took, are not named.
- **A group that an import makes** is on the machine that imports. Its icon and colour are the first ones, because Mycelium's are not read.
- **A chat whose group Mycelium does not list** shows under No Group, but is not imported.
- **An import holds one whole chat in memory,** pictures included, and there is no limit to its size.
- **A login for an import can live on for up to a day** in Mycelium if Runtime is killed, or if Mycelium does not answer when the login is ended.
- **A token count is what the agent says, and can be too low.** Claude Code gives none for a turn that failed, and OpenCode and Vibe give none for a turn that ended with an error. OpenCode leaves out its subagents, and so does Codex. Claude Code leaves out its subagents in the first turn of a resumed session. Such a turn counts as not reported, or with the part that is known.
- **What an agent used for a turn that goes on** with another agent is counted at the end of that turn. It is lost if the server stops before that, or if the machine that the turn goes on on has an older version. It is also lost if the agent does not end its turn within 10 seconds of being asked, and always when Claude Code goes on with the same session: it is then ended without a cancel, because a cancelled session tells the model to stop and wait for the person. An answer that was half written is often not counted, see Odd problems.
- **A window of Memories that says nothing for 2 seconds** is served as one from before Mycelium Runtime `d265edd`, which waits for the server to speak first. This goes once `d265edd` is installed on every machine.
- **An app that was disconnected from Memories on one machine** can still save on another until the record arrives there.
- **Two machines that import the same memory from Mycelium at the same time** make two of it, so an app imports over one connection at a time.
- **A `runtime_proxy` that is named by a script,** with `--proxy`, is replaced once by each server that starts, because the program that runs is another file than the script. It finishes its replies first.
- **What a control plane node cannot read of a report** from a machine with a newer version is missing in what it tells the others too, so they do not know it either, even with that version.
- **An old `runtime_proxy` is stopped before the new one is known to start.** If the new program cannot run, agents that are running are left without a provider until it can.
- **An app cannot give an agent** `SHELL`, `USER`, `TMPDIR` or a variable that starts with `GIT_` or `MYCELIUM_`, beside those that Runtime or the agent itself uses. A chat of an app that does so does not start.
- **A secret saved before Workspaces used the shared list of names** can have a name that an agent refuses. The chat does not start on that agent until a person removes the secret, and says which one it is. A chat on free models also refuses names that end in `_API_KEY`: there only the error in the chat says so.
- **A goal's usage limit** is not checked while the account reports no window with a length, or before the chat's agent has started for the first time. The goal goes on and says so.
- **A request of another version without a readable number** is ignored by the servers of Workspaces, Memories and Swarm, and the window is not told. An app that cannot read the answer of a newer server still waits.
- **A machine with a version from before Mycelium Runtime could tell harmless settings from others** does not report which agents it cannot start. The router can still send a chat there, where every unknown setting stops the agent.
- **An agent that has to be replaced while a new setting keeps it from starting,** for another account or changed tools, is ended first. The chat is then paused, or goes on on another machine.
- **The operator of an arbiter's server** learns the addresses of the network's relays, although the arbiter cannot read the ledger.
- **An arbiter that is off or cut off while the relays change,** and that no node reaches directly, keeps looking at the old ones. If it was last told not to use public relays, it does not come back through them. To get it back while an old relay still runs: 1. On the Network page of the settings, press "Add node", choose Relay, enter the address of the old relay and press "Add relay". 2. Press "Connection order", move that relay to the top and press Save. 3. Wait until the arbiter shows as online, and one minute more, in which it is told the relays. 4. Remove the old relay again. If no old relay runs any more and the arbiter was last told that public relays are allowed: in "Connection order", note the relays, remove them all, switch on "Use public relays" and press Save. Wait as in step 3, then add the relays again. Otherwise remove the arbiter from the network, and let it join again with an empty folder.
- **An arbiter in a network without public relays** goes on contacting the relays of its join code after they were removed from the settings, as a way back. Such a relay cannot read traffic, but it learns the arbiter's key and address, and the keys of the machines that the arbiter looks for.
- **An arbiter that is put back to an older version,** and cannot read the relays that the newer one saved, uses public relays until it is told again, also in a network that does not allow them.
- **Tools that an app offers only to some chats** follow the tags that the chat had when its agent started. If the chat's machine runs an older Runtime, which does not send the tags, the tool is still listed, and Workspaces takes 10 seconds to refuse it in a chat of another app.
- **The Calls page can name one node although it shows the calls of several.** This happens if the newest calls came from all nodes, and only a node with an older version is left to answer for older ones. The page then says "Only calls of" that node "are shown".
- **The calls that a removed control plane node recorded** are not in the list, because only the nodes of the network are asked.
- **Two control plane nodes that replace a sign-in of the same MCP server for the first time, at the same moment,** can lose one of the two old logins. That connection then stays at the server, and nobody is told. A person removes it there.
- **A control plane node with an older version that changes the address or token of an MCP server** does not follow the rules for replaced logins. After a new address it does not keep the login that was in use, so nothing ends it at the server. After a new token it leaves the login in use, and if that came from a new sign-in, newer nodes go on with the login and ignore the token. If it removes the server, the logins kept by newer nodes stay in the ledger. Update all control plane nodes first.
