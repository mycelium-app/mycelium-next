"""What the trials of a built package share: a server in a folder of its own, a client for it,
and Codex as a shell script with a made-up login."""

import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

TOOLS = """needs:
  Python 3.10 or newer (tried with 3.12), and nothing from PyPI
  git 2.35 or newer in /usr/bin (tried with 2.43)
  Linux with user namespaces, or bubblewrap as the package's installer asks for it
  a package built with scripts/release/build.sh
environment:
  TMPDIR  where the trial makes its folder; /var/tmp if unset. Keep it short: the path of a
          socket in it must not be longer than 107 bytes
The trial uses made-up logins only. It stops what it started and removes its folder."""

LOGIN = json.dumps(
    {
        "tokens": {
            "id_token": "made-up-id",
            "access_token": "made-up-access",
            "refresh_token": "made-up-refresh",
            "account_id": "made-up-account",
        },
        "last_refresh": "2099-01-01T09:00:00Z",
    }
)

AGENT = r"""#!/bin/sh
if [ "$1 $2" = "cli login" ]; then exit 1; fi
answer() { printf '{"jsonrpc":"2.0","id":"%s","result":{%s}}\n' "$id" "$1"; }
update() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{%s}}}\n' "$1"; }
state() { update '"sessionUpdate":"state_update","state":'"$1"; }
say() { update '"sessionUpdate":"agent_message_chunk","messageId":"a1","content":{"type":"text","text":"'"$1"'"}'; }
options='"configOptions":[{"configId":"model","name":"Model","category":"model","type":"select","currentValue":"large","options":[{"value":"large","name":"Large"}]}]'
login=${CODEX_HOME:-$HOME/.codex}
while read -r line; do
  id=${line#*'"id":"'}
  id=${id%%'"'*}
  case $line in
    *'"initialize"'*) answer '"protocolVersion":2,"info":{"name":"agent","version":"1"},"capabilities":{"session":{}}' ;;
    *'"session/new"'* | *'"session/resume"'*)
      if [ -e "$login/auth.json" ]; then answer '"sessionId":"s1",'"$options"
      else printf '{"jsonrpc":"2.0","id":"%s","error":{"code":-32000,"message":"Sign in"}}\n' "$id"; fi ;;
    *'"session/set_config_option"'*) answer "$options" ;;
    *'"session/prompt"'*)
      answer '"messageId":"m1"'
      state '"running"'
      PROMPT
      state '"idle","stopReason":"end_turn"' ;;
  esac
done
"""


