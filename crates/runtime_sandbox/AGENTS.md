# runtime_sandbox

Owns: turning a policy into a `nono` profile, starting the pinned `nono` with
it, and the network filter behind it.

Refuses: knowing about groups, ACP, or which policy applies. It never skips a
rule: one that it does not know or cannot enforce stops the start and is named.

Depends on: no runtime crate. Its settings are its own JSON with the field names
of `runtime_access`'s `ChatPolicy`.

## Use it

    runtime_sandbox run settings.json -- agent --its-arguments

Its caller holds the agent's own input, output and exit code, and a request to end
reaches the agent. Start it only for a chat with a policy.

    {
      "nono": "/path/to/nono",
      "bubblewrap": "/path/to/bwrap",
      "folder": "/the/chats/folder",
      "private_folder": "/for/this/chat/alone",
      "hidden_folders": ["/runtimes/data", "/runtimes/sockets"],
      "programs": ["/usr/local/bin/runtime_server", "/usr/bin/git"],
      "approvals": "/runtimes/sockets/chat-1.sock",
      "display": "/runtimes/sockets/chat-1.wl",
      "harness": { "read": [], "change": [], "environment": [], "sites": [], "ports": [],
                   "logins": [], "git_certificates": [] },
      "policy": { ... }
    }

- `folder` and the folders in `harness` may be inside a hidden folder, and only they
  are then opened. They may not hold a hidden folder or be in `private_folder`. Every
  other folder in the policy must be apart from the hidden ones, so name whole folders
  in `hidden_folders`: what appears in them later is hidden too.
- `private_folder` is a full path. It is made if missing, and can be deleted once the chat's agent
  has ended. Keep it in memory, such as in `$XDG_RUNTIME_DIR`: `nono` waits for
  its own files to reach the disk, which made starts take up to a minute on a busy
  machine.
- `display` may be left out. See "Desktop".
- `harness` is what the agent program needs whatever the policy says: its login
  folder, its provider's site, and the port of `runtime_proxy`.
- `folder` and the folders in the policy must be real paths without links, and may
  not hold Runtime's programs. A path in `harness` may be a link, but not one from
  outside a hidden folder into it.
- `nono` must be the full path that the server found once, not one it looks up on the
  path each time, where an agent could put another program first.
- `bubblewrap` may be left out or null. Leave it out where `check-machine` says that
  the machine refuses namespaces: with it, such a chat does not start.
- `harness.logins` are the agent's accounts, each written like the `token` login of a
  command. The agent gets a placeholder in `variable`, and only the site in `address`
  gets the login, in the header it names. That site is open whatever the policy says.
  A program that prints the login gets 60 seconds, and is asked again after 10.
- `harness.git_certificates` are files with authorities for the agent's Git, such as the
  one of `runtime_proxy`. They count beside those in `GIT_SSL_CAINFO`, which Git would
  otherwise take alone. Where that is not set, the agent's Git settings have to name them.
  A command with a rule does not get them. A missing file stops the start.
- A secret variable for the agent alone, such as one of an app, goes into the environment
  of `runtime_sandbox` as `MYCELIUM_RUNTIME_GIVEN_` and its name, and changes nothing
  outside the sandbox. The agent gets it under its own name, whatever the policy says. A
  command with a rule gets it only if the rule names it, because it may have a login that
  the agent does not. The value is then in `private_folder` until the command ends. A
  name that the sandbox sets itself stops the start. A `PATH` replaces the whole path of
  the agent, so it has to include what the agent program needs, such as `node`.
- `policy` has every field of `tests/isolated.json`, the built-in
  `Isolated` policy of `runtime_access`. None may be left out.

- A folder that does not exist on this machine is left out. A rule that names a
  missing program stops the start.
- A command may read the system's programs and what they need, as the agent may,
  and its own rule's folders.
- A program outside the usual folders lets its command read the folder it is in. The
  start is refused if that folder holds a login or something of Runtime's.
- A command that runs what it is given, such as `env` or Git with an alias or a
  hook, runs it in that command's own sandbox, with its folders, sites and login. So
  give such a command nothing the agent may not have.
- A rule gives a command more than the agent has. It does not stop an agent that
  starts the same program by its full path, which then runs with the agent's own
  access and no login.
- A command gets the basic variables of the machine and those its rule names. The
  caller can set only the ones its rule names.
