//! A proxy for the web servers in the VMs. Their pages are untrusted, so they come from a second address of the hub: there they
//! can neither read the login of the interface nor act in its name. All of them share it, as
//! `https://web.example.com/<session>/<port>/`. A worker in the browser puts the first two parts in front of every request, so
//! the pages only see their own paths; see the folder `web`.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    pin::Pin,
    sync::Arc,
    task::{self, Poll},
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode, Uri,
        header::{
            ACCEPT, ACCEPT_LANGUAGE, CACHE_CONTROL, CONNECTION, CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY_REPORT_ONLY,
            CONTENT_TYPE, COOKIE, HOST, LOCATION, ORIGIN, REFERER, SET_COOKIE, STRICT_TRANSPORT_SECURITY, UPGRADE,
            X_FRAME_OPTIONS,
        },
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::{
    client::legacy::{
        Client,
        connect::{Connected, Connection},
    },
    rt::{TokioExecutor, TokioIo, TokioTimer},
};
use maisbot_protocol::{ExecInput, ExecOutput, ExecSpec, InVm, Role};
use serde_bytes::ByteBuf;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    time::Instant,
};

use webauthn_rs::prelude::Url;

use crate::{
    ApiError, Hub,
    auth::{Caller, cookies},
    bad_request, check, random_code,
    runner_link::Link,
};

const COOKIE_NAME: &str = "maisbot_preview";
/// How long a preview stays open after its last request.
const LIFE: Duration = Duration::from_secs(12 * 3600);
/// Where the browsers of the VM are controlled, which only the agent uses; nothing to look at.
const BROWSERS: std::ops::Range<u16> = 9222..9225;
/// Everything of the hub itself at the second address.
const OWN: &str = "/.maisbot/";
const START: &str = "/.maisbot/open/";
/// The place of the page that asks, from the worker.
const FROM: &str = "x-maisbot-from";
/// The address of that page, instead of the one of the worker.
const PAGE: &str = "x-maisbot-page";
/// How much of the session's id marks its cookies; also in `page.js`.
const MARK: usize = 12;
/// How long a connection waits for another request. Many servers close theirs after 5 seconds.
const SPARE: Duration = Duration::from_secs(4);

#[derive(Clone)]
pub struct Target {
    /// Whose login opened it; without that login it ends.
    key: String,
    session: String,
    used: Instant,
}

pub type Targets = HashMap<String, Target>;
/// By session: the ports with a server, and whether it speaks HTTP.
pub type Servers = HashMap<String, BTreeMap<u16, bool>>;

/// The name of a server for the connections of this proxy.
fn name(session: &str, port: u16) -> String {
    format!("{port}-{session}.vm")
}

fn named(host: &str) -> Option<(&str, u16)> {
    let (port, session) = host.strip_suffix(".vm")?.split_once('-')?;
    Some((session, port.parse().ok()?))
}

/// Where the server of a VM is at the second address.
fn folder(session: &str, port: u16) -> String {
    format!("/{session}/{port}")
}

/// Session, port and the path on that server.
fn place(path: &str) -> Option<(&str, u16, &str)> {
    let (session, rest) = path.strip_prefix('/')?.split_once('/')?;
    let (port, page) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let is_session = session.len() == 32 && session.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    Some((session, port.parse().ok().filter(|_| is_session)?, page))
}

/// Allows the user's browser to open the servers of the VM. Returns the address to start with, to which a path can be added.
pub fn open(hub: &Hub, who: &Caller, session: &str, port: u16) -> Result<String, ApiError> {
    hub.may_session(who, session, Role::Editor)?;
    let web = hub.auth.web().ok_or_else(|| bad_request("no_web_address"))?;
    let mut state = hub.state.lock().unwrap();
    state.previews.retain(|_, target| target.used.elapsed() < LIFE);
    let code = random_code();
    state.previews.insert(code.clone(), Target { key: who.key.clone(), session: session.into(), used: Instant::now() });
    Ok(format!("{web}{START}{code}/{port}"))
}

fn codes(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    cookies(headers).filter(|(name, _)| *name == COOKIE_NAME).map(|(_, code)| code)
}

