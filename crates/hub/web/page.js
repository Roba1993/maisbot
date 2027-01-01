// The first script of every page of a VM. The page shares its address with those of other VMs; this keeps their data apart
// and leads what the worker cannot see to the right server. It is no protection: that is the other address of Maisbot.
(() => {
  const found = /^\/([0-9a-f]{32})\/(\d{1,5})(?=\/)/.exec(location.pathname);
  if (!found) return;
  const [place, session, port] = found;
  history.replaceState(history.state, "", location.pathname.slice(place.length) + location.search + location.hash);
  let inner = false;
  try { inner = parent !== window && !!parent.location.href } catch { /* The frame of Maisbot. */ }
  // Survives a reload, which only knows the short path.
  if (!inner) window.name = "maisbot:" + place;
  try { localStorage.setItem("maisbot:last", place) } catch { /* Forbidden by the user. */ }

  const LOCAL = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]"];
  const isPlace = path => /^\/[0-9a-f]{32}\/\d{1,5}\//.test(path);
  // The address behind Maisbot of one in the VM; `own` also for the server of this page.
  const lead = (address, own) => {
    let url;
    try { url = new URL(address, document.baseURI) } catch { return address }
    const secure = /^(https|wss):$/.test(url.protocol), socket = /^wss?:$/.test(url.protocol);
    if (!socket && !/^https?:$/.test(url.protocol)) return address;
    const scheme = socket ? location.protocol.replace("http", "ws") : location.protocol;
    const rest = url.pathname + url.search + url.hash;
    if (url.host === location.host) return own && !isPlace(url.pathname) ? `${scheme}//${location.host}${place}${rest}` : address;
    if (LOCAL.includes(url.hostname)) return `${scheme}//${location.host}/${session}/${url.port || (secure ? 443 : 80)}${rest}`;
    return address;
  };
  const wrap = (name, own) => {
    if (!window[name]) return;
    window[name] = new Proxy(window[name], {construct: (kind, [address, ...rest], target) =>
      Reflect.construct(kind, [lead(address, own), ...rest], target)});
  };
  wrap("WebSocket", true);
  wrap("Worker", true);
  wrap("SharedWorker", true);
  wrap("EventSource", false);
  const {fetch, open} = window;
  window.fetch = (what, how) => fetch(typeof what === "string" || what instanceof URL ? lead(what, false) : what, how);
  window.open = (address, ...rest) => open.call(window, address ? lead(address, true) : address, ...rest);
  const request = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function (method, address, ...rest) {
    return request.call(this, method, lead(address, false), ...rest);
  };
  const beacon = navigator.sendBeacon;
  if (beacon) Navigator.prototype.sendBeacon = function (address, data) { return beacon.call(this, lead(address, false), data) };

  // A form loses its data on a detour, and a new window does not know where it belongs.
  const submit = HTMLFormElement.prototype.submit;
  const aim = (form, button) => {
    const by = button?.hasAttribute("formaction") ? button : form;
    const name = by === form ? "action" : "formaction", old = by.getAttribute(name);
    by.setAttribute(name, lead(old || location.href, true));
    setTimeout(() => old === null ? by.removeAttribute(name) : by.setAttribute(name, old));
  };
  HTMLFormElement.prototype.submit = function () { aim(this); submit.call(this) };
  addEventListener("submit", event => { if (!event.defaultPrevented) aim(event.target, event.submitter) });
  const follow = event => {
    const link = event.composedPath().find(part => part instanceof HTMLAnchorElement && part.hasAttribute("href"));
    if (!link || event.defaultPrevented) return;
    const apart = (link.target && link.target !== "_self") || event.ctrlKey || event.metaKey || event.shiftKey || event.button === 1;
    const to = lead(link.href, apart);
    if (to === link.href) return;
    const old = link.getAttribute("href");
    link.setAttribute("href", to);
    setTimeout(() => link.setAttribute("href", old));
  };
  addEventListener("click", follow);
  addEventListener("auxclick", follow);
  window.navigation?.addEventListener("navigate", event => {
    const to = lead(event.destination.url, false);
    if (to === event.destination.url || !event.cancelable) return;
    event.preventDefault();
    location.href = to;
  });

  // Cookies go by session, because on one computer all ports share them, and other data by server.
  const mark = session.slice(0, 12) + ".";
  const cookies = Object.getOwnPropertyDescriptor(Document.prototype, "cookie");
  Object.defineProperty(document, "cookie", {
    configurable: true,
    get: () => {
      const all = cookies.get.call(document).split("; ").filter(pair => pair.startsWith(mark));
      return [...new Set(all.map(pair => pair.slice(mark.length)))].join("; ");
    },
    set: text => {
      const [pair, ...rules] = String(text).split(";");
      const kept = rules.filter(rule => !/^\s*(domain|path|samesite|secure|partitioned|httponly)\s*(=|$)/i.test(rule));
      const cookie = [mark + pair.trim(), ...kept, " Path=/"].join(";");
      cookies.set.call(document, cookie + "; SameSite=Lax");
      cookies.set.call(document, cookie + "; SameSite=None; Secure; Partitioned");
    },
  });
  for (const name of ["localStorage", "sessionStorage"]) {
    let store;
    try { store = window[name] } catch { continue }
    const front = place + ":", keys = () => Object.keys(store).filter(key => key.startsWith(front)).map(key => key.slice(front.length));
    const own = {
      getItem: key => store.getItem(front + key),
      setItem: (key, value) => store.setItem(front + key, value),
      removeItem: key => store.removeItem(front + key),
      clear: () => keys().forEach(key => store.removeItem(front + key)),
      key: index => keys()[index] ?? null,
    };
    const view = new Proxy(Object.create(Storage.prototype), {
      get: (_, key) => key === "length" ? keys().length : own[key] ?? (typeof key === "string" ? store.getItem(front + key) ?? undefined : Storage.prototype[key]),
      set: (_, key, value) => (own.setItem(key, value), true),
      has: (_, key) => key in own || store.getItem(front + String(key)) !== null,
      deleteProperty: (_, key) => (own.removeItem(key), true),
      ownKeys: keys,
      getOwnPropertyDescriptor: (_, key) => {
        const value = typeof key === "string" ? store.getItem(front + key) : null;
        return value === null ? undefined : {value, writable: true, enumerable: true, configurable: true};
      },
    });
    Object.defineProperty(window, name, {configurable: true, get: () => view});
  }
  if (window.IDBFactory) {
    const {open: openData, deleteDatabase} = IDBFactory.prototype;
    IDBFactory.prototype.open = function (name, ...rest) { return openData.call(this, `${place}:${name}`, ...rest) };
    IDBFactory.prototype.deleteDatabase = function (name) { return deleteDatabase.call(this, `${place}:${name}`) };
  }
  if (window.BroadcastChannel) {
    window.BroadcastChannel = new Proxy(BroadcastChannel, {construct: (kind, [name], target) =>
      Reflect.construct(kind, [`${place}:${name}`], target)});
  }
  // There is only one worker for all pages, and it is the one of Maisbot.
  if (window.ServiceWorkerContainer) {
    const worker = ServiceWorkerContainer.prototype;
    worker.register = () => Promise.reject(new DOMException("Maisbot allows no service workers here", "NotSupportedError"));
    worker.getRegistration = () => Promise.resolve(undefined);
    worker.getRegistrations = () => Promise.resolve([]);
    Object.defineProperty(worker, "controller", {configurable: true, get: () => null});
  }
})();
