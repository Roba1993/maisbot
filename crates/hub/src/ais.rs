//! The AIs of the hub: Claude Code and Codex with the logins of their providers, and model servers of the user.
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use maisbot_protocol::{
    AccessKind, Account, Agent, Ai, CLAUDE, CODEX, LoginWay, Model, ModelServer, Picture, ToBridge, TurnRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    ApiError, Hub,
    auth::{Caller, denied},
    bad_request, check_model, check_name,
    db::{TurnRow, Wish, new_id},
    documents,
};

/// What `Entry::User::by` says if the user only wants the chat summed up.
pub const SUMMARY: &str = "summary";
/// Most models of one AI. Some providers offer hundreds.
const MODELS: usize = 1000;
const ANSWER: usize = 4 * 1024 * 1024;
const TIME: Duration = Duration::from_secs(15);

/// What the hub stores of an AI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub name: String,
    pub enabled: bool,
    pub address: Option<String>,
    pub context: Option<u32>,
    /// Models that are not offered.
    pub hidden: Vec<String>,
    /// Models that the user added.
    pub added: Vec<String>,
    pub standard: Option<String>,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            address: None,
            context: None,
            hidden: Vec::new(),
            added: Vec::new(),
            standard: None,
        }
    }
}

pub struct StoredAi {
    pub id: String,
    pub settings: AiSettings,
    pub secret: Option<String>,
}

/// Claude and Codex exist on every hub, also without stored settings.
fn builtin(id: &str) -> Option<(Agent, &'static str)> {
    match id {
        CLAUDE => Some((Agent::Claude, "Claude")),
        CODEX => Some((Agent::Codex, "Codex")),
        _ => None,
    }
}

/// The address of the interface with the models. Most servers have it at `/v1`, so that part may be left out.
fn address(text: &str) -> Result<String, ApiError> {
    let wrong = || bad_request("the address must start with https:// or http://");
    let mut url: reqwest::Url = text.trim().parse().map_err(|_| wrong())?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() || url.query().is_some() || url.fragment().is_some() {
        return Err(wrong());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad_request("write the key into its own field"));
    }
    if url.path() == "/" {
        url.set_path("/v1");
    }
    Ok(url.as_str().trim_end_matches('/').into())
}

pub fn header(secret: &str) -> Result<reqwest::header::HeaderValue, ApiError> {
    let mut value: reqwest::header::HeaderValue =
        format!("Bearer {secret}").parse().map_err(|_| bad_request("the key has characters that are not possible"))?;
    value.set_sensitive(true);
    Ok(value)
}

/// The answer of a model server, up to a limit.
pub async fn read(mut answer: reqwest::Response) -> Result<Vec<u8>, ApiError> {
    let mut data = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|_| bad_request("the server is not reachable"))? {
        data.extend_from_slice(&chunk);
        if data.len() > ANSWER {
            return Err(bad_request("the answer of the server is too long"));
        }
    }
    Ok(data)
}

