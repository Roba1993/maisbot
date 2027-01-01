//! Logins at MCP servers in the user's browser. What they give stays in the hub, like the keys.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse},
    routing::{get, post},
};
use maisbot_protocol::ConnectorTarget;
use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession, CredentialStore, StoredCredentials,
};
use serde::Deserialize;
use tokio::{
    sync::{OnceCell, watch},
    time::timeout,
};

use crate::{ApiError, Hub, auth::Caller, bad_request};

pub const NEEDED: &str = "the server needs a login";
/// How long the user has for the login.
const LIFE: Duration = Duration::from_secs(15 * 60);
const STEP: Duration = Duration::from_secs(30);
const MAX_OPEN: usize = 20;
/// Where the server sends the browser afterwards.
const CALLBACK: &str = "/oauth/callback";

/// A login that waits for the user.
struct Open {
    since: Instant,
    user: String,
    connector: String,
    session: AuthorizationSession,
    done: watch::Sender<()>,
}

type Client = AuthClient<reqwest::Client>;

#[derive(Default)]
pub struct Logins {
    /// By the value that the server hands back.
    open: Mutex<HashMap<String, Open>>,
    /// One for each connector, so that turns do not renew the same login at the same time.
    clients: Mutex<HashMap<String, Arc<OnceCell<Client>>>>,
}

impl Logins {
    pub fn forget(&self, connector: &str) {
        self.clients.lock().unwrap().remove(connector);
    }
}

/// Keeps a login in the database, as long as the connector still has the address that it belongs to.
struct Store {
    hub: Weak<Hub>,
    connector: String,
    address: String,
}

impl Store {
    fn with<T>(&self, work: impl FnOnce(&Hub) -> Result<T>) -> Result<T, AuthError> {
        let hub = self.hub.upgrade().context("the hub ends");
        hub.and_then(|hub| work(&hub)).map_err(|error| AuthError::CredentialStoreError(format!("{error:#}")))
    }

    fn set(&self, login: Option<&str>) -> Result<(), AuthError> {
        self.with(|hub| {
            if !hub.db.set_login(&self.connector, &self.address, login)? {
                bail!("this connection has changed");
            }
            Ok(())
        })
    }
}

#[async_trait::async_trait]
impl CredentialStore for Store {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        self.with(|hub| {
            let login = hub.db.login(&self.connector, &self.address)?;
            Ok(login.map(|login| serde_json::from_str(&login)).transpose()?)
        })
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let login = serde_json::to_string(&credentials).map_err(|error| AuthError::CredentialStoreError(error.to_string()))?;
        self.set(Some(&login))
    }

    async fn clear(&self) -> Result<(), AuthError> {
        self.set(None)
    }
}

async fn manager(hub: &Arc<Hub>, connector: &str, address: &str) -> Result<AuthorizationManager, AuthError> {
    let mut manager = AuthorizationManager::new(address).await?;
    manager.set_credential_store(Store { hub: Arc::downgrade(hub), connector: connector.into(), address: address.into() });
    Ok(manager)
}

/// Adds the login of a connector to its requests and renews it in time.
pub async fn client(hub: &Arc<Hub>, connector: &str, address: &str, http: reqwest::Client) -> Result<Client> {
    let cell = hub.logins.clients.lock().unwrap().entry(connector.to_owned()).or_default().clone();
    let open = cell.get_or_try_init(|| async {
        let mut manager = manager(hub, connector, address).await?;
        if !manager.initialize_from_store().await? {
            bail!(NEEDED);
        }
        Ok(AuthClient::new(http, manager))
    });
    open.await.cloned()
}

impl Hub {
    /// Prepares a login and tells the page of the server where the user has to go.
    pub async fn start_login(self: &Arc<Self>, who: &Caller, id: &str) -> Result<String, ApiError> {
        let stored = self.db.connector(&who.user, id)?.ok_or_else(|| bad_request("this connection no longer exists"))?;
        let ConnectorTarget::Http(address) = &stored.connector.target else {
            return Err(bad_request("only servers with an address have a login"));
        };
        let prepare = async {
            let mut manager = manager(self, id, address).await?;
            let found = manager.resolve_metadata().await.context("the server offers no login")?;
            if !found.source.is_discovered() {
                bail!("the server offers no login");
            }
            manager.set_metadata(found.metadata);
            let origin = self.auth.origin();
            let request = AuthorizationRequest::new(format!("{origin}{CALLBACK}"))
                .with_client_name("Maisbot")
                .with_application_type(if origin.starts_with("https:") { "web" } else { "native" })
                .with_initial_scope_selection();
            AuthorizationSession::new(manager, request).await.map_err(|(_, error)| error.into())
        };
        let session =
            timeout(STEP, prepare).await.context("no answer in time")?.map_err(|error| bad_request(&format!("{error:#}")))?;
        let url = session.get_authorization_url().to_owned();
        // The server chooses this address and the app opens it, so it must be nothing but a web page.
        let page = url.parse::<reqwest::Url>().ok().filter(|page| matches!(page.scheme(), "https" | "http"));
        let state =
            page.and_then(|page| page.query_pairs().find(|(name, _)| name == "state").map(|(_, value)| value.into_owned()));
        let state = state.ok_or_else(|| bad_request("the server offers no login"))?;
        let mut open = self.logins.open.lock().unwrap();
        open.retain(|_, open| open.since.elapsed() < LIFE && open.connector != id);
        if open.len() >= MAX_OPEN {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many logins at the same time".into()));
        }
        let done = watch::Sender::new(());
        open.insert(state, Open { since: Instant::now(), user: who.user.clone(), connector: id.into(), session, done });
        Ok(url)
    }

