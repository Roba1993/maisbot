# Runs a command and ends with it, even if programs that it left in the background keep its output open.
import ctypes, os, selectors, signal, subprocess, sys

child = subprocess.Popen(
    sys.argv[1:],
    stdin=subprocess.DEVNULL,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    # The command also ends if this program is killed.
    preexec_fn=lambda: ctypes.CDLL(None).prctl(1, signal.SIGTERM),
)
for number in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
    signal.signal(number, lambda *_: child.terminate())
pipes = selectors.DefaultSelector()
for source, target in ((child.stdout, 1), (child.stderr, 2)):
    os.set_blocking(source.fileno(), False)
    pipes.register(source, selectors.EVENT_READ, target)


def copy(wait):
    """Passes on what is there. Returns whether there was anything."""
    ready = pipes.select(wait)
    for key, _ in ready:
        data = os.read(key.fd, 65536)
        if not data:
            pipes.unregister(key.fileobj)
        while data:
            data = data[os.write(key.data, data):]
    return bool(ready)


while child.poll() is None:
    if pipes.get_map():
        copy(0.05)
    else:
        child.wait()
# A program in the background may write without end.
for _ in range(1000):
    if not pipes.get_map() or not copy(0):
        break
sys.exit(child.returncode if child.returncode >= 0 else 128 - child.returncode)
