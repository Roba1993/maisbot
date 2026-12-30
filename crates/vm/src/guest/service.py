#!/usr/bin/env python3
"""Programs that go on running when nobody waits for them. Answers with one line of JSON.

start NAME FOLDER COMMAND | stop NAME | stop #PID | forget NAME | log NAME CHARACTERS | list | busy
wake reads [[name, folder, command], ...] and starts what the last stop of the machine ended.
"""
import json, os, re, shutil, signal, subprocess, sys, time

HOME = os.path.expanduser("~/.maisbot/services")
LOG = 4 * 1024 * 1024
# Where the browsers of this machine are controlled.
BROWSERS = range(9222, 9225)


def boot():
    return open("/proc/sys/kernel/random/boot_id").read().strip()


def path(name, *more):
    if not re.fullmatch(r"\w[\w .-]{0,39}", name):
        sys.exit("a name has up to 40 letters, digits, spaces, dots and dashes")
    return os.path.join(HOME, name, *more)


def write(name, state):
    file = path(name, "state")
    with open(file + ".new", "w") as new:
        json.dump(state, new)
    os.replace(file + ".new", file)


def read(name):
    try:
        with open(path(name, "state")) as file:
            return json.load(file)
    except (OSError, ValueError):
        return None


def processes():
    """Parent and command of every process."""
    found = {}
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            with open(f"/proc/{pid}/stat") as file:
                text = file.read()
            with open(f"/proc/{pid}/cmdline", "rb") as file:
                command = file.read().replace(b"\0", b" ").decode(errors="replace").strip()
        except OSError:
            continue
        state, parent = text.rsplit(")", 1)[1].split()[:2]
        if state != "Z":
            found[int(pid)] = (int(parent), command)
    return found


def family(root, known):
    """The process with all that it started."""
    all = [root] if root in known else []
    for pid in all:
        all.extend(child for child, (parent, _) in known.items() if parent == pid)
    return all


def ports(known):
    """The ports that each process listens on."""
    sockets = {}
    for table in ("tcp", "tcp6"):
        with open(f"/proc/net/{table}") as file:
            for line in list(file)[1:]:
                words = line.split()
                if words[3] == "0A":
                    sockets[words[9]] = int(words[1].rsplit(":", 1)[1], 16)
    found = {}
    for pid in known:
        try:
            files = os.listdir(f"/proc/{pid}/fd")
        except OSError:
            continue
        for number in files:
            try:
                target = os.readlink(f"/proc/{pid}/fd/{number}")
            except OSError:
                continue
            port = sockets.get(target[8:-1]) if target.startswith("socket:[") else None
            if port and port not in BROWSERS:
                found.setdefault(pid, set()).add(port)
    return found


def lives(state, known):
    return state["boot"] == boot() and "ended" not in state and state["pid"] in known


def end(pids):
    for sign, patience in ((signal.SIGTERM, 5), (signal.SIGKILL, 2)):
        for pid in pids:
            try:
                os.kill(pid, sign)
            except OSError:
                pass
        until = time.time() + patience
        while time.time() < until:
            known = processes()
            pids = [pid for pid in pids if pid in known]
            if not pids:
                return
            time.sleep(0.1)


def stop(name):
    state, known = read(name), processes()
    if state and lives(state, known):
        state["stopped"] = True
        write(name, state)
        # The keeper goes last, because it notes the end.
        end([pid for pid in family(state["pid"], known) if pid != state["pid"]])
        end([state["pid"]])
        state["ended"] = int(time.time() * 1000)
        write(name, state)


def keep(name, folder, command):
    """Becomes the parent of the program and writes down what it prints and how it ends."""
    state = {"command": command, "folder": folder, "pid": os.getpid(), "boot": boot(), "started": int(time.time() * 1000)}
    write(name, state)
    log = path(name, "log")
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    with open(log, "wb", buffering=0) as file:
        try:
            child = subprocess.Popen(
                ["bash", "-lc", command], cwd=folder, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
            )
            size = 0
            while data := os.read(child.stdout.fileno(), 65536):
                if size > LOG:
                    # Half of it stays under another name.
                    shutil.copyfile(log, log + ".old")
                    file.seek(0)
                    file.truncate()
                    size = 0
                size += file.write(data)
            code = child.wait()
        except OSError as error:
            file.write(f"{error}\n".encode())
            code = 127
    state = read(name) or state
    state["code"], state["ended"] = code, int(time.time() * 1000)
    write(name, state)


def start(name, folder, command):
    stop(name)
    os.makedirs(path(name), exist_ok=True)
    if os.fork() == 0:
        os.setsid()
        if os.fork():
            os._exit(0)
        nothing = os.open("/dev/null", os.O_RDWR)
        for number in range(3):
            os.dup2(nothing, number)
        keep(name, folder, command)
        os._exit(0)
    os.wait()
    # Long enough to see that a command does not exist or a port is taken.
    until = time.time() + 1.5
    while time.time() < until:
        time.sleep(0.1)
        state = read(name)
        if state and state["boot"] == boot() and "ended" in state:
            break


def names():
    try:
        return sorted(os.listdir(HOME))
    except OSError:
        return []


def everything():
    known = processes()
    listens, all, taken = ports(known), [], set()
    for name in names():
        state = read(name)
        if not state:
            continue
        runs = lives(state, known)
        members = family(state["pid"], known) if runs else []
        taken.update(members)
        open_ports = sorted(set().union(*(listens.get(pid, set()) for pid in members)))
        # Only a service that somebody wanted to run can fail.
        interrupted = not runs and "ended" not in state
        all.append({
            "name": name, "command": state["command"], "folder": state["folder"], "runs": runs, "ports": open_ports,
            "started": state["started"], "ended": state.get("ended"), "code": state.get("code"),
            "stopped": state.get("stopped", False) or interrupted,
        })
    for pid, found in sorted(listens.items()):
        if pid not in taken:
            all.append({"name": f"#{pid}", "command": known[pid][1][:300], "folder": "", "runs": True, "ports": sorted(found),
                        "started": 0, "ended": None, "code": None, "stopped": False})
    return all


def tail(name, count):
    text = b""
    for file in (path(name, "log.old"), path(name, "log")):
        try:
            with open(file, "rb") as file:
                text += file.read()
        except OSError:
            pass
    return text.decode(errors="replace")[-count:]


what, *words = sys.argv[1:]
answer = None
if what == "start":
    start(*words)
elif what == "stop" and words[0].startswith("#"):
    end(family(int(words[0][1:]), processes()))
elif what == "stop":
    stop(words[0])
elif what == "forget":
    stop(words[0])
    shutil.rmtree(path(words[0]), ignore_errors=True)
elif what == "log":
    answer = tail(words[0], int(words[1]))
elif what == "wake":
    for name, folder, command in json.loads(sys.stdin.readline()):
        state = read(name)
        if not state or state["boot"] != boot():
            start(name, folder, command)
elif what == "busy":
    sys.exit(0 if any(one["runs"] for one in everything()) else 1)
else:
    answer = everything()
print(json.dumps(answer))
