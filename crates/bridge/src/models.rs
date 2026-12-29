//! Stands between Codex and the user's own model servers. Most of these only know plain functions, while Codex groups
//! the tools of the hub under a common name; servers silently drop such groups. The key also stays out of Codex.
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, State},
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::stream;
use maisbot_protocol::ModelServer;
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// A long chat with pictures.
const BODY: usize = 64 * 1024 * 1024;

/// Inputs for asking the user to leave the sandbox. In Maisbot the VM is the sandbox and nobody can leave it, so
/// Codex always refuses. Small models use them anyway and then try the same command again and again.
const ASKING: [&str; 3] = ["sandbox_permissions", "justification", "prefix_rule"];

#[derive(Clone)]
pub struct Models {
    address: String,
    http: reqwest::Client,
    /// By a random part of the address, so that nobody else on this machine can use them.
    servers: Arc<Mutex<HashMap<String, ModelServer>>>,
}

/// The group and the name of a tool by the name that the server gets.
type Names = HashMap<String, (String, String)>;

impl Models {
    pub async fn new() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("http://{}", listener.local_addr()?);
        // A redirect could carry the key to somebody else.
        let http =
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).connect_timeout(Duration::from_secs(10));
        let models = Self { address, http: http.build()?, servers: Default::default() };
        let app = Router::new().route("/{secret}/responses", post(forward)).layer(DefaultBodyLimit::max(BODY));
        let app = app.with_state(models.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(models)
    }

    /// The address that Codex uses for a server.
    pub fn open(&self, server: &ModelServer) -> String {
        let mut servers = self.servers.lock().unwrap();
        let known = servers.iter().find(|(_, known)| *known == server).map(|(secret, _)| secret.clone());
        let secret = known.unwrap_or_else(|| {
            let secret: String = rand::random::<[u8; 32]>().iter().map(|byte| format!("{byte:02x}")).collect();
            servers.insert(secret.clone(), server.clone());
            secret
        });
        format!("{}/{secret}", self.address)
    }
}

/// One name from group and tool, at most 64 characters as most servers want it.
fn flat(group: &str, name: &str, names: &Names) -> String {
    let full = format!("{}__{name}", group.trim_end_matches('_'));
    let short: String = full.chars().take(64).collect();
    let mut tries = std::iter::once(short.clone()).chain((2..).map(|n| {
        let end = format!("_{n}");
        short.chars().take(64 - end.len()).chain(end.chars()).collect()
    }));
    let same = |place: &(String, String)| (place.0.as_str(), place.1.as_str()) == (group, name);
    tries.find(|name| names.get(name).is_none_or(same)).expect("endless")
}

/// Makes plain functions of all tools, also in the earlier calls of the chat.
fn simplify(request: &mut Value) -> Names {
    let mut names = Names::new();
    let mut tools = Vec::new();
    for tool in request["tools"].as_array_mut().map(std::mem::take).unwrap_or_default() {
        match tool["type"].as_str() {
            Some("function") => {
                let mut tool = tool;
                if let Some(inputs) = tool.pointer_mut("/parameters/properties").and_then(Value::as_object_mut) {
                    ASKING.iter().for_each(|name| drop(inputs.remove(*name)));
                }
                tools.push(tool);
            }
            Some("namespace") => {
                let group = tool["name"].as_str().unwrap_or_default();
                for inner in tool["tools"].as_array().into_iter().flatten().filter(|inner| inner["type"] == "function") {
                    let name = inner["name"].as_str().unwrap_or_default();
                    let flat = flat(group, name, &names);
                    names.insert(flat.clone(), (group.into(), name.into()));
                    let mut inner = inner.clone();
                    inner["name"] = json!(flat);
                    tools.push(inner);
                }
            }
            // Work of the provider, such as a web search.
            _ => {}
        }
    }
    request["tools"] = json!(tools);
    for item in request["input"].as_array_mut().into_iter().flatten().filter(|item| item["type"] == "function_call") {
        if let Some(group) = item["namespace"].as_str() {
            item["name"] = json!(flat(group, item["name"].as_str().unwrap_or_default(), &names));
        }
        item.as_object_mut().map(|item| item.remove("namespace"));
    }
    // Only for the provider of Codex; it tells about this installation.
    request.as_object_mut().map(|request| request.remove("client_metadata"));
    names
}