- A site that breaks a connection looks to a command like one that ended it.
- A command whose login cannot be read, such as when signed out, runs without it.

    runtime_sandbox check-machine --nono /path/to/nono --bubblewrap /path/to/bwrap

It starts a chat that does nothing and prints
`{"namespaces":null,"limits":null,"connections":null}`. A
sentence in place of `null` says for the person what this machine cannot enforce. Run
it as the server runs, because limits need a systemd user service. Where `limits` has a
sentence, a policy with a limit does not start. It fails without an answer if no chat
starts there now or the machine was too busy to tell, so try again later, and give it more than a minute.

## Questions

`approvals` is a socket the server owns, one for each chat. Each connection
carries one question and waits for its answer:

    {"site":{"host":"example.com","port":443}}
    {"login":{"command":"gh","method":"POST","address":"https://api.example.com","path":"/issues"}}

    {"allow":true}

Anything else, or a closed connection, is a no. If the sandbox hangs up first,
nobody waits for the answer any more. The server remembers answers.

## Desktop

The library starts a chat's desktop for Runtime. `DesktopLaunch::launch` returns the RFB
connection to the screen and a `DesktopGuard`. Dropping the guard, or the launch before it
is done, ends Sway and WayVNC. So does the end of Runtime or of the service between them.
It needs Sway 1.9 and WayVNC 0.9 or later, and the error says why a desktop did not start.

- Only Runtime gets the RFB connection. The chat's programs get the socket `display`,
  which Sway serves with a security context: what connects there cannot capture the
  screen, make up input or watch the clipboard. Copy and paste between its own windows
  works.
- With `bubblewrap`, Sway and WayVNC have their own processes, network and `/tmp`, and
  their other sockets are in there.
- Without `bubblewrap`, the desktop starts too, but nothing keeps an agent of the same
  user from its other sockets. The caller decides whether a chat may have that.
- Under a policy, the socket goes into `display` in the settings, and has to be in a hidden
  folder. The guard connects to it before it refuses Unix sockets, and gives the program
  that connection as `WAYLAND_SOCKET`. We do not open the path to the program, because it
  could then reach any socket of the person by swapping a path. So a second program that
  the first one starts gets no window. If the desktop has ended, the program starts
  without one.

## How it is built

- `nono` limits files, sockets, processes and commands. It sends all network
  traffic to our filter, because `nono` alone lets a listed site through when
  its name leads to a private address.
- The filter listens between ports 61000 and 65535, which no policy opens to an
  agent.
- The agent is started by `runtime_sandbox guard`, inside the finished sandbox.
  `nono` follows each path again after we checked it, so another chat could swap a
  folder for a link in between. The guard opens every folder itself without
  following links, and adds Landlock rules for exactly those. The agent gets what
  both sets of rules allow. A new folder that `nono` opens must be in both.
- With `bubblewrap`, the agent's `nono` runs in namespaces of its own. The agent sees
  only its own processes, and what it may not change is mounted read only, because
  Landlock does not cover permissions and times. The filter and the commands with a
  rule stay outside: in there, `root` owns nothing, so programs such as `ssh` refuse
  the system's settings. The filter finds a stand-in by the number that it has inside,
  and then checks its connection as always.
- `bubblewrap` follows paths, for what it mounts and for where. Another chat could swap
  a folder for a link in between, which would mount Runtime's data in this chat, or this
  chat's folder over `nono`. So each folder is opened first, and `bubblewrap` waits after
  its last mount (`--block-fd`). This program then compares every mount from outside, and
  only then lets it start `nono`. If they do not match within 60 seconds, nothing starts, and
  the exit code is 75.
- `nono` names the control group of a limit after its own process ID, which is 2 in every
  namespace, and ends each one whose process it cannot see. So each chat in a namespace
  gets a folder of its own (`runtime-chat.<process>`), mounted where `nono` makes its own.
  The next chat removes one that a killed chat left.
- `bubblewrap` passes on no request to end, so this program stays and sends it to
  `nono` itself. The keeper of a chat asks every program in it, so `bubblewrap` ignores
  the request, or it would end the agent at once. The guard undoes that for the agent.
