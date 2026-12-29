"""Whether agents work with a placeholder while `nono` holds the made-up login.

Every token here is made up, and every provider is `provider.py`.
"""

import base64
import json
import os
import queue
import shutil
import signal
import subprocess
import sys
import threading
import time
import traceback
from datetime import UTC, datetime
from pathlib import Path

CA, PORT_SCRIPT, *CHOSEN = sys.argv[1:]
PORT = 20123
HOME = Path.home()
REPORT = HOME / "report"
LOGINS = HOME / "logins"
ASKED = Path("/var/lib/provider/asked")
RENEWED = ASKED.parent / "renewed.json"
WORD = "heron"
FAR = int(time.time()) + 10 * 24 * 3600
PATH = "/run/current-system/sw/bin"
GROUPS = [
    "system_read_macos", "system_write_macos", "system_write_linux", "user_tools", "homebrew_macos",
    "homebrew_linux", "dangerous_commands", "dangerous_commands_macos", "dangerous_commands_linux",
    "unlink_protection",
]
rows = []


def row(question, answer):
    rows.append(f"{question}: {answer}")
    print(rows[-1], flush=True)


def encoded(value):
    return base64.urlsafe_b64encode(json.dumps(value).encode()).rstrip(b"=").decode()


def jwt(kind, expires):
    claims = {
        "iss": "https://auth.openai.com", "aud": ["https://api.openai.com/v1"], "iat": 1, "exp": expires,
        "email": "sam@example.com", "jti": kind,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "account-1", "chatgpt_plan_type": "plus",
            "chatgpt_user_id": "user-1", "user_id": "user-1",
        },
    }
    return ".".join([encoded({"alg": "RS256", "typ": "JWT"}), encoded(claims), encoded(kind)])


REAL = {"codex": jwt("real", FAR), "vibe": "real-vibe-key-0123456789abcdef", "opencode": "real-opencode-key-0123456789"}
NEVER = 4102444799
HELD_CLAIMS = {
    "email": "account@example.com", "exp": NEVER,
    "https://api.openai.com/auth": {"chatgpt_account_id": "account-1", "chatgpt_plan_type": "plus"},
}
HELD = ".".join([encoded({"alg": "none", "typ": "JWT"}), encoded(HELD_CLAIMS), encoded("placeholder")])


def codex_login(access, refresh, identity=None):
    return {
        "auth_mode": "chatgpt", "OPENAI_API_KEY": None,
        "tokens": {
            "id_token": identity or jwt("identity", FAR), "access_token": access,
            "refresh_token": refresh, "account_id": "account-1",
        },
        "last_refresh": datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }


def kind_of(header):
    if header is None:
        return "nothing"
    for name, token in REAL.items():
        if token in header:
            return f"the real {name} token"
    if HELD in header or "placeholder" in header:
        return "OUR PLACEHOLDER"
    if "foreign" in header:
        return "THE FOREIGN TOKEN"
    if "renewed" in header or RENEWED_ACCESS in header:
        return "the renewed token"
    if "nono_" in header:
        return "NONO'S PLACEHOLDER"
    return "something else"


RENEWED_ACCESS = jwt("renewed", FAR)


def asked_since(mark):
    return [json.loads(line) for line in ASKED.read_text().splitlines()[mark:]]


def mark():
    return len(ASKED.read_text().splitlines())


def printing(file):
    """`nono` follows links to a program, and `cat` is a link to one that goes by its name."""
    return [f"{PATH}/bash", "-c", 'exec cat "$0"', str(file)]


def login(name, address, source, variable, header="Authorization", form="Bearer {}"):
    return name, {
        "upstream": address, "credential_key": f"cmd://{name}", "env_var": variable,
        "inject_header": header, "credential_format": form, "tls_ca": CA,
    }, {"command": source, "timeout_secs": 30, "cache_ttl_secs": 2}


