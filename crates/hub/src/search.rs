//! Who searches the web for the AIs, and the search with SearXNG. Any installation works: below a path, behind a login, and
//! also if it only offers its usual page instead of JSON, which is how SearXNG is set up at first.
use std::{env, time::Duration};

use anyhow::{Context, Result};
use maisbot_protocol::{Account, Agent, Internet, SearchWith, ToolResult, WEB, WebSearch};
use reqwest::header::{ACCEPT, HeaderName, HeaderValue, LOCATION};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    ApiError, Hub, ais,
    auth::{Caller, denied},
    bad_request,
    connectors::{self, cut, failure},
};

/// There is at most one row. Without it nobody has chosen yet.
pub const TABLE: &str = "
CREATE TABLE web_search (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    info TEXT NOT NULL,
    secret TEXT
) STRICT;";

/// SearXNG itself waits a few seconds for the search engines.
const TIME: Duration = Duration::from_secs(30);
/// Pages that an agent gets to see, and characters about each.
const HITS: usize = 10;
const ABOUT: usize = 500;
const QUERY: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Settings {
    with: SearchWith,
    /// Nothing stands for the SearXNG that came with the hub.
    address: Option<String>,
}

struct Stored {
    settings: Settings,
    secret: Option<String>,
}

/// The address of the page with the search field.
fn address(text: &str) -> Result<String, ApiError> {
    let wrong = || bad_request("the address must start with https:// or http://");
    let url: reqwest::Url = text.trim().parse().map_err(|_| wrong())?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(wrong());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad_request("write the key into its own field"));
    }
    // Somebody may have copied the address of a search.
    let path = url.path().trim_end_matches('/');
    let path = path.strip_suffix("/search").unwrap_or(path);
    Ok(format!("{}{path}", url.origin().ascii_serialization()))
}

pub fn from_env() -> Result<Option<String>> {
    let text = env::var("MAISBOT_SEARXNG").unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(None);
    }
    address(&text).map(Some).map_err(|error| anyhow::anyhow!("MAISBOT_SEARXNG: {}", error.1))
}