- With files set to more than the chat's folder, the profile names much of the machine,
  and `nono` fails if any of that is gone when it opens it. A small process then stays
  as the parent of `nono`. It starts everything again, at most ten times, if the guard
  never ran and something that was only found on the machine is gone. The rules are
  made afresh each time. The errors of a start that is repeated are not shown, except
  in a terminal. With only the chat's folder open and no `bubblewrap`, the program
  becomes `nono`.
- The guard leaves folders that are closed out of the agent's `PATH`. A shell stops
  at a program that it finds and may not start.
- The guard closes everything that is open except the program's input, output and
  errors. `nono` leaves a socket open on which a program can ask for any file, and
  opens it if a person in the terminal agrees.
- `nono` opens everything that a chat may use at once, so it starts with the highest
  limit of open files that the machine allows. The guard gives the agent and each
  command the limit that the server had.
- No program in a sandbox connects, binds or listens itself. The kernel reads an address
  after a filter could check it, so a program can swap the address, a folder on its path
  or the socket in between. The guard installs a filter that hands these three calls to a
  supervisor, which is a thread of `runtime_sandbox` outside. It copies the address and
  the socket, and a helper inside carries the call out on those copies. The helper has the
  same Landlock rules as the program, so a mistake in it opens no file that is closed.
- The kernel allows one such supervisor for each sandbox, and `nono` 0.84.0 takes the
  place whenever it filters a network. So the profile sets `sandbox_policy` to `landlock`,
  and we do what `nono` then leaves out: a program connects only to this machine. The
  helper checks the ports, and Landlock does so a second time.
- Before Linux 6.7, Landlock knows no ports, and `nono` does not start with `landlock`. The
  profile then says `external`, and the helper is the only check. The guard reads the port
  of `nono`'s own proxy from the variables that `nono` gives it.
- Before Linux 6.2, Landlock does not keep a program from emptying a file that it may only
  read. A filter then refuses `truncate`, and `O_TRUNC` without write access. It cannot
  read the arguments of `openat2`, so that call is missing (`ENOSYS`), and programs use
  `openat`.
- Before Linux 5.19, a signal ends the wait for the supervisor, and the program asks for
  the same again. The supervisor joins that to the call that still runs, or gives the
  first answer again if the repeated call fails because it was already done. It cannot
  tell whether an answer was heard: the kernel can accept one and still drop it.
- The filter lists what is allowed: TCP, Unix stream sockets, and pairs of Unix sockets.
  Where the network is open to all, TCP and UDP are left alone. It also refuses the ways
  to connect without `connect`, which are TCP Fast Open and `io_uring`, and the options
  that send packets by another route. A chat without network, commands with a
  rule or ports of its harness gets no network socket at all.
- A program reaches a Unix socket only if a program of the same sandbox made it. The
  supervisor holds each one that it bound, and compares the file and the socket behind it
  when somebody connects. The kernel tells only half of a file's number, and on Btrfs not
  which subvolume it is in, so a stranger's socket can look the same. That is why a socket
  counts only if it is found in a folder that the chat may change.
- With `containers`, an agent also reaches the sockets of Docker and Podman, and a command
  that uses the SSH key agent reaches the agent, both by their real place.
- Each call has a thread of its own in the helper, so a slow one holds up no other. A call
  that a signal interrupts ends with `EINTR`. For a signal for the whole process, the kernel
  chooses a thread and wakes it. If that waits for an answer, its state in `/proc` changes
  from `S` to `D`, so only its call ends. A thread stays in `D` if another one took the
  signal, and all do after a stop and a continue. Then a later signal can end their calls too.
- `nono` ties the agent to itself only where it looks at the addresses, so the guard asks
  the kernel to end the agent with `nono`.
- If the supervisor ends, the calls fail with `ENOSYS`. That holds only because the last
  filter refuses every new listener: the kernel gives the place to the next one that asks,
  and a program could then let its own calls through. So `refuse` comes after everything
  that installs a listener, also where `nono` looks at the addresses.
- If the helper ends, the calls fail with `EACCES`. The helper holds no login, no program in the sandbox can read or trace it, and
  it ends with the chat.
- With `kernel.yama.ptrace_scope` above 1, or with an NVIDIA card that the policy opens,
  `nono` keeps the place and checks addresses itself. A program could then win the race
  above, so it gets no Unix sockets. Before Linux 6.7 it could reach any address that way,
  so a chat whose policy limits ports does not start. `check-machine` says so under
  `connections`.
