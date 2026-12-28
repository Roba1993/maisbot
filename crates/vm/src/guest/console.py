#!/usr/bin/env python3
"""A shell on a terminal. Reads one JSON message per line: {"input": base64} or {"size": [columns, rows]}."""
import base64, fcntl, json, os, pty, signal, struct, sys, termios, threading

child, terminal = pty.fork()
if child == 0:
    os.environ["TERM"] = "xterm-256color"
    os.execvp("bash", ["bash", "-l"])


def forward():
    for line in sys.stdin:
        message = json.loads(line)
        if "size" in message:
            columns, rows = message["size"]
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
        else:
            data = base64.b64decode(message["input"])
            while data:
                data = data[os.write(terminal, data):]
    os.kill(child, signal.SIGHUP)


threading.Thread(target=forward, daemon=True).start()
try:
    while data := os.read(terminal, 32768):
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()
except OSError:
    # The shell has ended.
    pass