/// Lists the models of a server and finds out whether an agent can work with it.
async fn find_models(address: &str, secret: Option<&str>) -> Result<Vec<String>, ApiError> {
    // A redirect could carry the key to somebody else.
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(TIME).build();
    let http = http.context("no HTTP client")?;
    let key = secret.map(header).transpose()?;
    let ask = async |request: reqwest::RequestBuilder| {
        let request = key.iter().fold(request, |request, key| request.header("authorization", key.clone()));
        request.send().await.map_err(|_| bad_request("the server is not reachable"))
    };
    let answer = ask(http.get(format!("{address}/models"))).await?;
    match answer.status().as_u16() {
        200..300 => {}
        401 | 403 => return Err(bad_request("the server refuses the key")),
        _ => return Err(bad_request("the server has no OpenAI interface at this address")),
    }
    let list: Value = serde_json::from_slice(&read(answer).await?).unwrap_or_default();
    let Some(list) = list["data"].as_array() else {
        return Err(bad_request("the server has no OpenAI interface at this address"));
    };
    let names = list.iter().filter_map(|model| model["id"].as_str());
    let mut models: Vec<String> = names.filter(|name| check_model(name).is_ok()).take(MODELS).map(Into::into).collect();
    models.sort();
    models.dedup();
    // An empty request is refused before any work, unless the server does not know the interface at all.
    let probe = async |path: &str| {
        let request = http.post(format!("{address}/{path}")).header("content-type", "application/json").body("{}");
        let answer = ask(request).await?;
        Ok::<_, ApiError>((answer.status().as_u16(), answer.text().await.unwrap_or_default().replace(path, "")))
    };
    let known = probe("chat/completions").await?;
    // Some servers also answer a missing model with 404, so compare with an address that no server has.
    if matches!(known.0, 404 | 405 | 501) && known == probe("maisbot-does-not-exist").await? {
        return Err(bad_request("the server has no OpenAI interface for chats"));
    }
    Ok(models)
}

impl Hub {
    /// The AIs are those of the whole hub, so only its first user may change them. Agents never may.
    pub fn manages_ais(&self, who: &Caller) -> bool {
        matches!(who.kind, AccessKind::Browser | AccessKind::App) && self.db.first_user().is_ok_and(|first| first == who.user)
    }

    fn may_manage_ais(&self, who: &Caller) -> Result<(), ApiError> {
        if self.manages_ais(who) { Ok(()) } else { Err(denied("only the owner of the server may change this")) }
    }

    /// Without `all` only what everybody needs to use them.
    pub fn ais(&self, all: bool) -> Result<Vec<Ai>> {
        let mut stored = self.db.ais()?;
        let reports = self.reports.borrow();
        let mut ais = Vec::new();
        for id in [CLAUDE, CODEX] {
            let (agent, name) = builtin(id).expect("both exist");
            let place = stored.iter().position(|ai| ai.id == id);
            let settings = place.map(|ix| stored.remove(ix).settings).unwrap_or_default();
            let settings = AiSettings { name: name.into(), ..settings };
            let known = reports.models.iter().find(|(known, ..)| *known == agent);
            let mut ai = view(id, settings, false, known.map(|(_, models, _)| models.as_slice()).unwrap_or_default());
            ai.usual = known.and_then(|(.., usual)| usual.clone());
            ai.account = reports.accounts.get(&agent).cloned().unwrap_or_default();
            ai.login = reports.logins.get(&agent).cloned();
            ais.push(ai);
        }
        ais.extend(stored.into_iter().map(|ai| view(&ai.id, ai.settings, ai.secret.is_some(), &[])));
        if !all {
            ais.retain(|ai| ai.enabled);
            for ai in &mut ais {
                (ai.address, ai.secret, ai.login) = (None, false, None);
                ai.models.retain(|model| model.shown);
                if let Account::LoggedIn { name, .. } = &mut ai.account {
                    name.clear();
                }
            }
        }
        Ok(ais)
    }

