// Runs in the browser under the address for the pages of the VMs. All of them share this address, so every request gets the
// place of its page, `/<session>/<port>`, in front of its path. The pages themselves only see their own paths.
const PLACE = /^\/[0-9a-f]{32}\/\d{1,5}(?=\/)/;
const LOCAL = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]"];
// For clients that do not tell their page, such as frames without an address.
let last = null;

const placeOf = path => PLACE.exec(path)?.[0];

addEventListener("install", () => skipWaiting());
addEventListener("activate", event => event.waitUntil(clients.claim()));
addEventListener("fetch", event => {
  const url = new URL(event.request.url);
  const here = url.origin === location.origin;
  if (here && url.pathname.startsWith("/.maisbot/")) return;
  const local = LOCAL.includes(url.hostname) && /^https?:$/.test(url.protocol);
  if (here || local) event.respondWith(answer(event, url, here));
});

async function answer(event, url, here) {
  const {request} = event;
  const navigates = request.mode === "navigate";
  let place = here && placeOf(url.pathname), from = place;
  if (navigates) {
    // Only the page knows where it belongs, see `start.html`.
    if (!place) return fetch("/.maisbot/start");
    last = place;
  } else {
    const client = event.clientId && await clients.get(event.clientId);
    from = (client && placeOf(new URL(client.url).pathname)) ?? last;
    if (!from) return Response.error();
    if (!here) place = `/${from.split("/")[1]}/${url.port || (url.protocol === "https:" ? 443 : 80)}`;
  }
  const path = here && placeOf(url.pathname) ? url.pathname : (place ?? from) + url.pathname;
  const headers = new Headers(request.headers);
  headers.set("x-maisbot-from", from);
  // Not every browser sends this for a worker.
  if (request.referrer.startsWith(location.origin + "/")) headers.set("x-maisbot-page", request.referrer);
  const body = ["GET", "HEAD"].includes(request.method) ? undefined : await request.arrayBuffer();
  const {method, redirect, signal} = request;
  const cache = request.cache === "only-if-cached" ? "default" : request.cache;
  const response = await fetch(path + url.search, {method, headers, body, redirect, signal, cache});
  if (response.type === "opaqueredirect") return response;
  const kept = new Headers(response.headers);
  // The browser has unpacked it already.
  kept.delete("content-encoding");
  kept.delete("content-length");
  const isPage = navigates && /^\s*(text\/html|application\/xhtml)/i.test(kept.get("content-type") ?? "");
  const data = isPage && response.body ? response.body.pipeThrough(withScript()) : response.body;
  // A new answer has the address of the request. Otherwise modules would be loaded twice under two names.
  return new Response([101, 204, 205, 304].includes(response.status) ? null : data, {status: response.status, statusText: response.statusText, headers: kept});
}

// Puts `page.js` before everything else of the page, but after its doctype, which has to be the first. The line is short,
// because browsers look for the encoding in the first 1024 bytes only.
function withScript() {
  const script = new TextEncoder().encode('<script src="/.maisbot/page.js"></script>');
  let start = new Uint8Array(0), done = false;
  const insert = control => {
    // One character for every byte.
    const text = Array.from(start.subarray(0, 4096), byte => String.fromCharCode(byte)).join("");
    const at = /^(?:\xef\xbb\xbf)?(?:\s|<!--[^]*?-->)*(?:<!doctype[^>]*>)?/i.exec(text)[0].length;
    for (const part of [start.slice(0, at), script, start.slice(at)]) if (part.length) control.enqueue(part);
    done = true;
  };
  return new TransformStream({
    transform(part, control) {
      if (done) return control.enqueue(part);
      const both = new Uint8Array(start.length + part.length);
      both.set(start);
      both.set(part, start.length);
      start = both;
      if (start.length >= 1024) insert(control);
    },
    flush(control) { if (!done) insert(control); },
  });
}
