#!/usr/bin/env python3
"""A screen for one program with windows, which the agent sees in pictures. Needs only the standard library."""
import base64, glob, json, mmap, os, queue, re, shlex, shutil, signal, struct, subprocess, sys, threading, time, zlib

FOLDER = os.path.expanduser("~/.screen")
DISPLAY = ":9"
HELP = """screen run COMMAND        start a program with windows and wait for its window; ends the one before
screen screenshot FILE    save a picture of the screen as PNG, for example while the program works
screen click X Y [right|middle|double]
screen move X Y           move the mouse, for example to see a tooltip
screen drag X1 Y1 X2 Y2
screen scroll X Y STEPS   scroll down there, or up with a negative number
screen type TEXT          type into the focused field
screen key KEY            for example Return, Tab, Escape, BackSpace, Down, ctrl+s
screen windows            the open windows with place and title
screen size W H           size of the screen, 1000 1000 without it; ends the program
screen log                the last output of the program
screen stop               end the program and the screen

After run, click, drag, scroll, type and key the screen is in /tmp/screen.png. Read that file to see it and find places.
For web pages use the command browser instead. Window titles are left out and the program fills the screen.
The user sees the screen live and can use it too."""

# Small models guess what is on the screen unless they are told how to look.
PICTURE = "/tmp/screen.png"
LOOK = f"The screen is now in {PICTURE}. Read that file to see it, then use: screen click X Y, screen type TEXT, screen key KEY"

WRONG = f"Nothing was done. Places are numbers, for example: screen click 500 300. Read {PICTURE} to find them."

# Some models give places in pixels, others in thousandths of the picture. Here both are the same.
SIZE = "1000 1000"

# The one program fills the screen, dialogs keep their size. No key belongs to the window manager.
WINDOWS = """<?xml version="1.0"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
<applications><application type="normal"><decor>no</decor><maximized>yes</maximized><focus>yes</focus></application></applications>
</openbox_config>
"""


def path(name):
    return os.path.join(FOLDER, name)


def read(name):
    try:
        with open(path(name), errors="replace") as file:
            return file.read()
    except FileNotFoundError:
        return ""


def write(name, text):
    os.makedirs(FOLDER, mode=0o700, exist_ok=True)
    with open(path(name), "w") as file:
        file.write(text)


def alive(name):
    """The process group that was started under this name, if it still runs."""
    group = read(name)
    if not group:
        return None
    try:
        os.killpg(int(group), 0)
        return int(group)
    except (ProcessLookupError, PermissionError):
        return None


def end(name):
    if group := alive(name):
        os.killpg(group, signal.SIGTERM)
        for _ in range(30):
            time.sleep(0.1)
            if not alive(name):
                break
        else:
            os.killpg(group, signal.SIGKILL)
    write(name, "")


def environment():
    values = dict(os.environ, DISPLAY=DISPLAY, XDG_SESSION_TYPE="x11", LIBGL_ALWAYS_SOFTWARE="1")
    values.pop("WAYLAND_DISPLAY", None)
    values.setdefault("XDG_RUNTIME_DIR", FOLDER)
    # There is no graphics card, so programs that need Vulkan draw with the processor.
    if drivers := glob.glob("/usr/share/vulkan/icd.d/lvp_icd*.json"):
        values["VK_DRIVER_FILES"] = values["VK_ICD_FILENAMES"] = drivers[0]
    return values


def spawn(name, command, log):
    with open(path(log), "wb") as output:
        process = subprocess.Popen(
            command, stdin=subprocess.DEVNULL, stdout=output, stderr=output, start_new_session=True, env=environment()
        )
    write(name, str(process.pid))
    return process


def tool(*words):
    result = subprocess.run(["xdotool", *map(str, words)], env=environment(), capture_output=True, text=True, timeout=60)
    return result.stdout if result.returncode == 0 else ""


def typing(text, delay):
    """What xdotool has to do to type a text. It loses the size of capital letters that the keyboard lacks, such as Ä."""
    all = []
    for part in re.split(r"([^\x00-\x7f])", text):
        if len(part) == 1 and part > "\x7f" and part.isupper() and len(part.lower()) == 1:
            all.append(["key", "--", f"shift+U{ord(part.lower()):04X}"])
        elif part:
            all.append(["type", "--delay", delay, "--", part])
    return all


