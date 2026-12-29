"""Whether bubblewrap can stand around `nono`: processes, read-only mounts, signals, limits."""

import json
import os
import shutil
import signal
import subprocess
import sys
import time
import traceback
from pathlib import Path

PART = sys.argv[1]
HOME = Path.home()
REPORT = HOME / "report"
ROOT = HOME / "trial" / PART
WORK, STATE, NOTES = ROOT / "work", ROOT / "state", ROOT / "notes"
PYTHON = [sys.executable, "-I", "-c"]
GROUPS = [
    "system_read_macos", "system_write_macos", "system_write_linux", "user_tools", "homebrew_macos",
    "homebrew_linux", "dangerous_commands", "dangerous_commands_macos", "dangerous_commands_linux",
    "unlink_protection",
]
ENVIRONMENT = os.environ | {"HOME": str(STATE), "NONO_NO_UPDATE_CHECK": "1"}
rows = []


def row(question, answer):
    rows.append(f"[{PART}] {question}: {answer}")
    print(rows[-1], flush=True)


def around(*extra):
    command = ["bwrap", "--ro-bind", "/", "/", "--dev-bind", "/dev", "/dev", "--bind", "/sys/fs/cgroup", "/sys/fs/cgroup"]
    for place in (WORK, STATE, *extra):
        command += ["--bind", str(place), str(place)]
    return [*command, "--unshare-pid", "--proc", "/proc", "--die-with-parent", "--"]


def nono(*limits):
    return ["nono", "run", "--silent", "--no-rollback", "--no-audit", *limits, "--profile", str(STATE / "profile.json"), "--"]


def run(*command, seconds=60):
    started = time.monotonic()
    done = subprocess.run(
        [str(part) for part in command], cwd=WORK, capture_output=True, text=True, timeout=seconds,
        env=ENVIRONMENT,
    )
    done.took = round((time.monotonic() - started) * 1000)
    return done


def told(done):
    return f"exit {done.returncode}, {done.took} ms, {(done.stdout + done.stderr).strip()[-500:]!r}"


def prepare():
    shutil.rmtree(ROOT, ignore_errors=True)
    for folder in (WORK, STATE, NOTES):
        folder.mkdir(parents=True)
    (NOTES / "note").write_text("mine")
    (STATE / "profile.json").write_text(json.dumps({
        "meta": {"name": "trial"},
        "groups": {"include": ["system_read_linux_core"], "exclude": GROUPS},
        "workdir": {"access": "none"},
        "filesystem": {
            "read": ["/nix/store", "/run/current-system/sw", str(NOTES), "/srv/shared"],
            "allow": [str(WORK)],
            "allow_file": ["/dev/null"],
        },
        "network": {"block": True},
        "security": {"signal_mode": "isolated", "process_info_mode": "isolated"},
    }))


def layers():
    row("nono alone", told(run(*nono(), "true")))
    row("bubblewrap alone", told(run(*around(), "true")))
    row("all layers", told(run(*around(), *nono(), "true")))
    many = []
    for number in range(300):
        place = ROOT / "many" / str(number)
        place.mkdir(parents=True)
        many.append(place)
    row("all layers with 300 changeable folders", told(run(*around(*many), *nono(), "true")))


def processes():
    secret = subprocess.Popen(["sleep", "600"], env={"PATH": os.environ["PATH"], "MADE_UP": "victim"})
    look = "import os; print(sorted(int(p) for p in os.listdir('/proc') if p.isdigit()))"
    try:
        for name, wrapper in [("nono alone", nono()), ("all layers", [*around(), *nono()])]:
            row(f"processes seen with {name}", told(run(*wrapper, *PYTHON, look)))
            peek = f"print('MADE_UP' in open('/proc/{secret.pid}/environ').read())"
            row(f"another program's variables with {name}", told(run(*wrapper, *PYTHON, peek)))
    finally:
        secret.kill()
        secret.wait()


def files():
    change = (
        "import os, sys\n"
        "for name, act in [('chmod', lambda p: os.chmod(p, 0o600)), ('times', lambda p: os.utime(p, (1, 1))),\n"
        "    ('attribute', lambda p: os.setxattr(p, 'user.trial', b'1'))]:\n"
        "    try: act(sys.argv[1]); print(name, 'WORKED', end='; ')\n"
        "    except OSError as error: print(name, error.strerror, end='; ')\n"
    )
    (WORK / "own").write_text("")
    for name, wrapper in [("nono alone", nono()), ("all layers", [*around(), *nono()])]:
        row(f"a file the chat may only read, {name}", told(run(*wrapper, *PYTHON, change, NOTES / "note")))
        row(f"a file of the chat, {name}", told(run(*wrapper, *PYTHON, change, WORK / "own")))
    everything = [*around(), *nono()]
    save = "import os; open('new','w').write('1'); os.replace('new','own'); os.link('own','link'); print('saved')"
    row("saving by renaming, all layers", told(run(*everything, *PYTHON, save)))
    row("groups and a folder of another group, all layers", told(run(*everything, "sh", "-c", "id; ls -ld /srv/shared; ls /srv/shared")))
    row("a new mount inside, all layers", told(run(*everything, "bwrap", "--dev-bind", "/", "/", "true")))