- A command with a rule is a stand-in, first on the agent's path. It asks our filter
  process, over a port on this machine and with a token that names the caller. That
  process takes over the stand-in's own input, output and errors, and starts the
  real command in a second `nono` sandbox, behind the same guard. We do not use the
  command rules of `nono`, because they need Unix sockets inside the sandbox.
- What a caller chooses, which is arguments, folder and variables, is read inside the
  command's sandbox. Nothing outside acts on it.
- The token of a command counts only from a process that the command started, because
  a command can print its own token. That process must also be a stand-in that made
  the connection itself, because a command can be given one.
- A small process stays with each command and ends all that it started, also what
  moved to a session of its own.
- `runtime_sandbox check-login` reads one login as JSON and exits with 0 if it can be
  read now. Otherwise it prints one sentence that says what to do.
- A login that comes from a command is read outside the sandbox, in `/`, also for the
  agent's own accounts. With `bubblewrap` the program for those can also change no file
  that the chat may not. Never start a program there from the caller's folder: many
  load files from it by themselves, and the agent can write them.
- Git stops at a file with settings that is there and that it may not read. If an agent
  cannot open the person's, `GIT_CONFIG_GLOBAL` leads it to a file with only their name
  and email address. The Git in `programs` is asked for both, outside the sandbox. Neither
  is taken from settings that hold only for some folders. That file also leads Git past a
  list of ignored files or attributes that is closed, such as `~/.config/git/ignore`, and
  includes the person's settings if they are open. If `/etc/gitconfig` is closed,
  `GIT_CONFIG_NOSYSTEM` has Git leave it out, and `GIT_ATTR_NOSYSTEM` does so for
  `/etc/gitattributes`.
- `nono` gets a home folder of its own. It refuses to run if the agent may reach
  the one it uses.
- `nono` adds access nobody asked for, such as writing to `/tmp`. The profile
  leaves those groups out by name, so check the list when `nono` is updated.

## Limits

- With `bubblewrap`, Ctrl-C in a terminal ends the whole chat, and an agent that a signal
  ended shows as exit code 128 and the signal's number.
- Without `bubblewrap`, an agent sees which other programs run, and can change the
  times and permissions of the person's files that it only reads.
- A command with a rule always sees which other programs run, with their arguments and
  the numbers of their open files. What those files are, and the files themselves, stay
  closed to it.
- An agent cannot use WebSockets at the site of an account in `harness.logins`: `nono`
  refuses them there.
- Linux only. A Mac refuses to start with a policy.
- A program can make Unix stream sockets with a path only. Datagram sockets, `SEQPACKET`
  ones and names without a file are refused.
- Postgres wants its socket in a folder that a chat may not change, so start it with `-k`
  and a folder of the chat.
- A command with a rule gets no Unix sockets, and an agent cannot reach one that another
  chat or the person made, even in the chat's folder.
- A server sees the process ID of the helper as that of its client. The user is right.
- A chat can keep 4,096 of its own sockets at once. They need a file system that can make
  files without a name, which NFS and many FUSE ones cannot.
- On Btrfs and XFS, a chat that swaps folders during the call, and gets a file with the same
  number, could reach a socket that somebody else made in a folder that the chat may change.
  With `files` at `whole_machine` and changes allowed, those folders include most of the
  person's home.
- A program that installs its own seccomp listener, as some container tools do, gets
  `EACCES`, also where the network is fully open.
- A program that the kernel lets nobody look into, such as `ssh-agent` or one without read
  permission, cannot connect, bind or listen. Neither can a thread on a descriptor that
  only it has.
- A path through `/proc/self/fd`, `/dev/fd` or `/proc/self/cwd` works, but the socket then
  has the name from there on. `/proc/self/fd/3` itself cannot be connected to.
- Where only this machine can be reached, no program can wait at a link-local IPv6 address.
- Where `check-machine` has a sentence under `connections`, a chat that wins a race can
  reach another machine on a port that is open to it on this one, and a command that uses
  the SSH key agent, or a chat with `containers`, can reach other sockets of the person.
- The helper counts as one process towards the limit of a chat, and each call that waits
  as one more.
- Before Linux 5.19, no program moves or links a file into another folder: it gets
  `EXDEV`. `mv` then copies, but `git mv` fails.
- Before Linux 6.2, `truncate` fails on every file, also on the chat's own. `ftruncate` on
  an open file works. `open` with both `O_PATH` and `O_TRUNC` is refused too.