def start():
    if not all(map(shutil.which, ("Xvfb", "openbox", "xdotool", "xprop", "import"))):
        sys.exit("this machine is older than the screen; only the machines of new sessions have one")
    if alive("screen") and alive("windows"):
        return
    end("screen")
    width, height = (read("size") or SIZE).split()
    write("windows.xml", WINDOWS)
    screen = ["Xvfb", DISPLAY, "-screen", "0", f"{width}x{height}x24", "-nolisten", "tcp", "-dpi", "96", "-fbdir", FOLDER]
    spawn("screen", screen, "screen.log")
    for _ in range(100):
        time.sleep(0.05)
        if tool("getdisplaygeometry"):
            break
    else:
        sys.exit(f"the screen did not start: {read('screen.log')[-500:]}")
    spawn("windows", ["openbox", "--sm-disable", "--config-file", path("windows.xml")], "windows.log")
    time.sleep(0.3)


def need():
    if not alive("screen"):
        sys.exit("nothing runs on the screen; start a program with: screen run COMMAND")


def windows():
    found = []
    # Not by title, because some windows have none.
    command = ["xprop", "-root", "_NET_CLIENT_LIST"]
    listed = subprocess.run(command, env=environment(), capture_output=True, text=True).stdout.partition("#")[2]
    for window in listed.replace(",", " ").split():
        place = dict(line.split("=", 1) for line in tool("getwindowgeometry", "--shell", window).splitlines() if "=" in line)
        title = tool("getwindowname", window).strip()
        if place:
            found.append(f"{place['X']},{place['Y']} {place['WIDTH']}x{place['HEIGHT']} {title or '(no title)'}")
    return found


def run(words):
    end("program")
    start()
    # One text with spaces is meant for the shell.
    command = ["sh", "-c", words[0]] if len(words) == 1 else words
    write("command", words[0] if len(words) == 1 else shlex.join(words))
    try:
        process = spawn("program", command, "log")
    except OSError as error:
        sys.exit(f"{shlex.join(command)}: {error.strerror}")
    limit = time.time() + 60
    while time.time() < limit:
        time.sleep(0.2)
        if found := windows():
            time.sleep(1)
            save(PICTURE)
            return print("\n".join([*(windows() or found), LOOK]))
        if process.poll() is not None:
            sys.exit(f"the program ended with {process.returncode} and showed no window:\n{read('log')[-3000:]}")
    print("There is no window yet, the program still runs. See: screen log, screen windows")


def save(file):
    command = ["import", "-window", "root", f"png:{file}"]
    result = subprocess.run(command, env=environment(), capture_output=True, text=True)
    if result.returncode:
        sys.exit(result.stderr.strip() or "the picture could not be saved")


def point(x, y):
    tool("mousemove", int(x), int(y))
    time.sleep(0.05)


def act(args):
    need()
    match args:
        case ["click", x, y, *how] if how in ([], ["left"], ["right"], ["middle"], ["double"]):
            point(x, y)
            kind = how[0] if how else "left"
            count = ["--repeat", 2, "--delay", 80] if kind == "double" else []
            tool("click", *count, {"right": 3, "middle": 2}.get(kind, 1))
            time.sleep(0.4)
        case ["drag", x1, y1, x2, y2]:
            point(x1, y1)
            tool("mousedown", 1)
            # In steps, because programs follow the way of the mouse.
            for step in range(1, 11):
                point(int(x1) + (int(x2) - int(x1)) * step / 10, int(y1) + (int(y2) - int(y1)) * step / 10)
            tool("mouseup", 1)
            time.sleep(0.4)
        case ["scroll", x, y, steps]:
            point(x, y)
            if count := abs(int(steps)):
                tool("click", "--repeat", count, "--delay", 30, 5 if int(steps) > 0 else 4)
            time.sleep(0.4)
        case ["type", *words] if words:
            for one in typing(" ".join(words), 15):
                tool(*one)
            time.sleep(0.3)
        case ["key", *keys] if keys:
            tool("key", "--delay", 40, "--", *keys)
            time.sleep(0.4)
        case _:
            sys.exit(WRONG)


class Pictures:
    """What is on the screen, straight from the memory of the X server."""

    def __init__(self):
        with open(path("Xvfb_screen0"), "rb") as file:
            self.memory = mmap.mmap(file.fileno(), 0, prot=mmap.PROT_READ)
        head = struct.unpack(">20I", self.memory[:80])
        self.width, self.height, self.line = head[4], head[5], head[12]
        self.start = head[0] + head[19] * 12
        self.last = None

    def next(self):
        """The screen as JPEG, or nothing if it still looks the same."""
        data = self.memory[self.start : self.start + self.line * self.height]
        sign = zlib.crc32(data)
        if sign == self.last:
            return None
        self.last = sign
        size = f"{self.line // 4}x{self.height}"
        command = ["convert", "-size", size, "-depth", "8", "BGRA:-", "-alpha", "off", "-quality", "80", "jpeg:-"]
        return subprocess.run(command, input=data, capture_output=True).stdout


