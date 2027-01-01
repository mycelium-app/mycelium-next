"""ubuntu.py <cloud image of Ubuntu 22.04 or later> <folder that pack.sh wrote> <acp_mock program>

Installs Mycelium Runtime with install.sh in a new virtual machine without Nix, runs a chat in a
sandbox, joins a control plane node and an arbiter, runs a chat on that node too, publishes
three versions to them: a newer one, a broken one, and one with a wrong checksum, and starts a
sign-in of each agent in the sandbox, up to its page. Needs /dev/kvm, the internet, and qemu and
cloud-utils in PATH:

    nix shell nixpkgs#qemu_kvm nixpkgs#cloud-utils -c python3 -I nix/trials/ubuntu.py ...
"""

import functools
import http.server
import json
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import urllib.parse
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HOST = "10.0.2.2"
PEOPLE = ("sam", "alex", "robin")
INSTALLED = ".local/share/mycelium-runtime"
TOOLS = {
    "claude-agent-acp --cli --version": "claude-code",
    "codex-acp cli -V": "codex",
    "opencode --version": "opencode",
    "vibe-acp --version": "vibe",
    "nono --version": "nono",
    "restic version": "restic",
}
BRIDGE = """
import os, socket, sys, threading
server = socket.socket(socket.AF_UNIX)
server.connect(os.environ["XDG_RUNTIME_DIR"] + "/mycelium-runtime/server.sock")
def answer():
    while part := server.recv(65536):
        sys.stdout.buffer.write(part)
        sys.stdout.buffer.flush()
    os._exit(0)
threading.Thread(target=answer, daemon=True).start()
while part := sys.stdin.buffer.readline():
    server.sendall(part)
"""
STAND_IN = """#!/bin/sh
tools=$(dirname "$(dirname "$(readlink -f "$0")")")
exec "$tools/stand-in/acp_mock" "$@"
"""
DROP_IN = """[Service]
Environment=MYCELIUM_RUNTIME_DEFAULT_HARNESS=mock MYCELIUM_RUNTIME_NO_PUBLIC_RELAYS=true
"""
OWN_RELEASES = """[Service]
Environment=MYCELIUM_RUNTIME_RELEASES={address}
"""
BROKEN = """#!/bin/sh
if [ "$1" = --version ]; then echo "{program} {version}"; exit; fi
exit 1
"""


def wait_until(what, is_done, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if found := is_done():
            return found
        time.sleep(1)
    raise AssertionError(f"{what}: not within {seconds} seconds")


class Machine:
    def __init__(self, work, image):
        self.work, self.key = work, work / "key"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", self.key], check=True)
        disk = work / "disk.qcow2"
        subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2",
                        "-b", image.resolve(), disk, "24G"], check=True)
        users = [{
            "name": name, "shell": "/bin/bash", "sudo": "ALL=(ALL) NOPASSWD:ALL",
            "ssh_authorized_keys": [self.key.with_suffix(".pub").read_text().strip()],
        } for name in PEOPLE]
        (work / "user").write_text("#cloud-config\n" + json.dumps({"users": users}))
        (work / "meta").write_text(json.dumps({"instance-id": "trial", "local-hostname": "atlas"}))
        subprocess.run(["cloud-localds", work / "seed.img", work / "user", work / "meta"], check=True)
        monitor = work / "monitor"
        self.process = subprocess.Popen([
            "qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-smp", "2", "-m", "2048",
            "-display", "none", "-serial", f"file:{work / 'console'}",
            "-monitor", f"unix:{monitor},server,nowait",
            "-drive", f"file={disk},if=virtio,cache=unsafe", "-drive", f"file={work / 'seed.img'},if=virtio,format=raw",
            "-nic", "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:0-:22",
        ])
        self.port = wait_until("the monitor", lambda: self.forwarded_port(monitor), 20)
        wait_until("SSH", lambda: self.run("sam", "true").returncode == 0, 120)
        self.done("sam", "cloud-init status --wait > /dev/null || true")

    @staticmethod
    def forwarded_port(monitor):
        import socket
        with socket.socket(socket.AF_UNIX) as asked:
            try:
                asked.connect(str(monitor))
            except OSError:
                return None
            asked.settimeout(2)
            asked.sendall(b"info usernet\n")
            said = b""
            try:
                while part := asked.recv(4096):
                    said += part
            except TimeoutError:
                pass
        found = re.search(rb"HOST_FORWARD\]\s+\d+\s+127\.0\.0\.1\s+(\d+)", said)
        return found and int(found[1])

    def ssh(self, person, *options):
        return ["ssh", "-q", "-i", self.key, "-p", str(self.port), "-o", "StrictHostKeyChecking=no",
                "-o", "UserKnownHostsFile=/dev/null", "-o", "ConnectTimeout=5", *options,
                f"{person}@127.0.0.1"]

    def run(self, person, command, **options):
        options = {"stdin": subprocess.DEVNULL} | options
        return subprocess.run([*self.ssh(person), command], stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, timeout=900, **options)

    def done(self, person, command):
        ran = self.run(person, command)
        assert ran.returncode == 0, f"{command}\n{ran.stdout}"
        return ran.stdout

    def write(self, person, place, content):
        subprocess.run([*self.ssh(person), f"cat > {place} && chmod 755 {place}"], input=content, check=True)

    def end(self):
        self.process.kill()
        self.process.wait()