/// `name:password` for a login of the web server in front, otherwise as for other tools.
fn header(secret: &str) -> Result<(HeaderName, HeaderValue), ApiError> {
    use base64::{Engine as _, prelude::BASE64_STANDARD};
    let login = secret.contains(':') && !secret.contains(": ");
    let secret = if login { format!("Authorization: Basic {}", BASE64_STANDARD.encode(secret)) } else { secret.into() };
    connectors::header(&secret).map_err(|error| bad_request(&error.to_string()))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Hit {
    title: String,
    url: String,
    about: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Found {
    /// What SearXNG knows without a page, such as a calculation.
    answers: Vec<String>,
    hits: Vec<Hit>,
    /// Search engines that did not answer, and why.
    silent: Vec<String>,
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Nothing if this is no answer of SearXNG.
fn from_json(answer: &Value) -> Option<Found> {
    let text = |value: &Value| one_line(value.as_str().unwrap_or_default());
    let list = |key: &str| answer[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let hits = answer["results"].as_array()?.iter().map(|hit| {
        let date = hit["publishedDate"].as_str().and_then(|date| date.get(..10)).map(|date| format!("{date}: "));
        let about = format!("{}{}", date.unwrap_or_default(), text(&hit["content"]));
        Hit { title: text(&hit["title"]), url: text(&hit["url"]), about }
    });
    // Older versions give a mere text.
    let answers = list("answers").iter().map(|one| if one.is_string() { text(one) } else { text(&one["answer"]) });
    let boxes = list("infoboxes").iter().map(|one| format!("{}: {}", text(&one["infobox"]), text(&one["content"])));
    let silent = list("unresponsive_engines").iter().map(|one| match one.as_array() {
        Some(parts) => parts.iter().map(text).collect::<Vec<_>>().join(": "),
        None => text(one),
    });
    Some(Found {
        answers: answers.chain(boxes.filter(|text| !text.ends_with(": "))).filter(|text| !text.is_empty()).collect(),
        hits: hits.filter(|hit| hit.url.starts_with("http")).collect(),
        silent: silent.collect(),
    })
}

/// The text of a piece of HTML.
fn plain(html: &str) -> String {
    let mut text = String::new();
    let mut rest = html;
    while let Some((before, tag)) = rest.split_once('<') {
        text.push_str(before);
        rest = tag.split_once('>').map_or("", |(_, after)| after);
    }
    text.push_str(rest);
    let mut plain = String::new();
    let mut rest = text.as_str();
    while let Some((before, after)) = rest.split_once('&') {
        plain.push_str(before);
        let sign = after.split_once(';').and_then(|(name, after)| {
            let number = || match name.strip_prefix('#')? {
                code if code.starts_with(['x', 'X']) => u32::from_str_radix(&code[1..], 16).ok(),
                code => code.parse().ok(),
            };
            let sign = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                _ => char::from_u32(number()?)?,
            };
            Some((sign, after))
        });
        plain.push(sign.map_or('&', |(sign, _)| sign));
        rest = sign.map_or(after, |(_, after)| after);
    }
    plain.push_str(rest);
    one_line(&plain)
}

/// What stands between two marks, without them.
fn between<'a>(text: &'a str, from: &str, to: &str) -> Option<&'a str> {
    Some(text.split_once(from)?.1.split_once(to)?.0)
}

/// Reads the usual page with results. Nothing if it is another page, such as one for a login.
fn from_page(page: &str) -> Option<Found> {
    let list = page.split_once("id=\"urls\"")?.1;
    let hits = list.split("<article class=\"result").skip(1).filter_map(|hit| {
        let hit = hit.split_once("</article>").map_or(hit, |(hit, _)| hit);
        let title = between(hit, "<h3>", "</h3>")?;
        let url = plain(between(title, "href=\"", "\"")?);
        let about = between(hit, "<p class=\"content\">", "</p>").map(plain).unwrap_or_default();
        Some(Hit { title: plain(title), url, about })
    });
    Some(Found { hits: hits.filter(|hit| hit.url.starts_with("http")).collect(), ..Default::default() })
}

/// What an agent gets to read.
fn told(found: &Found) -> Result<String, ApiError> {
    if found.hits.is_empty() && found.answers.is_empty() {
        if found.silent.is_empty() {
            return Ok("Nothing was found. Try other words.".into());
        }
        // An agent would otherwise believe that there is nothing.
        return Err(bad_request(&format!("SearXNG got no answer from the search engines ({})", found.silent.join("; "))));
    }
    let answers = found.answers.iter().map(|answer| cut(answer, ABOUT));
    let hits = found.hits.iter().take(HITS).enumerate().map(|(ix, hit)| {
        let about = if hit.about.is_empty() { String::new() } else { format!("\n{}", cut(&hit.about, ABOUT)) };
        format!("{}. {}\n{}{about}", ix + 1, cut(&hit.title, 200), hit.url)
    });
    Ok(answers.chain(hits).collect::<Vec<_>>().join("\n\n"))
}

async fn search(address: &str, secret: Option<&str>, query: &str) -> Result<Found, ApiError> {
    // A redirect could carry the key to somebody else.
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(TIME);
    let http = http.user_agent(concat!("maisbot/", env!("CARGO_PKG_VERSION"))).build().context("no HTTP client")?;
    let key = secret.map(header).transpose()?;
    let ask = async |format: &[(&str, &str)]| {
        let all = [("q", query)].into_iter().chain(format.iter().copied());
        let url = reqwest::Url::parse_with_params(&format!("{address}/search"), all).context("the address is not valid")?;
        let request = http.get(url);
        let request = request.header(ACCEPT, "application/json, text/html;q=0.9");
        let request = key.iter().fold(request, |request, (name, value)| request.header(name, value.clone()));
        let answer = request.send().await.map_err(|error| {
            bad_request(if error.is_timeout() { "SearXNG took too long" } else { "SearXNG is not reachable" })
        })?;
        match answer.status().as_u16() {
            200 => Ok(Some(ais::read(answer).await?)),
            401 | 407 => Err(bad_request("SearXNG wants a login, or refuses the key")),
            403 => Ok(None),
            404 => Err(bad_request("there is no SearXNG at this address")),
            429 => Err(bad_request(
                "SearXNG limits its searches; switch its limiter off, or add the address of the Maisbot server to pass_ip",
            )),
            300..=399 => {
                let to = answer.headers().get(LOCATION).and_then(|to| to.to_str().ok()).unwrap_or("?");
                let to = to.split('?').next().unwrap_or_default();
                Err(bad_request(&format!("SearXNG sends the search to another address; enter that one: {}", cut(to, 200))))
            }
            status => Err(bad_request(&format!("SearXNG answers with status {status}"))),
        }
    };
    if let Some(answer) = ask(&[("format", "json")]).await? {
        let found = serde_json::from_slice(&answer).ok().as_ref().and_then(from_json);
        return found.ok_or_else(|| bad_request("this is not SearXNG, or a login is in front of it"));
    }
    // So it says that JSON is switched off. Its usual page is for everybody who may search.
    let page = ask(&[]).await?.ok_or_else(|| bad_request("SearXNG wants a login, or refuses the key"))?;
    from_page(&String::from_utf8_lossy(&page))
        .ok_or_else(|| bad_request("the page of this SearXNG cannot be read; allow json under search, formats in its settings"))
}

impl Hub {
    fn stored_search(&self) -> Result<Option<Stored>> {
        self.db.read(|connection| {
            let row = connection
                .query_row("SELECT info, secret FROM web_search", [], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)));
            let Some((info, secret)) = row.optional()? else { return Ok(None) };
            Ok(Some(Stored { settings: serde_json::from_str(&info)?, secret }))
        })
    }

    fn store_search(&self, new: &Stored) -> Result<()> {
        let info = serde_json::to_string(&new.settings)?;
        self.db.write(|tx| {
            tx.execute("INSERT OR REPLACE INTO web_search VALUES (1, ?1, ?2)", params![info, new.secret])?;
            Ok(())
        })
    }

    /// As long as nobody has chosen: the SearXNG that came with the hub, otherwise who is logged in.
    /// The second value tells whether this can change by itself.
    fn usual_search(&self) -> (SearchWith, bool) {
        if self.searxng.is_some() {
            return (SearchWith::Searxng, false);
        }
        let reports = self.reports.borrow();
        let there = |agent| matches!(reports.accounts.get(&agent), Some(Account::LoggedIn { .. }));
        match (there(Agent::Claude), there(Agent::Codex)) {
            (true, _) => (SearchWith::Claude, true),
            (_, true) => (SearchWith::Codex, true),
            _ => (SearchWith::Searxng, false),
        }
    }

    pub fn search_view(&self) -> Result<WebSearch> {
        Ok(match self.stored_search()? {
            Some(Stored { settings, secret }) => WebSearch {
                with: settings.with,
                address: settings.address.or_else(|| self.searxng.clone()),
                secret: secret.is_some(),
            },
            None => WebSearch { with: self.usual_search().0, address: self.searxng.clone(), secret: false },
        })
    }

    /// Who searches in the turn that begins. The first one stays, so a later login or logout moves no search elsewhere.
    pub fn settle_search(&self) -> Result<SearchWith> {
        if let Some(stored) = self.stored_search()? {
            return Ok(stored.settings.with);
        }
        let (with, moves) = self.usual_search();
        if moves {
            self.store_search(&Stored { settings: Settings { with, address: None }, secret: None })?;
        }
        Ok(with)
    }

    /// Whether the agents of a session may use the web. A project that may not reach the whole internet must not get around that.
    pub fn may_web(&self, session: &str) -> Result<bool> {
        Ok(self.db.switched_on(session, WEB)? && self.db.network(session)?.internet == Internet::All)
    }

    /// The address and the key to use, after a change by the user. Also tells whether searches then go elsewhere.
    fn search_target(&self, new: &WebSearch, secret: Option<String>) -> Result<(Option<String>, Option<String>, bool), ApiError> {
        let text = new.address.as_deref().unwrap_or_default();
        let wanted = if text.trim().is_empty() { self.searxng.clone() } else { Some(address(text)?) };
        let old = self.search_view()?;
        let moved = wanted != old.address;
        let changed = moved || secret.is_some();
        let secret = match secret {
            Some(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
            // Otherwise somebody could have the key sent to another place.
            None if moved && old.secret => return Err(bad_request("enter the key again, because the address has changed")),
            None => self.stored_search()?.and_then(|old| old.secret),
        };
        secret.as_deref().map(header).transpose()?;
        Ok((wanted, secret, changed))
    }

    fn may_manage_search(&self, who: &Caller) -> Result<(), ApiError> {
        if self.manages_ais(who) { Ok(()) } else { Err(denied("only the owner of the server may change this")) }
    }

    /// Where the words of all searches go needs the passkey, like the address of an AI.
    pub fn save_search(&self, who: &Caller, new: WebSearch, secret: Option<String>) -> Result<(), ApiError> {
        self.may_manage_search(who)?;
        let (address, secret, changed) = self.search_target(&new, secret)?;
        if new.with == SearchWith::Searxng && address.is_none() {
            return Err(bad_request("enter the address of SearXNG"));
        }
        if changed {
            self.proven(who)?;
        }
        let address = address.filter(|address| self.searxng.as_ref() != Some(address));
        Ok(self.store_search(&Stored { settings: Settings { with: new.with, address }, secret })?)
    }

    /// How many pages SearXNG finds for a word that stands everywhere.
    pub async fn test_search(&self, who: &Caller, new: &WebSearch, secret: Option<String>) -> Result<usize, ApiError> {
        self.may_manage_search(who)?;
        let (address, secret, _) = self.search_target(new, secret)?;
        let address = address.ok_or_else(|| bad_request("enter the address of SearXNG"))?;
        let found = search(&address, secret.as_deref(), "wikipedia").await?;
        told(&found)?;
        Ok(found.hits.len())
    }

    async fn search_with_searxng(&self, session: &str, query: &str) -> Result<String, ApiError> {
        // The choice may have changed since the turn began.
        let view = self.search_view()?;
        if !self.may_web(session)? || view.with != SearchWith::Searxng {
            return Err(bad_request("the web search was just changed or switched off"));
        }
        let address = view
            .address
            .ok_or_else(|| bad_request("no web search is set up; the owner of the server chooses one under Tools"))?;
        let query = query.trim();
        if query.is_empty() || query.chars().count() > QUERY {
            return Err(bad_request("the query has 1 to 1000 characters"));
        }
        let secret = self.stored_search()?.and_then(|stored| stored.secret);
        told(&search(&address, secret.as_deref(), query).await?)
    }

    /// A search for an agent.
    pub async fn search_for(&self, session: &str, query: &str) -> ToolResult {
        match self.search_with_searxng(session, query).await {
            Ok(text) => ToolResult { content: json!([{"type": "text", "text": text}]).to_string(), failed: false },
            Err(error) => failure(&format!("the web search failed: {}", error.1)),
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        Json, Router,
        extract::Query,
        http::{HeaderMap, StatusCode},
        response::{Html, IntoResponse, Redirect, Response},
        routing,
    };
    use maisbot_protocol::AccessKind;

    use super::*;
    use crate::tests::{login, start};

    /// As the theme of SearXNG writes it.
    const PAGE: &str = r##"<main><div id="results" class=""><div id="sidebar"></div><div id="urls" role="main">
<article class="result result-default category-general"><div class="result_inner"><a href="https://a.example/?x=1&amp;y=2" class="url_header" rel="noreferrer"><div class="url_wrapper"><span class="url_o1">https://a.example</span></div></a><h3><a href="https://a.example/?x=1&amp;y=2" rel="noreferrer">Tom &amp; <span class="highlight">Jerry</span></a></h3>
  <p class="content">
    It&#39;s a <span class="highlight">cat</span> &lt;and&gt; a mouse
  </p></div><div class="engines"><span>bing</span></div></article>
<article class="result result-default category-general"><div class="result_inner"><h3><a href="https://b.example/" rel="noreferrer">B</a></h3>
  <p class="content empty_element">
    This site did not provide any description.
  </p></div></article></div></div></main>"##;

    fn reason<T>(result: Result<T, ApiError>) -> String {
        result.err().expect("it is refused").1
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(axum::serve(listener, app).into_future());
        address
    }

    fn answer() -> Value {
        json!({"query": "x", "results": [{"title": "A", "url": "https://a.example/", "content": "about\n a",
                "publishedDate": "2026-12-01T00:00:00"}, {"title": "no page", "url": null}],
            "answers": [{"answer": "42", "url": null}], "infoboxes": [], "unresponsive_engines": [["google", "CAPTCHA"]]})
    }

    fn with(address: &str) -> WebSearch {
        WebSearch { address: Some(address.into()), ..Default::default() }
    }

    #[test]
    fn addresses_of_any_installation_are_understood() {
        for (text, clean) in [
            (" https://s.example/ ", "https://s.example"),
            ("http://nas.lan:8888", "http://nas.lan:8888"),
            ("https://a.example/searxng/", "https://a.example/searxng"),
            ("https://a.example/searxng/search?q=x&format=json", "https://a.example/searxng"),
        ] {
            assert_eq!(address(text).unwrap(), clean);
        }
        for bad in ["", "nas.lan:8888", "file:///etc", "https://me:key@a.example"] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn logins_become_headers() {
        let text = |secret: &str| {
            let (name, value) = header(secret).unwrap();
            format!("{name}={}", value.to_str().unwrap())
        };
        assert_eq!(text("me:key"), "authorization=Basic bWU6a2V5");
        assert_eq!(text("abc"), "authorization=Bearer abc");
        assert_eq!(text("X-Key: a:b"), "x-key=a:b");
    }

    #[test]
    fn answers_are_read() {
        let found = from_json(&answer()).unwrap();
        assert_eq!(told(&found).unwrap(), "42\n\n1. A\nhttps://a.example/\n2026-12-01: about a");
        assert!(from_json(&json!({"error": "x"})).is_none());
        let nothing = Found { silent: vec!["google: CAPTCHA".into()], ..Default::default() };
        assert!(reason(told(&nothing)).contains("CAPTCHA"));
        assert!(told(&Found::default()).unwrap().contains("Nothing was found"));
    }

    #[test]
    fn pages_are_read() {
        let hits = from_page(PAGE).unwrap().hits;
        let first = Hit {
            title: "Tom & Jerry".into(),
            url: "https://a.example/?x=1&y=2".into(),
            about: "It's a cat <and> a mouse".into(),
        };
        let second = Hit { title: "B".into(), url: "https://b.example/".into(), about: String::new() };
        assert_eq!(hits, [first, second]);
        assert!(from_page("<html><form>Log in</form></html>").is_none());
    }

    #[tokio::test]
    async fn every_kind_of_installation_answers() {
        // Below a path, with a login, and JSON is allowed.
        let json = async |headers: HeaderMap, Query(query): Query<Vec<(String, String)>>| {
            if headers.get("authorization").is_none_or(|key| key != "Basic bWU6a2V5") {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            assert_eq!(query, [("q".into(), "a & b".into()), ("format".into(), "json".into())]);
            Json(answer()).into_response()
        };
        let place = format!("{}/searxng", serve(Router::new().route("/searxng/search", routing::get(json))).await);
        assert_eq!(search(&place, Some("me:key"), "a & b").await.unwrap().hits.len(), 1);
        assert!(reason(search(&place, None, "x").await).contains("login"));
        // As it is set up at first.
        let page = async |Query(query): Query<Vec<(String, String)>>| {
            if query.iter().any(|(name, _)| name == "format") {
                StatusCode::FORBIDDEN.into_response()
            } else {
                Html(PAGE).into_response()
            }
        };
        let place = serve(Router::new().route("/search", routing::get(page))).await;
        assert_eq!(search(&place, None, "x").await.unwrap().hits.len(), 2);
        // What is wrong is said.
        let with = async |answer: fn() -> Response| {
            let app = Router::new().route("/search", routing::get(move || async move { answer() }));
            reason(search(&serve(app).await, None, "x").await)
        };
        assert!(with(|| StatusCode::TOO_MANY_REQUESTS.into_response()).await.contains("limiter"));
        assert!(with(|| StatusCode::FORBIDDEN.into_response()).await.contains("login"));
        assert!(with(|| Html("<form>Log in</form>").into_response()).await.contains("not SearXNG"));
        let moved = with(|| Redirect::to("https://b.example/search?q=x").into_response()).await;
        assert!(moved.ends_with("https://b.example/search"));
        assert!(reason(search(&serve(Router::new()).await, None, "x").await).contains("no SearXNG"));
        assert!(reason(search("http://127.0.0.1:1", None, "x").await).contains("not reachable"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_first_choice_stays() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Browser, None);
        let account = |agent, there: bool| {
            let state = if there { Account::LoggedIn { name: "me".into(), plan: "pro".into() } } else { Account::LoggedOut };
            hub.reports.send_modify(|reports| drop(reports.accounts.insert(agent, state)));
        };
        // Nobody is there yet, so nothing is decided.
        assert_eq!(hub.settle_search().unwrap(), SearchWith::Searxng);
        account(Agent::Codex, true);
        assert_eq!(hub.search_view().unwrap().with, SearchWith::Codex);
        assert_eq!(hub.settle_search().unwrap(), SearchWith::Codex);
        account(Agent::Claude, true);
        account(Agent::Codex, false);
        assert_eq!(hub.settle_search().unwrap(), SearchWith::Codex);
        assert!(reason(hub.save_search(&who, WebSearch::default(), None)).contains("enter the address"));
        hub.save_search(&who, WebSearch { with: SearchWith::Claude, ..Default::default() }, None).unwrap();
        assert_eq!(hub.settle_search().unwrap(), SearchWith::Claude);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_search_goes_only_where_the_owner_wants() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Browser, None);
        let agent = Caller { kind: AccessKind::Mcp, ..who.clone() };
        assert!(hub.save_search(&agent, with("http://a.example"), None).is_err());
        assert!(hub.test_search(&agent, &with("http://a.example"), None).await.is_err());
        assert!(crate::client::overview(&hub, &agent).unwrap().search.is_none());
        hub.save_search(&who, with("http://a.example/"), Some("me:key".into())).unwrap();
        let seen = crate::client::overview(&hub, &who).unwrap().search.unwrap();
        assert_eq!(seen, WebSearch { secret: true, ..with("http://a.example") });
        // The key does not follow to another address, and another address needs the passkey.
        assert!(reason(hub.save_search(&who, with("http://b.example"), None)).contains("enter the key again"));
        assert!(reason(hub.test_search(&who, &with("http://b.example"), None).await).contains("enter the key again"));
        hub.db.age_proof(&who.key);
        let moved = hub.save_search(&who, with("http://b.example"), Some("x".into()));
        assert_eq!(reason(moved), maisbot_protocol::PROOF_NEEDED);
        hub.save_search(&who, WebSearch { with: SearchWith::Codex, ..seen.clone() }, None).unwrap();
        assert_eq!(hub.search_view().unwrap(), WebSearch { with: SearchWith::Codex, ..seen });
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agents_search_only_if_they_may() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Browser, None);
        let place = serve(Router::new().route("/search", routing::get(async || Json(answer())))).await;
        let session = hub.db.create_session(&hub.db.chats(&who.user).unwrap(), "x", None, None).unwrap();
        let none = hub.search_for(&session, "x").await;
        assert!(none.failed && none.content.contains("no web search is set up"), "{}", none.content);
        hub.save_search(&who, with(&place), None).unwrap();
        assert_eq!(hub.test_search(&who, &with(&place), None).await.unwrap(), 1);
        let found = hub.search_for(&session, "x").await;
        assert!(!found.failed && found.content.contains("https://a.example/"), "{}", found.content);
        hub.db.switch(&session, WEB, Some(false)).unwrap();
        assert!(hub.search_for(&session, "x").await.failed);
    }
}