fn find(hub: &Hub, code: &str) -> Option<Target> {
    let target = {
        let mut state = hub.state.lock().unwrap();
        let target = state.previews.get_mut(code).filter(|target| target.used.elapsed() < LIFE)?;
        target.used = Instant::now();
        target.clone()
    };
    hub.db.has_key(&target.key).unwrap_or(false).then_some(target)
}

/// The connections into the VMs. Those that are left wait for another request, because a new one takes much longer.
type Connections = Client<Tunnels, Body>;

/// Takes the requests to the second address out of those for the hub.
pub fn route(hub: Arc<Hub>, app: Router) -> Router {
    let mut client = Client::builder(TokioExecutor::new());
    let client = client.pool_idle_timeout(SPARE).pool_timer(TokioTimer::new()).build(Tunnels(hub.clone()));
    app.layer(middleware::from_fn_with_state((hub, client), choose))
}

async fn choose(State((hub, client)): State<(Arc<Hub>, Connections)>, request: Request, next: Next) -> Response {
    let host = request.headers().get(HOST).and_then(|host| host.to_str().ok()).or(request.uri().authority().map(|a| a.as_str()));
    let wanted = host.and_then(|host| Some(Url::parse(&format!("http://{host}")).ok()?.host_str()?.to_owned()));
    if request.uri().path() == check::PATH {
        return next.run(request).await;
    }
    match hub.auth.web().and_then(|web| Url::parse(web).ok()) {
        Some(web) if web.host_str() == wanted.as_deref() => serve(&hub, &client, request).await,
        _ => next.run(request).await,
    }
}

/// The address of a page of the preview. More than one slash at the beginning would lead to another server.
fn inside(page: &str) -> String {
    format!("/{}", page.trim_start_matches(['/', '\\']))
}

/// The files that make the browser send every request to the right server.
fn own_file(name: &str) -> Response {
    let (kind, text) = match name {
        "worker.js" => ("text/javascript; charset=utf-8", include_str!("../web/worker.js")),
        "page.js" => ("text/javascript; charset=utf-8", include_str!("../web/page.js")),
        "start" => ("text/html; charset=utf-8", include_str!("../web/start.html")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(CONTENT_TYPE.as_str(), kind), (CACHE_CONTROL.as_str(), "no-cache"), ("service-worker-allowed", "/")], text).into_response()
}

/// Session, port and page that the request may have. Otherwise the answer.
fn wanted(hub: &Hub, request: &Request) -> Result<(String, u16, String), Response> {
    let whole = request.uri().path_and_query().map_or("/", |whole| whole.as_str());
    let asks = |name: &str, value: &str| request.headers().get(name).is_some_and(|given| given.as_bytes() == value.as_bytes());
    if let Some(rest) = whole.strip_prefix(START) {
        let (code, rest) = rest.split_once('/').unwrap_or((rest, ""));
        let (port, page) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (Some(target), Ok(port)) = (find(hub, code), port.parse()) else {
            return Err((StatusCode::NOT_FOUND, "This preview has ended. Open it again in Maisbot.").into_response());
        };
        // The code does not stay in the address, where pages of the preview could see it.
        let cookie = format!("{COOKIE_NAME}={code}; Path=/{}/; HttpOnly; SameSite=Lax{}", target.session, hub.auth.secure());
        let mut headers = HeaderMap::new();
        add_cookie(&mut headers, &cookie);
        headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
        let Ok(page) = (folder(&target.session, port) + &inside(page)).try_into() else {
            return Err(StatusCode::BAD_REQUEST.into_response());
        };
        headers.insert(LOCATION, page);
        return Err((StatusCode::SEE_OTHER, headers).into_response());
    }
    if let Some(name) = request.uri().path().strip_prefix(OWN) {
        return Err(own_file(name));
    }
    // A worker of a page would take the place of the one that separates the servers.
    if asks("service-worker", "script") {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    // The first page comes without the worker, which has to be there before it.
    let wants_page = |accept: &HeaderValue| accept.to_str().is_ok_and(|accept| accept.contains("text/html"));
    let navigates = asks("sec-fetch-mode", "navigate") || request.headers().get(ACCEPT).is_some_and(wants_page);
    if navigates && !request.headers().contains_key(FROM) {
        return Err(own_file("start"));
    }
    let found = place(whole).map(|(session, port, page)| (session.to_owned(), port, inside(page)));
    let Some((session, port, page)) = found else {
        return Err((StatusCode::NOT_FOUND, "Open a preview in Maisbot first.").into_response());
    };
    // The worker only asks for pages that were opened before, so the browser has kept the cookie back.
    if request.headers().contains_key(FROM) && codes(request.headers()).next().is_none() {
        return Err((StatusCode::NOT_FOUND, no_cookies(is_german(request))).into_response());
    }
    if !codes(request.headers()).filter_map(|code| find(hub, code)).any(|target| target.session == session) {
        return Err((StatusCode::NOT_FOUND, "Open a preview in Maisbot first.").into_response());
    }
    Ok((session, port, page))
}

async fn serve(hub: &Arc<Hub>, client: &Connections, request: Request) -> Response {
    let (session, port, page) = match wanted(hub, &request) {
        Ok(wanted) => wanted,
        Err(answer) => return answer,
    };
    let german = is_german(&request);
    match forward(hub, client, (&session, port), &page, request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::info!(port, "preview: {error:#}");
            let ports = in_vm(hub, &session).await.unwrap_or_default().ports;
            (StatusCode::BAD_GATEWAY, no_answer(port, &ports, german)).into_response()
        }
    }
}