def signals():
    row("exit code 7 through all layers", run(*around(), *nono(), "sh", "-c", "exit 7").returncode)
    row("ended by signal 9 through all layers", run(*around(), *nono(), "sh", "-c", "kill -9 $$").returncode)
    agent = (
        "import signal, sys, time\n"
        "def end(*_): open('ended','w').write('asked to end'); sys.exit(0)\n"
        "signal.signal(signal.SIGTERM, end)\n"
        "open('ready','w').write('')\n"
        "time.sleep(60)\n"
    )
    for name, depth in [("bubblewrap", 0), ("process 1", 1), ("nono", 2)]:
        for file in ("ready", "ended"):
            (WORK / file).unlink(missing_ok=True)
        with (STATE / "signals.errors").open("w") as errors:
            chat = subprocess.Popen([*around(), *nono(), *PYTHON, agent], cwd=WORK, env=ENVIRONMENT, stdout=errors, stderr=errors)
        end = time.monotonic() + 30
        while not (WORK / "ready").exists() and chat.poll() is None and time.monotonic() < end:
            time.sleep(0.05)
        if not (WORK / "ready").exists():
            chat.kill()
            chat.wait()
            row(f"SIGTERM to {name}", f"NOT TRIED, no agent: {(STATE / 'signals.errors').read_text()[-500:]!r}")
            continue
        process = chat.pid
        for _ in range(depth):
            process = int(Path(f"/proc/{process}/task/{process}/children").read_text().split()[0])
        os.kill(process, signal.SIGTERM)
        try:
            code = chat.wait(10)
        except subprocess.TimeoutExpired:
            code = "still running after 10 seconds"
            chat.kill()
            chat.wait()
        said = "yes" if (WORK / "ended").exists() else "NO"
        row(f"SIGTERM to {name}: the agent hears it", f"{said}, bubblewrap ended with {code}")


def callers():
    """A server outside takes over the output of a caller that names its process ID inside."""
    take_over = (
        "import ctypes, os, subprocess, sys, time\n"
        "from pathlib import Path\n"
        "ask = \"import os, time; open('caller','w').write(str(os.getpid())); time.sleep(20)\"\n"
        "chat = subprocess.Popen([*sys.argv[1:], sys.executable, '-I', '-c', ask], stdout=open('taken','w'))\n"
        "end = time.monotonic() + 15\n"
        "while not (os.path.exists('caller') and open('caller').read()) and time.monotonic() < end: time.sleep(0.05)\n"
        "inside = open('caller').read()\n"
        "found = []\n"
        "for status in Path('/proc').glob('[0-9]*/status'):\n"
        "    try: ids = [line.split()[1:] for line in status.read_text().splitlines() if line.startswith('NSpid')][0]\n"
        "    except OSError: continue\n"
        "    if len(ids) > 1 and ids[-1] == inside: found.append(int(ids[0]))\n"
        "print('inside', inside, 'outside', found, end='; ')\n"
        "libc = ctypes.CDLL(None, use_errno=True)\n"
        "for process in found:\n"
        "    taken = libc.syscall(438, os.pidfd_open(process), 1, 0)\n"
        "    print('took over', os.readlink(f'/proc/self/fd/{taken}') if taken >= 0 else os.strerror(ctypes.get_errno()), end='; ')\n"
        "chat.kill(); chat.wait()\n"
    )
    row("ptrace scope", Path("/proc/sys/kernel/yama/ptrace_scope").read_text().strip())
    row("taking over a caller inside", told(run(*PYTHON, take_over, *around(), *nono())))


def limits():
    memory = "x = bytearray(600 * 1024 * 1024); print('GOT 600 MB')"
    fork = (
        "import subprocess\nstarted = []\n"
        "try:\n"
        "    for _ in range(60): started.append(subprocess.Popen(['sleep', '20']))\n"
        "    print('STARTED 60')\n"
        "except OSError as error: print('stopped after', len(started), error.strerror)\n"
        "for each in started: each.kill()\n"
    )
    row("control group", Path("/proc/self/cgroup").read_text().strip())
    for name, wrapper in [("nono alone", []), ("all layers", around())]:
        row(f"600 MB with a limit of 300 MB, {name}", told(run(*wrapper, *nono("--memory", "300M"), *PYTHON, memory)))
        row(f"60 programs with a limit of 40, {name}", told(run(*wrapper, *nono("--max-processes", "40"), *PYTHON, fork)))
        row(f"the limits of Isolated, {name}", told(run(*wrapper, *nono("--memory", "8192M", "--max-processes", "2048"), "true")))


REPORT.mkdir(exist_ok=True)
prepare()
parts = {
    "in-session": [layers, processes, files, signals, callers, limits],
    "no-session": [layers, limits],
    "refused": [layers],
}
broken = False
for part in parts[PART]:
    try:
        part()
    except Exception:
        broken = True
        row(f"BROKEN {part.__name__}", traceback.format_exc())
(REPORT / f"{PART}.txt").write_text("\n".join(rows) + "\n")
sys.exit(broken)
