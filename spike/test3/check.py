import http.server, io, json, os, platform, resource, subprocess, sys, tarfile, threading, time, urllib.request

ARCH = {"x86_64": ("x64", "x86_64"), "aarch64": ("arm64", "aarch64")}[platform.machine()]
MCP = '''
import sys, json
for l in sys.stdin:
    m = json.loads(l); i = m.get("id")
    if i is None: continue
    k = m["method"]
    if k == "initialize": r = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "v", "version": "0"}}
    elif k == "tools/list": r = {"tools": [{"name": "Bash", "description": "run", "inputSchema": {"type": "object", "properties": {"command": {"type": "string"}}}}]}
    else: r = {"content": [{"type": "text", "text": "tool-ran"}]}
    print(json.dumps({"jsonrpc": "2.0", "id": i, "result": r}), flush=True)
'''

def say(*a): print("[robos]", *a, flush=True)

class Fake(http.server.BaseHTTPRequestHandler):
    """Local stand-in for the AI service: one tool call, then a final answer."""
    def log_message(self, *a): pass
    def do_GET(self): self.send_response(404); self.end_headers()
    do_HEAD = do_GET
    def do_POST(self):
        b = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        if not b.get("stream"): return self.do_GET()
        done = "tool-ran" in json.dumps(b["messages"])
        block = {"type": "text", "text": ""} if done else {"type": "tool_use", "id": "toolu_1", "name": "mcp__v__Bash", "input": {}}
        delta = {"type": "text_delta", "text": "fertig"} if done else {"type": "input_json_delta", "partial_json": '{"command":"ls"}'}
        msg = {"id": "m", "type": "message", "role": "assistant", "model": b["model"], "content": [], "stop_reason": None, "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1}}
        self.send_response(200); self.send_header("content-type", "text/event-stream"); self.end_headers()
        for e in [{"type": "message_start", "message": msg}, {"type": "content_block_start", "index": 0, "content_block": block},
                  {"type": "content_block_delta", "index": 0, "delta": delta}, {"type": "content_block_stop", "index": 0},
                  {"type": "message_delta", "delta": {"stop_reason": "end_turn" if done else "tool_use", "stop_sequence": None}, "usage": {"output_tokens": 5}},
                  {"type": "message_stop"}]:
            self.wfile.write(("event: %s\ndata: %s\n\n" % (e["type"], json.dumps(e))).encode())

def fetch(url, dest):
    meta = json.load(urllib.request.urlopen(url, timeout=60))
    data = urllib.request.urlopen(meta["dist"]["tarball"], timeout=600).read()
    tarfile.open(fileobj=io.BytesIO(data)).extractall(dest, filter="data")

def run(name, cmd, ok, **kw):
    t = time.time()
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=240, **kw)
        good, out, code = ok(p), (p.stderr + p.stdout)[-600:], p.returncode
    except subprocess.TimeoutExpired:
        good, out, code = False, "Zeit abgelaufen", None
    say("OK    " if good else "FEHLER", name, "(%.1f s)" % (time.time() - t))
    if not good: say("   Code", code, "|", out.replace("\n", " "))
    return good

cpu = open("/proc/cpuinfo").read()
say("Kernel", platform.release(), "|", next((l.split(":")[1].strip() for l in cpu.splitlines() if l.startswith("model name")), platform.machine()))
say("AVX", "ja" if " avx " in cpu else "nein", "| Kerne", os.cpu_count(), "|", *[l.strip() for l in open("/proc/meminfo") if l.startswith(("MemTotal", "MemAvailable"))])
say("Lade Claude Code und Codex, das dauert ein paar Minuten ...")
fetch("https://registry.npmjs.org/@anthropic-ai/claude-code-linux-%s/2.1.352" % ARCH[0], "/t/claude")
fetch("https://registry.npmjs.org/@openai/codex/0.180.0-linux-%s" % ARCH[0], "/t/codex")
claude, codex = "/t/claude/package/claude", "/t/codex/package/vendor/%s-unknown-linux-musl/bin/codex" % ARCH[1]
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fake)
threading.Thread(target=srv.serve_forever, daemon=True).start()
open("/t/mcp.py", "w").write(MCP); os.makedirs("/t/home", exist_ok=True)
env = dict(os.environ, HOME="/t/home", ANTHROPIC_BASE_URL="http://127.0.0.1:%d" % srv.server_port, ANTHROPIC_API_KEY="dummy-local-test", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
cfg = json.dumps({"mcpServers": {"v": {"command": sys.executable, "args": ["/t/mcp.py"]}}})
r = [run("Claude startet", [claude, "--version"], lambda p: p.returncode == 0, env=env)]
r.append(run("Claude arbeitet mit Werkzeug", [claude, "-p", "test", "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--mcp-config", cfg, "--allowedTools", "mcp__v", "--output-format", "stream-json", "--verbose"],
             lambda p: p.returncode == 0 and "tool-ran" in p.stdout and "fertig" in p.stdout, env=env, stdin=subprocess.DEVNULL))
r.append(run("Codex startet", [codex, "--version"], lambda p: p.returncode == 0, env=env))
init = json.dumps({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "robos", "version": "0"}, "capabilities": {"experimentalApi": True}}})
r.append(run("Codex-Server antwortet", ["sh", "-c", "(echo '%s'; sleep 15) | %s app-server" % (init, codex)], lambda p: '"id":1' in p.stdout and '"result"' in p.stdout, env=env))
say("Größter Speicherbedarf eines Prozesses: %d MB" % (resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss // 1024))
say("ERGEBNIS:", "ALLES OK" if all(r) else "NICHT OK", "- Container kann gelöscht werden")