fn is_german(request: &Request) -> bool {
    request.headers().get(ACCEPT_LANGUAGE).is_some_and(|languages| languages.as_bytes().starts_with(b"de"))
}

/// Some browsers, such as Safari, take names below `localhost` for different sites and give their frames no cookies.
fn no_cookies(german: bool) -> &'static str {
    if german {
        "Dein Browser sperrt hier Cookies. Nutze oben „Extern öffnen“, die Maisbot-App oder einen anderen Browser."
    } else {
        "Your browser blocks cookies here. Use the button above to open the page outside, the Maisbot app or another browser."
    }
}

/// What to do when a port gives no answer; `ports` are those with a server.
fn no_answer(port: u16, ports: &[u16], german: bool) -> String {
    let others: Vec<String> = ports.iter().filter(|other| **other != port).map(u16::to_string).collect();
    let others = others.join(", ");
    match (ports.contains(&port), others.is_empty(), german) {
        (true, _, true) => format!("Der Server auf Port {port} in der VM hat die Verbindung ohne Antwort beendet."),
        (true, _, false) => format!("The server on port {port} in the VM closed the connection without an answer."),
        (false, true, true) => {
            format!("Auf Port {port} läuft in der VM nichts. Starte dort einen Server und lade diese Seite neu.")
        }
        (false, true, false) => format!("Nothing runs on port {port} in the VM. Start a server there and load this page again."),
        (false, false, true) => {
            format!("Auf Port {port} läuft in der VM nichts. Server gibt es auf: {others}. Öffne die Vorschau in Maisbot neu.")
        }
        (false, false, false) => {
            format!("Nothing runs on port {port} in the VM. There are servers on: {others}. Open the preview in Maisbot again.")
        }
    }
}

/// Asks every port for its head only. A slow server counts too, because databases and the like answer at once.
const PROBE: &str =
    r#"for p; do (curl -sI -o /dev/null -m 3 "http://localhost:$p/"; case $? in 0|28) echo "$p";; esac) & done; wait"#;

/// What there is to see in the session's VM. Nothing but services if it does not run.
pub async fn in_vm(hub: &Hub, session: &str) -> Result<InVm> {
    let services = !hub.db.services(session)?.is_empty();
    let found = reachable(hub, session).await;
    let Some((link, Open { ports, screen })) = found.as_ref().ok().and_then(Option::as_ref) else {
        hub.state.lock().unwrap().servers.remove(session);
        return found.map(|_| InVm { services, ..Default::default() });
    };
    // Every server is asked only once, so its log stays readable.
    let known = hub.state.lock().unwrap().servers.get(session).cloned().unwrap_or_default();
    let new: Vec<String> = ports.iter().filter(|port| !known.contains_key(port)).map(u16::to_string).collect();
    let mut web = String::new();
    if !new.is_empty() {
        let probe = ["sh", "-c", PROBE, "probe"].into_iter().map(String::from).chain(new);
        let result = link.open(session, ExecSpec::new(probe)).await?.collect(&[][..], 64 * 1024).await?;
        web = String::from_utf8_lossy(&result.stdout).into_owned();
    }
    let answers = |port: &u16| web.lines().any(|line| line.parse() == Ok(*port));
    let servers: BTreeMap<u16, bool> =
        ports.iter().map(|port| (*port, known.get(port).copied().unwrap_or_else(|| answers(port)))).collect();
    let ports: Vec<u16> = servers.iter().filter(|(_, web)| **web).map(|(port, _)| *port).collect();
    hub.state.lock().unwrap().servers.insert(session.into(), servers);
    Ok(InVm { services: services || !ports.is_empty(), ports, screen: *screen })
}

