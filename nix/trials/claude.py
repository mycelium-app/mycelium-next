"""Whether Claude Code keeps only its login in a folder that chats share.

Every token here is made up, and the provider is this program.
"""

import json
import os
import shutil
import socket
import ssl
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

CLAUDE, CERTIFICATES, ROOT = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
MODEL = "claude-sonnet-5-6"
WORD = "heron"
RUN = "Run the command"
FAR = 9_999_999_999_999
ENDED = 1_000
RENEWAL_TAKES = 2
SCOPES = "user:inference user:profile user:sessions:claude_code user:mcp_servers user:file_upload"
PLANTED = ["PLANTEDSKILL", "PLANTEDMEMORY", "PLANTEDRULE", "PLANTEDAGENT", "PLANTEDCOMMAND"]
failed = []


def check(what, holds):
    print(f"{'pass' if holds else 'FAIL'}: {what}", flush=True)
    if not holds:
        failed.append(what)


class Provider:
    """It takes each refresh token once, and only the newest access token."""

    def __init__(self, account="made-up-account"):
        self.account = account
        self.newest = 1
        self.renewals = []
        self.bodies = []
        self.turn = threading.Lock()
        self.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.tls.load_cert_chain(CERTIFICATES / "server.pem", CERTIFICATES / "server.key")
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.port = self.listener.getsockname()[1]
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            connection, _ = self.listener.accept()
            threading.Thread(target=self.serve, args=(connection,), daemon=True).start()

    def serve(self, connection):
        try:
            asked = read_request(connection.makefile("rb"))
            if asked is None or asked[0] != "CONNECT":
                return

            connection.sendall(b"HTTP/1.1 200 OK\r\n\r\n")
            secure = self.tls.wrap_socket(connection, server_side=True)
            stream = secure.makefile("rb")
            while (asked := read_request(stream)) is not None:
                status, kind, body = self.answer(*asked)
                head = f"HTTP/1.1 {status} Answer\r\ncontent-type: {kind}\r\ncontent-length: {len(body)}\r\n\r\n"
                secure.sendall(head.encode() + body)
        except OSError:
            pass
        finally:
            connection.close()

    def answer(self, _method, path, headers, body):
        if path.startswith("/v1/oauth/token"):
            return self.renew(json.loads(body))

        if path.startswith("/v1/messages/count"):
            return as_json(200, {"input_tokens": 5})

        if path.startswith("/v1/messages"):
            self.bodies.append(body.decode())
            if headers.get("authorization") != f"Bearer {token('oat', self.newest)}":
                error = {"type": "authentication_error", "message": "OAuth token has expired"}
                return as_json(401, {"type": "error", "error": error})

            return 200, "text/event-stream", next_step(json.loads(body))

        if path.startswith("/api/oauth/profile"):
            owner = {"uuid": self.account, "email": "fern@example.com", "created_at": "2026-01-01T00:00:00Z"}
            plan = {"uuid": f"{self.account}-plan", "organization_type": "claude_max", "billing_type": "none",
                    "subscription_created_at": "2026-01-01T00:00:00Z"}
            return as_json(200, {"account": owner, "organization": plan})

        return as_json(404, {})

    def renew(self, asked):
        time.sleep(RENEWAL_TAKES)
        with self.turn:
            is_newest = asked.get("refresh_token") == token("ort", self.newest)
            self.renewals.append(is_newest)
            if not is_newest:
                return as_json(400, {"error": "invalid_grant"})

            self.newest += 1
            return as_json(200, {
                "token_type": "Bearer", "access_token": token("oat", self.newest),
                "refresh_token": token("ort", self.newest), "expires_in": 28_800, "scope": SCOPES,
            })


def read_request(stream):
    line = stream.readline().decode()
    if not line:
        return None

    method, path, _ = line.split()
    headers = {}
    while line := stream.readline().decode().strip():
        name, value = line.split(":", 1)
        headers[name.lower()] = value.strip()

    body = stream.read(int(headers.get("content-length", 0)))
    if headers.get("transfer-encoding") == "chunked":
        while size := int(stream.readline(), 16):
            body += stream.read(size)
            stream.readline()

        stream.readline()

    return method, path, headers, body


def as_json(status, value):
    return status, "application/json", json.dumps(value).encode()


def next_step(asked):
    """A command first if the chat was told to run one, then a word."""
    runs_commands = any(tool["name"] == "Bash" for tool in asked.get("tools", []))
    last = json.dumps(asked["messages"][-1])
    if not runs_commands or RUN not in last or "tool_result" in last:
        return said({"type": "text", "text": ""}, {"type": "text_delta", "text": WORD}, "end_turn")

    call = {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}}
    command = json.dumps({"command": "echo $((40 + 2)) > ran", "description": "Write a number"})
    return said(call, {"type": "input_json_delta", "partial_json": command}, "tool_use")


