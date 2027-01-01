#!/usr/bin/env python3
"""The browser of this machine, for the agent. It only runs while it is used. Needs only the standard library."""
import atexit, base64, fcntl, json, os, socket, struct, subprocess, sys, time, urllib.request

# The first browser; each further one has the next port and a folder of its own.
PORT = FIRST = 9222
MOST = 3
PROFILE = "/home/agent/.browser"
# Seconds without a command after which the browser closes. An animated page would otherwise keep the processors busy for ever.
IDLE = float(os.environ.get("BROWSER_IDLE", 300))
HELP = """browser open URL          open a page and wait until it is loaded
browser text              title, address, visible text and the elements you can use, each with a number
browser click N|TEXT      click element N, or the first one with this text
browser type N TEXT       replace the content of field N
browser key KEY           press a key, for example Enter, Tab, Escape or a letter
browser scroll PIXELS     scroll down, or up with a negative number
browser size W H          size of the page, for example 390 844 for a phone
browser screenshot FILE   save a picture of the page as PNG
browser eval CODE         run JavaScript in the page and print the result
browser log               messages and errors of the page since it was opened
browser 2 COMMAND ...     the same in a second browser with logins of its own, for example for a second user; 3 works too

Servers in this machine are reachable at http://localhost:PORT. The user does not see this browser, but opens the same servers
in a view of their own. After 5 minutes without a command the browser closes; the next command brings back the page, its size
and the logins, but not what was typed."""


