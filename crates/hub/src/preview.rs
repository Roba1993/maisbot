//! Shows servers of a VM in the user's own browser. Their pages are untrusted, so they have an own port
//! and with it an own origin: they can neither read the login of the interface nor act in its name.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{ACCEPT_LANGUAGE, CONNECTION, COOKIE, HOST, LOCATION, SET_COOKIE, UPGRADE},
        uri::PathAndQuery,
    },
    response::{IntoResponse, Response},
};
use hyper_util::rt::TokioIo;
use maisbot_protocol::{BROWSERS, ExecInput, ExecOutput, ExecSpec, InVm, Role};
use serde_bytes::ByteBuf;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    time::Instant,
};

use crate::{
    ApiError, Hub,
    auth::{self, Caller, cookies},
    random_code,
    runner_link::Link,
};

const COOKIE_NAME: &str = "maisbot_preview";
/// How long a preview stays open after its last request.
const LIFE: Duration = Duration::from_secs(12 * 3600);
/// Where the first browser of the VM is controlled, and the others after it; nothing to look at.
const BROWSER: u16 = 9222;
const START: &str = "/.maisbot/open/";

#[derive(Clone)]
pub struct Target {
    /// Whose login opened it; without that login it ends.
    key: String,
    session: String,
    port: u16,
    used: Instant,
}

pub type Targets = HashMap<String, Target>;
/// By session: the ports with a server, and whether it speaks HTTP.
pub type Servers = HashMap<String, BTreeMap<u16, bool>>;

/// Allows the user's browser to open the port. Returns the path to start with.
pub fn open(hub: &Hub, who: &Caller, session: &str, port: u16) -> Result<String, ApiError> {
    hub.may_session(who, session, Role::Editor)?;
    let mut state = hub.state.lock().unwrap();
    state.previews.retain(|_, target| target.used.elapsed() < LIFE);
    let code = random_code();
    state.previews.insert(code.clone(), Target { key: who.key.clone(), session: session.into(), port, used: Instant::now() });
    Ok(format!("{START}{code}"))
}

fn is_ours(cookie: &str) -> bool {
    cookie == COOKIE_NAME || cookie == auth::COOKIE_NAME
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    cookies(headers).find(|(name, _)| *name == COOKIE_NAME).map(|(_, code)| code)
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

pub fn app(hub: Arc<Hub>) -> Router {
    Router::new().fallback(serve).with_state(hub)
}

async fn serve(State(hub): State<Arc<Hub>>, request: Request) -> Response {
    if let Some(code) = request.uri().path().strip_prefix(START) {
        if find(&hub, code).is_none() {
            return (StatusCode::NOT_FOUND, "This preview has ended. Open it again in Maisbot.").into_response();
        }
        // The code does not stay in the address, where pages of the preview could see it.
        let cookie = format!("{COOKIE_NAME}={code}; Path=/; HttpOnly; SameSite=Lax{}", hub.auth.secure());
        let headers = [(SET_COOKIE, cookie), (LOCATION, "/".into())];
        return (StatusCode::SEE_OTHER, headers, [("referrer-policy", "no-referrer")]).into_response();
    }
    let Some(target) = cookie(request.headers()).and_then(|code| find(&hub, code)) else {
        return (StatusCode::NOT_FOUND, "Open a preview in Maisbot first.").into_response();
    };
    let german = request.headers().get(ACCEPT_LANGUAGE).is_some_and(|languages| languages.as_bytes().starts_with(b"de"));
    match forward(&hub, &target, request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::info!(port = target.port, "preview: {error:#}");
            let ports = in_vm(&hub, &target.session).await.unwrap_or_default().ports;
            (StatusCode::BAD_GATEWAY, no_answer(target.port, &ports, german)).into_response()
        }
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
    let Some((link, Open { ports, browsers, screen })) = found.as_ref().ok().and_then(Option::as_ref) else {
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
    Ok(InVm { services: services || !ports.is_empty(), ports, browsers: browsers.clone(), screen: *screen })
}

/// What waits for connections in a VM.
#[derive(Debug, PartialEq)]
struct Open {
    /// The ports that `connect` reaches.
    ports: BTreeSet<u16>,
    browsers: Vec<u8>,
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
        u16::from_str_radix(port, 16).ok().filter(|_| listens)
    });
    let mut ports: BTreeSet<u16> = ports.collect();
    let browsers = (1..=BROWSERS).filter(|number| ports.remove(&(BROWSER + u16::from(*number) - 1))).collect();
    Open { ports, browsers, screen: tables.contains("/tmp/.X11-unix/X9") }
}

