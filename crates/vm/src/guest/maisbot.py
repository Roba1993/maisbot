#!/usr/bin/env python3
"""Passes a wish to the server of Maisbot. This program knows nothing itself, so it never has to change."""
import base64, json, os, socket, sys, tempfile

PATH = "/tmp/.maisbot.sock"

words = sys.argv[1:] or ["help"]
if "-" in words:
    text = sys.stdin.read()
    words = [text if word == "-" else word for word in words]
connection = socket.socket(socket.AF_UNIX)
try:
    connection.connect(PATH)
except OSError:
    sys.exit("Maisbot only listens here while an AI works in this session")
wish = {"words": words, "folder": os.getcwd()}
connection.sendall(json.dumps(wish).encode() + b"\n")
line = connection.makefile("rb").readline()
if not line:
    sys.exit("Maisbot went away before it answered")
answer = json.loads(line)
print(answer["text"], file=sys.stderr if answer["code"] else sys.stdout)
for ending, data in answer["pictures"]:
    with tempfile.NamedTemporaryFile(prefix="maisbot-", suffix="." + ending, delete=False) as file:
        file.write(base64.b64decode(data))
    print("picture saved as", file.name)
sys.exit(answer["code"])