/// What waits for connections in a VM.
#[derive(Debug, PartialEq)]
struct Open {
    /// The ports that `connect` reaches.
    ports: BTreeSet<u16>,
    screen: bool,
}

/// Nothing if the VM does not run.
async fn reachable(hub: &Hub, session: &str) -> Result<Option<(Arc<Link>, Open)>> {
    let mut link = hub.running_machine(session)?;
    // Whoever opens something in the VM keeps it for a moment.
    for _ in 0..5 {
        if link.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        link = hub.running_machine(session)?;
    }
    let Some(link) = link else { return Ok(None) };
    let spec = ExecSpec::sh("cat /proc/net/tcp /proc/net/tcp6; grep -m 1 /tmp/.X11-unix/X9 /proc/net/unix", [""; 0]);
    let result = link.open(session, spec).await?.collect(&[][..], 1024 * 1024).await?;
    Ok(Some((link, listening(&String::from_utf8_lossy(&result.stdout)))))
}

/// Reads the tables of the kernel. Only servers that `localhost` reaches count.
fn listening(tables: &str) -> Open {
    const LISTENS: &str = "0A";
    // 127.0.0.1, all of IPv4, all of IPv6, ::1 and 127.0.0.1 as IPv6, in the byte order of the VM.
    const LOCAL: [&str; 5] = [
        "0100007F",
        "00000000",
        "00000000000000000000000000000000",
        "00000000000000000000000001000000",
        "0000000000000000FFFF00000100007F",
    ];
    let ports = tables.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let (address, port) = words.nth(1)?.split_once(':')?;
        let listens = words.nth(1)? == LISTENS && LOCAL.contains(&address);
        u16::from_str_radix(port, 16).ok().filter(|port| listens && !BROWSERS.contains(port))
    });
    Open { ports: ports.collect(), screen: tables.contains("/tmp/.X11-unix/X9") }
}

/// A connection to a port of the VM.
async fn connect(hub: &Hub, session: &str, port: u16) -> Result<DuplexStream> {
    let link = hub.machine_now(session).await?;
    // It ends soon after the server closes the connection, because that is how some answers end.
    let spec = ExecSpec::new(["socat", "-", &format!("TCP:localhost:{port}")]);
    let mut exec = link.open(session, spec).await?;
    let (near, far) = tokio::io::duplex(256 * 1024);
    let (mut from_hub, mut to_hub) = tokio::io::split(far);
    let input = exec.input();
    tokio::spawn(async move {
        let send = async {
            let mut buffer = vec![0; maisbot_protocol::CHUNK];
            while let Ok(n @ 1..) = from_hub.read(&mut buffer).await {
                if input.send(ExecInput::Data(ByteBuf::from(&buffer[..n]))).await.is_err() {
                    return;
                }
            }
        };
        let receive = async {
            loop {
                match exec.next().await {
                    ExecOutput::Stdout(data) => {
                        if to_hub.write_all(&data).await.is_err() {
                            return;
                        }
                    }
                    ExecOutput::Stderr(_) => {}
                    ExecOutput::Exit(_) | ExecOutput::Failed(_) => {
                        to_hub.shutdown().await.ok();
                        return;
                    }
                }
            }
        };
        // Whoever ends first ends the connection.
        tokio::select! { () = send => {}, () = receive => {} }
    });
    Ok(near)
}

/// Makes the connections of the client, which knows a server by its name.
#[derive(Clone)]
struct Tunnels(Arc<Hub>);

impl tower::Service<Uri> for Tunnels {
    type Response = Tunnel;
    type Error = anyhow::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Tunnel>> + Send>>;

