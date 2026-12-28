"""Throwaway spike: run one Codex turn through `codex app-server`, with all execution in the VM."""
import json, os, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
env = dict(os.environ, CODEX_HOME=f"{HERE}/agent-home/codex")
log = open(f"{HERE}/results/codex2-events.jsonl", "w")
p = subprocess.Popen(["codex", "app-server"], cwd=f"{HERE}/agent-home/work", env=env, text=True, bufsize=1,
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(f"{HERE}/results/codex2-stderr.log", "w"))


def send(**m):
    p.stdin.write(json.dumps(m) + "\n")


def read():
    line = p.stdout.readline()
    if not line:
        sys.exit("codex app-server ended, see results/codex2-stderr.log")
    log.write(line); log.flush()
    m = json.loads(line)
    if "id" in m and "method" in m:  # a request to us: nothing should ask, so refuse and show it
        print("REFUSED REQUEST", m["method"])
        send(id=m["id"], error={"code": -32601, "message": "not supported"})
    return m


def request(i, method, **params):
    send(id=i, method=method, params=params)
    while True:
        m = read()
        if m.get("id") == i and "method" not in m:
            if "error" in m:
                sys.exit(f"{method}: {m['error']}")
            return m["result"]


start = time.time()
request(1, "initialize", clientInfo={"name": "robos_spike", "title": "robos spike", "version": "0"},
        capabilities={"experimentalApi": True})
send(method="initialized", params={})
threads = {}
for n, vm in enumerate(["x1", "x2"]):
    t = request(10 + n, "thread/start", approvalPolicy="never", sandbox="danger-full-access",
                environments=[{"environmentId": vm, "cwd": "/work/lib"}])["thread"]["id"]
    threads[t] = vm
for n, t in enumerate(threads):
    request(20 + n, "turn/start", threadId=t, input=[{"type": "text", "text": open(f"{HERE}/TASK2.md").read()}])
open_turns = set(threads)
while open_turns:
    m = read()
    if m.get("method") == "turn/completed":
        t = m["params"]["threadId"]; open_turns.discard(t)
        print(threads[t], m["params"]["turn"]["status"], m["params"]["turn"].get("error"), f"{time.time() - start:.0f}s", flush=True)
rss = subprocess.run(["ps", "-o", "rss=", "-p", str(p.pid)], capture_output=True, text=True).stdout
print("codex app-server RAM:", int(rss) // 1024, "MB for 2 sessions")
p.kill()