def profile(name, folder, chat, logins, sites=(), more=None):
    network = {
        "allow_domain": list(sites) or ["nothing.invalid"],
        "credentials": [name for name, _, _ in logins],
        "custom_credentials": {name: route | (more or {}) for name, route, _ in logins},
        "tls_intercept": {"ca_env_vars": ["CODEX_CA_CERTIFICATE"]},
        "open_port": [PORT],
    }
    file = REPORT / f"{name}.profile.json"
    file.write_text(json.dumps({
        "meta": {"name": "trial"},
        "groups": {"include": ["system_read_linux_core"], "exclude": GROUPS},
        "workdir": {"access": "none"},
        "filesystem": {
            "read": ["/nix/store", "/run/current-system/sw", "/etc/static"],
            "allow": [str(folder), str(chat)],
            "allow_file": ["/dev/null", "/dev/zero", "/dev/full", "/dev/tty"],
        },
        "network": network,
        "credential_capture": {name: capture for name, _, capture in logins},
        "security": {"signal_mode": "isolated", "process_info_mode": "isolated"},
    }, indent=1))
    return ["nono", "run", "--silent", "--no-rollback", "--no-audit", "-v", "--log-file", str(REPORT / f"{name}.nono"), "--profile", str(file), "--"]


def clean(chat, **more):
    chosen = {"PATH": PATH, "HOME": str(chat), "USER": "sam", "LANG": "C.UTF-8", "TMPDIR": str(chat / "tmp")}
    return chosen | {name: str(value) for name, value in more.items()}


def inside(nono, environment, *command):
    """`nono` keeps its own data in a home that the agent cannot see."""
    return [*nono, "env", *(f"{name}={value}" for name, value in environment.items()), *command]


def outside():
    home = HOME / "nono"
    home.mkdir(exist_ok=True)
    return {"PATH": PATH, "HOME": str(home), "USER": "sam", "LANG": "C.UTF-8", "NONO_NO_UPDATE_CHECK": "1"}


def folders(name):
    folder, chat = HOME / "work" / name, HOME / "chats" / name
    for each in (folder, chat / "tmp"):
        shutil.rmtree(each, ignore_errors=True)
        each.mkdir(parents=True)
    return folder, chat


class Agent:
    def __init__(self, name, command, folder, environment):
        self.errors = (REPORT / f"{name}.errors").open("wb")
        self.wire = (REPORT / f"{name}.wire").open("w")
        self.process = subprocess.Popen(
            command, cwd=folder, env=environment, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=self.errors, start_new_session=True, text=True,
        )
        self.lines, self.number, self.said = queue.Queue(), 0, ""
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def send(self, message):
        text = json.dumps({"jsonrpc": "2.0"} | message)
        self.wire.write(f"> {text}\n")
        self.process.stdin.write(text + "\n")
        self.process.stdin.flush()

    def ask(self, method, params, seconds=60):
        self.number += 1
        self.send({"id": self.number, "method": method, "params": params})
        end = time.monotonic() + seconds
        while True:
            line = self.lines.get(timeout=max(0.1, end - time.monotonic()))
            if line is None:
                raise RuntimeError(f"the agent ended during {method}")
            self.wire.write(f"< {line}")
            try:
                message = json.loads(line)
            except ValueError:
                continue
            if message.get("id") == self.number and "method" not in message:
                if "error" in message:
                    raise RuntimeError(f"{method}: {message['error']}")
                return message["result"]
            if message.get("method") == "session/update":
                update = message["params"]["update"]
                if update.get("sessionUpdate") == "agent_message_chunk":
                    self.said += update["content"].get("text", "")
            elif "id" in message:
                self.send({"id": message["id"], "error": {"code": -32601, "message": "not here"}})

    def turn(self, folder):
        self.ask("initialize", {
            "protocolVersion": 1, "clientInfo": {"name": "trial", "version": "1"}, "clientCapabilities": {},
        })
        session = self.ask("session/new", {"cwd": str(folder), "mcpServers": []})["sessionId"]
        prompt = [{"type": "text", "text": "Name a bird"}]
        return self.ask("session/prompt", {"sessionId": session, "prompt": prompt})

    def end(self):
        try:
            os.killpg(self.process.pid, signal.SIGTERM)
            self.process.wait(10)
        except (ProcessLookupError, subprocess.TimeoutExpired):
            pass
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.process.wait()
        self.wire.close()
        self.errors.close()


