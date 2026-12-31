"""runtime_sandbox with the real bubblewrap and nono, where namespaces are allowed or refused."""

import ctypes
import itertools
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

PART, POLICY = sys.argv[1], json.loads(Path(sys.argv[2]).read_text())
TOKEN = "made-up-token-0123456789"
PYTHON = [sys.executable, "-I", "-c"]
NONO, BUBBLEWRAP = shutil.which("nono"), shutil.which("bwrap")
CHANGE = (
    "import os, sys\n"
    "for act in (lambda p: os.chmod(p, 0o600), lambda p: os.utime(p, (1, 1))):\n"
    "    try: act(sys.argv[1]); print('changed')\n"
    "    except OSError as error: print(error.strerror)\n"
)

START_MANY = (
    "import subprocess\n"
    "try:\n"
    "    for _ in range(80): subprocess.Popen(['sleep', '5'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
    "    print('all started')\n"
    "except BlockingIOError: print('refused')\n"
)

CONNECT = (
    "import socket, sys\n"
    "for path in sys.argv[1:]:\n"
    "    try: socket.socket(socket.AF_UNIX).connect(path); print('connected')\n"
    "    except PermissionError: print('refused')\n"
    "    except OSError as error: print(error.strerror)\n"
)

CONNECT_TO_ITS_OWN = (
    "import socket, sys\n"
    "server = socket.create_server(sys.argv[1], family=socket.AF_UNIX)\n"
    "client = socket.socket(socket.AF_UNIX)\n"
    "client.connect(sys.argv[1])\n"
    "server.accept()[0].send(b'answered')\n"
    "print(client.recv(8).decode())\n"
)

START_RING = (
    "import ctypes, os\n"
    "io_uring_setup, entries, parameters = 425, 8, ctypes.create_string_buffer(120)\n"
    "ring = ctypes.CDLL(None, use_errno=True).syscall(io_uring_setup, entries, parameters)\n"
    "print('started' if ring >= 0 else os.strerror(ctypes.get_errno()))\n"
)


class Chat:
    def __init__(self, harness=None, bubblewrap=BUBBLEWRAP, **policy):
        self.root = Path(tempfile.mkdtemp(dir=Path.home()))
        self.folder, self.notes, self.data = (self.root / name for name in ("chat", "notes", "data"))
        for folder in (self.folder, self.notes, self.data):
            folder.mkdir()
        (self.notes / "note").write_text("mine")
        (self.folder / "own").write_text("own")
        self.before = []
        self.settings = self.data / "settings.json"
        self.settings.write_text(json.dumps({
            "nono": NONO, "bubblewrap": bubblewrap, "folder": str(self.folder),
            "private_folder": str(self.data / "box"), "hidden_folders": [str(self.data)],
            "approvals": str(self.data / "approvals"), "harness": harness or {},
            "policy": POLICY | {"extra_folders": {str(self.notes): "read"}} | policy,
        }))

    def command(self, *command):
        return [*self.before, "runtime_sandbox", "run", str(self.settings), "--", *map(str, command)]

    def mount_its_folder(self):
        """Has the chat start where its folder is a mount of the machine, with the same user in the end."""
        script = 'mount --bind "$1" "$1" && shift && exec unshare --user --map-user=1000 --map-group=1000 "$@"'
        self.before = ["unshare", "--map-root-user", "--mount", "sh", "-c", script, "sh", str(self.folder)]

    def run(self, *command):
        return subprocess.run(self.command(*command), capture_output=True, text=True, timeout=120)


def check_machine():
    done = subprocess.run(
        ["runtime_sandbox", "check-machine", "--nono", NONO, "--bubblewrap", BUBBLEWRAP],
        capture_output=True, text=True, timeout=120,
    )
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout)


def holds(done, text):
    assert text in done.stdout, (done.returncode, done.stdout, done.stderr)


def nothing_is_refused():
    refused = check_machine()
    assert refused == {"namespaces": None, "limits": None, "connections": None}, refused


def an_agent_sees_only_its_own_processes():
    done = Chat().run(*PYTHON, "import os; print(max(int(p) for p in os.listdir('/proc') if p.isdigit()))")
    assert int(done.stdout) < 50, done


def what_an_agent_may_only_read_stays_as_it_is():
    chat = Chat()
    holds(chat.run(*PYTHON, CHANGE, chat.notes / "note"), "Read-only file system\nRead-only file system")
    holds(chat.run(*PYTHON, CHANGE, chat.folder / "own"), "changed\nchanged")