- Before Linux 5.19, a second `bind` of the same socket to the same address gives 0 instead
  of `EINVAL`, or of `EADDRINUSE` for a Unix socket. A second `connect` gives 0 instead of
  `EISCONN`, and `EINPROGRESS` instead of `EALREADY` where it does not wait.
- Before Linux 6.12 a sandbox cannot refuse signals, so what runs in one can stop any
  process of the person. A command that kills or stops the process that stays with it
  can then outlive the chat, and may no longer count towards the 64. It keeps its own
  sandbox.
- A command with a rule gets no Git settings. A rule for `git` has to open the person's.
- What a command leaves running in the background, such as `ssh -f`, ends with it.
- The policy's limits on memory and processes hold for the agent and for each command
  by itself. A chat runs at most 64 commands at once.
- Commands with a rule need `kernel.yama.ptrace_scope` at 0 or 1, the usual values.
- With `containers`, the agent can do through Docker or Podman what the person can.
- With the whole machine open to changes, an agent can change the person's own
  startup files, such as `.bashrc`, and what they start then runs outside the
  sandbox. `runtime_sandbox`, `nono` and what the server lists in `programs` stay
  read only, with their folders and every link that leads to them. A program that
  prints a login is one of those that Runtime then starts, if the agent can change it or
  what it loads.
- A site that is only in a command's rule can also be reached by the agent when
  other sites are asked about or the local network is on. The command's login
  stays with the command.
- A read-only site is open on port 443 only.
- A rule for an address holds for every name that leads to it. A rule for a name
  does not hold for its bare address, which matters when the local network is on.
- A command reads the usual system folders only. A program with files elsewhere
  needs them in its rule, such as `/usr/local/go` for Go.
- A login that comes from a command is not compared with what the chat may read.
- `nono` does not notice an agent that stops waiting for an answer, so its
  question can stay open for up to a day.
- With `internet` set to any, programs reach it through an HTTP proxy. Raw TCP
  and UDP stay closed.
- Java cannot list the network interfaces unless the policy sets `internet` to any,
  allows the local network and open ports, and has no command rule with sites or a token
  login, because `nono` refuses UDP otherwise. Gradle then stops with "Could not
  determine a usable wildcard IP for this machine".
- Chats that may change files share pnpm's lock folder in `/tmp` with each other and with
  the person, if pnpm is installed. A chat can make the others' installs wait or fail, or
  remove a lock that is in use. pnpm follows no link there and writes nothing to a lock.
- A second place where Runtime's data can be found is noticed only if it is a mount of
  the same file system. One through FUSE, an overlay or a network is not.
- With `change_files` off, the chat's temporary folder and the harness's own
  folders can still be written.
- With the whole machine open, system folders stay read only, and so does `/sys`, where
  an agent could lift its own limits. The folders above a hidden one, such as the
  person's home, cannot be listed, and a file made there later is not visible. What is
  in them can be opened by name.
- A login needs an address with a name, because `nono` cannot add one to a request
  to a bare IP address.
- An agent without a policy runs as Runtime's own user, so it can reach the desktop's
  other sockets and act there while a person has control. So can one whose policy allows
  `containers` where `check-machine` has a sentence under `connections`.
- The rest are in `docs-agent/deviations.md` under "Known limits".

## Tests

`nix build -f nix/trials sandbox` runs the built package with the real `bubblewrap` in a
VM, where namespaces and limits work and where they are refused. The tests here use a
stand-in for `bubblewrap`, because many machines refuse namespaces.

They need `nono` 0.84.0 on the path, and try each rule from inside. After a change
to logins, also run the one that sends a made-up login to a public echo service:
`cargo test -p runtime_sandbox -- --ignored`.

`cargo test -p runtime_sandbox --test desktop -- --ignored` starts a real desktop through the
library. It needs `sway` and `wayvnc` on the path.

`tests/ordinary_work.sh` does ordinary coding under `Isolated`, with and without
containers. Run it on a built program after a change to what the agent may open.

When `nono` is updated, check that with `sandbox_policy` at `landlock` it still installs no
filter that waits for an answer (`Seccomp: 2` and a start that does not fail with `EBUSY`),
still limits ports with Landlock, and still refuses what its other filter did. `escape.rs`
fails if one of these changes.