    /// Stores a message for the AI that the request names. Returns the turn and the number of the message.
    /// `by` tells what wrote the message if it was not the user.
    pub fn queue(&self, request: &TurnRequest, by: Option<&str>) -> Result<(i64, i64), ApiError> {
        request.model.as_deref().map_or(Ok(()), check_model)?;
        let pictures = &request.pictures;
        if !request.summarize && request.prompt.trim().is_empty() && pictures.is_empty() && request.documents.is_empty() {
            return Err(bad_request("the message is empty"));
        }
        if pictures.iter().map(|picture| picture.data.len()).sum::<usize>() > Picture::LIMIT {
            return Err(bad_request("the pictures are too large"));
        }
        if request.documents.len() > documents::COUNT {
            return Err(bad_request("these are too many files for one message"));
        }
        let begins = |picture: &Picture| if picture.kind == "image/png" { "iVBORw0KGgo" } else { "/9j/" };
        let good = |picture: &Picture| {
            Picture::KINDS.contains(&&*picture.kind)
                && picture.data.starts_with(begins(picture))
                && BASE64_STANDARD.decode(&picture.data).is_ok()
        };
        if !pictures.iter().all(good) {
            return Err(bad_request("only pictures in PNG and JPEG are possible"));
        }
        if let Some(chat) = request.chat
            && !self.db.is_chat_of(chat, &request.session)?
        {
            return Err(bad_request("there is no such chat"));
        }
        let ais = self.ais(true)?;
        let named = || ais.iter().find(|ai| ai.name.to_lowercase() == request.ai.to_lowercase());
        let ai = ais.iter().find(|ai| ai.id == request.ai).or_else(named).ok_or_else(|| bad_request("there is no such AI"))?;
        if !ai.enabled {
            return Err(bad_request("this AI is turned off"));
        }
        if request.summarize
            && !(ai.is_own()
                && self.db.thread(request.chat.map_or_else(|| self.db.last_chat(&request.session), Ok)?, &ai.id)?.is_some())
        {
            return Err(bad_request("there is nothing to sum up yet"));
        }
        let by = if request.summarize { Some(SUMMARY) } else { by };
        let wish = Wish { effort: request.effort, plan: request.plan, summarize: request.summarize };
        let usual = ai.preferred().map(|model| model.name.as_str()).or(ai.standard.as_deref());
        let model = request.model.as_deref().or(usual);
        if ai.is_own() && model.is_none() {
            return Err(bad_request("choose a model"));
        }
        let TurnRequest { session, chat, prompt, pictures, documents, .. } = request;
        Ok(self.db.queue_turn(session, *chat, (&ai.id, &ai.name), model, prompt, pictures, documents, by, wish)?)
    }

    /// Which program works for a turn, and with whose models.
    pub fn agent_of(&self, turn: &TurnRow) -> Result<(Agent, Option<ModelServer>)> {
        if let Some((agent, _)) = builtin(&turn.ai) {
            return Ok((agent, None));
        }
        let ai = self.db.ai(&turn.ai)?.context("this AI no longer exists")?;
        let AiSettings { name, address, context, .. } = ai.settings;
        let address = address.context("this AI has no address")?;
        Ok((Agent::Codex, Some(ModelServer { name, address, key: ai.secret, context })))
    }

    /// The address and the key to use, after a change by the user.
    fn server_of(&self, ai: &Ai, secret: Option<String>) -> Result<(String, Option<String>), ApiError> {
        let new = address(ai.address.as_deref().unwrap_or_default())?;
        let old = if ai.id.is_empty() { None } else { self.db.ai(&ai.id)? };
        let secret = match (secret, old) {
            (Some(text), _) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
            // Otherwise somebody could have the key sent to another place.
            (None, Some(old)) if old.secret.is_some() && old.settings.address.as_ref() != Some(&new) => {
                return Err(bad_request("enter the key again, because the address has changed"));
            }
            (None, old) => old.and_then(|old| old.secret),
        };
        secret.as_deref().map(header).transpose()?;
        Ok((new, secret))
    }

    pub async fn find_models(&self, who: &Caller, ai: &Ai, secret: Option<String>) -> Result<Vec<String>, ApiError> {
        self.may_manage_ais(who)?;
        let (address, secret) = self.server_of(ai, secret)?;
        find_models(&address, secret.as_deref()).await
    }

