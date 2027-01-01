//! Helps the interface to find out whether both addresses lead here. It asks for this through each of them.
use std::sync::{Arc, LazyLock};

use axum::{
    Json,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, rejection::WebSocketUpgradeRejection},
    },
    http::{
        HeaderMap,
        header::{ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, HOST},
    },
    response::{IntoResponse, Response},
};
use serde_json::json;

use crate::{Hub, random_code};

pub const PATH: &str = "/.maisbot/check";

/// The app only tries WebSockets. This tells it who answered if they do not get through.
const ID_HEADER: &str = "x-maisbot-id";

/// Tells this server from others that may answer.
static ID: LazyLock<String> = LazyLock::new(random_code);

/// What arrives here of a request, also through a WebSocket. Nothing of it is secret.
pub async fn serve(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let answer = json!({
        "id": *ID,
        "host": headers.get(HOST).and_then(|host| host.to_str().ok()),
        "forwarded": headers.contains_key("x-forwarded-for"),
        "url": hub.auth.origin(),
        "web": hub.auth.web(),
        "behind_proxy": hub.auth.behind_proxy(),
    });
    if let Ok(upgrade) = upgrade {
        return upgrade.on_upgrade(async move |mut socket| drop(socket.send(Message::text(answer.to_string())).await));
    }
    // The interface in a browser comes from the first address and also asks the second one.
    ([(ACCESS_CONTROL_ALLOW_ORIGIN, hub.auth.origin()), (CACHE_CONTROL, "no-store")], [(ID_HEADER, ID.as_str())], Json(answer))
        .into_response()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::PATH;

    #[tokio::test(flavor = "multi_thread")]
    async fn tells_how_a_request_arrives() {
        let (address, _hub) = crate::tests::start().await;
        let ask = reqwest::Client::new().get(format!("http://{address}{PATH}"));
        let answer = ask.header("host", "web.localhost:8470").header("x-forwarded-for", "1.1.1.1").send().await.unwrap();
        assert_eq!(answer.headers()["access-control-allow-origin"], "http://localhost:8470");
        let id = answer.headers()["x-maisbot-id"].to_str().unwrap().to_owned();
        let answer: Value = answer.json().await.unwrap();
        assert_eq!(answer["id"], id);
        assert_eq!((&answer["host"], &answer["forwarded"]), (&json!("web.localhost:8470"), &json!(true)));
        assert_eq!((&answer["web"], &answer["behind_proxy"]), (&json!("http://web.localhost:8470"), &json!(false)));
    }
}