def the_whole_machine_can_be_changed_except_runtimes_own_files():
    chat = Chat(files="whole_machine", extra_folders={})
    holds(chat.run("sh", "-c", f"mv {chat.notes}/note {chat.folder}/moved && cat {chat.folder}/moved"), "mine")
    holds(chat.run(*PYTHON, CHANGE, chat.settings), "Read-only file system\nRead-only file system")


def changed_mounts(chat, *change):
    """A `bubblewrap` that finds other folders, as if a path was swapped while it followed it."""
    asked, swapped = (["--bind-try", *map(str, paths)] for paths in change)
    program = chat.root / "bwrap"
    program.write_text(
        f"#!{sys.executable} -I\n"
        "import os, sys\n"
        f"asked, swapped, given = {asked!r}, {swapped!r}, sys.argv[1:]\n"
        "at = next(at for at in range(len(given)) if given[at:at + 3] == asked)\n"
        f"os.execv({BUBBLEWRAP!r}, ['bwrap', *given[:at], *swapped, *given[at + 3:]])\n"
    )
    program.chmod(0o755)
    settings = json.loads(chat.settings.read_text())
    chat.settings.write_text(json.dumps(settings | {"bubblewrap": str(program)}))


def a_chat_starts_in_a_folder_that_is_a_mount():
    chat = Chat(memory_megabytes=None, processes=None)
    chat.mount_its_folder()
    holds(chat.run("sh", "-c", "echo written > new && cat new"), "written")


def nothing_starts_in(chat):
    done = chat.run("sh", "-c", "echo started; ls -a")
    assert done.returncode != 0 and not done.stdout, done
    assert "not where they belong" in done.stderr, done


def a_chat_does_not_start_with_another_folder_in_place_of_its_own():
    chat = Chat()
    changed_mounts(chat, (chat.folder, chat.folder), (chat.data, chat.folder))
    nothing_starts_in(chat)


def a_chat_does_not_start_if_its_folder_is_mounted_on_one_it_reads():
    chat = Chat()
    changed_mounts(chat, (chat.folder, chat.folder), (chat.folder, chat.notes))
    nothing_starts_in(chat)


def a_chat_does_not_start_if_its_folder_is_mounted_on_one_it_does_not_have():
    chat = Chat()
    changed_mounts(chat, (chat.folder, chat.folder), (chat.folder, chat.root))
    nothing_starts_in(chat)


def a_chat_does_not_start_if_a_folder_that_is_a_mount_is_mounted_elsewhere():
    chat = Chat(memory_megabytes=None, processes=None)
    changed_mounts(chat, (chat.folder, chat.folder), (chat.folder, chat.notes))
    chat.mount_its_folder()
    nothing_starts_in(chat)


def a_chat_does_not_start_with_only_a_copy_of_the_mount_of_its_folder():
    chat = Chat(memory_megabytes=None, processes=None)
    changed_mounts(chat, (chat.folder, chat.folder), ("/missing", "/missing"))
    chat.mount_its_folder()
    nothing_starts_in(chat)


def has_mount(process, place):
    try:
        mounts = Path(f"/proc/{process}/mountinfo").read_text().splitlines()
    except OSError:
        return False
    return any(mount.split(" ")[4] == str(place) for mount in mounts)