    fn poll_ready(&mut self, _: &mut task::Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, server: Uri) -> Self::Future {
        let hub = self.0.clone();
        Box::pin(async move {
            let (session, port) = server.host().and_then(named).context("no server of a VM")?;
            Ok(Tunnel(TokioIo::new(connect(&hub, session, port).await?)))
        })
    }
}

struct Tunnel(TokioIo<DuplexStream>);

impl Connection for Tunnel {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

impl Read for Tunnel {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>, to: ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, to)
    }
}

impl Write for Tunnel {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

async fn forward(
    hub: &Arc<Hub>,
    client: &Connections,
    (session, port): (&str, u16),
    page: &str,
    mut request: Request,
) -> Result<Response> {
    let upgrade = request.headers().get(UPGRADE).cloned();
    let incoming = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));
    *request.uri_mut() = format!("http://{}{page}", name(session, port)).parse()?;
    *request.version_mut() = axum::http::Version::HTTP_11;
    clean(request.headers_mut(), upgrade.as_ref(), hub.auth.web().unwrap_or_default(), session, port)?;
    let mut response = client.request(request).await?;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS
        && let Some(incoming) = incoming
    {
        let outgoing = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            if let (Ok(a), Ok(b)) = tokio::join!(incoming, outgoing) {
                tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b)).await.ok();
            }
        });
    }
    let headers = response.headers_mut();
    if let Some(to) = headers.get(LOCATION).and_then(|to| to.to_str().ok()).and_then(|to| redirect(to, session, port)) {
        headers.insert(LOCATION, to.try_into()?);
    }
    keep_own_cookies(headers, session);
    allow_frame(headers, hub.auth.origin());
    Ok(response.map(Body::new))
}

/// Where a redirect of this server leads at the second address. Nothing if it stays as it is.
fn redirect(to: &str, session: &str, port: u16) -> Option<String> {
    if let Some((port, page)) = in_same_vm(to) {
        return Some(folder(session, port) + &page);
    }
    (to.starts_with('/') && !to.starts_with("//")).then(|| folder(session, port) + to)
}

/// Port and page of a redirect to `localhost`, which means the VM and not the computer of the user.
fn in_same_vm(to: &str) -> Option<(u16, String)> {
    let to: Uri = to.parse().ok()?;
    let usual = match to.scheme_str()? {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let local = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]"].contains(&to.host()?);
    local.then(|| (to.port_u16().unwrap_or(usual), inside(to.path_and_query().map_or("/", |page| page.as_str()))))
}

/// If the two addresses belong to different sites, frames only get cookies that say so; the usual one is for all others.
fn add_cookie(headers: &mut HeaderMap, cookie: &str) {
    for cookie in [cookie.to_owned(), without(cookie, &["samesite", "secure"]) + "; SameSite=None; Secure; Partitioned"] {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.append(SET_COOKIE, value);
        }
    }
}

/// The cookie without these rules.
fn without(cookie: &str, rules: &[&str]) -> String {
    let mut parts = cookie.split(';');
    let pair = parts.next().unwrap_or_default().trim().to_owned();
    let name = |rule: &str| rule.split('=').next().unwrap_or_default().trim().to_ascii_lowercase();
    parts.filter(|rule| !rules.contains(&name(rule).as_str())).fold(pair, |cookie, rule| cookie + ";" + rule)
}

/// Marks the cookies of a VM, so each one only gets its own and none replaces those of Maisbot. Like on one computer all its
/// ports share them.
fn keep_own_cookies(headers: &mut HeaderMap, session: &str) {
    let theirs: Vec<HeaderValue> = headers.get_all(SET_COOKIE).iter().cloned().collect();
    headers.remove(SET_COOKIE);
    for cookie in theirs.iter().filter_map(|value| std::str::from_utf8(value.as_bytes()).ok()) {
        let cookie = without(cookie, &["domain", "path", "partitioned"]);
        add_cookie(headers, &format!("{}.{cookie}; Path=/", &session[..MARK]));
    }
}