    /// Where chats go and who pays for them is as important as who may log in, so these changes need the passkey.
    pub fn save_ai(&self, who: &Caller, ai: Ai, secret: Option<String>) -> Result<String, ApiError> {
        self.may_manage_ais(who)?;
        let names = || ai.models.iter().map(|model| &model.name).chain(&ai.standard);
        if ai.models.len() > MODELS {
            return Err(bad_request("these are too many models"));
        }
        names().try_for_each(|name| check_model(name))?;
        let list = |filter: fn(&&Model) -> bool| ai.models.iter().filter(filter).map(|model| model.name.clone()).collect();
        let mut settings = AiSettings {
            name: ai.name.trim().into(),
            enabled: ai.enabled,
            address: None,
            context: None,
            hidden: list(|model| !model.shown),
            added: list(|model| model.added),
            standard: ai.standard.clone(),
        };
        let mut id = ai.id.clone();
        let mut key = None;
        if ai.is_own() {
            check_name(&settings.name)?;
            let taken = |other: &Ai| other.id != id && other.name.to_lowercase() == settings.name.to_lowercase();
            if self.ais(true)?.iter().any(taken) {
                return Err(bad_request("another AI has this name"));
            }
            if ai.context.is_some_and(|count| !(4096..=10_000_000).contains(&count)) {
                return Err(bad_request("the context has at least 4096 tokens"));
            }
            let changed = secret.is_some();
            let (address, secret) = self.server_of(&ai, secret)?;
            let old = if id.is_empty() { None } else { self.db.ai(&id)? };
            if !id.is_empty() && old.is_none() {
                return Err(bad_request("this AI no longer exists"));
            }
            if changed || old.is_none_or(|old| old.settings.address.as_ref() != Some(&address)) {
                self.proven(who)?;
            }
            (settings.address, settings.context, key) = (Some(address), ai.context, secret);
            if id.is_empty() {
                id = new_id();
            }
        }
        self.db.set_ai(&StoredAi { id: id.clone(), settings, secret: key })?;
        Ok(id)
    }

    pub fn delete_ai(&self, who: &Caller, id: &str) -> Result<(), ApiError> {
        self.may_manage_ais(who)?;
        if builtin(id).is_some() {
            return Err(bad_request("this AI can only be turned off"));
        }
        Ok(self.db.delete_ai(id)?)
    }

    fn tell_bridge(&self, message: ToBridge) -> Result<(), ApiError> {
        let sent = self.bridge.borrow().as_ref().is_some_and(|bridge| bridge.send(message).is_ok());
        if sent { Ok(()) } else { Err(ApiError::from(anyhow!("the agents are not ready yet"))) }
    }

    fn agent_to_log_in(&self, who: &Caller, id: &str) -> Result<Agent, ApiError> {
        self.may_manage_ais(who)?;
        builtin(id).map(|(agent, _)| agent).ok_or_else(|| bad_request("this AI has no login"))
    }

    pub fn log_in_ai(&self, who: &Caller, id: &str, way: LoginWay) -> Result<(), ApiError> {
        let agent = self.agent_to_log_in(who, id)?;
        match (agent, &way) {
            (_, LoginWay::Subscription) | (Agent::Claude, LoginWay::Console) => {}
            (Agent::Codex, LoginWay::Key(key)) if key.len() <= 1000 && !key.is_empty() && key.is_ascii() => {}
            _ => return Err(bad_request("this AI has no such login")),
        }
        self.proven(who)?;
        self.tell_bridge(ToBridge::LogIn { agent, way })
    }

    pub fn login_input(&self, who: &Caller, id: &str, text: &str) -> Result<(), ApiError> {
        let agent = self.agent_to_log_in(who, id)?;
        let text = text.trim();
        if text.is_empty() || text.len() > 4000 || text.contains(|c: char| c.is_control()) {
            return Err(bad_request("this code is not valid"));
        }
        self.tell_bridge(ToBridge::LoginInput { agent, text: text.into() })
    }

    pub fn cancel_login(&self, who: &Caller, id: &str) -> Result<(), ApiError> {
        let agent = self.agent_to_log_in(who, id)?;
        self.tell_bridge(ToBridge::CancelLogin { agent })
    }

    pub fn log_out_ai(&self, who: &Caller, id: &str) -> Result<(), ApiError> {
        let agent = self.agent_to_log_in(who, id)?;
        self.tell_bridge(ToBridge::LogOut { agent })
    }
}

