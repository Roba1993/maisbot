#!/usr/bin/env python3
"""A screen for one program with windows, which the agent sees in pictures. Needs only the standard library."""
import glob, os, shlex, shutil, signal, subprocess, sys, time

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
For web pages use the command browser instead. Window titles are left out and the program fills the screen."""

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


def start():
    if not all(map(shutil.which, ("Xvfb", "openbox", "xdotool", "xprop", "import"))):
        sys.exit("this machine is older than the screen; only the machines of new sessions have one")
    if alive("screen") and alive("windows"):
        return
    end("screen")
    width, height = (read("size") or SIZE).split()
    write("windows.xml", WINDOWS)
    screen = ["Xvfb", DISPLAY, "-screen", "0", f"{width}x{height}x24", "-nolisten", "tcp", "-dpi", "96"]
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
            tool("type", "--delay", 15, "--", " ".join(words))
            time.sleep(0.3)
        case ["key", *keys] if keys:
            tool("key", "--delay", 40, "--", *keys)
            time.sleep(0.4)
        case _:
            sys.exit(WRONG)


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