/// The interface shows the page in a frame, which many servers forbid, and the worker needs its own script in it. So the rules
/// of the page go; other sites still cannot show it.
fn allow_frame(headers: &mut HeaderMap, hub: &str) {
    for name in [X_FRAME_OPTIONS, CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY_REPORT_ONLY, STRICT_TRANSPORT_SECURITY] {
        headers.remove(name);
    }
    // These would reach the worker and the data of all VMs.
    headers.remove("clear-site-data");
    headers.remove("service-worker-allowed");
    if let Ok(policy) = HeaderValue::from_str(&format!("frame-ancestors 'self' {hub}")) {
        headers.insert(CONTENT_SECURITY_POLICY, policy);
    }
}

/// Development servers often accept only their own name, and the VM must learn neither the preview's code nor the cookies of
/// other VMs.
fn clean(headers: &mut HeaderMap, upgrade: Option<&HeaderValue>, web: &str, session: &str, port: u16) -> Result<()> {
    let mut known = BTreeSet::new();
    let mark = format!("{}.", &session[..MARK]);
    // The same one may come twice, see `add_cookie`.
    let cookies: Vec<String> = headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| Some(pair.trim().strip_prefix(&mark)?.to_owned()))
        .filter(|pair| known.insert(pair.clone()))
        .collect();
    headers.remove(COOKIE);
    if !cookies.is_empty() {
        headers.insert(COOKIE, HeaderValue::from_str(&cookies.join("; "))?);
    }
    headers.insert(HOST, HeaderValue::from_str(&format!("localhost:{port}"))?);
    // The server has to recognize requests from other pages, so only those of its VM get the name that it knows.
    let from = headers.remove(FROM);
    // The address of the worker or of another VM is nothing for the server.
    let page = headers.remove(PAGE).or(headers.get(REFERER).cloned());
    if headers.get(REFERER).is_some_and(|page| page.as_bytes().starts_with(web.as_bytes())) {
        headers.remove(REFERER);
    }
    let from = from.as_ref().and_then(|from| from.to_str().ok()).map(|from| format!("{from}/"));
    let asking = from.as_deref().map_or(Some(port), |from| place(from).filter(|from| from.0 == session).map(|from| from.1));
    if let Some(asking) = asking {
        let local = format!("http://localhost:{asking}");
        if headers.get(ORIGIN).is_some_and(|origin| origin.as_bytes() == web.as_bytes()) {
            headers.insert(ORIGIN, HeaderValue::from_str(&local)?);
        }
        let page = page.as_ref().and_then(|page| page.to_str().ok()).and_then(|page| page.strip_prefix(web));
        if let Some(page) = page.map(|page| place(page).map_or(page, |(_, _, page)| page)).filter(|page| !page.starts_with(OWN)) {
            headers.insert(REFERER, HeaderValue::from_str(&(local + &inside(page)))?);
        }
    }
    headers.remove(CONNECTION);
    if let Some(upgrade) = upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, upgrade.clone());
    }
    headers.get(HOST).context("no host").map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_servers() {
        let tables = "  sl  local_address rem_address   st tx_queue rx_queue
   0: 0100007F:2406 00000000:0000 0A 00000000:00000000
   1: 0100007F:1F40 00000000:0000 0A 00000000:00000000
   2: 0100007F:1F40 0100007F:9C40 01 00000000:00000000
   3: 0201A8C0:0050 00000000:0000 0A 00000000:00000000
  sl  local_address                         remote_address                        st
   0: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A
   1: 00000000000000000000000000000000:1F40 00000000000000000000000000000000:0000 0A
";
        let open = |screen| Open { ports: BTreeSet::from([3000, 8000]), screen };
        assert_eq!(listening(tables), open(false));
        let more = "   7: 0100007F:2407 00000000:0000 0A 0\n0000: 00000002 00000000 00010000 0001 01 7 @/tmp/.X11-unix/X9";
        assert_eq!(listening(&format!("{tables}\n{more}")), open(true));
    }

    #[test]
    fn a_preview_stays_on_its_own_server() {
        for (page, address) in
            [("", "/"), ("/", "/"), ("/a/b?c=//d", "/a/b?c=//d"), ("?c", "/?c"), ("//x.y", "/x.y"), ("/\\x.y", "/x.y")]
        {
            assert_eq!(inside(page), address);
        }
    }

    #[test]
    fn only_maisbot_may_show_the_pages() {
        let mut headers = HeaderMap::new();
        headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        headers.insert("clear-site-data", HeaderValue::from_static("*"));
        for policy in ["default-src 'self'; Frame-Ancestors 'none'; img-src *", "frame-ancestors 'self'"] {
            headers.append(CONTENT_SECURITY_POLICY, HeaderValue::from_static(policy));
        }
        allow_frame(&mut headers, "https://maisbot.example.com");
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[CONTENT_SECURITY_POLICY], "frame-ancestors 'self' https://maisbot.example.com");
    }

    #[test]
    fn names_the_right_ports() {
        assert!(no_answer(8081, &[3000, 8000], true).contains("Server gibt es auf: 3000, 8000."));
        assert!(no_answer(8081, &[], false).starts_with("Nothing runs on port 8081"));
        assert!(no_answer(8081, &[8081], false).contains("closed the connection"));
    }

    const ONE: &str = "65a5cb30a905509bd383876ab2f458a4";
    const TWO: &str = "7c5f0c8d0eaac9338eb7553354815771";

    #[test]
    fn every_vm_has_its_own_cookies() {
        let web = "https://web.example.com";
        let mut headers = HeaderMap::new();
        let all = "65a5cb30a905.a=1; maisbot_preview=secret; maisbot_login=key; 7c5f0c8d0eaa.c=3; 65a5cb30a905.a=1; b=2";
        headers.insert(COOKIE, HeaderValue::from_static(all));
        headers.insert(ORIGIN, HeaderValue::from_static(web));
        headers.insert(REFERER, HeaderValue::from_str(&format!("{web}/{ONE}/3000/a?b")).unwrap());
        assert_eq!(codes(&headers).collect::<Vec<_>>(), ["secret"]);
        let asked = |from: &str| {
            let mut headers = headers.clone();
            headers.insert(FROM, HeaderValue::from_str(from).unwrap());
            clean(&mut headers, None, web, ONE, 8000).unwrap();
            assert!(!headers.contains_key(FROM));
            headers
        };
        let same = asked(&folder(ONE, 3000));
        assert_eq!((&same[COOKIE], &same[HOST]), (&"a=1".parse().unwrap(), &"localhost:8000".parse().unwrap()));
        assert_eq!(
            (&same[ORIGIN], &same[REFERER]),
            (&"http://localhost:3000".parse().unwrap(), &"http://localhost:3000/a?b".parse().unwrap())
        );
        assert_eq!(asked(&folder(TWO, 3000))[ORIGIN], web);
        let mut answer = HeaderMap::new();
        answer.append(SET_COOKIE, HeaderValue::from_static("own=1; Domain=hub; Path=/api; HttpOnly"));
        keep_own_cookies(&mut answer, ONE);
        let marked = "65a5cb30a905.own=1; HttpOnly; Path=/";
        let framed = format!("{marked}; SameSite=None; Secure; Partitioned");
        assert_eq!(answer.get_all(SET_COOKIE).iter().collect::<Vec<_>>(), [marked, &framed]);
    }

    #[test]
    fn every_server_has_its_own_folder() {
        assert_eq!(place(&format!("/{ONE}/3000/a?b")), Some((ONE, 3000, "/a?b")));
        assert_eq!(place(&format!("/{ONE}/3000?b")), Some((ONE, 3000, "?b")));
        for path in ["/", "/a/3000/", "/3000/", &format!("/{ONE}/99999/"), &format!("/{ONE}/x/"), &format!("/{ONE}")] {
            assert_eq!(place(path), None, "{path}");
        }
        assert_eq!(named(&name(ONE, 3000)), Some((ONE, 3000)));
    }

    #[test]
    fn redirects_stay_in_the_vm() {
        let to = |to| redirect(to, ONE, 8000).map(|to| to.replace(ONE, "x"));
        assert_eq!(to("http://localhost:3000/a?b").as_deref(), Some("/x/3000/a?b"));
        assert_eq!(to("https://127.0.0.1").as_deref(), Some("/x/443/"));
        assert_eq!(to("/a?b").as_deref(), Some("/x/8000/a?b"));
        for elsewhere in ["a", "//example.com/", "https://example.com/", "http://localhost.example.com/", "http://a@example.com/"]
        {
            assert_eq!(to(elsewhere), None, "{elsewhere}");
        }
    }
}