/// Gives the calls in an answer their groups back.
fn restore(value: &mut Value, names: &Names) {
    match value {
        Value::Object(object) => {
            if object.get("type").is_some_and(|kind| kind == "function_call")
                && let Some((group, name)) = object.get("name").and_then(Value::as_str).and_then(|name| names.get(name))
            {
                object.insert("namespace".into(), json!(group));
                object.insert("name".into(), json!(name));
            }
            object.values_mut().for_each(|value| restore(value, names));
        }
        Value::Array(list) => list.iter_mut().for_each(|value| restore(value, names)),
        _ => {}
    }
}

/// One line of the answer.
fn line(line: &[u8], names: &Names) -> Vec<u8> {
    let Some(data) = line.strip_prefix(b"data:") else { return line.to_vec() };
    let Ok(mut event) = serde_json::from_slice::<Value>(data) else { return line.to_vec() };
    restore(&mut event, names);
    format!("data: {event}\n").into_bytes()
}

async fn forward(State(models): State<Models>, Path(secret): Path<String>, Json(mut request): Json<Value>) -> Response {
    let server = models.servers.lock().unwrap().get(&secret).cloned();
    let Some(server) = server else { return StatusCode::NOT_FOUND.into_response() };
    let names = simplify(&mut request);
    let mut call = models.http.post(format!("{}/responses", server.address));
    call = call.header(CONTENT_TYPE, "application/json").body(request.to_string());
    if let Some(key) = &server.key {
        call = call.bearer_auth(key);
    }
    let answer = match call.send().await {
        Ok(answer) => answer,
        Err(error) => {
            tracing::warn!("model server {}: {error}", server.name);
            let message = format!("the server of {} is not reachable", server.name);
            return (StatusCode::BAD_GATEWAY, Json(json!({"error": {"message": message}}))).into_response();
        }
    };
    let status = answer.status();
    let kind = answer.headers().get(CONTENT_TYPE).cloned();
    let lines = stream::unfold((answer, Vec::new(), names, false), |(mut answer, mut rest, names, ended)| async move {
        if ended {
            return None;
        }
        match answer.chunk().await {
            Ok(Some(chunk)) => {
                rest.extend_from_slice(&chunk);
                let complete = rest.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
                let done: Vec<u8> = rest.drain(..complete).collect();
                let out = done.split_inclusive(|byte| *byte == b'\n').flat_map(|part| line(part, &names)).collect::<Vec<_>>();
                Some((Ok::<_, Infallible>(out), (answer, rest, names, false)))
            }
            // Codex notices itself if the end is missing.
            _ => Some((Ok(line(&rest, &names)), (answer, Vec::new(), names, true))),
        }
    });
    let mut response = (status, Body::from_stream(lines)).into_response();
    if let Some(kind) = kind {
        response.headers_mut().insert(CONTENT_TYPE, kind);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_become_functions_and_come_back() {
        let long = "x".repeat(70);
        let mut request = json!({"client_metadata": {"a": 1}, "tools": [
            {"type": "function", "name": "exec_command", "parameters": {"properties": {"cmd": {}, "justification": {}}}},
            {"type": "web_search"},
            {"type": "namespace", "name": "mcp__hub", "tools": [
                {"type": "function", "name": "check"},
                {"type": "function", "name": format!("{long}1")},
                {"type": "function", "name": format!("{long}2")},
            ]},
        ], "input": [{"type": "function_call", "name": "check", "namespace": "mcp__hub", "arguments": "{}"}]});
        let names = simplify(&mut request);
        let sent: Vec<_> = request["tools"].as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert_eq!(sent[..2], ["exec_command", "mcp__hub__check"]);
        assert!(sent.len() == 4 && sent[2] != sent[3] && sent.iter().all(|name| name.len() <= 64));
        assert_eq!(request["input"][0], json!({"type": "function_call", "name": "mcp__hub__check", "arguments": "{}"}));
        assert!(request["client_metadata"].is_null());
        assert_eq!(request["tools"][0]["parameters"]["properties"], json!({"cmd": {}}));

        let call = |name: &str| json!({"type": "x", "item": {"type": "function_call", "name": name}});
        let back = |name: &str| -> Value {
            let line = line(format!("data: {}\n", call(name)).as_bytes(), &names);
            serde_json::from_slice(line.strip_prefix(b"data: ").unwrap()).unwrap()
        };
        let found = back(sent[3]);
        assert_eq!((&found["item"]["namespace"], &found["item"]["name"]), (&json!("mcp__hub"), &json!(format!("{long}2"))));
        assert_eq!(back("exec_command"), call("exec_command"));
        assert_eq!(line(b"event: done\n", &names), b"event: done\n");
    }
}