fn view(id: &str, settings: AiSettings, secret: bool, known: &[Model]) -> Ai {
    let AiSettings { name, enabled, address, context, hidden, added, standard } = settings;
    let new = added.iter().filter(|name| !known.iter().any(|model| model.name == **name));
    let new = new.map(|name| Model { name: name.clone(), label: name.clone(), shown: true, added: true });
    let models = known.iter().cloned().chain(new).map(|model| Model { shown: !hidden.contains(&model.name), ..model });
    let models = models.collect();
    Ai { id: id.into(), name, enabled, address, secret, context, models, standard, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use axum::{Json, Router, http::StatusCode, routing};
    use serde_json::json;

    use super::*;
    use crate::tests::{login, start};

    fn own(address: &str) -> Ai {
        let models = vec![Model { name: "qwen3:8b".into(), label: "qwen3:8b".into(), shown: true, added: true }];
        Ai { name: "Keller".into(), enabled: true, address: Some(address.into()), models, ..Default::default() }
    }

    fn reason<T>(result: Result<T, ApiError>) -> String {
        result.err().expect("it is refused").1
    }

    #[test]
    fn addresses_are_completed_and_checked() {
        assert_eq!(address(" http://box:11434 ").unwrap(), "http://box:11434/v1");
        assert_eq!(address("https://a.example/api/v1/").unwrap(), "https://a.example/api/v1");
        for bad in ["", "box:11434", "file:///etc", "http://a.example/?x=1", "http://key@a.example"] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_key_stays_with_its_address() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Browser, None);
        let id = hub.save_ai(&who, own("http://a.example"), Some("secret".into())).unwrap();
        let saved = || hub.ais(true).unwrap().into_iter().find(|ai| ai.id == id).unwrap();
        assert!(saved().secret && saved().address.as_deref() == Some("http://a.example/v1"));
        let moved = Ai { address: Some("http://b.example".into()), ..saved() };
        assert!(reason(hub.save_ai(&who, moved.clone(), None)).contains("enter the key again"));
        assert!(reason(hub.find_models(&who, &moved, None).await).contains("enter the key again"));
        // Without the passkey only settings can change that lead nowhere else.
        hub.db.age_proof(&who.key);
        assert_eq!(reason(hub.save_ai(&who, moved, Some("secret".into()))), maisbot_protocol::PROOF_NEEDED);
        assert_eq!(reason(hub.log_in_ai(&who, CLAUDE, LoginWay::Subscription)), maisbot_protocol::PROOF_NEEDED);
        hub.save_ai(&who, Ai { standard: Some("qwen3:8b".into()), ..saved() }, None).unwrap();
        assert!(saved().secret);
        assert!(reason(hub.save_ai(&who, Ai { id: String::new(), ..saved() }, None)).contains("this name"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_owner_changes_ais() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Browser, None);
        hub.save_ai(&who, own("http://a.example"), Some("secret".into())).unwrap();
        let account = Account::LoggedIn { name: "me@a.example".into(), plan: "pro".into() };
        hub.reports.send_modify(|reports| drop(reports.accounts.insert(Agent::Codex, account)));
        let agent = Caller { kind: AccessKind::Mcp, ..who.clone() };
        let other = Caller { user: "somebody".into(), ..who };
        for who in [&agent, &other] {
            assert!(hub.save_ai(who, own("http://b.example"), None).is_err());
            assert!(hub.log_out_ai(who, CODEX).is_err() && hub.login_input(who, CLAUDE, "x").is_err());
            assert!(hub.delete_ai(who, CODEX).is_err() && hub.find_models(who, &own("http://b.example"), None).await.is_err());
            let seen = serde_json::to_string(&crate::client::overview(&hub, who).unwrap().ais).unwrap();
            assert!(seen.contains("Keller") && !seen.contains("a.example"), "{seen}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pictures_are_checked_and_stay_in_their_session() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Browser, None);
        let project = hub.db.create_project(&who.user, &maisbot_protocol::NewProject::named("p"), None).unwrap();
        let session = hub.db.create_session(&project, "s", None, None).unwrap();
        let ask = |kind: &str, data: &str| {
            let pictures = vec![Picture { kind: kind.into(), data: data.into() }];
            hub.queue(
                &TurnRequest { session: session.clone(), ai: CODEX.into(), model: None, pictures, ..Default::default() },
                None,
            )
        };
        assert!(reason(ask("image/svg+xml", "PHN2Zz4=")).contains("PNG and JPEG"));
        assert!(reason(ask("image/png", "/9j/")).contains("PNG and JPEG"));
        assert!(reason(ask("image/jpeg", &"/9j/".repeat(Picture::LIMIT / 4 + 1))).contains("too large"));
        let (turn, _) = ask("image/jpeg", "/9j/").unwrap();
        let ids = hub.db.attached_to(turn).unwrap().0;
        assert_eq!(hub.db.picture(&session, &ids[0]).unwrap().unwrap().data, "/9j/");
        assert!(hub.db.picture("another", &ids[0]).unwrap().is_none());
        hub.db.delete_session(&session).unwrap();
        assert!(hub.db.picture(&session, &ids[0]).unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn messages_go_to_the_chosen_ai() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Browser, None);
        let project = hub.db.create_project(&who.user, &maisbot_protocol::NewProject::named("p"), None).unwrap();
        let session = hub.db.create_session(&project, "s", None, None).unwrap();
        let ask = |ai: &str, model: Option<&str>| {
            hub.queue(
                &TurnRequest {
                    session: session.clone(),
                    ai: ai.into(),
                    model: model.map(Into::into),
                    prompt: "x".into(),
                    ..Default::default()
                },
                None,
            )
        };
        assert!(reason(ask("Keller", None)).contains("no such AI"));
        let id = hub.save_ai(&who, own("http://a.example"), None).unwrap();
        assert_eq!(reason(ask("keller", None)), "choose a model");
        ask("keller", Some("qwen3:8b")).unwrap();
        let turn = hub.db.start_next(&session).unwrap().unwrap();
        let (agent, server) = hub.agent_of(&turn).unwrap();
        assert_eq!((agent, server.unwrap().address.as_str(), turn.ai.as_str()), (Agent::Codex, "http://a.example/v1", &*id));
        hub.delete_ai(&who, &id).unwrap();
        assert!(hub.agent_of(&turn).is_err());
        let claude = hub.ais(true).unwrap().remove(0);
        hub.save_ai(&who, Ai { enabled: false, ..claude }, None).unwrap();
        assert_eq!(reason(ask(CLAUDE, None)), "this AI is turned off");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn servers_are_asked_for_their_models() {
        let list = || async { Json(json!({"data": [{"id": "b"}, {"id": "a:7b"}, {"id": "bad name"}]})) };
        let good = Router::new()
            .route("/v1/models", routing::get(list))
            .route("/v1/chat/completions", routing::post(|| async { (StatusCode::NOT_FOUND, "model '' not found") }));
        let old = Router::new().route("/v1/models", routing::get(list));
        let closed = Router::new().route("/v1/models", routing::get(|| async { StatusCode::UNAUTHORIZED }));
        let serve = async |app: Router| {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = format!("http://{}/v1", listener.local_addr().unwrap());
            tokio::spawn(axum::serve(listener, app).into_future());
            address
        };
        assert_eq!(find_models(&serve(good).await, Some("k")).await.unwrap(), ["a:7b", "b"]);
        assert!(reason(find_models(&serve(old).await, None).await).contains("for chats"));
        assert!(reason(find_models(&serve(closed).await, None).await).contains("refuses"));
        assert!(reason(find_models(&serve(Router::new()).await, None).await).contains("OpenAI"));
        assert!(reason(find_models("http://127.0.0.1:1/v1", None).await).contains("not reachable"));
    }
}