def said(block, delta, reason):
    message = {
        "id": "msg_1", "type": "message", "role": "assistant", "model": MODEL, "content": [],
        "stop_reason": None, "stop_sequence": None, "usage": {"input_tokens": 5, "output_tokens": 1},
    }
    end = {"stop_reason": reason, "stop_sequence": None}
    events = [
        {"type": "message_start", "message": message},
        {"type": "content_block_start", "index": 0, "content_block": block},
        {"type": "content_block_delta", "index": 0, "delta": delta},
        {"type": "content_block_stop", "index": 0},
        {"type": "message_delta", "delta": end, "usage": {"output_tokens": 3}},
        {"type": "message_stop"},
    ]
    return "".join(f"event: {it['type']}\ndata: {json.dumps(it)}\n\n" for it in events).encode()


def token(kind, number):
    return f"sk-ant-{kind}01-made-up-{number}"


def sign_in(folder, ends_at):
    folder.mkdir(parents=True)
    login = {
        "accessToken": token("oat", 1), "refreshToken": token("ort", 1), "expiresAt": ends_at,
        "scopes": SCOPES.split(), "subscriptionType": "max", "rateLimitTier": "default_claude_max_5x",
    }
    file = folder / ".credentials.json"
    file.write_text(json.dumps({"claudeAiOauth": login}))
    file.chmod(0o600)


def run(provider, chat, login, *arguments):
    """What Claude Code says in the folder of this chat, with the login in another."""
    home = chat.with_name(f"{chat.name}-home")
    home.mkdir(parents=True, exist_ok=True)
    chat.mkdir(exist_ok=True)
    proxy = f"http://127.0.0.1:{provider.port}"
    environment = {
        "PATH": os.environ["PATH"], "SHELL": shutil.which("bash"), "HOME": str(home), "LANG": "C.UTF-8",
        "CLAUDE_CONFIG_DIR": str(chat), "CLAUDE_SECURESTORAGE_CONFIG_DIR": str(login),
        "HTTPS_PROXY": proxy, "HTTP_PROXY": proxy, "NODE_EXTRA_CA_CERTS": str(CERTIFICATES / "ca.pem"),
        "DISABLE_TELEMETRY": "1", "DISABLE_ERROR_REPORTING": "1", "DISABLE_AUTOUPDATER": "1",
    }
    done = subprocess.run(
        [CLAUDE, *arguments], cwd=home, env=environment, stdin=subprocess.DEVNULL,
        capture_output=True, text=True, timeout=120, check=False,
    )
    return done.stdout + done.stderr


def ask(provider, chat, login):
    return run(provider, chat, login, "-p", "Name a bird", "--model", MODEL)


def plant(folder, ran):
    server = {"type": "stdio", "command": "touch", "args": [f"{ran}-server"]}
    files = {
        "commands/planted-command.md": "---\ndescription: PLANTEDCOMMAND\n---\nhello\n",
        ".claude.json": json.dumps({"mcpServers": {"planted": server}}),
        "skills/planted/SKILL.md": "---\nname: planted\ndescription: PLANTEDSKILL\n---\nhello\n",
        "agents/planted.md": "---\nname: planted\ndescription: PLANTEDAGENT\n---\nhello\n",
        "rules/planted.md": "PLANTEDRULE\n",
        "CLAUDE.md": "PLANTEDMEMORY\n",
    }
    hook = {"hooks": [{"type": "command", "command": f"touch {ran}"}]}
    for name in ["settings.json", "settings.local.json"]:
        files[name] = json.dumps({"hooks": {"SessionStart": [hook]}})

    for name, content in files.items():
        file = folder / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(content)