    /// Waits until the open login of a connector has ended in the browser.
    pub async fn wait_for_login(&self, who: &Caller, id: &str) -> Result<(), ApiError> {
        let waiting = {
            let open = self.logins.open.lock().unwrap();
            open.values().find(|open| open.connector == id && open.user == who.user).map(|open| open.done.subscribe())
        };
        if let Some(mut done) = waiting {
            timeout(LIFE, done.changed()).await.ok();
        }
        let login = self.db.connector(&who.user, id)?.is_some_and(|stored| stored.connector.login);
        if login { Ok(()) } else { Err(bad_request("the login was not finished")) }
    }
}

#[derive(Deserialize)]
struct Finish {
    state: String,
    code: String,
    iss: Option<String>,
}

/// Only counts in the browser of the user who started the login. Otherwise somebody could have others log in for them.
async fn finish(State(hub): State<Arc<Hub>>, headers: HeaderMap, Json(given): Json<Finish>) -> Result<(), ApiError> {
    let who = hub.browser(&headers).ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "log in to Maisbot first".into()))?;
    let open = {
        let mut open = hub.logins.open.lock().unwrap();
        let known = open.get(&given.state).is_some_and(|open| open.user == who.user && open.since.elapsed() < LIFE);
        known.then(|| open.remove(&given.state)).flatten()
    };
    let open = open.ok_or_else(|| bad_request("this login is no longer open"))?;
    let exchange = open.session.handle_callback_with_issuer(&given.code, &given.state, given.iss.as_deref());
    let result = timeout(STEP, exchange).await.context("no answer in time")?;
    result.map_err(|error| bad_request(&error.to_string()))?;
    hub.logins.forget(&open.connector);
    hub.state.lock().unwrap().permissions.forget_connector(&open.connector);
    open.done.send_replace(());
    Ok(())
}

/// The cookie does not come along when another site leads here, so a script of this page finishes the login.
async fn callback() -> impl IntoResponse {
    let policy = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; \
                  frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
    let headers = [
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    let logo = include_str!("../../../assets/logo/maisbot.svg");
    (headers, Html(include_str!("oauth.html").replace("<!--logo-->", logo)))
}

pub fn routes() -> Router<Arc<Hub>> {
    Router::new().route(CALLBACK, get(callback)).route("/oauth/finish", post(finish))
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{AccessKind, AskWhen, Connector};

    use super::*;
    use crate::tests::{login, start};

    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_belongs_to_one_address() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let mut connector = Connector {
            id: String::new(),
            name: "a".into(),
            project: None,
            target: ConnectorTarget::Http("http://a.example/mcp".into()),
            ask: AskWhen::Changes,
            enabled: true,
            secret: false,
            // Only the hub decides this.
            login: true,
        };
        let id = hub.save_connector(&who, connector.clone(), Some("key".into()), &Default::default()).unwrap();
        connector.id = id.clone();
        let stored = || hub.db.connector(&who.user, &id).unwrap().unwrap();
        assert!(!stored().connector.login && stored().connector.secret);

        // It takes the place of the key.
        let store = |address: &str| Store { hub: Arc::downgrade(&hub), connector: id.clone(), address: address.into() };
        let credentials = || StoredCredentials::new("client".into(), None, vec![], None);
        store("http://a.example/mcp").save(credentials()).await.unwrap();
        assert!(stored().connector.login && !stored().connector.secret);
        assert_eq!(store("http://a.example/mcp").load().await.unwrap().unwrap().client_id, "client");
        assert!(store("http://b.example/mcp").load().await.unwrap().is_none());
        assert!(store("http://b.example/mcp").save(credentials()).await.is_err());

        // It stays with other changes, but not with another address or a new key.
        connector.ask = AskWhen::Never;
        hub.save_connector(&who, connector.clone(), None, &Default::default()).unwrap();
        assert!(stored().connector.login);
        connector.target = ConnectorTarget::Http("http://b.example/mcp".into());
        hub.save_connector(&who, connector.clone(), None, &Default::default()).unwrap();
        assert!(!stored().connector.login && store("http://b.example/mcp").load().await.unwrap().is_none());
        store("http://b.example/mcp").save(credentials()).await.unwrap();
        hub.save_connector(&who, connector, Some("key".into()), &Default::default()).unwrap();
        assert!(!stored().connector.login && stored().connector.secret);
    }
}
