# Runs in the VM during a turn and passes what the command `maisbot` wants to the hub, one line of JSON each.
import json, os, socket, sys, threading

PATH = "/tmp/.maisbot.sock"
if os.path.lexists(PATH):
    os.unlink(PATH)
server = socket.socket(socket.AF_UNIX)
server.bind(PATH)
server.listen(16)
waiting, lock = {}, threading.Lock()


def read(number, connection):
    try:
        wish = json.loads(connection.makefile("rb").readline(4 << 20))
        with lock:
            waiting[number] = connection
            print(json.dumps({"number": number, **wish}), flush=True)
    except (OSError, ValueError, TypeError):
        connection.close()


def accept():
    number = 0
    while True:
        connection, _ = server.accept()
        number += 1
        threading.Thread(target=read, args=(number, connection), daemon=True).start()


threading.Thread(target=accept, daemon=True).start()
for line in sys.stdin:
    with lock:
        connection = waiting.pop(json.loads(line)["number"], None)
    try:
        if connection:
            connection.sendall(line.encode())
            connection.close()
    except OSError:
        pass
os._exit(0)