class Releases(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass


class Server:
    """A connection to the Runtime of one person."""

    def __init__(self, machine, person):
        command = f"python3 -I -c '{BRIDGE}'"
        self.process = subprocess.Popen([*machine.ssh(person), command], stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, text=True)
        self.told, self.last = [], 0
        self.send({"hello": {"version": 8}})
        assert "hello" in self.read(), "no hello"

    def end(self):
        self.process.kill()
        self.process.wait()

    def send(self, message):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def read(self):
        timer = threading.Timer(120, self.process.kill)
        timer.start()
        line = self.process.stdout.readline()
        timer.cancel()
        assert line, "the server said nothing for 120 seconds, or closed the connection"
        return json.loads(line)

    def ask(self, command):
        self.last += 1
        self.send({"request": {"id": self.last, "command": command}})
        while True:
            message = self.read()
            answer = message.get("answer")
            if answer and answer["id"] == self.last:
                assert "Ok" in answer["result"], (command, answer)
                return answer["result"]["Ok"]
            self.told.append(message)

    def next(self, kind):
        while True:
            message = self.told.pop(0) if self.told else self.read()
            if kind in message:
                return message[kind]


def publish(site, files):
    version = (files / "latest").read_text().strip()
    there = site / "download" / f"v{version}"
    there.mkdir(parents=True)
    for file in files.glob("*-portable-*"):
        shutil.copy(file, there)
    latest = site / "latest" / "download"
    latest.mkdir(parents=True, exist_ok=True)
    shutil.copy(files / "latest", latest)
    shutil.copy(ROOT / "install.sh", site)
    return version


def another_version(version, major):
    return f"{major}.{version.split('.', 1)[1]}"


def with_version(program, old, new):
    """A program of version `old` that says it is `new`, which differs in its first digit only.
    The compiler also keeps the first four characters of a version in the code itself."""
    old, new = old.encode(), new.encode()
    changed = bytearray(program.replace(old, new))
    first_header, = struct.unpack_from("<Q", program, 32)
    size, count = struct.unpack_from("<HH", program, 54)
    for header in range(first_header, first_header + size * count, size):
        kind, flags, start, _, _, length = struct.unpack_from("<IIQQQQ", program, header)
        if kind == 1 and flags & 1:
            changed[start:start + length] = changed[start:start + length].replace(old[:4], new[:4])
    return bytes(changed)


def publish_another(site, work, files, old, version, broken=False):
    packed = work / f"mycelium-runtime-{version}"
    packed.mkdir()
    archive, = files.glob("*-portable-*.tar.xz")
    subprocess.run(["tar", "-xf", archive, "-C", packed, "--strip-components=1"], check=True)
    for program in (packed / "bin").iterdir():
        if broken:
            program.write_text(BROKEN.format(program=program.name, version=version))
        else:
            program.write_bytes(with_version(program.read_bytes(), old, version))
    there = site / "download" / f"v{version}"
    there.mkdir()
    name = f"mycelium-runtime-{version}-portable-x86_64-linux.tar.xz"
    subprocess.run(["tar", "-C", work, "-I", "xz -T4 -0", "-cf", there / name, packed.name], check=True)
    digest = subprocess.run(["sha256sum", name], cwd=there, stdout=subprocess.PIPE, check=True).stdout
    (there / f"{name}.sha256").write_bytes(digest)
    (site / "latest" / "download" / "latest").write_text(version + "\n")
    shutil.rmtree(packed)


def updates_only_from_the_trial(machine, person, service, address):
    folder = f".config/systemd/user/{service}.service.d"
    machine.done(person, f"mkdir -p {folder}")
    machine.write(person, f"{folder}/releases.conf", OWN_RELEASES.format(address=address).encode())


def set_up_the_service(machine, person, service):
    machine.write(person, f".config/systemd/user/{service}.service.d/trial.conf", DROP_IN.encode())
    machine.done(person, f"systemctl --user daemon-reload && systemctl --user restart {service}")


def installs_and_runs_what_it_printed(machine, address, version):
    machine.done("sam", "! command -v nix")
    updates_only_from_the_trial(machine, "sam", "mycelium-runtime", address)
    said = machine.done("sam", f"curl -fsSL {address}/install.sh | MYCELIUM_RUNTIME_RELEASES={address} sh")
    print(said)
    commands = re.findall(r"^  (sudo .*)$|Then run: (.*)$", said, re.MULTILINE)
    commands = [first or then for first, then in commands]
    assert any("enable-linger" in it for it in commands), said
    limit = machine.run("sam", "cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns").stdout.strip()
    assert any("apparmor_parser" in it for it in commands) == (limit == "1"), said
    for command in commands:
        machine.done("sam", command)
    again = machine.done("sam", f"curl -fsSL {address}/install.sh | MYCELIUM_RUNTIME_RELEASES={address} sh")
    assert "sudo" not in again, again
    machine.done("sam", "systemctl --user is-active mycelium-runtime")
    assert machine.done("sam", ".local/bin/runtime_server --version").split()[-1] == version


def every_tool_runs(machine):
    listed = json.loads(machine.done("sam", f"cat {INSTALLED}/current/share/mycelium-runtime/tools.json"))
    versions = {tool["name"]: tool["version"] for tool in listed}
    for command, name in TOOLS.items():
        said = machine.done("sam", f"{INSTALLED}/current/tools/bin/{command}")
        print(f"{name}: {said.strip()}")
        assert versions[name] in said, said


def wait_for_server(machine, person):
    socket = "$XDG_RUNTIME_DIR/mycelium-runtime/server.sock"
    wait_until("the server", lambda: machine.run(person, f"test -S {socket}").returncode == 0, 60)


def a_chat_in_a_sandbox_answers(machine, person, acp_mock):
    tools = f"{INSTALLED}/current/tools"
    machine.done(person, f"mkdir -p {tools}/stand-in")
    machine.write(person, f"{tools}/stand-in/acp_mock", acp_mock.read_bytes())
    machine.write(person, f"{tools}/bin/acp_mock", STAND_IN.encode())
    set_up_the_service(machine, person, "mycelium-runtime")
    wait_for_server(machine, person)
    server = Server(machine, person)
    chat, prompt = str(uuid.uuid4()), str(uuid.uuid4())
    server.ask({"start_chat": {
        "chat": chat, "group": None, "folder": "throwaway", "tags": [], "route": None,
        "agent": {"harness": "mock", "model": None},
    }})
    server.ask({"follow": {"chat": chat, "from": "start"}})
    server.ask({"send_prompt": {"chat": chat, "prompt": prompt, "content": [{"type": "text", "text": "hello"}]}})
    seen = []
    while not any(entry["kind"] in ("turn_ended", "chat_paused") for entry in seen):
        seen += server.next("entries")["entries"]
    starts = [entry["data"] for entry in seen if entry["kind"] == "agent_starting"]
    transcript = json.dumps(seen, indent=1)
    assert starts and starts[-1]["sandboxed"], transcript
    said = "".join(re.findall(r'"text": "([^"]*)"', transcript.split('"turn_started"')[-1]))
    assert "Echo:" in said.replace("\\", ""), transcript


def sam_creates_the_network(machine):
    server = Server(machine, "sam")
    server.ask({"create_network": {"name": "atlas"}})
    server.end()


def others_join(machine, address):
    server = Server(machine, "sam")
    for person, words, name, role in (("alex", "", "orion", "control_plane"),
                                      ("robin", "arbiter", "willow", "arbiter")):
        service = "mycelium-arbiter" if role == "arbiter" else "mycelium-runtime"
        updates_only_from_the_trial(machine, person, service, address)
        code = server.ask("invite")["invitation"]["code"]
        terminal = subprocess.Popen(machine.ssh(person, "-tt"), stdin=subprocess.PIPE,
                                    stdout=subprocess.PIPE, text=True)
        type_line(terminal, f"curl -fsSL {address}/install.sh | MYCELIUM_RUNTIME_RELEASES={address} sh -s -- {words}")
        said = read_to(terminal, "type the code:") + read_to(terminal, "\n") + read_to(terminal, "\n")
        printed = said.splitlines()[-1].strip()
        assert printed.startswith("~/.local/bin/"), said
        type_line(terminal, printed)
        said += read_to(terminal, "Join code:")
        type_line(terminal, code)
        joining = server.next("machine_joining")
        shown = read_to(terminal, "Type yes if they are the same:")
        for picture in joining["pictures"]:
            assert picture["name"] in shown, (joining, shown)
        type_line(terminal, "yes")
        server.ask({"confirm_machine": {"machine": joining["machine"], "name": name, "role": role}})
        joined = read_to(terminal, "Joined.")
        type_line(terminal, "exit")
        rest = joined + terminal.stdout.read()
        assert terminal.wait() == 0, said + shown + rest
        machine.done(person, f"systemctl --user is-active {service}")
        assert f"sudo loginctl enable-linger {person}" in said, said
        machine.done(person, f"sudo loginctl enable-linger {person}")
        set_up_the_service(machine, person, service)

    machines = wait_until("three machines online", lambda: all_online(machine), 60)
    own = next(it for it in machines if it["is_this_machine"])
    assert own["sandbox_gaps"] == [], own


def every_agent_shows_its_page_to_sign_in(machine):
    without_page = []
    for harness in ("vibe", "claude", "codex"):
        server, account = Server(machine, "sam"), str(uuid.uuid4())
        kind = {"subscription": {"harness": harness}}
        server.ask({"change_settings": {"changes": [[{"account": account}, {"name": harness, "kind": kind}]]}})
        server.ask({"start_sign_in": {
            "machine": None, "harness": harness, "account": account, "sandboxed": True,
        }})
        timer = threading.Timer(180, server.process.kill)
        timer.start()
        try:
            told = server.next("sign_in")
            while "output" in told:
                told = server.next("sign_in")
        except AssertionError as error:
            told = str(error)
        timer.cancel()
        server.end()
        if "page" in told:
            print(f"{harness}: a page of {urllib.parse.urlsplit(told['page']['address']).hostname}")
        else:
            print(f"{harness}: no page, {told}")
            without_page.append(harness)

    assert not without_page, f"no page to sign in: {', '.join(without_page)}"


def list_machines(machine):
    server = Server(machine, "sam")
    try:
        return server.ask("list_machines")["machines"]
    finally:
        server.end()


def all_online(machine):
    try:
        machines = list_machines(machine)
    except (AssertionError, BrokenPipeError):
        return None
    return machines if len(machines) == 3 and all(it["is_online"] for it in machines) else None


def agent_of(machine):
    return machine.done("sam", "pgrep -u sam -x acp_mock").split()


def every_machine_updates_and_the_agent_goes_on(machine, site, work, files, version):
    agent = agent_of(machine)
    newer = another_version(version, 1)
    publish_another(site, work, files, version, newer)
    machine.done("robin", "systemctl --user restart mycelium-arbiter")
    machine.done("alex", "systemctl --user restart mycelium-runtime")
    machine.done("sam", "systemctl --user restart mycelium-runtime")

    def all_newer():
        machines = all_online(machine)
        return machines and all(it["version"] == newer for it in machines) and all(
            person_version(machine, person, program) == newer
            for person, program in (("sam", "runtime_server"), ("alex", "runtime_server"), ("robin", "runtime_arbiter"))
        )

    wait_until("three machines with the new version", all_newer, 600)
    assert agent_of(machine) == agent, "the agent did not go on"
    machine.done("sam", f"test -d {INSTALLED}/versions/{version}")


def person_version(machine, person, program):
    return machine.done(person, f".local/bin/{program} --version").split()[-1]


def a_broken_version_goes_back(machine, site, work, files, version):
    newer, broken = another_version(version, 1), another_version(version, 2)
    publish_another(site, work, files, version, broken, broken=True)
    machine.done("sam", "systemctl --user restart mycelium-runtime")

    def went_back():
        said = json.loads(machine.done("sam", f"cat {INSTALLED}/update.json"))
        return said if said["version"] == broken and "failed" in said["outcome"] else None

    print(wait_until("a failed update", went_back, 300))
    wait_for_server(machine, "sam")
    machines = wait_until("three machines online again", lambda: all_online(machine), 120)
    assert_all_stayed(machine, machines, newer, broken)


def a_wrong_checksum_changes_nothing(machine, address, site, work, files, version):
    newer, damaged = another_version(version, 1), another_version(version, 3)
    publish_another(site, work, files, version, damaged)
    checksum, = (site / "download" / f"v{damaged}").glob("*.sha256")
    checksum.write_text("0" * 64 + checksum.read_text()[64:])
    installing = machine.run("sam", f"curl -fsSL {address}/install.sh | MYCELIUM_RUNTIME_RELEASES={address} sh")
    assert installing.returncode != 0 and "does not match its checksum" in installing.stdout, installing.stdout
    machine.done("sam", "systemctl --user restart mycelium-runtime")

    def refused():
        machines = all_online(machine)
        updates = machines and own_updates(machines)
        return machines if updates and f'"failed": {{"version": "{damaged}"' in json.dumps(updates["state"]) else None

    machines = wait_until("a refused download", refused, 300)
    assert_all_stayed(machine, machines, newer, damaged)
    machine.done("sam", f"! test -e {INSTALLED}/versions/{damaged}")


def own_updates(machines):
    return next(it for it in machines if it["is_this_machine"])["updates"]


def assert_all_stayed(machine, machines, newer, refused):
    assert own_updates(machines)["state"]["failed"]["version"] == refused, machines
    for person, program in (("sam", "runtime_server"), ("alex", "runtime_server"), ("robin", "runtime_arbiter")):
        assert person_version(machine, person, program) == newer, person


def type_line(terminal, line):
    terminal.stdin.write(line + "\n")
    terminal.stdin.flush()


def read_to(terminal, text):
    said = ""
    timer = threading.Timer(600, terminal.kill)
    timer.start()
    while not said.endswith(text):
        part = terminal.stdout.read(1)
        assert part, said
        said += part
    timer.cancel()
    return said


def what_happened(machine):
    try:
        machines = json.dumps(list_machines(machine), indent=1)
    except (AssertionError, BrokenPipeError) as error:
        machines = f"No list of machines: {error}"
    journal = machine.run("sam", "sudo journalctl --no-pager -n 150 _COMM=systemd + _COMM=runtime_server"
                          " + _COMM=runtime_arbiter + _TRANSPORT=kernel | grep -v STATUS").stdout
    return machines + "\n" + journal


def main():
    image, files, acp_mock = map(Path, sys.argv[1:])
    with tempfile.TemporaryDirectory(prefix="ubuntu-trial-", dir="/var/tmp") as work:
        work = Path(work)
        site = work / "site"
        site.mkdir()
        version = publish(site, files)
        handler = functools.partial(Releases, directory=site)
        releases = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=releases.serve_forever, daemon=True).start()
        address = f"http://{HOST}:{releases.server_port}"
        machine = Machine(work, image)
        needed_by_the_rest = (installs_and_runs_what_it_printed, sam_creates_the_network, others_join)
        failed = []
        try:
            print(f"Linux {machine.done('sam', 'uname -r').strip()}", flush=True)
            for part in (
                lambda: installs_and_runs_what_it_printed(machine, address, version),
                lambda: every_tool_runs(machine),
                lambda: a_chat_in_a_sandbox_answers(machine, "sam", acp_mock),
                lambda: sam_creates_the_network(machine),
                lambda: every_agent_shows_its_page_to_sign_in(machine),
                lambda: others_join(machine, address),
                lambda: a_chat_in_a_sandbox_answers(machine, "alex", acp_mock),
                lambda: every_machine_updates_and_the_agent_goes_on(machine, site, work, files, version),
                lambda: a_broken_version_goes_back(machine, site, work, files, version),
                lambda: a_wrong_checksum_changes_nothing(machine, address, site, work, files, version),
            ):
                started = time.monotonic()
                name = part.__code__.co_names[0]
                try:
                    part()
                except Exception:
                    print(f"FAIL {name}", flush=True)
                    traceback.print_exc(file=sys.stdout)
                    print(what_happened(machine))
                    failed.append(name)
                    if name in [it.__name__ for it in needed_by_the_rest]:
                        break
                    continue
                print(f"ok   {name}, {time.monotonic() - started:.0f} s", flush=True)
        finally:
            machine.end()
    sys.exit(f"failed: {', '.join(failed)}" if failed else 0)


main()