class Page:
    """A connection to the open page over the browser's debugging protocol."""

    def __init__(self, restore=True):
        fresh = start()
        self.connect()
        if fresh:
            self.restore(restore)

    def connect(self):
        pages = [p for p in fetch("/json") if p["type"] == "page"]
        page = pages[0] if pages else fetch("/json/new?about:blank", "PUT")
        path = page["webSocketDebuggerUrl"].split(str(PORT), 1)[1]
        self.socket = socket.create_connection(("127.0.0.1", PORT))
        key = base64.b64encode(os.urandom(16)).decode()
        self.socket.sendall(
            f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode()
        )
        self.input = self.socket.makefile("rb")
        if b" 101 " not in self.input.readline():
            sys.exit("the browser refused the connection")
        while self.input.readline() not in (b"\r\n", b""):
            pass
        self.last = 0
        self.events = []

    def frame(self, code, data):
        size = len(data)
        head = bytes([0x80 | code])
        if size < 126:
            head += bytes([0x80 | size])
        elif size < 65536:
            head += bytes([0x80 | 126]) + struct.pack(">H", size)
        else:
            head += bytes([0x80 | 127]) + struct.pack(">Q", size)
        # The mask only matters for proxies between client and server; there are none here.
        self.socket.sendall(head + b"\0\0\0\0" + data)

    def send(self, text):
        self.frame(1, text.encode())

    def receive(self):
        """The next message as text, or None once the browser is gone."""
        parts = b""
        while True:
            head = self.input.read(2)
            if len(head) < 2:
                return None
            code, size = head[0] & 15, head[1] & 127
            if size == 126:
                size = struct.unpack(">H", self.input.read(2))[0]
            elif size == 127:
                size = struct.unpack(">Q", self.input.read(8))[0]
            data = self.input.read(size)
            if code == 8:
                return None
            if code == 9:
                self.frame(10, data)
            elif code < 3:
                parts += data
                if head[0] & 0x80:
                    return parts.decode("utf-8", "replace")

    def call(self, method, **params):
        self.last += 1
        self.send(json.dumps({"id": self.last, "method": method, "params": params}))
        while True:
            text = self.receive()
            if text is None:
                sys.exit("the browser is gone")
            message = json.loads(text)
            if message.get("id") == self.last:
                if "error" in message:
                    sys.exit(message["error"]["message"])
                return message["result"]
            self.events.append(message)

    def eval(self, code):
        result = self.call("Runtime.evaluate", expression=code, returnByValue=True, awaitPromise=True, userGesture=True)
        if "exceptionDetails" in result:
            details = result["exceptionDetails"]
            sys.exit(details.get("exception", {}).get("description") or details["text"])
        return result["result"].get("value")

    def resize(self, width, height):
        window = self.call("Browser.getWindowForTarget")["windowId"]
        self.call("Browser.setContentsSize", windowId=window, width=width, height=height)

    def keep(self):
        """Writes down what would be lost when the browser closes."""
        state = {
            "url": self.eval("location.href"),
            "size": self.eval("[innerWidth, innerHeight]"),
            "cookies": [cookie for cookie in self.call("Network.getAllCookies")["cookies"] if cookie["session"]],
        }
        with open(os.open(f"{PROFILE}/maisbot.json", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as file:
            json.dump(state, file)

    def restore(self, page):
        try:
            with open(f"{PROFILE}/maisbot.json") as file:
                state = json.load(file)
            os.remove(file.name)
        except (OSError, ValueError):
            return
        names = ("name", "value", "domain", "path", "secure", "httpOnly", "sameSite")
        cookies = [{name: cookie[name] for name in names if name in cookie} for cookie in state["cookies"]]
        if cookies:
            self.call("Network.setCookies", cookies=cookies)
        self.resize(*state["size"])
        if page and state["url"].startswith(("http://", "https://")):
            self.call("Page.navigate", url=state["url"])
            self.settle()

    def settle(self):
        """Waits until the page is loaded and quiet for a moment."""
        end = time.time() + 15
        time.sleep(0.2)
        while time.time() < end:
            if self.eval("document.readyState") == "complete":
                time.sleep(0.3)
                return
            time.sleep(0.1)


def fetch(path, method="GET"):
    request = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}", method=method)
    # Never through a proxy from the environment.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    return json.load(opener.open(request, timeout=5))


def start():
    """Returns whether the browser did not run before."""
    global used
    os.makedirs(PROFILE, exist_ok=True)
    # As long as a command has this lock the browser stays. While it closes, new commands wait here.
    used = open(f"{PROFILE}/maisbot.used", "w")
    fcntl.flock(used, fcntl.LOCK_SH)
    os.utime(used.name)
    atexit.register(os.utime, used.name)
    try:
        fetch("/json/version")
        return False
    except OSError:
        pass
    number = str(PORT - FIRST + 1)
    subprocess.Popen(
        [sys.executable, os.path.abspath(__file__), number, "keep"],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
    )
    for _ in range(150):
        time.sleep(0.1)
        try:
            fetch("/json/version")
            return True
        except OSError:
            pass
    sys.exit("the browser did not start")


def keep():
    """Runs the browser until nobody has used it for a while."""
    # The machine itself is the sandbox; the one of the browser needs rights that this user does not have.
    browser = subprocess.Popen(
        ["chromium", "--headless=new", "--no-sandbox", f"--remote-debugging-port={PORT}", "--no-first-run",
         f"--user-data-dir={PROFILE}", "--disable-dev-shm-usage", "--disable-gpu", "--window-size=1280,800",
         "--disable-background-networking", "--disable-sync", "--hide-scrollbars", "about:blank"],
    )
    with open(f"{PROFILE}/maisbot.used", "a") as used:
        while True:
            try:
                browser.wait(min(5, IDLE))
                return
            except subprocess.TimeoutExpired:
                pass
            if time.time() - os.path.getmtime(used.name) < IDLE:
                continue
            try:
                fcntl.flock(used, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError:
                continue
            # A command may have come and gone just before.
            if time.time() - os.path.getmtime(used.name) >= IDLE:
                break
            fcntl.flock(used, fcntl.LOCK_UN)
        try:
            page = Page.__new__(Page)
            page.connect()
            page.socket.settimeout(10)
            page.keep()
        except (OSError, SystemExit, KeyError, ValueError):
            # A page that hangs is no reason to go on.
            pass
        browser.terminate()
        try:
            browser.wait(10)
        except subprocess.TimeoutExpired:
            browser.kill()
            browser.wait()


# Numbers stay valid until the next `text`.
ELEMENTS = """(() => {
  const all = document.querySelectorAll('a[href],button,input,select,textarea,summary,[role=button],[role=link],[role=tab],[role=checkbox],[role=menuitem],[onclick],[contenteditable=true]');
  const seen = [...all].filter(e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(e).visibility !== 'hidden'; });
  window.__maisbot = seen;
  const name = e => (e.getAttribute('aria-label') || e.labels?.[0]?.innerText || e.innerText || e.placeholder || e.name || e.title || '').trim().replace(/\\s+/g, ' ').slice(0, 80);
  const list = seen.slice(0, 200).map((e, i) => {
    const kind = e.tagName.toLowerCase() + (e.type ? ':' + e.type : '');
    const value = e.type === 'password' ? '' : e.type === 'checkbox' || e.type === 'radio' ? (e.checked ? ' [checked]' : '') : e.value && e.tagName !== 'BUTTON' ? ' = ' + JSON.stringify(e.value.slice(0, 80)) : '';
    return `[${i + 1}] ${kind} ${name(e)}${value}${e.disabled ? ' [disabled]' : ''}`;
  });
  return `${document.title}\\n${location.href}\\n\\n${(document.body?.innerText || '').slice(0, 15000)}\\n\\n${list.join('\\n')}`;
})()"""

FIND = """((wanted, focus) => {
  let e = /^\\d+$/.test(wanted) ? (window.__maisbot || [])[wanted - 1] : null;
  if (!e && !focus) {
    const text = x => (x.getAttribute('aria-label') || x.innerText || x.value || '').trim().toLowerCase();
    const all = [...document.querySelectorAll('a,button,input,label,summary,[role],[onclick],li,td,span,div')].filter(x => x.getClientRects().length);
    const w = wanted.toLowerCase();
    e = all.find(x => text(x) === w) || all.filter(x => text(x).includes(w)).sort((a, b) => text(a).length - text(b).length)[0];
  }
  if (!e || !e.isConnected) return null;
  e.scrollIntoView({block: 'center', inline: 'center', behavior: 'instant'});
  if (focus) { e.focus(); if (e.select) e.select(); }
  const r = e.getBoundingClientRect();
  return [r.x + r.width / 2, r.y + r.height / 2];
})"""

KEYS = {"Enter": (13, "\r"), "Tab": (9, ""), "Escape": (27, ""), "Backspace": (8, ""), "Delete": (46, ""), "ArrowLeft": (37, ""),
        "ArrowUp": (38, ""), "ArrowRight": (39, ""), "ArrowDown": (40, ""), "Home": (36, ""), "End": (35, ""),
        "PageUp": (33, ""), "PageDown": (34, ""), "Space": (32, " ")}


def find(page, wanted, focus=False):
    place = page.eval(f"{FIND}({json.dumps(wanted)}, {json.dumps(focus)})")
    if place is None:
        sys.exit(f"there is no element {wanted}; run: browser text")
    return place


def main(args):
    global PORT, PROFILE
    if len(args) > 1 and args[0] in map(str, range(1, MOST + 1)):
        number = int(args[0])
        if number > 1:
            PORT, PROFILE = PORT + number - 1, f"{PROFILE}-{number}"
        args = args[1:]
    match args:
        case ["keep"]:
            keep()
        case ["open", url]:
            page = Page(restore=False)
            if "://" not in url and not url.startswith(("about:", "data:")):
                url = "http://" + url
            result = page.call("Page.navigate", url=url)
            if result.get("errorText"):
                sys.exit(f"{url}: {result['errorText']}")
            page.settle()
            print(page.eval(ELEMENTS))
        case ["text"]:
            print(Page().eval(ELEMENTS))
        case ["click", *words] if words:
            page = Page()
            x, y = find(page, " ".join(words))
            for kind in ("mouseMoved", "mousePressed", "mouseReleased"):
                page.call("Input.dispatchMouseEvent", type=kind, x=x, y=y, button="left", clickCount=1)
            page.settle()
            print(page.eval(ELEMENTS))
        case ["type", number, *words]:
            page = Page()
            find(page, number, focus=True)
            page.call("Input.insertText", text=" ".join(words))
        case ["key", key]:
            code, text = KEYS.get(key, (ord(key[0].upper()), key[0]))
            page = Page()
            values = {"key": key, "windowsVirtualKeyCode": code}
            page.call("Input.dispatchKeyEvent", type="keyDown", **values, **({"text": text} if text else {}))
            page.call("Input.dispatchKeyEvent", type="keyUp", **values)
            page.settle()
        case ["scroll", pixels]:
            Page().eval(f"window.scrollBy({{top: {int(pixels)}, behavior: 'instant'}})")
        case ["size", width, height]:
            # The window keeps its size after this command ends.
            Page().resize(int(width), int(height))
        case ["screenshot", path]:
            data = Page().call("Page.captureScreenshot", format="png")["data"]
            with open(path, "wb") as file:
                file.write(base64.b64decode(data))
            print(f"saved {path}")
        case ["eval", *words] if words:
            print(json.dumps(Page().eval(" ".join(words)), ensure_ascii=False, indent=2))
        case ["log"]:
            page = Page()
            # The browser repeats earlier messages when these are switched on.
            page.call("Runtime.enable")
            page.call("Log.enable")
            page.call("Runtime.evaluate", expression="0")
            for event in page.events:
                values = event.get("params", {})
                if event.get("method") == "Runtime.consoleAPICalled":
                    words = [str(a.get("value", a.get("description", ""))) for a in values["args"]]
                    print(f"{values['type']}: {' '.join(words)}")
                elif event.get("method") == "Runtime.exceptionThrown":
                    details = values["exceptionDetails"]
                    print(f"exception: {details.get('exception', {}).get('description', details['text'])}")
                elif event.get("method") == "Log.entryAdded":
                    print(f"{values['entry']['level']}: {values['entry']['text']} {values['entry'].get('url', '')}")
        case _:
            print(HELP)
            sys.exit(0 if args in ([], ["help"], ["--help"]) else 2)


main(sys.argv[1:])