KEYS = {"Enter": "Return", "Backspace": "BackSpace", "ArrowLeft": "Left", "ArrowUp": "Up", "ArrowRight": "Right",
        "ArrowDown": "Down", "PageUp": "Prior", "PageDown": "Next"}
# Of the wheel, in the pixels that a browser counts.
STEP = 50


def words_for(event, wheel):
    """What xdotool has to do for an input of the user."""
    kind, *values = event
    match kind:
        case "move":
            return ["mousemove", *values]
        case "button":
            x, y, down, right = values
            return ["mousemove", x, y, "mousedown" if down else "mouseup", 3 if right else 1]
        case "wheel":
            x, y, *way = values
            words = ["mousemove", x, y]
            for axis, buttons in ((0, (6, 7)), (1, (4, 5))):
                wheel[axis] += way[axis]
                steps = int(wheel[axis] / STEP)
                wheel[axis] -= steps * STEP
                if steps:
                    words += ["click", "--repeat", min(abs(steps), 20), "--delay", 5, buttons[steps > 0]]
            return words
        case "key":
            key, held = values
            # The key with the apple stands for Ctrl, because people are used to it.
            names = [name for bit, name in ((2 | 4, "ctrl"), (1, "alt"), (8, "shift")) if held & bit]
            return ["key", "--", "+".join([*names, KEYS.get(key, key)])]


def work(events, say):
    """Carries out what the user does, one after the other."""
    wheel, waiting = [0, 0], None
    while True:
        event = waiting or events.get()
        waiting = None
        # Only the last place counts if the mouse was faster.
        while event[0] == "move" and waiting is None:
            try:
                newer = events.get_nowait()
            except queue.Empty:
                break
            if newer[0] == "move":
                event = newer
            else:
                waiting = newer
        if event[0] == "run":
            result = subprocess.run([sys.argv[0], "run", event[1]], capture_output=True, text=True, stdin=subprocess.DEVNULL)
            if result.returncode:
                say(problem=result.stderr[-3000:].strip())
        elif event[0] == "stop":
            main(["stop"])
        elif event[0] == "text":
            for one in typing(event[1], 5):
                tool(*one)
        elif alive("screen"):
            tool(*words_for(event, wheel))


def pipe():
    """Shows the screen to a person: one JSON message per line, a picture only after the one before was wanted."""
    lock, wanted, events = threading.Lock(), threading.Semaphore(0), queue.Queue()

    def say(**message):
        with lock:
            sys.stdout.write(json.dumps(message) + "\n")
            sys.stdout.flush()

    def listen():
        for line in sys.stdin:
            message = json.loads(line)
            if message == ["next"]:
                wanted.release()
            else:
                events.put(message)
        os._exit(0)

    threading.Thread(target=listen, daemon=True).start()
    threading.Thread(target=work, args=(events, say), daemon=True).start()
    group, known, pictures = None, None, None
    while True:
        now = alive("screen")
        if now != group or now and pictures is None:
            group, pictures = now, None
            try:
                pictures = Pictures() if now else None
            except (OSError, ValueError, struct.error):
                pass  # It is just starting.
        command = read("command") if pictures else ""
        if command != known:
            known = command
            say(command=command)
        if not pictures:
            time.sleep(0.3)
            continue
        if picture := pictures.next():
            say(picture=base64.b64encode(picture).decode())
            wanted.acquire()
        time.sleep(0.06)


def main(args):
    if args and args[0] in ("click", "drag", "scroll", "type", "key") and len(args) > 1:
        try:
            act(args)
        except ValueError:
            sys.exit(WRONG)
        save(PICTURE)
        return print(f"done. {LOOK}")
    match args:
        case ["run", *words] if words:
            run(words)
        case ["pipe"]:
            pipe()
        case ["stop"]:
            for name in ("program", "windows", "screen"):
                end(name)
        case ["log"]:
            print(read("log")[-8000:], end="")
        case ["size", width, height]:
            if not (200 <= int(width) <= 4096 and 200 <= int(height) <= 4096):
                sys.exit("sizes go from 200 to 4096")
            main(["stop"])
            write("size", f"{int(width)} {int(height)}")
        case ["windows"]:
            need()
            print("\n".join(windows()) or "no window")
        case ["screenshot", file]:
            need()
            save(file)
            print(f"saved {file}")
        case ["move", x, y]:
            need()
            point(x, y)
        case _:
            print(HELP)
            sys.exit(0 if args in ([], ["help"], ["--help"]) else 2)


main(sys.argv[1:])
