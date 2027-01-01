//! Finds out in the app whether both addresses of the hub lead to it. In a browser the page does this, see `index.html`.
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;
use tokio::time::timeout;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error, Message},
};

use crate::platform::{Problem, socket_url};

const PATIENCE: Duration = Duration::from_secs(8);

enum Answer {
    /// What arrived at the hub.
    Here(Value),
    /// Something answers, but not through a WebSocket. With the id of the hub if it is one.
    NoSocket(Option<String>),
    Nothing,
}

async fn ask(address: &str) -> Answer {
    let talk = async {
        let mut socket = match connect_async(socket_url(address, "/.maisbot/check")).await {
            Ok((socket, _)) => socket,
            Err(Error::Http(answer)) => {
                let id = answer.headers().get("x-maisbot-id").and_then(|id| id.to_str().ok());
                return Answer::NoSocket(id.map(Into::into));
            }
            Err(_) => return Answer::Nothing,
        };
        match socket.next().await {
            Some(Ok(Message::Text(text))) => serde_json::from_str(&text).map_or(Answer::NoSocket(None), Answer::Here),
            _ => Answer::NoSocket(None),
        }
    };
    timeout(PATIENCE, talk).await.unwrap_or(Answer::Nothing)
}

fn is_local(address: &str) -> bool {
    let host = address.split_once("://").map_or(address, |(_, rest)| rest).split(['/', ':']).next().unwrap_or_default();
    host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1"
}

/// The name without a port that is usual.
fn name(address: &str) -> &str {
    let host = address.split_once("://").map_or(address, |(_, rest)| rest);
    host.strip_suffix(":443").or_else(|| host.strip_suffix(":80")).unwrap_or(host)
}

/// Keys of texts, each with an address. Nothing if the hub does not say how it is set up.
pub async fn run(hub: &str) -> Option<Vec<Problem>> {
    let Answer::Here(here) = ask(hub).await else { return None };
    let url = here["url"].as_str()?;
    // The app itself may use another way to the hub, but names of one computer only lead there from that computer.
    if is_local(url) && !is_local(hub) {
        return Some(vec![("check_url".into(), url.into())]);
    }
    let mut problems = Vec::new();
    if here["forwarded"] == true && here["behind_proxy"] != true {
        problems.push(("check_proxy".into(), url.into()));
    }
    let Some(web) = here["web"].as_str() else {
        problems.push(("check_no_web".into(), url.into()));
        return Some(problems);
    };
    let problem = match ask(web).await {
        Answer::Nothing => "check_reach",
        Answer::NoSocket(id) if id.as_deref() == here["id"].as_str() => "check_sockets",
        Answer::NoSocket(_) => "check_other",
        Answer::Here(there) if there["id"] != here["id"] => "check_other",
        Answer::Here(there) if there["host"].as_str().map(name) != Some(name(web)) => "check_host",
        Answer::Here(_) => return Some(problems),
    };
    problems.push((problem.into(), web.into()));
    Some(problems)
}

#[cfg(test)]
mod tests {
    use futures_util::SinkExt;
    use serde_json::json;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    /// Answers through a WebSocket, or with this text instead.
    async fn server(answer: impl Fn(&str) -> Result<Value, &'static str> + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        let own = address.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                match answer(&own) {
                    Ok(answer) => {
                        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                        socket.send(Message::text(answer.to_string())).await.unwrap();
                    }
                    Err(head) => {
                        assert!(stream.read(&mut [0; 2048]).await.unwrap() > 0);
                        let answer = format!("HTTP/1.1 {head}\r\nContent-Length: 0\r\n\r\n");
                        stream.write_all(answer.as_bytes()).await.unwrap();
                    }
                }
            }
        });
        address
    }

    async fn found(web: Option<String>, more: Value) -> Vec<String> {
        let hub = server(move |own| {
            let mut answer = json!({"id": "a", "url": own, "web": web});
            answer.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            Ok(answer)
        });
        run(&hub.await).await.unwrap().into_iter().map(|(key, _)| key).collect()
    }

    #[tokio::test]
    async fn names_what_is_wrong() {
        let good = server(|own| Ok(json!({"id": "a", "host": name(own)}))).await;
        assert!(found(Some(good.clone()), json!({})).await.is_empty());
        assert_eq!(found(Some(good), json!({"forwarded": true})).await, ["check_proxy"]);
        assert_eq!(found(None, json!({"forwarded": true, "behind_proxy": true})).await, ["check_no_web"]);
        let web = [
            (server(|_| Ok(json!({"id": "a", "host": "localhost"}))).await, "check_host"),
            (server(|own| Ok(json!({"id": "b", "host": name(own)}))).await, "check_other"),
            (server(|_| Err("200 OK\r\nx-maisbot-id: a")).await, "check_sockets"),
            (server(|_| Err("404 Not Found")).await, "check_other"),
            ("http://localhost:1".into(), "check_reach"),
        ];
        for (web, problem) in web {
            assert_eq!(found(Some(web), json!({})).await, [problem]);
        }
        let old = server(|_| Err("404 Not Found")).await;
        assert_eq!(run(&old).await, None);
    }

    #[test]
    fn knows_names() {
        assert!(is_local("http://web.localhost:8470") && is_local("127.0.0.1:8470"));
        assert!(!is_local("https://localhost.example.com"));
        assert_eq!((name("https://a.b:443"), name("a.b:8443")), ("a.b", "a.b:8443"));
    }
}
