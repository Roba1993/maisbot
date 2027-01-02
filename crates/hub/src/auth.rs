//! Who may use the hub. People log in with a passkey in a browser. Programs get their own key after a person
//! has typed the code that they show into a logged-in browser. The hub only stores hashes of keys.
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    net::{IpAddr, SocketAddr},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{
        ConnectInfo, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{
        HeaderMap, StatusCode,
        header::{AUTHORIZATION, COOKIE, ORIGIN, SET_COOKIE},
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use maisbot_protocol::{Access, AccessKind, PROOF_NEEDED, PairAnswer, PairInfo, PairRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{oneshot, watch},
    time::timeout,
};
use webauthn_rs::prelude::{
    DiscoverableAuthentication, DiscoverableKey, Passkey, PasskeyRegistration, PublicKeyCredential, RegisterPublicKeyCredential,
    Url, Uuid, Webauthn, WebauthnBuilder,
};

use crate::{ApiError, Hub, addresses::Addresses, bad_request, check_name, db::NewKey, random_code};

const COOKIE_NAME: &str = "maisbot_login";
/// With HTTPS. Browsers then refuse one that a page below the address of the hub wants to set.
const SAFE_COOKIE_NAME: &str = "__Host-maisbot_login";
/// A browser that is not used for this long has to log in again.
pub const BROWSER_LIFE: Duration = Duration::from_secs(30 * 24 * 3600);
/// How long a login with a passkey counts as fresh.
const PROOF_LIFE: Duration = Duration::from_secs(5 * 60);
const CEREMONY_LIFE: Duration = Duration::from_secs(5 * 60);
const SETUP_LIFE: Duration = Duration::from_secs(24 * 3600);
const PAIR_LIFE: Duration = Duration::from_secs(10 * 60);
/// How long one call waits for a confirmation. Proxies often end requests after a minute.
const PROOF_WAIT: Duration = Duration::from_secs(20);
/// Attempts per address and minute.
const ATTEMPTS: u32 = 20;
const MAX_OPEN: usize = 100;
const RECOVERY_CODES: usize = 8;

/// The owner of a valid key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// Id of the key, not the key itself.
    pub key: String,
    pub user: String,
    pub kind: AccessKind,
    /// The device that a runner's key belongs to.
    pub device: Option<String>,
}

pub struct Auth {
    webauthn: Webauthn,
    origin: String,
    web: Option<String>,
    /// Behind a reverse proxy the real address is in a header.
    behind_proxy: bool,
    setup: PathBuf,
    state: Mutex<AuthState>,
    /// Changes when keys were taken away, so their connections end.
    pub changed: watch::Sender<u64>,
}

#[derive(Default)]
struct AuthState {
    ceremonies: HashMap<String, (Instant, Ceremony)>,
    pairs: HashMap<String, Pair>,
    proofs: HashMap<String, Proof>,
    attempts: HashMap<IpAddr, (Instant, u32)>,
}

enum Ceremony {
    Register { state: PasskeyRegistration, user: String, name: String, code: Option<String> },
    Login(DiscoverableAuthentication),
}

struct Pair {
    made: Instant,
    request: PairRequest,
    address: String,
    answer: oneshot::Sender<String>,
}

/// A program with a key that waits until its user confirms sensitive changes in a browser.
struct Proof {
    made: Instant,
    who: Caller,
}

pub fn hash(key: &str) -> String {
    Sha256::digest(key.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// A code for people, without characters that look alike: `ABCD-EFGH`.
fn code(groups: usize) -> String {
    const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let group = || rand::random::<[u8; 4]>().iter().map(|b| char::from(LETTERS[usize::from(b % 32)])).collect::<String>();
    (0..groups).map(|_| group()).collect::<Vec<_>>().join("-")
}

/// The code without what people add or change when they type it.
fn plain(code: &str) -> String {
    code.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect()
}

pub fn denied(text: &str) -> ApiError {
    ApiError(StatusCode::FORBIDDEN, text.into())
}

/// Creates the code that lets the first passkey in, or the next one after all are lost.
pub fn new_setup_code(data: &Path) -> Result<String> {
    let code = code(6);
    fs::create_dir_all(data)?;
    let path = data.join("setup-code");
    match fs::remove_file(&path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    std::io::Write::write_all(&mut file, code.as_bytes())?;
    Ok(code)
}

impl Auth {
    pub fn new(addresses: &Addresses, data: &Path) -> Result<Self> {
        let url = Url::parse(&addresses.url).context("no address")?;
        let host = url.domain().context("an address needs a name")?;
        Ok(Self {
            webauthn: WebauthnBuilder::new(host, &url)?.rp_name("Maisbot").build()?,
            origin: addresses.url.clone(),
            web: addresses.web.clone(),
            behind_proxy: addresses.proxy,
            setup: data.join("setup-code"),
            state: Default::default(),
            changed: watch::Sender::new(0),
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Where the pages of the VMs are.
    pub fn web(&self) -> Option<&str> {
        self.web.as_deref()
    }

    pub fn behind_proxy(&self) -> bool {
        self.behind_proxy
    }

    /// The page where a logged-in user confirms this code.
    pub fn confirm_link(&self, code: &str) -> String {
        format!("{}/#confirm={code}", self.origin)
    }

    pub fn address(&self, headers: &HeaderMap, peer: SocketAddr) -> IpAddr {
        // The last entry is from the proxy itself; everything before it can be made up.
        let given = headers.get_all("x-forwarded-for").iter().next_back().and_then(|value| value.to_str().ok());
        let given = given.and_then(|all| all.rsplit(',').next()).and_then(|address| address.trim().parse().ok());
        given.filter(|_| self.behind_proxy).unwrap_or(peer.ip())
    }

    /// Slows down everybody who tries a lot.
    pub fn attempt(&self, address: IpAddr) -> Result<(), ApiError> {
        let mut state = self.state.lock().unwrap();
        state.attempts.retain(|_, (since, _)| since.elapsed() < Duration::from_secs(60));
        let (_, count) = state.attempts.entry(address).or_insert((Instant::now(), 0));
        *count += 1;
        if *count > ATTEMPTS {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many attempts; wait a minute".into()));
        }
        Ok(())
    }

    /// Only the hub's own page may act for a browser that is logged in.
    fn own_page(&self, headers: &HeaderMap) -> bool {
        headers.get(ORIGIN).is_some_and(|origin| origin.as_bytes() == self.origin.as_bytes())
    }

    fn remember(&self, ceremony: Ceremony) -> Result<String, ApiError> {
        let mut state = self.state.lock().unwrap();
        state.ceremonies.retain(|_, (since, _)| since.elapsed() < CEREMONY_LIFE);
        if state.ceremonies.len() >= MAX_OPEN {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many logins at the same time".into()));
        }
        let id = random_code();
        state.ceremonies.insert(id.clone(), (Instant::now(), ceremony));
        Ok(id)
    }

    /// Every ceremony can be finished once only.
    fn recall(&self, id: &str) -> Result<Ceremony, ApiError> {
        let found = self.state.lock().unwrap().ceremonies.remove(id);
        let found = found.filter(|(since, _)| since.elapsed() < CEREMONY_LIFE);
        found.map(|(_, ceremony)| ceremony).ok_or_else(|| bad_request("this took too long; try again"))
    }

    pub fn secure(&self) -> &'static str {
        if self.origin.starts_with("https") { "; Secure" } else { "" }
    }

    fn cookie_name(&self) -> &'static str {
        if self.secure().is_empty() { COOKIE_NAME } else { SAFE_COOKIE_NAME }
    }

    fn login_key<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        cookies(headers).find(|(name, _)| *name == self.cookie_name()).map(|(_, key)| key)
    }

    fn cookie(&self, key: &str, life: u64) -> String {
        let secure = self.secure();
        let name = self.cookie_name();
        format!("{name}={key}; Path=/; HttpOnly; SameSite=Strict; Max-Age={life}{secure}")
    }

    fn is_setup_code(&self, code: &str) -> bool {
        let age = fs::metadata(&self.setup).and_then(|file| file.modified()).ok().and_then(|time| time.elapsed().ok());
        if age.is_none_or(|age| age > SETUP_LIFE) {
            return false;
        }
        let stored = fs::read_to_string(&self.setup).map(|code| plain(&code)).unwrap_or_default();
        !stored.is_empty() && bool::from(stored.as_bytes().ct_eq(plain(code).as_bytes()))
    }
}

pub fn cookies(headers: &HeaderMap) -> impl Iterator<Item = (&str, &str)> {
    let all = headers.get_all(COOKIE).iter().filter_map(|value| value.to_str().ok()).flat_map(|value| value.split(';'));
    all.filter_map(|pair| pair.trim().split_once('='))
}

/// What a browser calls itself, short enough for a list.
fn browser_name(headers: &HeaderMap) -> String {
    let agent = headers.get("user-agent").and_then(|value| value.to_str().ok()).unwrap_or_default();
    let find = |all: &[(&str, &'static str)]| all.iter().find(|(sign, _)| agent.contains(sign)).map(|(_, name)| *name);
    let browser = find(&[("Edg/", "Edge"), ("Firefox/", "Firefox"), ("Chrome/", "Chrome"), ("Safari/", "Safari")]);
    let system = find(&[
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Mac OS X", "macOS"),
        ("Windows", "Windows"),
        ("Linux", "Linux"),
    ]);
    [browser, system].into_iter().flatten().collect::<Vec<_>>().join(", ")
}

#[derive(Deserialize)]
struct Register {
    /// The setup code or a recovery code. A browser that is logged in needs none.
    #[serde(default)]
    code: Option<String>,
    name: String,
}

#[derive(Deserialize)]
struct Finish<T> {
    id: String,
    credential: T,
}

#[derive(Serialize)]
struct Start {
    id: String,
    options: Value,
}

type Peer = ConnectInfo<SocketAddr>;

impl Hub {
    /// The owner of a key, or nothing if it is unknown, taken away or too old.
    pub fn caller(&self, key: &str) -> Option<Caller> {
        if key.is_empty() {
            return None;
        }
        self.db.key(&hash(key)).inspect_err(|error| tracing::error!("keys: {error:#}")).ok().flatten()
    }

    /// The key that a program sends in its header.
    pub fn bearer(&self, headers: &HeaderMap) -> Option<Caller> {
        let given = headers.get(AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?;
        self.caller(given)
    }

    /// The login of a browser. Only counts for requests of the hub's own page.
    pub fn browser(&self, headers: &HeaderMap) -> Option<Caller> {
        let key = self.auth.login_key(headers).filter(|_| self.auth.own_page(headers))?;
        self.caller(key).filter(|caller| caller.kind == AccessKind::Browser)
    }

    /// Enough for files that hold no secret. Browsers tell no origin when they load one.
    pub fn logged_in(&self, headers: &HeaderMap) -> bool {
        let browser = || self.auth.login_key(headers).and_then(|key| self.caller(key));
        self.bearer(headers).or_else(browser).is_some_and(|who| matches!(who.kind, AccessKind::App | AccessKind::Browser))
    }

    /// Waits until the key no longer counts.
    pub async fn revoked(&self, key: &str) {
        let mut changed = self.auth.changed.subscribe();
        while self.db.has_key(key).unwrap_or(false) && changed.changed().await.is_ok() {}
    }

    pub fn proven(&self, who: &Caller) -> Result<(), ApiError> {
        if self.is_proven(who)? { Ok(()) } else { Err(denied(PROOF_NEEDED)) }
    }

    fn is_proven(&self, who: &Caller) -> Result<bool> {
        Ok(matches!(who.kind, AccessKind::Browser | AccessKind::App) && self.db.proven(&who.key, PROOF_LIFE)?)
    }

    /// The code for a confirmation, or nothing if there is a fresh one.
    pub fn ask_proof(&self, who: &Caller) -> Result<Option<String>, ApiError> {
        if who.kind != AccessKind::App {
            return Err(denied("only programs ask this way"));
        }
        if self.is_proven(who)? {
            return Ok(None);
        }
        let shown = code(2);
        let mut state = self.auth.state.lock().unwrap();
        state.proofs.retain(|_, proof| proof.made.elapsed() < PAIR_LIFE && proof.who.key != who.key);
        if state.proofs.len() >= MAX_OPEN {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many programs are waiting".into()));
        }
        state.proofs.insert(plain(&shown), Proof { made: Instant::now(), who: who.clone() });
        Ok(Some(shown))
    }

    /// Whether the confirmation has come, after waiting a while for it.
    pub async fn await_proof(&self, who: &Caller) -> Result<bool, ApiError> {
        let mut changed = self.auth.changed.subscribe();
        let wait = async {
            while !self.is_proven(who)? {
                changed.changed().await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        match timeout(PROOF_WAIT, wait).await {
            Ok(result) => Ok(result.map(|()| true)?),
            Err(_) => Ok(false),
        }
    }

    /// The program that waits for a confirmation by this user. Only browsers may give one; otherwise a program could
    /// confirm its own changes for ever.
    fn proof_at(&self, who: &Caller, code: &str) -> Option<Caller> {
        let mut state = self.auth.state.lock().unwrap();
        state.proofs.retain(|_, proof| proof.made.elapsed() < PAIR_LIFE);
        let proof = state.proofs.get(&plain(code)).filter(|_| who.kind == AccessKind::Browser)?;
        (proof.who.user == who.user).then(|| proof.who.clone())
    }

    pub fn access(&self, who: &Caller) -> Result<Access, ApiError> {
        Ok(self.db.access(&who.user, &who.key)?)
    }

    fn pair_at(&self, code: &str) -> Result<PairInfo, ApiError> {
        let mut state = self.auth.state.lock().unwrap();
        state.pairs.retain(|_, pair| pair.made.elapsed() < PAIR_LIFE && !pair.answer.is_closed());
        let pair = state.pairs.get(&plain(code)).ok_or_else(|| bad_request("nothing waits with this code"))?;
        let (name, address) = (pair.request.name.clone(), pair.address.clone());
        Ok(PairInfo { kind: pair.request.kind, name, address, proof: false })
    }

    pub fn find_pair(&self, who: &Caller, code: &str) -> Result<PairInfo, ApiError> {
        if let Some(asks) = self.proof_at(who, code) {
            let key = self.access(&asks)?.keys.into_iter().find(|key| key.current);
            let key = key.ok_or_else(|| bad_request("nothing waits with this code"))?;
            return Ok(PairInfo { kind: key.kind, name: key.name, address: key.address, proof: true });
        }
        self.pair_at(code)
    }

    pub fn allow_pair(&self, who: &Caller, code: &str) -> Result<(), ApiError> {
        self.proven(who)?;
        if let Some(asks) = self.proof_at(who, code) {
            let info = self.find_pair(who, code)?;
            self.auth.state.lock().unwrap().proofs.remove(&plain(code));
            self.db.prove(&asks.key)?;
            self.db.log_access(Some(&who.user), "confirmed", &info.name, &info.address)?;
            self.auth.changed.send_modify(|count| *count += 1);
            return Ok(());
        }
        self.pair_at(code)?;
        let pair = self.auth.state.lock().unwrap().pairs.remove(&plain(code)).ok_or_else(|| bad_request("too late"))?;
        let PairRequest { kind, name, device } = &pair.request;
        if let Some(device) = device {
            self.db.see_device(device, &who.user, name).map_err(|_| denied("this device belongs to another user"))?;
        }
        let key = random_code();
        let device = device.as_deref();
        self.db.add_key(&NewKey { hash: &hash(&key), user: &who.user, kind: *kind, name, address: &pair.address, device })?;
        self.db.log_access(Some(&who.user), "paired", name, &pair.address)?;
        self.auth.changed.send_modify(|count| *count += 1);
        pair.answer.send(key).map_err(|_| bad_request("the program no longer waits"))
    }

    /// Browsers can take away every key of the user, other programs only their own without a confirmation.
    pub fn revoke(&self, who: &Caller, id: &str) -> Result<(), ApiError> {
        if who.kind != AccessKind::Browser && who.key != id {
            self.proven(who)?;
        }
        if let Some(name) = self.db.remove_key(&who.user, id)? {
            self.db.log_access(Some(&who.user), "revoked", &name, "")?;
            self.auth.changed.send_modify(|count| *count += 1);
        }
        Ok(())
    }

    /// Forgets a device after its key was taken away.
    pub fn remove_device(&self, who: &Caller, device: &str) -> Result<(), ApiError> {
        if !self.db.owns_device(&who.user, device)? {
            return Err(bad_request("this is not your device"));
        }
        if self.runners.borrow().contains_key(device) || self.db.has_device_key(device)? {
            return Err(bad_request("disconnect the device first"));
        }
        let folders = self.db.folder_projects(device)?;
        if !folders.is_empty() {
            return Err(bad_request(&format!("these projects come from folders of the device: {}", folders.join(", "))));
        }
        let name = self.db.forget_device(device)?;
        self.db.log_access(Some(&who.user), "device_removed", &name, "")?;
        // Tells the interfaces.
        self.runners.send_modify(|_| {});
        Ok(())
    }

    pub fn remove_passkey(&self, who: &Caller, id: &str) -> Result<(), ApiError> {
        self.proven(who)?;
        let name = self.db.remove_passkey(&who.user, id)?.ok_or_else(|| bad_request("the last passkey cannot be removed"))?;
        Ok(self.db.log_access(Some(&who.user), "passkey_removed", &name, "")?)
    }

    pub fn new_key(&self, who: &Caller, name: &str) -> Result<String, ApiError> {
        self.proven(who)?;
        crate::check_name(name)?;
        let (key, name) = (random_code(), name.trim());
        self.db.add_key(&NewKey {
            hash: &hash(&key),
            user: &who.user,
            kind: AccessKind::Mcp,
            name,
            address: "",
            device: None,
        })?;
        self.db.log_access(Some(&who.user), "key_new", name, "")?;
        Ok(key)
    }

    pub fn new_recovery(&self, who: &Caller) -> Result<Vec<String>, ApiError> {
        self.proven(who)?;
        self.recovery_codes(&who.user)
    }

    fn recovery_codes(&self, user: &str) -> Result<Vec<String>, ApiError> {
        let codes: Vec<String> = (0..RECOVERY_CODES).map(|_| code(5)).collect();
        self.db.set_recovery(user, &codes.iter().map(|code| hash(&plain(code))).collect::<Vec<_>>())?;
        self.db.log_access(Some(user), "recovery_new", "", "")?;
        Ok(codes)
    }

    /// The user that a setup or recovery code belongs to.
    fn code_owner(&self, code: &str) -> Result<Option<String>> {
        if self.auth.is_setup_code(code) {
            return Ok(Some(self.db.first_user()?));
        }
        self.db.recovery_owner(&hash(&plain(code)))
    }

    fn use_code(&self, code: &str) -> Result<bool> {
        if self.auth.is_setup_code(code) {
            fs::remove_file(&self.auth.setup)?;
            return Ok(true);
        }
        self.db.use_recovery(&hash(&plain(code)))
    }

    /// Logs a browser in and returns its cookie.
    fn log_in(&self, user: &str, headers: &HeaderMap, address: IpAddr) -> Result<String, ApiError> {
        // The old login of the same browser would only stay in the list.
        if let Some(old) = self.browser(headers) {
            self.db.remove_key(&old.user, &old.key)?;
            self.auth.changed.send_modify(|count| *count += 1);
        }
        let (key, name, address) = (random_code(), browser_name(headers), address.to_string());
        let new = NewKey { hash: &hash(&key), user, kind: AccessKind::Browser, name: &name, address: &address, device: None };
        self.db.add_key(&new)?;
        self.db.log_access(Some(user), "login", &name, &address)?;
        Ok(self.auth.cookie(&key, BROWSER_LIFE.as_secs()))
    }
}

async fn state(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Response, ApiError> {
    // A page may read this about itself without an `Origin`, so the cookie is looked up directly.
    let key = hub.auth.login_key(&headers).filter(|key| hub.caller(key).is_some());
    let answer = Json(json!({"setup": !hub.db.has_passkeys()?, "user": key.is_some(), "url": hub.auth.origin}));
    // A browser that is used stays logged in.
    let renewed = key.map(|key| [(SET_COOKIE, hub.auth.cookie(key, BROWSER_LIFE.as_secs()))]);
    Ok((renewed, answer).into_response())
}

fn check_page(hub: &Hub, headers: &HeaderMap) -> Result<(), ApiError> {
    if hub.auth.own_page(headers) {
        return Ok(());
    }
    Err(denied(&format!("open Maisbot at {}; passkeys only work there", hub.auth.origin)))
}

async fn register(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): Peer,
    headers: HeaderMap,
    Json(new): Json<Register>,
) -> Result<Json<Start>, ApiError> {
    check_page(&hub, &headers)?;
    check_name(&new.name)?;
    let address = hub.auth.address(&headers, peer);
    hub.auth.attempt(address)?;
    let code = new.code.filter(|code| !code.trim().is_empty());
    let user = match &code {
        Some(code) => match hub.code_owner(code)? {
            Some(user) => user,
            None => {
                hub.db.log_access(None, "code_failed", &browser_name(&headers), &address.to_string())?;
                return Err(denied("this code is not valid"));
            }
        },
        None => {
            let who = hub.browser(&headers).ok_or_else(|| denied("a code is needed"))?;
            hub.proven(&who)?;
            who.user
        }
    };
    let known = hub.db.passkeys(&user)?;
    let known = known.iter().filter_map(|key| serde_json::from_str::<Passkey>(key).ok()).map(|key| key.cred_id().clone());
    let id = Uuid::parse_str(&user).context("user id")?;
    let (options, state) =
        hub.auth.webauthn.start_passkey_registration(id, "Maisbot", "Maisbot", Some(known.collect())).context("passkey")?;
    let mut options = serde_json::to_value(options).context("passkey")?;
    // The passkey itself says who logs in, so nobody can ask the hub for users.
    let selection = &mut options["publicKey"]["authenticatorSelection"];
    selection["residentKey"] = "required".into();
    selection["requireResidentKey"] = true.into();
    let id = hub.auth.remember(Ceremony::Register { state, user, name: new.name.trim().into(), code })?;
    Ok(Json(Start { id, options }))
}

async fn registered(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): Peer,
    headers: HeaderMap,
    Json(done): Json<Finish<RegisterPublicKeyCredential>>,
) -> Result<Response, ApiError> {
    check_page(&hub, &headers)?;
    let address = hub.auth.address(&headers, peer);
    let Ceremony::Register { state, user, name, code } = hub.auth.recall(&done.id)? else {
        return Err(bad_request("this is another login"));
    };
    let passkey = hub.auth.webauthn.finish_passkey_registration(&done.credential, &state);
    let passkey = passkey.map_err(|error| denied(&format!("the passkey was not accepted: {error}")))?;
    // The same code cannot let two passkeys in.
    if let Some(code) = &code
        && !hub.use_code(code)?
    {
        return Err(denied("this code was used already"));
    }
    let first = hub.db.passkeys(&user)?.is_empty();
    let id = hash(&format!("{:?}", passkey.cred_id()));
    hub.db.add_passkey(&id, &user, &name, &serde_json::to_string(&passkey).context("passkey")?)?;
    hub.db.log_access(Some(&user), "passkey_added", &name, &address.to_string())?;
    let recovery = if first { Some(hub.recovery_codes(&user)?) } else { None };
    let answer = Json(json!({"recovery": recovery}));
    if code.is_none() {
        return Ok(answer.into_response());
    }
    let cookie = hub.log_in(&user, &headers, address)?;
    Ok(([(SET_COOKIE, cookie)], answer).into_response())
}

async fn login(State(hub): State<Arc<Hub>>, ConnectInfo(peer): Peer, headers: HeaderMap) -> Result<Json<Start>, ApiError> {
    check_page(&hub, &headers)?;
    hub.auth.attempt(hub.auth.address(&headers, peer))?;
    let (options, state) = hub.auth.webauthn.start_discoverable_authentication().context("passkey")?;
    let options = json!({"publicKey": options.public_key});
    Ok(Json(Start { id: hub.auth.remember(Ceremony::Login(state))?, options }))
}

/// Ends a login with a passkey. For a browser that is logged in already, it is the proof for sensitive calls.
async fn proof(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): Peer,
    headers: HeaderMap,
    Json(done): Json<Finish<PublicKeyCredential>>,
) -> Result<Response, ApiError> {
    check_page(&hub, &headers)?;
    let address = hub.auth.address(&headers, peer);
    let Ceremony::Login(state) = hub.auth.recall(&done.id)? else { return Err(bad_request("this is another login")) };
    let user = match check_passkey(&hub, &done.credential, state) {
        Ok(user) => user,
        Err(error) => {
            tracing::info!(%address, "login refused: {error:#}");
            hub.db.log_access(None, "login_failed", &browser_name(&headers), &address.to_string())?;
            return Err(denied("this passkey is not known here"));
        }
    };
    if let Some(who) = hub.browser(&headers).filter(|who| who.user == user) {
        hub.db.prove(&who.key)?;
        return Ok(Json(json!({})).into_response());
    }
    let cookie = hub.log_in(&user, &headers, address)?;
    Ok(([(SET_COOKIE, cookie)], Json(json!({}))).into_response())
}

fn check_passkey(hub: &Hub, credential: &PublicKeyCredential, state: DiscoverableAuthentication) -> Result<String> {
    let (user, id) = hub.auth.webauthn.identify_discoverable_authentication(credential)?;
    let user = user.simple().to_string();
    for stored in hub.db.passkeys(&user)? {
        let mut passkey: Passkey = serde_json::from_str(&stored)?;
        if passkey.cred_id()[..] != *id {
            continue;
        }
        let key = DiscoverableKey::from(&passkey);
        let result = hub.auth.webauthn.finish_discoverable_authentication_v2(credential, state, &key)?;
        passkey.update_credential(&result);
        let id = hash(&format!("{:?}", passkey.cred_id()));
        hub.db.used_passkey(&id, &serde_json::to_string(&passkey)?)?;
        return Ok(user);
    }
    anyhow::bail!("unknown passkey")
}

async fn logout(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if let Some(who) = hub.browser(&headers) {
        hub.db.remove_key(&who.user, &who.key)?;
        hub.auth.changed.send_modify(|count| *count += 1);
    }
    Ok(([(SET_COOKIE, hub.auth.cookie("", 0))], Json(json!({}))).into_response())
}

async fn pair(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): Peer,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let address = hub.auth.address(&headers, peer);
    hub.auth.attempt(address)?;
    // Programs send no origin; pages of other sites have no business here.
    if headers.contains_key(ORIGIN) && !hub.auth.own_page(&headers) {
        return Err(denied("not from this page"));
    }
    Ok(upgrade.max_message_size(4096).on_upgrade(async move |socket| {
        if let Err(error) = serve_pair(&hub, socket, address).await {
            tracing::info!("pairing: {error:#}");
        }
    }))
}

async fn serve_pair(hub: &Hub, mut socket: WebSocket, address: IpAddr) -> Result<()> {
    let text = |answer: &PairAnswer| Message::Text(serde_json::to_string(answer).expect("answers serialize").into());
    let first = timeout(Duration::from_secs(10), socket.recv()).await?.context("closed")??;
    let mut request: PairRequest = serde_json::from_slice(&first.into_data())?;
    request.name = request.name.chars().filter(|c| !c.is_control()).take(60).collect();
    let device = match request.kind {
        // Keys for other programs are created in the interface.
        AccessKind::Browser | AccessKind::Mcp => false,
        AccessKind::App => request.device.is_none(),
        AccessKind::Runner => {
            request.device.as_ref().is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        }
    };
    ensure!(device && !request.name.trim().is_empty(), "unreadable request");
    let (answer, mut key) = oneshot::channel();
    let shown = code(2);
    let full = {
        let mut state = hub.auth.state.lock().unwrap();
        state.pairs.retain(|_, pair| pair.made.elapsed() < PAIR_LIFE && !pair.answer.is_closed());
        let full = state.pairs.len() >= MAX_OPEN;
        if !full {
            state.pairs.insert(plain(&shown), Pair { made: Instant::now(), request, address: address.to_string(), answer });
        }
        full
    };
    if full {
        return Ok(socket.send(text(&PairAnswer::Refused("too many programs are waiting".into()))).await?);
    }
    let link = hub.auth.confirm_link(&shown);
    socket.send(text(&PairAnswer::Code { code: shown, link })).await?;
    let mut ping = tokio::time::interval(crate::PING);
    let end = tokio::time::sleep(PAIR_LIFE);
    tokio::pin!(end);
    loop {
        tokio::select! {
            key = &mut key => {
                let key = key.context("the code is no longer valid")?;
                return Ok(socket.send(text(&PairAnswer::Key(key))).await?);
            }
            _ = ping.tick() => socket.send(Message::Ping(Default::default())).await?,
            message = socket.recv() => drop(message.context("closed")??),
            () = &mut end => {
                return Ok(socket.send(text(&PairAnswer::Refused("nobody typed in the code; try again".into()))).await?);
            }
        }
    }
}

/// The only routes besides the interface itself that work without a login.
pub fn routes() -> Router<Arc<Hub>> {
    Router::new()
        .route("/auth/state", get(state))
        .route("/auth/register", post(register))
        .route("/auth/registered", post(registered))
        .route("/auth/login", post(login))
        .route("/auth/proof", post(proof))
        .route("/auth/logout", post(logout))
        .route("/pair", get(pair))
}

#[cfg(test)]
mod tests {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
    use futures_util::{SinkExt, StreamExt};
    use maisbot_protocol::{API_VERSION, Call, LOGIN_NEEDED, Login, ServerMessage};
    use p256::ecdsa::{Signature, SigningKey, signature::Signer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as Ws, client::IntoClientRequest},
    };

    use super::*;
    use crate::tests::start;

    const HERE: &str = "http://localhost:8470";

    /// A passkey as a browser would keep it.
    struct Authenticator {
        key: SigningKey,
        id: Vec<u8>,
        user: String,
        count: u32,
    }

    impl Authenticator {
        fn new() -> Self {
            let key = SigningKey::from_slice(&rand::random::<[u8; 32]>()).unwrap();
            Self { key, id: rand::random::<[u8; 16]>().to_vec(), user: String::new(), count: 0 }
        }

        fn client(kind: &str, options: &Value, origin: &str) -> Vec<u8> {
            let challenge = &options["publicKey"]["challenge"];
            json!({"type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false}).to_string().into_bytes()
        }

        fn data(&mut self, flags: u8) -> Vec<u8> {
            self.count += 1;
            let mut data = Sha256::digest(b"localhost").to_vec();
            data.push(flags);
            data.extend(self.count.to_be_bytes());
            data
        }

        fn create(&mut self, options: &Value) -> Value {
            self.user = options["publicKey"]["user"]["id"].as_str().unwrap().into();
            // Present, verified, with the new key.
            let mut data = self.data(0x45);
            data.extend([0; 16]);
            data.extend([0, self.id.len() as u8]);
            data.extend(&self.id);
            let point = self.key.verifying_key().to_sec1_point(false);
            data.extend([0xa5, 1, 2, 3, 0x26, 0x20, 1, 0x21, 0x58, 32]);
            data.extend(point.x().unwrap());
            data.extend([0x22, 0x58, 32]);
            data.extend(point.y().unwrap());
            let mut object = b"\xa3\x63fmt\x64none\x67attStmt\xa0\x68authData\x58".to_vec();
            object.push(data.len() as u8);
            object.extend(data);
            let client = Self::client("webauthn.create", options, HERE);
            self.credential(json!({"attestationObject": BASE64.encode(object), "clientDataJSON": BASE64.encode(client)}))
        }

        fn get(&mut self, options: &Value, origin: &str, flags: u8) -> Value {
            let (data, client) = (self.data(flags), Self::client("webauthn.get", options, origin));
            let signed = [&data[..], &Sha256::digest(&client)].concat();
            let signature: Signature = self.key.sign(&signed);
            self.credential(json!({
                "authenticatorData": BASE64.encode(data),
                "clientDataJSON": BASE64.encode(client),
                "signature": BASE64.encode(signature.to_der().as_bytes()),
                "userHandle": self.user,
            }))
        }

        fn credential(&self, response: Value) -> Value {
            let id = BASE64.encode(&self.id);
            json!({"id": id, "rawId": id, "type": "public-key", "response": response, "extensions": {}})
        }
    }

    struct Answer {
        status: u16,
        cookie: Option<String>,
        body: Value,
    }

    async fn ask(address: &str, path: &str, origin: &str, cookie: &str, body: Option<&Value>) -> Answer {
        let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
        let method = if body.is_some() { "POST" } else { "GET" };
        let body = body.map(Value::to_string).unwrap_or_default();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nhost: x\r\norigin: {origin}\r\ncookie: a=b; {COOKIE_NAME}={cookie}\r\n\
             content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).await.unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let cookie = head.lines().find_map(|line| line.strip_prefix(&format!("set-cookie: {COOKIE_NAME}=")));
        Answer {
            status: head.split(' ').nth(1).unwrap().parse().unwrap(),
            cookie: cookie.map(|cookie| cookie.split(';').next().unwrap().into()),
            body: serde_json::from_str(body).unwrap_or_else(|_| body.into()),
        }
    }

    async fn post(address: &str, path: &str, cookie: &str, body: Value) -> Answer {
        ask(address, path, HERE, cookie, Some(&body)).await
    }

    async fn register(address: &str, device: &mut Authenticator, code: &str) -> Answer {
        let start = post(address, "/auth/register", "", json!({"code": code, "name": "Key"})).await;
        if start.status != 200 {
            return start;
        }
        let credential = device.create(&start.body["options"]);
        post(address, "/auth/registered", "", json!({"id": start.body["id"], "credential": credential})).await
    }

    async fn login(address: &str, device: &mut Authenticator, cookie: &str, origin: &str, flags: u8) -> Answer {
        let start = post(address, "/auth/login", cookie, json!({})).await;
        let credential = device.get(&start.body["options"], origin, flags);
        post(address, "/auth/proof", cookie, json!({"id": start.body["id"], "credential": credential})).await
    }

    /// The first answer of the interface's connection.
    async fn client(address: &str, origin: &str, cookie: &str) -> ServerMessage {
        let mut request = format!("ws://{address}/client").into_client_request().unwrap();
        request.headers_mut().insert(ORIGIN, origin.parse().unwrap());
        request.headers_mut().insert(COOKIE, format!("{COOKIE_NAME}={cookie}").parse().unwrap());
        let (mut socket, _) = connect_async(request).await.unwrap();
        let login = serde_json::to_string(&Login { version: API_VERSION, key: String::new() }).unwrap();
        socket.send(Ws::Text(login.into())).await.unwrap();
        loop {
            let message = socket.next().await.unwrap().unwrap();
            if message.is_text() {
                return serde_json::from_slice(&message.into_data()).unwrap();
            }
        }
    }

    #[test]
    fn pages_below_the_hub_cannot_set_the_login() {
        let folder = std::env::temp_dir().join(format!("maisbot-cookie-{}", std::process::id()));
        let auth = Auth::new(&Addresses::new("https://maisbot.example.com", None, true).unwrap(), &folder).unwrap();
        assert!(
            auth.cookie("key", 5).starts_with("__Host-maisbot_login=key; Path=/;") && auth.cookie("key", 5).ends_with("; Secure")
        );
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, "maisbot_login=theirs".parse().unwrap());
        assert_eq!(auth.login_key(&headers), None);
        headers.insert(COOKIE, "maisbot_login=theirs; __Host-maisbot_login=own".parse().unwrap());
        assert_eq!(auth.login_key(&headers), Some("own"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_passkeys_and_codes_let_browsers_in() {
        let (address, hub) = start().await;
        let code = new_setup_code(hub.auth.setup.parent().unwrap()).unwrap();
        let mut first = Authenticator::new();
        assert_eq!(ask(&address, "/auth/state", HERE, "", None).await.body["setup"], true);
        for wrong in ["", "ABCD", &code[1..]] {
            assert_eq!(register(&address, &mut first, wrong).await.status, 403);
        }
        // People type codes in their own way, but every code works once.
        let done = register(&address, &mut first, &code.to_lowercase().replace('-', " ")).await;
        assert_eq!((done.status, done.body["recovery"].as_array().unwrap().len()), (200, RECOVERY_CODES));
        assert_eq!(register(&address, &mut Authenticator::new(), &code).await.status, 403);
        let recovery = done.body["recovery"][0].as_str().unwrap().to_owned();
        let state = ask(&address, "/auth/state", HERE, &done.cookie.unwrap(), None).await;
        assert_eq!((&state.body["setup"], &state.body["user"]), (&json!(false), &json!(true)));

        let cookie = login(&address, &mut first, "", HERE, 5).await.cookie.unwrap();
        assert!(matches!(client(&address, HERE, &cookie).await, ServerMessage::Overview(_)));
        // Other pages, also the previews on another port, cannot use the login.
        let elsewhere = client(&address, "http://3000-a.localhost:8470", &cookie).await;
        assert_eq!(elsewhere, ServerMessage::Refused(LOGIN_NEEDED.into()));
        assert_eq!(client(&address, HERE, "wrong").await, ServerMessage::Refused(LOGIN_NEEDED.into()));

        assert_eq!(login(&address, &mut first, "", "http://evil.example", 5).await.status, 403);
        assert_eq!(login(&address, &mut first, "", HERE, 1).await.status, 403, "without PIN or fingerprint");
        assert_eq!(ask(&address, "/auth/login", "http://3000-a.localhost:8470", "", Some(&json!({}))).await.status, 403);
        let mut other = Authenticator { user: first.user.clone(), ..Authenticator::new() };
        assert_eq!(login(&address, &mut other, "", HERE, 5).await.status, 403);
        first.count = 0;
        assert_eq!(login(&address, &mut first, "", HERE, 5).await.status, 403, "a copied key");
        first.count = 100;

        let mut second = Authenticator::new();
        assert_eq!(register(&address, &mut second, &recovery).await.status, 200);
        assert_eq!(register(&address, &mut Authenticator::new(), &recovery).await.status, 403);
        assert_eq!(login(&address, &mut second, "", HERE, 5).await.status, 200);

        assert_eq!(post(&address, "/auth/logout", &cookie, json!({})).await.status, 200);
        assert_eq!(client(&address, HERE, &cookie).await, ServerMessage::Refused(LOGIN_NEEDED.into()));
        let access = hub.db.access(&hub.db.first_user().unwrap(), "").unwrap();
        assert_eq!((access.passkeys.len(), access.recovery), (2, RECOVERY_CODES - 1));
        assert!(access.events.iter().any(|event| event.what == "login_failed" && event.address == "127.0.0.1"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_is_forgotten_only_after_it_was_disconnected() {
        let (_, hub) = start().await;
        let (who, _) = crate::tests::login(&hub, AccessKind::Browser, None);
        let (runner, _) = crate::tests::login(&hub, AccessKind::Runner, Some("here"));
        let (mut other, _) = crate::tests::login(&hub, AccessKind::Browser, None);
        other.user = "other".into();
        let project = hub.db.create_project(&who.user, &maisbot_protocol::NewProject::named("Shop"), None).unwrap();
        let session = hub.db.create_session(&project, "a", Some("here"), None).unwrap();
        let key = hub.access(&who).ok().unwrap().keys.into_iter().find(|key| key.device.as_deref() == Some("here")).unwrap();
        assert_eq!(key.id, runner.key);
        assert!(hub.remove_device(&who, "here").is_err(), "it still has a key");
        hub.revoke(&who, &key.id).ok().unwrap();
        assert!(hub.db.device_of(&session).unwrap().is_some(), "it can come back with its VMs");
        assert!(hub.remove_device(&other, "here").is_err(), "it belongs to somebody else");
        hub.remove_device(&who, "here").ok().unwrap();
        assert!(hub.db.device_of(&session).unwrap().is_none() && hub.db.devices(&who.user).unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_gets_a_key_only_with_a_fresh_passkey() {
        let (address, hub) = start().await;
        let mut device = Authenticator::new();
        let code = new_setup_code(hub.auth.setup.parent().unwrap()).unwrap();
        let cookie = register(&address, &mut device, &code).await.cookie.unwrap();
        let who = hub.caller(&cookie).unwrap();
        let (mut socket, _) = connect_async(format!("ws://{address}/pair")).await.unwrap();
        let request = PairRequest { kind: AccessKind::Runner, name: "alpha".into(), device: Some("a".repeat(32)) };
        socket.send(Ws::Text(serde_json::to_string(&request).unwrap().into())).await.unwrap();
        let mut next = async || loop {
            let message = socket.next().await.unwrap().unwrap();
            if message.is_text() {
                return serde_json::from_slice::<PairAnswer>(&message.into_data()).unwrap();
            }
        };
        let PairAnswer::Code { code, link } = next().await else { panic!("no code") };
        assert!(link.ends_with(&format!("/#confirm={code}")), "{link}");
        let refused = |result: Result<_, ApiError>| assert_eq!(result.err().unwrap().1, PROOF_NEEDED);
        hub.db.age_proof(&who.key);
        assert_eq!(hub.find_pair(&who, &code).ok().unwrap().name, "alpha");
        refused(hub.allow_pair(&who, &code));
        refused(hub.new_recovery(&who).map(drop));
        // The same browser proves itself again and keeps its login.
        assert!(login(&address, &mut device, &cookie, HERE, 5).await.cookie.is_none());
        hub.allow_pair(&who, &code).ok().unwrap();
        let PairAnswer::Key(key) = next().await else { panic!("no key") };
        let runner = hub.caller(&key).unwrap();
        assert_eq!((runner.kind, runner.device), (AccessKind::Runner, Some("a".repeat(32))));
        assert!(hub.find_pair(&who, &code).is_err());
        assert!(crate::client::answer(&hub, &who, Call::Revoke { id: runner.key.clone() }).await.is_ok());
        timeout(Duration::from_secs(5), hub.revoked(&runner.key)).await.unwrap();
        assert!(hub.caller(&key).is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn programs_are_confirmed_in_a_browser() {
        let (_, hub) = start().await;
        let (who, _) = crate::tests::login(&hub, AccessKind::Browser, None);
        let (app, _) = crate::tests::login(&hub, AccessKind::App, None);
        let (agent, _) = crate::tests::login(&hub, AccessKind::Mcp, None);
        let refused = |result: Result<_, ApiError>| assert_eq!(result.err().unwrap().1, PROOF_NEEDED);
        refused(hub.new_recovery(&app).map(drop));
        refused(hub.revoke(&app, &who.key));
        let old = hub.ask_proof(&app).ok().unwrap().unwrap();
        let code = hub.ask_proof(&app).ok().unwrap().unwrap();
        assert!(hub.find_pair(&who, &old).is_err(), "only the newest code counts");
        // Neither the program itself nor an agent nor another user gets anywhere with the code.
        for other in [&app, &agent, &Caller { user: "somebody".into(), ..who.clone() }] {
            assert!(hub.find_pair(other, &code).is_err() && hub.allow_pair(other, &code).is_err());
        }
        assert!(hub.ask_proof(&agent).is_err());
        assert!(hub.find_pair(&who, &code).ok().unwrap().proof);
        hub.db.age_proof(&who.key);
        refused(hub.allow_pair(&who, &code));
        hub.db.prove(&who.key).unwrap();
        let waiting = tokio::spawn({
            let (hub, app) = (hub.clone(), app.clone());
            async move { hub.await_proof(&app).await.ok().unwrap() }
        });
        hub.allow_pair(&who, &code).ok().unwrap();
        assert!(timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap());
        assert!(hub.new_recovery(&app).is_ok() && hub.ask_proof(&app).ok().unwrap().is_none());
        assert!(hub.allow_pair(&who, &code).is_err(), "a code works once");
        hub.db.age_proof(&app.key);
        refused(hub.new_recovery(&app).map(drop));
        // A key of an agent is never enough, however fresh it is.
        hub.db.prove(&agent.key).unwrap();
        refused(hub.new_recovery(&agent).map(drop));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn guessing_is_slowed_down() {
        let (address, _hub) = start().await;
        let mut last = 0;
        for _ in 0..=ATTEMPTS {
            last = post(&address, "/auth/register", "", json!({"code": "x", "name": "Key"})).await.status;
        }
        assert_eq!(last, 429);
    }

    #[test]
    fn addresses_of_a_proxy_only_count_behind_one() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "1.1.1.1, 2.2.2.2".parse().unwrap());
        let peer = "3.3.3.3:1".parse().unwrap();
        for (behind, expected) in [(false, "3.3.3.3"), (true, "2.2.2.2")] {
            let auth = Auth::new(&Addresses::new("https://a.example", None, behind).unwrap(), Path::new("/x")).unwrap();
            assert_eq!(auth.address(&headers, peer).to_string(), expected);
        }
    }
}