def does_a_turn(name, command, folder, chat, environment):
    before, started = mark(), time.monotonic()
    agent = Agent(name, command, folder, environment)
    try:
        agent.turn(folder)
        row(f"{name} answers", "yes" if WORD in agent.said else f"NO, it said {agent.said[:300]!r}")
    except Exception as error:
        row(f"{name} answers", f"NO, {type(error).__name__} {str(error)[:600]}")
    finally:
        agent.end()
    row(f"{name} seconds", round(time.monotonic() - started, 1))
    seen = {}
    for each in asked_since(before):
        upgrade = " as WebSocket" if "upgrade" in each else ""
        key = f"{each['method']} {each['host']}{each['path'].split('?')[0]}{upgrade}"
        other = f", x-api-key {kind_of(each['x-api-key'])}" if "x-api-key" in each else ""
        account = f", account {each['chatgpt-account-id']}" if "chatgpt-account-id" in each else ""
        seen[f"{key} with {kind_of(each.get('authorization'))}{other}{account}"] = None
    row(f"{name} asked", "".join(f"\n    {each}" for each in seen) or "NOTHING")
    if chat:
        with (REPORT / f"{name}.agent").open("a") as log:
            for file in sorted(chat.rglob("*.log")):
                log.write(f"{file.name}\n{file.read_text(errors='replace')[-20000:]}\n")
        tokens = [token.encode() for token in REAL.values()]
        files = [file for place in (folder, chat) for file in place.rglob("*") if file.is_file()]
        leaks = [str(file) for file in files if any(token in file.read_bytes() for token in tokens)]
        row(f"{name} files of the chat with a real token", leaks or "none")


