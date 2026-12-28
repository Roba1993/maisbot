"""Throwaway spike: MCP server (stdio) that runs file and shell tools inside a microVM.

Usage: vm_tools.py <sandbox-name> <log-file>
Claude Code runs outside the VM with its own tools switched off and only sees these.
"""

import json
import subprocess
import sys
import time

SANDBOX, LOG = sys.argv[1], sys.argv[2]
ROOT = sys.argv[3] if len(sys.argv) > 3 else "/work/shop"
MAX_OUTPUT = 30_000


def vm(argv, stdin=b"", timeout=120):
    cmd = ["msb", "exec", "-q", "--stream", "-u", "agent", "-w", ROOT, SANDBOX, "--", *argv]
    r = subprocess.run(cmd, input=stdin, capture_output=True, timeout=timeout)
    return r.returncode, r.stdout, r.stderr


def clip(text):
    if len(text) <= MAX_OUTPUT:
        return text
    half = MAX_OUTPUT // 2
    return f"{text[:half]}\n[... {len(text) - MAX_OUTPUT} characters cut ...]\n{text[-half:]}"


def read_bytes(path):
    code, out, err = vm(["cat", "--", path])
    if code:
        raise ValueError(err.decode(errors="replace").strip() or f"cannot read {path}")
    return out


def write_bytes(path, data):
    script = 'mkdir -p -- "$(dirname -- "$1")" && cat > "$1"'
    code, _, err = vm(["sh", "-c", script, "sh", path], stdin=data)
    if code:
        raise ValueError(err.decode(errors="replace").strip() or f"cannot write {path}")


def bash(command, timeout_seconds=120):
    seconds = max(1, min(int(timeout_seconds), 600))
    code, out, err = vm(["timeout", str(seconds), "bash", "-c", command], timeout=seconds + 15)
    text = (out + err).decode(errors="replace")
    return clip(text) + (f"\n[exit code {code}]" if code else "") or "(no output)"


def read(file_path, offset=1, limit=2000):
    lines = read_bytes(file_path).decode(errors="replace").splitlines()
    part = lines[offset - 1 : offset - 1 + limit]
    return clip("\n".join(f"{n:6}\t{line}" for n, line in enumerate(part, offset))) or "(empty file)"


def write(file_path, content):
    write_bytes(file_path, content.encode())
    return f"Wrote {file_path}"


def edit(file_path, old_string, new_string, replace_all=False):
    text = read_bytes(file_path).decode()
    count = text.count(old_string) if old_string else 0
    if count == 0:
        raise ValueError("old_string was not found in the file")
    if count > 1 and not replace_all:
        raise ValueError(f"old_string occurs {count} times; add context or set replace_all")
    write_bytes(file_path, text.replace(old_string, new_string).encode())
    return f"Edited {file_path} ({count} replacement{'s' if count > 1 else ''})"


def schema(required, **props):
    return {"type": "object", "properties": props, "required": required, "additionalProperties": False}


S, I, B = {"type": "string"}, {"type": "integer"}, {"type": "boolean"}
TOOLS = {
    "Bash": (bash, f"Run a bash command in the project machine. Starts in {ROOT}; each call is a new shell. "
             "Use it for tests, git, and searching with grep or find.",
             schema(["command"], command=S, timeout_seconds=I)),
    "Read": (read, "Read a file with line numbers. offset is the first line, counted from 1.",
             schema(["file_path"], file_path=S, offset=I, limit=I)),
    "Write": (write, "Create or overwrite a file with the given content.",
              schema(["file_path", "content"], file_path=S, content=S)),
    "Edit": (edit, "Replace an exact string in a file. old_string must be unique unless replace_all is true. "
             "Do not include the line numbers that Read shows.",
             schema(["file_path", "old_string", "new_string"], file_path=S, old_string=S, new_string=S, replace_all=B)),
}


def call(name, args):
    start = time.time()
    try:
        text, failed = TOOLS[name][0](**args), False
    except Exception as e:  # every failure goes back to the model as a tool error
        text, failed = f"{type(e).__name__}: {e}", True
    with open(LOG, "a") as f:
        f.write(json.dumps({"tool": name, "args": args, "error": failed, "ms": round((time.time() - start) * 1000)}) + "\n")
    return {"content": [{"type": "text", "text": text}], "isError": failed}


def handle(method, params):
    if method == "initialize":
        return {"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
                "serverInfo": {"name": "vm", "version": "0"}}
    if method == "tools/list":
        return {"tools": [{"name": n, "description": d, "inputSchema": s} for n, (_, d, s) in TOOLS.items()]}
    if method == "tools/call":
        return call(params["name"], params.get("arguments") or {})
    if method == "ping":
        return {}
    return None


for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg or "method" not in msg:
        continue
    result = handle(msg["method"], msg.get("params") or {})
    reply = {"jsonrpc": "2.0", "id": msg["id"]}
    reply.update({"result": result} if result is not None else {"error": {"code": -32601, "message": "unknown method"}})
    print(json.dumps(reply), flush=True)
