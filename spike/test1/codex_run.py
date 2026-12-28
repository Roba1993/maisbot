"""Throwaway spike: run one Codex turn through `codex app-server`, with all execution in the VM."""
import json, os, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
env = dict(os.environ, CODEX_HOME=f"{HERE}/agent-home/codex")
log = open(f"{HERE}/results/codex-events.jsonl", "w")
p = subprocess.Popen(["codex", "app-server"], cwd=f"{HERE}/agent-home/work", env=env, text=True, bufsize=1,
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(f"{HERE}/results/codex-stderr.log", "w"))


def send(**m):
    p.stdin.write(json.dumps(m) + "\n")


def read():
    line = p.stdout.readline()
    if not line:
        sys.exit("codex app-server ended, see results/codex-stderr.log")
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
if "--info" in sys.argv:
    print(json.dumps(request(2, "environment/info", environmentId="vm"))[:600]); p.kill(); sys.exit()
thread = request(2, "thread/start", approvalPolicy="never", sandbox="danger-full-access",
                 environments=[{"environmentId": "vm", "cwd": "/work/shop"}])
print("model:", thread.get("model"))
request(3, "turn/start", threadId=thread["thread"]["id"], input=[{"type": "text", "text": open(f"{HERE}/TASK.md").read()}])
while True:
    m = read()
    if m.get("method") == "item/completed":
        item = m["params"]["item"]
        print("-", item["type"], str(item.get("command") or item.get("text") or "")[:300].replace("\n", " "))
    if m.get("method") == "turn/completed":
        print("status:", m["params"]["turn"]["status"], m["params"]["turn"].get("error")); break
print(f"seconds: {time.time() - start:.0f}")
p.kill()