def arguments(about, *packages):
    parser = argparse.ArgumentParser(
        description=about, epilog=TOOLS, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    for name, explained in packages:
        parser.add_argument(name, type=Path, help=explained)
        parser.add_argument(
            f"--{name}-protocol",
            type=int,
            default=8,
            help=f"the version of the protocol that {name} speaks (default: 8)",
        )

    return parser.parse_args()


class Trial:
    """`on_prompt` is what the agent does with a prompt: shell, with the prompt in `$line`."""

    def __init__(self, on_prompt):
        self.folder = Path(tempfile.mkdtemp(prefix="trial-", dir=os.environ.get("TMPDIR", "/var/tmp")))
        self.home, self.data = self.folder / "home", self.folder / "data"
        self.socket = self.folder / "rt" / "server.sock"
        for folder in (self.home / "bin", self.data, self.socket.parent):
            folder.mkdir(parents=True, mode=0o700)
        agent = self.home / "bin" / "codex-acp"
        agent.write_text(AGENT.replace("PROMPT", on_prompt))
        agent.chmod(0o755)
        self.failed = []
        self.server = None

    def __enter__(self):
        signal.signal(signal.SIGTERM, lambda *_: sys.exit("stopped"))
        return self

    def __exit__(self, kind, error, trace):
        if kind is not None and (self.folder / "server.log").exists():
            print((self.folder / "server.log").read_text()[-2000:], file=sys.stderr)

        self._stop_all()
        for folder, _, _ in os.walk(self.folder):
            os.chmod(folder, 0o700)
        shutil.rmtree(self.folder)

    def _stop_all(self):
        """Also what outlives the server, which is known by its home."""
        for sent in (signal.SIGTERM, signal.SIGKILL):
            started = self._started()
            for process in started:
                try:
                    os.kill(process, sent)
                except ProcessLookupError:
                    pass
            until = time.time() + 5
            while self._started() and time.time() < until:
                time.sleep(0.1)

    def _started(self):
        own, found = str(self.folder).encode(), []
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit() or int(entry.name) == os.getpid():
                continue
            try:
                if own in (entry / "environ").read_bytes():
                    found.append(int(entry.name))
            except OSError:
                continue

        return found

    def check(self, what, is_right):
        print("ok  " if is_right else "BAD ", what, flush=True)
        if not is_right:
            self.failed.append(what)

    def end(self):
        print("ALL OK" if not self.failed else f"BAD: {len(self.failed)}")
        return 1 if self.failed else 0

    def serve(self, package):
        self.socket.unlink(missing_ok=True)
        log = open(self.folder / "server.log", "ab")
        self.server = subprocess.Popen(
            [
                package.resolve() / "bin" / "runtime_server",
                *("--data-dir", self.data, "--runtime-dir", self.socket.parent),
                *("--default-harness", "codex", "--no-public-relays"),
            ],
            env={"PATH": f"{self.home}/bin:/usr/bin:/bin", "HOME": str(self.home)},
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=log,
        )
        for _ in range(900):
            if self.socket.exists():
                return
            time.sleep(0.1)
        raise TimeoutError("the server did not start")

    def crash(self):
        self.server.kill()
        self.server.wait()

    def connect(self, version):
        return Client(self.socket, version)

    def set_up(self, client):
        """A network, and Codex with the login that an earlier version left. Gives the account
        and the settings of chats without a group."""
        account, route = new_id(), new_id()
        client.ask({"create_network": {"name": "atlas"}})
        client.change(
            {"account": account}, {"name": "Codex", "kind": {"subscription": {"harness": "codex"}}}
        )
        choice = {"harness": "codex", "model": "large", "account": account, "effort": None}
        client.change({"route": route}, {"name": "Everyday", "steps": [{"choices": [choice]}]})
        settings = client.ask("read_settings")["Ok"]["settings"]
        no_group = next(value for name, value in settings if name == {"group": None})
        no_group.update(routes=[route], default_route=route)
        client.change({"group": None}, no_group)
        folder = self.data / "logins" / f"{account}-sandboxed"
        folder.mkdir(parents=True, exist_ok=True, mode=0o700)
        login = folder / "auth.json"
        login.write_text(LOGIN)
        login.chmod(0o600)
        client.ask("list_harnesses")
        return account, no_group


class Client:
    def __init__(self, path, version):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(str(path))
        self.received, self.asked, self.entries = b"", 0, []
        self._send({"hello": {"version": version}})
        hello = self._receive(60)
        if "hello" not in hello:
            sys.exit(f"the server does not speak version {version}: {json.dumps(hello)[:200]}")

    def _send(self, message):
        self.socket.sendall(json.dumps(message).encode() + b"\n")

    def _receive(self, seconds):
        self.socket.settimeout(max(seconds, 0.1))
        while b"\n" not in self.received:
            more = self.socket.recv(65536)
            if not more:
                raise ConnectionError("the server closed the connection")
            self.received += more
        line, self.received = self.received.split(b"\n", 1)
        message = json.loads(line)
        if "entries" in message:
            self.entries += message["entries"]["entries"]
        return message

    def ask(self, command):
        self.asked += 1
        self._send({"request": {"id": self.asked, "command": command}})
        while True:
            message = self._receive(240)
            if "answer" in message:
                result = message["answer"]["result"]
                if "Err" in result:
                    print("     refused:", json.dumps(command)[:80], result)
                return result

    def change(self, name, value):
        return self.ask({"change_settings": {"changes": [[name, value]]}})

    def until(self, has, seconds):
        """Whether the entries get to this in time."""
        end = time.time() + seconds
        while not has():
            if time.time() > end:
                return False
            try:
                self._receive(end - time.time())
            except TimeoutError:
                return False
        return True

    def start_chat(self, **more):
        chat = new_id()
        about = {"group": None, "folder": "throwaway", "tags": ["chat"], "route": None, "agent": None}
        self.ask({"start_chat": {"chat": chat, **about, **more}})
        self.ask({"follow": {"chat": chat, "from": "start"}})
        return chat

    def prompt(self, chat, text):
        content = [{"type": "text", "text": text}]
        self.ask({"send_prompt": {"chat": chat, "prompt": new_id(), "content": content}})

    def all_of(self, kind):
        return [entry["data"] for entry in self.entries if entry["kind"] == kind]

    def _updates(self):
        messages = (data["message"].get("params", {}) for data in self.all_of("acp_message"))
        return [message.get("update", {}) for message in messages]

    def is_running(self):
        return any(update.get("state") == "running" for update in self._updates())

    def said(self):
        chunks = (it for it in self._updates() if it.get("sessionUpdate") == "agent_message_chunk")
        return "".join(chunk["content"]["text"] for chunk in chunks)


def new_id():
    return str(uuid.uuid4())


def isolated_without_internet(client, no_group):
    """Chats without a group get a policy that allows no internet and no site."""
    limits = {
        "web_search": True,
        "internet": "off",
        "local_network": False,
        "files": "folder_only",
        "change_files": True,
        "extra_folders": {},
        "open_ports": False,
        "containers": False,
        "graphics_card": False,
        "environment": "basic",
        "memory_megabytes": None,
        "processes": None,
    }
    limits = {name: {"value": value, "choices": []} for name, value in limits.items()}
    policy = new_id()
    about = {"name": "Isolated", "sites": {}, "other_sites": "deny", "command_sets": []}
    client.change({"policy": policy}, {**about, "limits": limits})
    no_group["throwaway_policy"] = {"policy": policy}
    client.change({"group": None}, no_group)


def add_git_tools(client, rules):
    """GitHub and GitLab without an access token. Gives the tool of GitHub."""
    tools = {
        new_id(): {
            "forge": forge,
            "address": f"https://{forge}.com",
            "ssh_addresses": [f"git@{forge}.com:"],
            "rules": {},
            "no_group_rules": rules,
        }
        for forge in ("github", "gitlab")
    }
    client.change({"named": "git_tools"}, tools)
    return next(iter(tools))