/// A connection to a port of the VM.
async fn connect(hub: &Hub, target: &Target) -> Result<DuplexStream> {
    let link = hub.machine_now(&target.session).await?;
    // It ends soon after the server closes the connection, because that is how some answers end.
    let spec = ExecSpec::new(["socat", "-", &format!("TCP:localhost:{}", target.port)]);
    let mut exec = link.open(&target.session, spec).await?;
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

async fn forward(hub: &Hub, target: &Target, mut request: Request) -> Result<Response> {
    let stream = connect(hub, target).await?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(async move { connection.with_upgrades().await.ok() });

    let upgrade = request.headers().get(UPGRADE).cloned();
    let incoming = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));
    let path = request.uri().path_and_query().cloned().unwrap_or_else(|| PathAndQuery::from_static("/"));
    *request.uri_mut() = path.into();
    *request.version_mut() = axum::http::Version::HTTP_11;
    clean(request.headers_mut(), upgrade.as_ref(), target.port)?;
    let mut response = sender.send_request(request).await?;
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
    keep_own_cookies(response.headers_mut());
    Ok(response.map(Body::new))
}

/// Cookies ignore ports, so a page of the VM could otherwise replace the login of the interface.
fn keep_own_cookies(headers: &mut HeaderMap) {
    let theirs: Vec<HeaderValue> = headers.get_all(SET_COOKIE).iter().cloned().collect();
    headers.remove(SET_COOKIE);
    for value in theirs {
        let name = value.as_bytes().split(|b| *b == b'=').next().unwrap_or_default().trim_ascii();
        if std::str::from_utf8(name).is_ok_and(|name| !is_ours(name)) {
            headers.append(SET_COOKIE, value);
        }
    }
}

/// Development servers often accept only their own name, and the VM must learn neither the preview's code nor the login.
fn clean(headers: &mut HeaderMap, upgrade: Option<&HeaderValue>, port: u16) -> Result<()> {
    let cookies: Vec<String> = headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(|pair| pair.trim().to_owned())
        .filter(|pair| !pair.is_empty() && !is_ours(pair.split('=').next().unwrap_or_default().trim()))
        .collect();
    headers.remove(COOKIE);
    if !cookies.is_empty() {
        headers.insert(COOKIE, HeaderValue::from_str(&cookies.join("; "))?);
    }
    let host = format!("localhost:{port}");
    headers.insert(HOST, HeaderValue::from_str(&host)?);
    if headers.contains_key("origin") {
        headers.insert("origin", HeaderValue::from_str(&format!("http://{host}"))?);
    }
    headers.remove(CONNECTION);
    if let Some(upgrade) = upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, upgrade.clone());
    }
    // Compressed answers are fine, but one connection is used for one request only.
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
        let open = |browsers: &[u8], screen| Open { ports: BTreeSet::from([3000, 8000]), browsers: browsers.into(), screen };
        assert_eq!(listening(tables), open(&[1], false));
        let more = "   7: 0100007F:2407 00000000:0000 0A 0\n0000: 00000002 00000000 00010000 0001 01 7 @/tmp/.X11-unix/X9";
        assert_eq!(listening(&format!("{tables}\n{more}")), open(&[1, 2], true));
    }

    #[test]
    fn names_the_right_ports() {
        assert!(no_answer(8081, &[3000, 8000], true).contains("Server gibt es auf: 3000, 8000."));
        assert!(no_answer(8081, &[], false).starts_with("Nothing runs on port 8081"));
        assert!(no_answer(8081, &[8081], false).contains("closed the connection"));
    }

    #[test]
    fn the_vm_never_sees_the_code() {
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_static("a=1; maisbot_preview=secret; maisbot_login=key; b=2"));
        headers.insert("origin", HeaderValue::from_static("https://hub"));
        assert_eq!(cookie(&headers), Some("secret"));
        clean(&mut headers, None, 3000).unwrap();
        assert_eq!(headers[COOKIE], "a=1; b=2");
        assert_eq!(headers[HOST], "localhost:3000");
        assert_eq!(headers["origin"], "http://localhost:3000");
        let mut answer = HeaderMap::new();
        for value in ["maisbot_login=x; Path=/", " maisbot_preview=y", "own=1"] {
            answer.append(SET_COOKIE, HeaderValue::from_static(value));
        }
        keep_own_cookies(&mut answer);
        assert_eq!(answer.get_all(SET_COOKIE).iter().collect::<Vec<_>>(), ["own=1"]);
    }
}