def probes():
    folder, chat = folders("probes")
    file = LOGINS / "probes.token"
    file.write_text(REAL["codex"])
    source = printing(file)
    route = login("probes", "https://chatgpt.com", source, "HELD_TOKEN")
    nono = profile("probes", folder, chat, [route], ["opencode.ai"])

    def run(*command, wrapper=nono):
        return subprocess.run(
            inside(wrapper, clean(chat), *command), cwd=folder, env=outside(), capture_output=True, text=True, timeout=60,
        )

    def fetch(question, *options, address="https://chatgpt.com/probe", wrapper=nono):
        done = run("curl", "-sS", "-m", "20", "-w", "\n%{http_code}", *options, address, wrapper=wrapper)
        body, _, status = done.stdout.rpartition("\n")
        try:
            seen = json.loads(body)
            key = kind_of(seen.get("x-api-key"))
            answer = f"{status}, the provider got {kind_of(seen.get('authorization'))}, x-api-key {key}"
        except ValueError:
            answer = f"{status}, never reached the provider: {body[:200]!r} {done.stderr[-300:]!r}"
        row(f"curl {question}", answer)

    done = subprocess.run(["nono", "profile", "validate", nono[-2]], env=outside(), capture_output=True, text=True)
    row("nono takes the profile", f"{done.returncode} {(done.stdout + done.stderr)[-600:]}")
    fetch("without a header")
    fetch("with a foreign Authorization", "-H", "Authorization: Bearer foreign")
    fetch("with a foreign x-api-key", "-H", "x-api-key: foreign")
    fetch("with two Authorization headers", "-H", "Authorization: Bearer foreign", "-H", "authorization: Bearer foreign2")
    fetch("to a site without a login", address="https://opencode.ai/probe")
    fetch("to a site that is not listed", address="https://auth.openai.com/probe")
    fetch("with another Host header", "-H", "Host: opencode.ai")
    done = run("sh", "-c", 'curl -sS -m 20 "$PROBES_BASE_URL/probe" -H "Authorization: Bearer foreign" -w " %{http_code}"')
    row("reverse address with a foreign token", (done.stdout + done.stderr)[-300:].replace(REAL["codex"], "THE REAL TOKEN"))
    done = run("env")
    row("variables hold a real token", "YES" if REAL["codex"] in done.stdout else "no")
    names = sorted(line.split("=")[0] for line in done.stdout.splitlines() if "nono" in line or "127.0.0.1" in line)
    row("variables that nono sets", names)
    done = run("cat", str(file))
    row("the login file can be read inside", "YES" if done.returncode == 0 else "no")
    rules = {"endpoint_rules": [{"method": "GET", "path": "/probe"}]}
    limited = profile("limited", folder, chat, [("probes", *route[1:])], more=rules)
    fetch("to an allowed request", wrapper=limited)
    fetch("to a request that is not allowed", address="https://chatgpt.com/probe/other", wrapper=limited)

    script = "curl -sS -m 20 https://chatgpt.com/probe/1; sleep 4; curl -sS -m 20 https://chatgpt.com/probe/2"
    before = mark()
    running = subprocess.Popen(
        inside(nono, clean(chat), "sh", "-c", script), cwd=folder, env=outside(),
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    end = time.monotonic() + 30
    while mark() == before and time.monotonic() < end:
        time.sleep(0.1)
    file.write_text(RENEWED_ACCESS)
    running.wait(60)
    row("a renewal during a chat", [kind_of(each.get("authorization")) for each in asked_since(before)])
    file.unlink()
    fetch("when the login is gone")


def codex():
    own = LOGINS / "codex"
    own.mkdir()
    (own / "auth.json").write_text(json.dumps(codex_login(REAL["codex"], "made-up-refresh")))
    source = [f"{PATH}/jq", "-er", ".tokens.access_token", str(own / "auth.json")]
    folder, chat = folders("codex")
    (chat / "codex").mkdir()
    (chat / "codex/auth.json").write_text(json.dumps(codex_login(HELD, "placeholder", HELD)))
    route = login("codex", "https://chatgpt.com", source, "MYCELIUM_LOGIN_CODEX")
    nono = profile("codex", folder, chat, [route])
    does_a_turn("codex", inside(nono, clean(chat, CODEX_HOME=chat / "codex"), "codex-acp"), folder, chat, outside())
    kept = json.loads((chat / "codex/auth.json").read_text())
    row("codex keeps its placeholder file", kept["tokens"]["access_token"] == HELD)


def vibe():
    own = LOGINS / "vibe.key"
    own.write_text(REAL["vibe"])
    source = printing(own)
    signed_in = {
        "version": 1, "access_token": HELD, "refresh_token": None, "id_token": HELD, "expires_at": NEVER,
        "id_token_expires_at": NEVER, "issuer": "https://auth.mistral.ai", "client_id": "829da7e7-628f-4795-829a-8cca609c76d4",
        "audience": "https://api.mistral.ai", "subject": "user-1", "tenant": None, "session_id": "session-1",
    }
    tokens = {"version": 1, "entries": {"cli-oidc:v1:tokens:fallback": json.dumps(signed_in)}}
    for name, mechanism, variable in [
        ("vibe_key", "api_key", "MISTRAL_API_KEY"), ("vibe_signed_in", "oidc", "MYCELIUM_LOGIN"),
    ]:
        folder, chat = folders(name)
        place = chat / "vibe"
        place.mkdir()
        choice = {"version": 1, "mechanism": mechanism, "source": "explicit"}
        (place / "auth_mechanism.json").write_text(json.dumps(choice))
        if mechanism == "oidc":
            (place / "oidc_tokens.json").write_text(json.dumps(tokens))
        nono = profile(name, folder, chat, [login(name, "https://api.mistral.ai", source, variable)])
        environment = clean(
            chat, VIBE_HOME=place, VIBE_ENABLE_TELEMETRY="false",
            PYTHON_KEYRING_BACKEND="keyring.backends.fail.Keyring",
        )
        does_a_turn(name, inside(nono, environment, "vibe-acp"), folder, chat, outside())


def model(name, **more):
    return {
        "id": name, "name": name, "release_date": "2026-01-01", "attachment": False, "reasoning": False,
        "temperature": True, "tool_call": True, "limit": {"context": 200000, "output": 8000},
        "cost": {"input": 1, "output": 1}, "modalities": {"input": ["text"], "output": ["text"]},
    } | more


def opencode():
    own = LOGINS / "opencode.key"
    own.write_text(REAL["opencode"])
    source = printing(own)

    def provider(name, variable, package, *models, **more):
        found = {each["id"]: each for each in models}
        return {name: {"id": name, "name": name, "env": [variable], "npm": package, "models": found} | more}

    claude = model("claude-sonnet-4-5", provider={"npm": "@ai-sdk/anthropic"})
    catalogue = (
        provider("openai", "OPENAI_API_KEY", "@ai-sdk/openai", model("gpt-5.5"), model("gpt-5.6"))
        | provider("mistral", "MISTRAL_API_KEY", "@ai-sdk/mistral", model("mistral-large-latest"))
        | provider("anthropic", "ANTHROPIC_API_KEY", "@ai-sdk/anthropic", model("claude-sonnet-4-5"))
        | provider(
            "opencode", "OPENCODE_API_KEY", "@ai-sdk/openai-compatible", claude, model("kimi-k2"),
            api="https://opencode.ai/zen/v1",
        )
    )
    imported = [{
        "id": "credential-1", "integrationID": "openai", "label": "default", "active": True,
        "value": {
            "type": "oauth", "methodID": "chatgpt-token-sharing", "access": "placeholder",
            "refresh": "placeholder", "expires": 0, "metadata": {"clientID": "client-1", "scopes": ["openid"]},
        },
    }]
    bearer = ("Authorization", "Bearer {}")
    openai, zen = "https://api.openai.com", "https://opencode.ai"
    for name, address, variable, header, chosen in [
        ("opencode_mistral_key", "https://api.mistral.ai", "MISTRAL_API_KEY", bearer, "mistral/mistral-large-latest"),
        ("opencode_openai_key", openai, "OPENAI_API_KEY", bearer, "openai/gpt-5.5"),
        ("opencode_anthropic_key", "https://api.anthropic.com", "ANTHROPIC_API_KEY", ("x-api-key", "{}"), "anthropic/claude-sonnet-4-5"),
        ("opencode_zen_key_claude", zen, "OPENCODE_API_KEY", bearer, "opencode/claude-sonnet-4-5"),
        ("opencode_zen_key_other", zen, "OPENCODE_API_KEY", bearer, "opencode/kimi-k2"),
        ("opencode_chatgpt", openai, "MYCELIUM_LOGIN", bearer, "openai/gpt-5.5"),
    ]:
        folder, chat = folders(name)
        (chat / "data/opencode").mkdir(parents=True)
        (chat / "models.json").write_text(json.dumps(catalogue))
        others = [site for site in ("models.dev", "opencode.ai") if not address.endswith(site)]
        nono = profile(name, folder, chat, [login(name, address, source, variable, *header)], others)
        (chat / "choose-port.js").write_text(Path(PORT_SCRIPT).read_text())
        environment = clean(
            chat, XDG_DATA_HOME=chat / "data", XDG_CACHE_HOME=chat / "cache",
            BUN_INSPECT_PRELOAD=chat / "choose-port.js", MYCELIUM_RUNTIME_PORT=PORT, OPENCODE_DISABLE_AUTOUPDATE=1,
            OPENCODE_MODELS_PATH=chat / "models.json", OPENCODE_DISABLE_MODELS_FETCH=1,
            OPENCODE_CONFIG_CONTENT=json.dumps({"model": chosen, "small_model": chosen}),
        )
        if name == "opencode_chatgpt":
            done = subprocess.run(
                inside(nono, environment, "opencode", "auth", "import", "--standalone"), cwd=folder,
                env=outside(), input=json.dumps(imported), capture_output=True, text=True, timeout=90,
            )
            row(f"{name} takes the placeholder", f"{done.returncode} {(done.stdout + done.stderr)[-300:]!r}")
        does_a_turn(name, inside(nono, environment, "opencode", "acp"), folder, chat, outside())
        if name == "opencode_chatgpt":
            done = subprocess.run(
                inside(nono, environment, "opencode", "auth", "logout", "openai", "credential-1", "--standalone"),
                cwd=folder, env=outside(), stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=90,
            )
            row(f"{name} forgets the placeholder", f"{done.returncode} {(done.stdout + done.stderr)[-300:]!r}")
            name = "opencode_chatgpt_then_key"
            nono = profile(name, folder, chat, [login(name, address, source, "OPENAI_API_KEY", *header)], others)
            does_a_turn(name, inside(nono, environment, "opencode", "acp"), folder, chat, outside())


def renewal():
    """Codex by itself, as Runtime starts it to look after a login that has ended."""
    folder, _ = folders("renewal")
    own = LOGINS / "ended"
    own.mkdir()
    ended = codex_login(jwt("ended", int(time.time()) - 60), "made-up-refresh")
    file = own / "auth.json"
    file.write_text(json.dumps(ended))
    RENEWED.write_text(json.dumps({
        "id_token": jwt("identity", FAR), "access_token": RENEWED_ACCESS, "refresh_token": "made-up-refresh-2",
    }))
    environment = clean(HOME, CODEX_HOME=own, TMPDIR="/tmp", SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt")
    before = mark()
    agent = Agent("renewal_when_asked", ["codex-acp", "cli", "app-server"], folder, environment)
    try:
        agent.ask("initialize", {"clientInfo": {"name": "trial", "version": "1"}})
        agent.send({"method": "initialized", "params": {}})
        agent.ask("account/read", {"refreshToken": True})
    except Exception as error:
        row("renewal when asked", f"{type(error).__name__} {str(error)[:300]}")
    finally:
        agent.end()
    renewed = json.loads(file.read_text())["tokens"]["access_token"] == RENEWED_ACCESS
    row("asking Codex renews the login", "yes" if renewed else "NO")
    row("requests for it", [f"{each['method']} {each['host']}{each['path']}" for each in asked_since(before)])
    file.write_text(json.dumps(ended))
    does_a_turn("renewal_with_a_turn", ["codex-acp"], folder, None, environment)
    renewed = json.loads(file.read_text())["tokens"]["access_token"] == RENEWED_ACCESS
    row("a turn renews the login", "yes" if renewed else "NO")


REPORT.mkdir()
LOGINS.mkdir(mode=0o700)
broken = []
PARTS = {part.__name__: part for part in (codex, vibe, opencode, probes, renewal)}
for part in [PARTS[name] for name in CHOSEN or PARTS]:
    try:
        part()
    except Exception:
        broken.append(part.__name__)
        row(f"BROKEN {part.__name__}", traceback.format_exc())
    (REPORT / "report.txt").write_text("\n".join(rows) + "\n")
for file in sorted(file for kind in ("errors", "nono", "agent") for file in REPORT.glob(f"*.{kind}")):
    print(f"--- {file.name}\n{file.read_text(errors='replace')[-2500:]}")
sys.exit(bool(broken))
