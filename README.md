> <picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/mycelium-app/mycelium-next/HEAD/docs/ai-x-dark.svg"><img align="left" width="72" height="72" alt="AI:X" src="docs/ai-x-light.svg"></picture>
> **This software is [AI made](https://0rwx.com/).**<br>
> This software is still quite heavy in development, most components are stable but may exhibit weird behaviour. My confidence level of this project is 3/5.<br clear="left">

# Mycelium

Mycelium is an agent platform and runtime.

This is early software. Settings, data and the sandbox can still change or fail, so keep a backup of anything you need.

## Mycelium Runtime

Mycelium Runtime is a routing & orchestration layer for ACP, sort of like LiteLM except with ACP.

It has a few opinionated design decisions:

- Transcripts and ACP sessions are managed by Inference
- All ACP sessions belong to groups, ACLs dictate what each group can do
- First-class peer-to-peer
- Automatic model and worker fallback, active ACP chats move between models and workers depending on availability
- Deep control over every harness
- Additional toggleable modules for agents, e.g. SSH, VNC
- Use ACP from other apps, e.g. Zed or another harness

## Apps on Runtime

- **Mycelium Chats:** chat with agents.
- **Mycelium Workspaces:** agents that work in a folder, with Git, files and terminals beside the chat, and assistants.
- **Mycelium Swarm:** agents with a duty, which work in rounds and talk with each other.
- **Mycelium Memories:** what agents learn, shared by the agents of every app.

## Install it on Ubuntu, or another Linux without Nix

On x86_64 with glibc 2.35 or newer, such as Ubuntu 22.04. This installs Mycelium Runtime for your user, without windows: use the apps on another machine of the network.

```sh
curl -fsSL https://raw.githubusercontent.com/mycelium-app/mycelium-next/main/install.sh | sh
```

It fetches Claude Code, Codex, Mistral Vibe and OpenCode from their makers, about 1 GB, and starts Mycelium Runtime as the systemd user service `mycelium-runtime`. It needs no root. Where something does, it prints the command.

To join a network too, choose to add a machine in Runtime settings on another machine, then run this and type the code:

```sh
curl -fsSL https://raw.githubusercontent.com/mycelium-app/mycelium-next/main/install.sh | sh -s -- join
```

For an arbiter, end the line with `arbiter join` instead. If Mycelium Runtime is installed already, `~/.local/bin/runtime_server join` does the same as the line above.

It updates itself. Running the first command again repairs the installation, or brings the newest version. Everything is in `~/.local/share/mycelium-runtime`, together with your chats.

## Install it on NixOS

On x86_64. Nix downloads the programs, and nothing of Mycelium is compiled. The newest version is on [the releases page](https://github.com/mycelium-app/mycelium-next/releases).

In the flake of your system or of Home Manager:

```nix
{
  inputs.mycelium.url = "github:mycelium-app/mycelium-next/nix";
}
```

With NixOS, pass `inputs` to your modules through `specialArgs` and add:

```nix
environment.systemPackages = [ inputs.mycelium.packages.x86_64-linux.default ];
```

With Home Manager, pass it through `extraSpecialArgs` and add:

```nix
home.packages = [ inputs.mycelium.packages.x86_64-linux.default ];
```

To update, run `nix flake update mycelium`.

Do not let its `nixpkgs` follow yours: the agents then come in versions that were not tried with it.

To try it without installing:

```sh
nix run github:mycelium-app/mycelium-next/nix
```

If flakes are not switched on, put `--extra-experimental-features 'nix-command flakes'` after `nix`.

In a clone of this repository, `nix run` builds it from the source.

The chat app, Mycelium Chats, starts Mycelium Runtime when it is not running. Claude Code, Codex, Mistral Vibe and OpenCode come with it.

Every chat needs a route: the accounts and models it may use, in the order to try them. Accounts, signing in, groups and routes are in Runtime settings, which the chat app opens. They need a network: Runtime settings makes one when you ask, also for a single machine.

Chats run in a sandbox with a login of their own, so sign in there even if you already use the agent in a terminal. If an agent is signed out, the chat has a button that opens its sign-in in Runtime settings.

**The sandbox does not yet contain an agent that tries to get out.** It stops accidents. An agent that follows a malicious page or repository can still reach Mycelium Runtime's own data, and through it everything your user account can. This also applies to every policy you set.

Chats are kept in `~/.local/share/mycelium-runtime`. Runtime keeps running after the app closes, so agents finish their work.

### Start it at login

The apps start Mycelium Runtime when it is not running. To have it run from login on, also without an app, import the module and switch it on. With NixOS:

```nix
{
  imports = [ inputs.mycelium.nixosModules.default ];
  services.mycelium-runtime.enable = true;
}
```

With Home Manager, import `inputs.mycelium.homeManagerModules.default` instead. Use only one of the two.

A Runtime that an app started has to end first, or the service gives up after five tries. Close the apps, run `pkill -u "$USER" -x '[.]runtime_server'`, then `systemctl --user restart mycelium-runtime`. Replies in progress go on.

Check it with `systemctl --user status mycelium-runtime`.

It starts before your desktop, so it does not know an SSH agent that the desktop starts. If chats need yours, name its socket. This is the one of `programs.ssh.startAgent` in NixOS:

```nix
systemd.user.services.mycelium-runtime.environment.SSH_AUTH_SOCK = "%t/ssh-agent";
```

With Home Manager, the line is `systemd.user.services.mycelium-runtime.Service.Environment = [ "SSH_AUTH_SOCK=%t/ssh-agent" ];`.

### With Nix on Ubuntu 24.04

Ubuntu refuses user namespaces to most programs, so there a chat can see which other programs run. The chat says so. To allow them for `bubblewrap`, run this once as an administrator:

```sh
sudo tee /etc/apparmor.d/mycelium-bwrap > /dev/null <<'EOF'
abi <abi/4.0>,
include <tunables/global>

profile mycelium-bwrap /nix/store/*-bubblewrap-*/bin/bwrap flags=(unconfined) {
  userns,
}
EOF
sudo apparmor_parser -r /etc/apparmor.d/mycelium-bwrap
```

Any program of yours can then use this `bubblewrap` too. This has not been tried yet.

Check it after Mycelium Runtime has restarted: `sudo aa-status | grep mycelium-bwrap` shows the name, and a chat with a policy no longer says that it can see other programs. To undo it:

```sh
sudo apparmor_parser -R /etc/apparmor.d/mycelium-bwrap
sudo rm /etc/apparmor.d/mycelium-bwrap
```

The setting covers only `bubblewrap` from the Nix store, in any version, so an update does not need it again. Do not turn off `kernel.apparmor_restrict_unprivileged_userns` instead: that allows user namespaces for every program.

Without it, the desktop of a chat with a policy does not start on this machine.

## Work on it

Install [mise](https://mise.jdx.dev) on Linux, then:

```sh
mise install
mise run test
mise run test-app
mise run lint
```

[docs-agent](docs-agent) says how it is built and why, and each crate has an `AGENTS.md` that says what it owns.

## Run your own relay

Machines that cannot reach each other directly meet through a relay. Use [`iroh-relay` 1.7.0](https://github.com/n0-computer/iroh/releases/tag/v1.7.0) on a computer with a public DNS name. This has been tested over plain http only, not yet with a real certificate.

Save this as `relay.toml`, with your own name, email address and folder:

```toml
enable_quic_addr_discovery = true
enable_metrics = false

[tls]
cert_mode = "LetsEncrypt"
hostname = "relay.example.com"
contact = "you@example.com"
cert_dir = "/var/lib/iroh-relay"
```

Open TCP ports 80 and 443 and UDP port 7842, keep the folder in `cert_dir`, and start it with the right to use ports below 1024:

```sh
iroh-relay --config-path relay.toml
```

The relay's address is then `https://relay.example.com`.

Behind a web server that has the certificate, let it pass on every path and WebSockets, and use this instead:

```toml
http_bind_addr = "127.0.0.1:3340"
relay_urls = ["https://relay.example.com/"]
enable_metrics = false
```

## Licence

[WTFPL](LICENSE), except the parts that have a licence of their own: the [fonts](crates/ui_appearance/fonts), the [logos](crates/ui_appearance/icons/SOURCES.md) and the [list of pictures](crates/runtime_mesh/licences) from the Matrix specification.