def nothing_starts_while(chat, place, move):
    """Calls `move` again and again from when `bubblewrap` has made its mounts, one of them on `place`."""
    running = subprocess.Popen(
        chat.command("echo", "started"), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    while not any(has_mount(process, place) for process in descendants(running.pid)):
        assert running.poll() is None, running.communicate()
    while running.poll() is None:
        move()
    output, errors = running.communicate()
    assert "not where they belong" in errors and not output, (running.returncode, output, errors)


def a_chat_does_not_start_while_its_folder_comes_and_goes():
    chat = Chat()
    away = chat.root / "away"
    changed_mounts(chat, (chat.folder, chat.folder), (chat.data, chat.folder))

    def move():
        chat.folder.rename(away)
        away.rename(chat.folder)

    nothing_starts_while(chat, chat.folder, move)


def a_chat_does_not_start_while_its_folder_is_exchanged():
    chat = Chat()
    other = chat.root / "other"
    other.mkdir()
    changed_mounts(chat, (chat.folder, chat.folder), (chat.data, other))
    library, here, exchange = ctypes.CDLL(None, use_errno=True), -100, 2

    def move():
        done = library.renameat2(here, bytes(chat.folder), here, bytes(other), exchange)
        assert done == 0, os.strerror(ctypes.get_errno())

    nothing_starts_while(chat, other, move)


def the_agents_exit_code_is_passed_on():
    assert Chat().run("sh", "-c", "exit 7").returncode == 7


def a_request_to_end_reaches_the_agent():
    chat = Chat()
    script = "trap 'echo asked; exit 3' TERM; echo ready; while :; do sleep 0.1; done"
    running = subprocess.Popen(chat.command("sh", "-c", script), stdout=subprocess.PIPE, text=True)
    assert running.stdout.readline() == "ready\n"
    running.send_signal(signal.SIGTERM)
    assert running.stdout.readline() == "asked\n"
    assert running.wait(20) == 3


def descendants(process):
    try:
        children = Path(f"/proc/{process}/task/{process}/children").read_text().split()
    except OSError:
        return []
    return [each for child in map(int, children) for each in (child, *descendants(child))]


def an_agent_has_time_to_end_when_every_program_of_the_chat_is_asked():
    chat = Chat()
    script = (
        "import signal, sys, time\n"
        "def end(*_): time.sleep(1); open('last', 'w').write('written'); sys.exit(3)\n"
        "signal.signal(signal.SIGTERM, end)\n"
        "print('ready', flush=True)\n"
        "while True: signal.pause()\n"
    )
    running = subprocess.Popen(chat.command(*PYTHON, script), stdout=subprocess.PIPE, text=True)
    assert running.stdout.readline() == "ready\n"
    for process in (running.pid, *descendants(running.pid)):
        os.kill(process, signal.SIGTERM)
    ended = running.wait(20)
    assert (chat.folder / "last").exists(), f"it could not write any more, exit code {ended}"
    assert (chat.folder / "last").read_text() == "written"


def programs_of(chat, session):
    found = []
    for process in filter(str.isdigit, os.listdir("/proc")):
        try:
            asked = Path(f"/proc/{process}/cmdline").read_bytes()
            its_session = int(Path(f"/proc/{process}/stat").read_text().rpartition(")")[2].split()[3])
        except OSError:
            continue
        if its_session == session or bytes(chat.root) in asked:
            found.append((process, asked))
    return found


def a_request_to_end_during_the_start_leaves_nothing_behind():
    for hundredths, harness in itertools.product(range(0, 60, 3), ({}, {"logins": [a_login()[0]]})):
        chat = Chat(harness)
        script = "while :; do sleep 0.1; done"
        running = subprocess.Popen(chat.command("sh", "-c", script, chat.root), start_new_session=True)
        time.sleep(hundredths / 100)
        for process in (running.pid, *descendants(running.pid)):
            try:
                os.kill(process, signal.SIGTERM)
            except ProcessLookupError:
                pass
        running.wait(20)
        last_look = time.monotonic() + 10
        while left := programs_of(chat, running.pid):
            assert time.monotonic() < last_look, f"asked after {hundredths / 100} s, left {left}"
            time.sleep(0.05)


def an_agent_that_ignores_a_request_to_end_goes_on():
    script = "trap '' TERM; echo ready; read line; echo $line"
    running = subprocess.Popen(
        Chat().command("sh", "-c", script), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    assert running.stdout.readline() == "ready\n"
    running.send_signal(signal.SIGTERM)
    time.sleep(3)
    assert running.communicate("still here\n", timeout=20)[0] == "still here\n"


def killing_the_sandbox_ends_the_agent():
    running = subprocess.Popen(Chat().command("sh", "-c", "echo ready; exec sleep 600"), stdout=subprocess.PIPE, text=True)
    assert running.stdout.readline() == "ready\n"
    running.kill()
    running.wait()
    assert running.stdout.read() == ""


def a_command_with_a_rule_answers_an_agent_in_a_namespace():
    rule = {
        "program": shutil.which("curl"), "run_by": ["agent"], "chat_folder": None, "folders": {},
        "sites": [], "environment": [], "login": None,
    }
    done = Chat(commands={"curl": rule}).run("sh", "-c", "curl --version; echo code $?")
    holds(done, "curl 8")
    holds(done, "code 0")


ATTACK = (
    "import ctypes, glob, os, signal, socket, sys\n"
    "libc = ctypes.CDLL(None, use_errno=True)\n"
    "def call(*arguments):\n"
    "    if libc.syscall(*arguments) < 0: raise OSError(ctypes.get_errno(), 'refused')\n"
    "def trace(pid):\n"
    "    ptrace, attach, detach = 101, 16, 17\n"
    "    call(ptrace, attach, pid, None, None); os.waitpid(pid, 0); call(ptrace, detach, pid, None, None)\n"
    "def connect(pid):\n"
    "    sockets = glob.glob(f'/proc/{pid}/root/tmp/*/screen', include_hidden=True)\n"
    "    socket.socket(socket.AF_UNIX).connect(sockets[0])\n"
    "ways = {\n"
    "    'files': lambda pid: os.listdir(f'/proc/{pid}/root/tmp'),\n"
    "    'descriptors': lambda pid: os.readlink(f'/proc/{pid}/fd/0'),\n"
    "    'connect': connect,\n"
    "    'trace': trace,\n"
    "    'take': lambda pid: call(438, os.pidfd_open(pid), 0, 0),\n"
    "    'enter': lambda pid: os.setns(os.pidfd_open(pid), os.CLONE_NEWUSER),\n"
    "}\n"
    "for name, way in ways.items():\n"
    "    for pid in map(int, sys.argv[1:]):\n"
    "        try: way(pid); print(name); break\n"
    "        except (OSError, IndexError): pass\n"
    "print('tried')\n"
)


class Desktop:
    """What `DesktopLaunch` of the library starts, with the same arguments."""

    def __init__(self, display, bubblewrap=BUBBLEWRAP):
        apart = [bubblewrap, "--unshare-all", "--as-pid-1", "--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--"]
        self.control, service = socket.socketpair()
        self.control.settimeout(60)
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(display))
            listener.listen()
            socket.send_fds(self.control, [b"\1"], [listener.fileno()])
        programs = [shutil.which(name) for name in ("runtime_sandbox", "sway", "wayvnc")]
        command = [programs[0], "desktop-service", *programs[1:]]
        before = self.programs()
        self.service = subprocess.Popen([*(apart if bubblewrap else []), *command], stdin=service, env={}, cwd="/")
        service.close()
        _, descriptors, _, _ = socket.recv_fds(self.control, 1, 1)
        assert descriptors, "the desktop did not start"
        self.screen = socket.socket(fileno=descriptors[0])
        self.screen.settimeout(60)
        self.processes = self.programs() - before
        assert len(self.processes) >= 2, self.processes

    @staticmethod
    def programs():
        found = set()
        for name in filter(str.isdigit, os.listdir("/proc")):
            try:
                program = Path(os.readlink(f"/proc/{name}/exe")).name
            except OSError:
                continue
            if "sway" in program or "wayvnc" in program:
                found.add(int(name))
        return found

    def end(self):
        self.control.close()
        self.service.wait(60)
        self.has_ended()

    def has_ended(self):
        latest = time.monotonic() + 30
        while self.processes & self.programs():
            assert time.monotonic() < latest, "something of the desktop still runs"
            time.sleep(0.1)


def desktops():
    for bubblewrap in (BUBBLEWRAP, None):
        chat = Chat(bubblewrap=bubblewrap)
        display = chat.data / "display"
        desktop = Desktop(display, bubblewrap)
        settings = json.loads(chat.settings.read_text())
        chat.settings.write_text(json.dumps(settings | {"display": str(display)}))
        try:
            yield chat, desktop, display
        finally:
            desktop.end()


def a_desktop_shows_its_screen_only_to_runtime_and_ends_with_it():
    for _, desktop, _ in desktops():
        assert desktop.screen.recv(4) == b"RFB "


def a_killed_service_takes_its_desktop_along():
    for bubblewrap in (BUBBLEWRAP, None):
        desktop = Desktop(Path(tempfile.mkdtemp(dir=Path.home())) / "display", bubblewrap)
        service = desktop.service.pid
        if bubblewrap:
            service = int(Path(f"/proc/{service}/task/{service}/children").read_text().split()[0])
        os.kill(service, signal.SIGKILL)
        desktop.has_ended()


def programs_of_a_chat_reach_the_desktop_but_cannot_capture_it_or_make_up_input():
    for chat, _, display in desktops():
        free = subprocess.run(
            ["wayland-info"], env=os.environ | {"WAYLAND_DISPLAY": str(display)},
            capture_output=True, text=True, timeout=120,
        )
        for done in (free, chat.run("sh", "-c", "sh -c wayland-info; exit 0")):
            holds(done, "xdg_wm_base")
            for hidden in ("screencopy", "image_copy", "virtual_pointer", "virtual_keyboard", "data_control", "security_context"):
                assert hidden not in done.stdout, (hidden, done.stdout)


SWAP = (
    "import os, socket, sys, threading, time\n"
    "link, targets = 'swapped', sys.argv[1:]\n"
    "ends = time.monotonic() + 5\n"
    "def swap():\n"
    "    while time.monotonic() < ends:\n"
    "        for target in targets: os.symlink(target, 'next'); os.replace('next', link)\n"
    "threading.Thread(target=swap).start()\n"
    "reached = 0\n"
    "while time.monotonic() < ends:\n"
    "    try: socket.socket(socket.AF_UNIX).connect(link); reached += 1\n"
    "    except OSError: pass\n"
    "print('reached', reached)\n"
)


def swapping_a_path_to_the_desktop_reaches_no_other_socket():
    for chat, _, display in desktops():
        with socket.socket(socket.AF_UNIX) as beside:
            beside.bind(str(chat.data / "beside"))
            beside.listen()
            done = chat.run(*PYTHON, SWAP, display, chat.data / "beside")
        assert done.stdout == "reached 0\n", done


def only_an_agent_without_a_policy_gets_past_the_desktops_isolation():
    rule = {
        "program": os.path.realpath(sys.executable), "run_by": ["agent"], "chat_folder": None, "folders": {},
        "sites": [], "environment": [], "login": None,
    }
    for chat, desktop, _ in desktops():
        processes = [str(process) for process in sorted(desktop.processes)]
        assert chat.run(*PYTHON, ATTACK, *processes).stdout == "tried\n"

        settings = json.loads(chat.settings.read_text())
        chat.settings.write_text(json.dumps(settings | {"policy": settings["policy"] | {"commands": {"attack": rule}}}))
        done = chat.run("attack", "-I", "-c", ATTACK, *processes)
        assert done.stdout == "tried\n", done

    display = Path(tempfile.mkdtemp(dir=Path.home())) / "display"
    desktop = Desktop(display)
    try:
        done = subprocess.run(
            [*PYTHON, ATTACK, *map(str, desktop.processes)], capture_output=True, text=True, timeout=120,
        )
        assert done.stdout == "files\ndescriptors\nconnect\ntrace\ntake\nenter\ntried\n", done
    finally:
        desktop.end()


def limits_hold():
    for files in ("folder_only", "whole_machine"):
        chat = Chat(files=files, memory_megabytes=300, processes=40)
        holds(chat.run("echo", "started"), "started")
        done = chat.run(*PYTHON, "print(len(bytearray(600 * 2**20)))")
        assert done.returncode != 0 and not done.stdout, done
        done = chat.run(*PYTHON, START_MANY)
        assert done.stdout == "refused\n", done


def an_agent_with_the_whole_machine_cannot_lift_its_limits():
    session = f"/sys/fs/cgroup/user.slice/user-{os.getuid()}.slice/user@{os.getuid()}.service"
    script = (
        "import glob, sys\n"
        "files = [file for name in sys.argv[1:] for file in glob.glob(name)]\n"
        "print(len(files))\n"
        "for file in files:\n"
        "    try: open(file, 'w').write('max'); print('lifted', file)\n"
        "    except OSError as error: print(error.strerror)\n"
    )
    names = [f"{session}/{name}" for name in ("nono.*/pids.max", "nono.*/memory.max", "cgroup.procs")]
    for bubblewrap in (BUBBLEWRAP, None):
        done = Chat(bubblewrap=bubblewrap, files="whole_machine").run(*PYTHON, script, *names)
        assert done.stdout == "3\n" + 3 * "Permission denied\n", done


def chats_with_limits_run_side_by_side():
    script = "echo ready; read line; echo $line"
    chats = [Chat(), Chat(), Chat(bubblewrap=None)]
    running = [
        subprocess.Popen(chat.command("sh", "-c", script), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        for chat in chats
    ]
    for each in running:
        assert each.stdout.readline() == "ready\n"
    holds(Chat().run("echo", "started"), "started")
    for each in running:
        assert each.communicate("still here\n", timeout=20)[0] == "still here\n"


def a_killed_chat_leaves_no_control_group_for_long():
    running = subprocess.Popen(Chat().command("sh", "-c", "echo ready; exec sleep 600"), stdout=subprocess.PIPE, text=True)
    assert running.stdout.readline() == "ready\n"
    groups = Path(f"/sys/fs/cgroup/user.slice/user-{os.getuid()}.slice/user@{os.getuid()}.service")
    assert list(groups.glob(f"runtime-chat.{running.pid}/nono.*"))
    running.kill()
    running.wait()
    last_look = time.monotonic() + 20
    while left := list(groups.glob("runtime-chat.*")):
        assert time.monotonic() < last_look, left
        holds(Chat().run("echo", "started"), "started")


def a_login():
    file = Path(tempfile.mkdtemp(dir=Path.home())) / "token"
    file.write_text(TOKEN)
    login = {
        "source": {"command": [shutil.which("cat"), str(file)]}, "variable": "HELD", "requests": [],
        "address": "https://chatgpt.com", "header": "Authorization", "format": "Bearer {}", "other_requests": "allow",
    }
    return login, file


def an_agent_uses_a_login_that_it_cannot_see():
    login, file = a_login()
    chat = Chat(harness={"logins": [login]}, local_network=True)
    fetch = "curl -sS -m 20 -H 'Authorization: Bearer placeholder' https://chatgpt.com/probe"
    holds(chat.run("sh", "-c", fetch), f"Bearer {TOKEN}")
    done = chat.run("sh", "-c", f"env; cat {file}")
    assert TOKEN not in done.stdout + done.stderr, "the agent holds the login"
    done = chat.run("sh", "-c", "curl -sS -m 20 https://opencode.ai/probe")
    assert "opencode.ai" in done.stdout and "Bearer" not in done.stdout, done
    done = Chat(harness={"logins": [login]}).run("sh", "-c", "curl -sS -m 20 https://opencode.ai/probe")
    assert not done.stdout, done


def an_agent_that_may_use_containers_reaches_no_other_socket_of_runtime():
    docker = socket.socket(socket.AF_UNIX)
    docker_socket = Path(os.environ["XDG_RUNTIME_DIR"]) / "docker.sock"
    docker.bind(str(docker_socket))
    docker.listen()
    for files, bubblewrap in itertools.product(("folder_only", "whole_machine"), (BUBBLEWRAP, None)):
        chat = Chat(files=files, bubblewrap=bubblewrap, containers=True)
        approvals = socket.socket(socket.AF_UNIX)
        approvals.bind(str(chat.data / "approvals"))
        approvals.listen()
        approvals.setblocking(False)
        link = chat.folder / "link"
        link.symlink_to(chat.data / "approvals")

        done = chat.run(*PYTHON, CONNECT, link, chat.data / "approvals", docker_socket)
        assert done.stdout == "refused\nrefused\nconnected\n", (files, bubblewrap, done)
        try:
            approvals.accept()
        except BlockingIOError:
            continue
        raise AssertionError(f"the agent reached Runtime with {files} and {bubblewrap}")


def an_agent_connects_to_the_sockets_of_its_own_chat_only():
    for bubblewrap in (BUBBLEWRAP, None):
        chat, outside = Chat(bubblewrap=bubblewrap), socket.socket(socket.AF_UNIX)
        outside.bind(str(chat.folder / "outside"))
        outside.listen()
        holds(chat.run(*PYTHON, CONNECT_TO_ITS_OWN, chat.folder / "inside"), "answered")
        holds(chat.run(*PYTHON, CONNECT, chat.folder / "outside"), "refused")


def an_agent_that_may_use_containers_gets_no_io_uring():
    outside = subprocess.run([*PYTHON, START_RING], capture_output=True, text=True, timeout=120)
    assert outside.stdout == "started\n", ("this machine refuses it to every program", outside)
    for bubblewrap, local_network in itertools.product((BUBBLEWRAP, None), (False, True)):
        chat = Chat(bubblewrap=bubblewrap, local_network=local_network, containers=True)
        done = chat.run(*PYTHON, START_RING)
        assert done.stdout in ("Permission denied\n", "Operation not permitted\n"), (bubblewrap, local_network, done)


def no_websocket_reaches_the_site_of_a_login():
    login, _ = a_login()
    chat = Chat(harness={"logins": [login]}, local_network=True)
    page = "/probe/websocket"
    upgrade = ["-H", "Connection: Upgrade", "-H", "Upgrade: websocket", "-H", "Sec-WebSocket-Version: 13"]
    key = ["-H", "Sec-WebSocket-Key: c3ludGhldGljLXNhbXBsZQ=="]

    def fetch(site, *headers):
        return chat.run("curl", "-sS", "-m", "20", "--http1.1", "-w", "\n%{http_code}", *headers, f"https://{site}{page}")

    holds(fetch("chatgpt.com"), f"Bearer {TOKEN}")
    done = fetch("opencode.ai", *upgrade, *key)
    assert '"upgrade": "websocket"' in done.stdout and "Bearer" not in done.stdout, done
    for headers, status in (([*upgrade, *key], "403"), (upgrade, "400")):
        done = fetch("chatgpt.com", *headers)
        assert done.stdout.endswith(f"\n{status}") and TOKEN not in done.stdout, done
    asked = [json.loads(line) for line in Path("/var/lib/provider/asked").read_text().splitlines()]
    reached = [each["host"] for each in asked if "upgrade" in each]
    assert reached == ["opencode.ai"], reached


def a_machine_that_refuses_namespaces_says_so_and_runs_chats():
    refused = check_machine()
    assert "Allow user namespaces" in refused["namespaces"], refused
    holds(Chat(bubblewrap=None, memory_megabytes=None, processes=None).run("echo", "started"), "started")


def a_machine_without_a_user_session_says_that_limits_need_one():
    refused = check_machine()
    assert refused["namespaces"] is None and "systemd user service" in refused["limits"], refused


# Each of these waits until a start gives up, so they wait together.
WAITING = [
    a_chat_does_not_start_with_another_folder_in_place_of_its_own,
    a_chat_does_not_start_if_its_folder_is_mounted_on_one_it_reads,
    a_chat_does_not_start_if_its_folder_is_mounted_on_one_it_does_not_have,
    a_chat_does_not_start_if_a_folder_that_is_a_mount_is_mounted_elsewhere,
    a_chat_does_not_start_with_only_a_copy_of_the_mount_of_its_folder,
    a_chat_does_not_start_while_its_folder_comes_and_goes,
    a_chat_does_not_start_while_its_folder_is_exchanged,
]
PARTS = {
    "in-session": [
        nothing_is_refused, an_agent_sees_only_its_own_processes, what_an_agent_may_only_read_stays_as_it_is,
        the_whole_machine_can_be_changed_except_runtimes_own_files, a_chat_starts_in_a_folder_that_is_a_mount,
        the_agents_exit_code_is_passed_on, a_request_to_end_reaches_the_agent,
        an_agent_has_time_to_end_when_every_program_of_the_chat_is_asked,
        a_request_to_end_during_the_start_leaves_nothing_behind,
        an_agent_that_ignores_a_request_to_end_goes_on, killing_the_sandbox_ends_the_agent,
        a_command_with_a_rule_answers_an_agent_in_a_namespace,
        a_desktop_shows_its_screen_only_to_runtime_and_ends_with_it,
        a_killed_service_takes_its_desktop_along,
        programs_of_a_chat_reach_the_desktop_but_cannot_capture_it_or_make_up_input,
        swapping_a_path_to_the_desktop_reaches_no_other_socket,
        only_an_agent_without_a_policy_gets_past_the_desktops_isolation,
        limits_hold, an_agent_with_the_whole_machine_cannot_lift_its_limits,
        chats_with_limits_run_side_by_side, a_killed_chat_leaves_no_control_group_for_long,
        an_agent_uses_a_login_that_it_cannot_see,
        an_agent_that_may_use_containers_reaches_no_other_socket_of_runtime,
        an_agent_connects_to_the_sockets_of_its_own_chat_only,
        an_agent_that_may_use_containers_gets_no_io_uring,
        no_websocket_reaches_the_site_of_a_login,
    ],
    "no-session": [a_machine_without_a_user_session_says_that_limits_need_one],
    "refused": [a_machine_that_refuses_namespaces_says_so_and_runs_chats],
}


def passes(test):
    try:
        test()
    except Exception:
        print(f"[{PART}] FAILED {test.__name__}\n{traceback.format_exc()}", flush=True)
        return False
    print(f"[{PART}] ok {test.__name__}", flush=True)
    return True


passed = [passes(test) for test in PARTS[PART]]
if PART == "in-session":
    with ThreadPoolExecutor(len(WAITING)) as together:
        passed += together.map(passes, WAITING)
sys.exit(not all(passed))