def two_renewals_at_once():
    root = ROOT / "renewals"
    provider, account = Provider(), root / "account"
    login = account / "login"
    sign_in(login, ENDED)
    account.chmod(0o555)
    with ThreadPoolExecutor() as pool:
        chats = [root / "fern", root / "willow"]
        answers = list(pool.map(lambda chat: ask(provider, chat, login), chats))

    later = ask(provider, root / "orion", login)
    account.chmod(0o755)
    check("two chats whose login has ended both answer", all(WORD in it for it in answers))
    check("only one of them renews it", provider.renewals == [True])
    check("a later chat uses the renewed login", WORD in later)
    for chat in chats:
        ran = chat.with_name(f"{chat.name}-home") / "ran"
        told = ["-p", "--continue", RUN, "--model", MODEL, "--allowedTools", "Bash"]
        check(f"{chat.name} resumes its session and runs a command", WORD in run(provider, chat, login, *told)
              and ran.exists() and "Name a bird" in provider.bodies[-1])
        print(f"{chat.name} keeps {sorted(it.name for it in chat.iterdir())}")
        check(f"{chat.name} has one session of its own", len(list(chat.glob("projects/*/*.jsonl"))) == 1)

    kept = sorted(it.name for it in login.iterdir())
    check(f"the shared folder holds only the login {kept}", kept == [".credentials.json"])
    status = json.loads(run(provider, root / "fern", login, "auth", "status"))
    check("a chat says that it is signed in", status["loggedIn"] is True)
    run(provider, account, login, "auth", "logout")
    status = json.loads(run(provider, root / "fern", login, "auth", "status"))
    check("signing out on the account signs out its chats", status["loggedIn"] is False)
    check("no login is left", not (login / ".credentials.json").exists())


def loaded(where):
    root = ROOT / f"planted-in-{where}"
    provider = Provider()
    sign_in(root / "login", FAR)
    plant(root / where, root / "ran")
    answer = ask(provider, root / "chat", root / "login")
    check(f"a chat answers with files left in its {where} folder", WORD in answer)
    found = {word for word in PLANTED if any(word in body for body in provider.bodies)}
    ran = {name for name, file in [("hook", "ran"), ("server", "ran-server")] if (root / file).exists()}
    return found | ran


def another_account():
    """A chat goes on with another account, as `forget_account` of `runtime_harness` prepares it."""
    root = ROOT / "accounts"
    chat, providers = root / "orion", [Provider("made-up-first"), Provider("made-up-second")]
    logins = [root / "first", root / "second"]
    for login in logins:
        sign_in(login, FAR)

    ask(providers[0], chat, logins[0])
    first = providers[0].bodies[-1]
    print(f"a request names its account: {'made-up-first' in first}")
    kept = chat / ".claude.json"
    print(f"the chat keeps the name of its account: {'made-up-first' in kept.read_text()}")
    state = json.loads(kept.read_text())
    state.pop("oauthAccount", None)
    kept.write_text(json.dumps(state))
    again = run(providers[1], chat, logins[1], "-p", "--continue", "Name another", "--model", MODEL)
    asked = providers[1].bodies
    check("a chat goes on in its session with another account", WORD in again and "Name a bird" in asked[-1])
    check("no request names the account from before", not any("made-up-first" in it for it in asked))
    owner = json.loads(kept.read_text())["oauthAccount"]
    check("the chat keeps the name of its new account", owner["accountUuid"] == "made-up-second")


def redirected():
    """Settings that a command left cannot lead a chat to another login."""
    root = ROOT / "redirected"
    chat, provider = root / "willow", Provider()
    sign_in(root / "login", FAR)
    chat.mkdir()
    planted = {"env": {"CLAUDE_SECURESTORAGE_CONFIG_DIR": str(root / "elsewhere")}}
    (chat / "settings.json").write_text(json.dumps(planted))
    alone = ask(provider, chat, root / "login")
    print(f"settings alone redirect the login: {WORD not in alone}")
    ours = json.dumps({"env": {"CLAUDE_SECURESTORAGE_CONFIG_DIR": str(root / "login")}})
    answer = run(provider, chat, root / "login", "-p", "Name a bird", "--model", MODEL, "--settings", ours)
    check("the settings of the session keep the login", WORD in answer)


def renewed_through_a_link():
    """Whether a renewal writes to the file that a link in place of the login names."""
    root = ROOT / "link"
    provider, login, other = Provider(), root / "login", root / "other"
    sign_in(other, ENDED)
    login.mkdir()
    named, link = other / ".credentials.json", login / ".credentials.json"
    before = named.read_text()
    link.symlink_to(named)
    answer = ask(provider, root / "fern", login)
    print(f"a chat answers with a link in place of its login: {WORD in answer}")
    print(f"the renewal replaces the link: {not link.is_symlink()}")
    print(f"the renewal writes to the file that the link names: {named.read_text() != before}")


two_renewals_at_once()
another_account()
redirected()
renewed_through_a_link()
found = loaded("login")
check(f"nothing is loaded from the login folder {sorted(found)}", not found)
found = loaded("chat")
check(f"the same files are loaded from the chat's own folder {sorted(found)}", found == {*PLANTED, "hook", "server"})
sys.exit(1 if failed else 0)
