//! Asks model servers how many tokens a model can keep in mind there. That depends on the settings of the server, so what the
//! model could do elsewhere does not count. A server that has less than we think cuts off chats without a word.
use std::time::Duration;

use maisbot_protocol::ModelServer;
use reqwest::{Client, RequestBuilder, redirect::Policy};
use serde_json::{Value, json};

use crate::ais::{header, read};

/// Without an answer and without a setting.
pub const USUAL: u32 = 32_768;
/// With less, the instructions and tools alone fill much of it.
pub const LITTLE: u32 = 16_384;
pub const TOO_LITTLE: &str =
    "the model server gives this model little room; set a larger context there, for Ollama with OLLAMA_CONTEXT_LENGTH";
const TIME: Duration = Duration::from_secs(4);
/// Loading a large model from a slow disk.
const LOADING: Duration = Duration::from_secs(300);
/// What servers call it in their list of models: vLLM and SGLang, LM Studio, OpenRouter and others, Groq, Mistral.
const NAMES: [&str; 5] = ["loaded_context_length", "max_model_len", "context_length", "context_window", "max_context_length"];

struct Server<'a> {
    http: Client,
    server: &'a ModelServer,
}

/// The setting of the user is an upper limit, so a small one saves memory and time.
pub fn agree(setting: Option<u32>, found: Option<u32>) -> u32 {
    match (setting, found) {
        (Some(setting), Some(found)) => setting.min(found),
        (one, other) => one.or(other).unwrap_or(USUAL),
    }
}

/// Nothing if the server does not tell it.
pub async fn ask(server: &ModelServer, model: &str) -> Option<u32> {
    // A redirect could carry the key to somebody else.
    let http = Client::builder().redirect(Policy::none()).connect_timeout(TIME).build().ok()?;
    let this = Server { http, server };
    let listed = this.get(&format!("{}/models", server.address)).await;
    let entry = listed.as_ref().and_then(|list| list["data"].as_array()?.iter().find(|one| one["id"] == model));
    if let Some(count) = entry.and_then(told) {
        return Some(count);
    }
    // The other ways lie next to the OpenAI interface.
    let root = server.address.strip_suffix("/v1")?;
    let (running, props, studio) = (format!("{root}/api/ps"), format!("{root}/props"), format!("{root}/api/v0/models"));
    let (running, props, studio) = tokio::join!(this.get(&running), this.get(&props), this.get(&studio));
    if let Some(running) = running.filter(|running| running["models"].is_array()) {
        return this.ollama(root, model, running).await;
    }
    if let Some(count) = props.and_then(|props| count(&props["default_generation_settings"]["n_ctx"])) {
        return Some(count);
    }
    // One that is not loaded only says what it could have.
    count(&studio?["data"].as_array()?.iter().find(|one| one["id"] == model)?["loaded_context_length"])
}

fn count(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|count| u32::try_from(count).ok()).filter(|count| *count >= 1024)
}

fn told(entry: &Value) -> Option<u32> {
    NAMES.iter().find_map(|name| count(&entry[name]))
}

impl Server<'_> {
    async fn send(&self, request: RequestBuilder, time: Duration) -> Option<Value> {
        let key = self.server.key.as_deref().and_then(|key| header(key).ok());
        let request = key.into_iter().fold(request, |request, key| request.header("authorization", key));
        let work = async {
            let answer = request.send().await.ok().filter(|answer| answer.status().is_success())?;
            serde_json::from_slice(&read(answer).await.ok()?).ok()
        };
        tokio::time::timeout(time, work).await.ok()?
    }

    async fn get(&self, address: &str) -> Option<Value> {
        self.send(self.http.get(address), TIME).await
    }

    /// Ollama decides when it loads a model, for example by the memory that is free.
    async fn ollama(&self, root: &str, model: &str, running: Value) -> Option<u32> {
        let full = if model.contains(':') { model.to_owned() } else { format!("{model}:latest") };
        let find = |running: &Value| {
            let mut models = running["models"].as_array()?.iter();
            count(&models.find(|one| one["name"] == *full)?["context_length"])
        };
        if let Some(count) = find(&running) {
            return Some(count);
        }
        // Without a prompt it only loads the model, which the message needs anyway.
        let load = self.http.post(format!("{root}/api/generate")).json(&json!({"model": model, "stream": false}));
        self.send(load, LOADING).await?;
        find(&self.get(&format!("{root}/api/ps")).await?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use axum::{Json, Router, routing};

    use super::*;

    async fn asked(app: Router, model: &str) -> Option<u32> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        ask(&ModelServer { name: "Keller".into(), address, key: None, context: None }, model).await
    }

    fn says(path: &str, answer: Value) -> Router {
        Router::new().route(path, routing::get(move || async move { Json(answer) }))
    }

    #[test]
    fn the_smaller_one_counts() {
        assert_eq!(agree(Some(32_768), Some(4096)), 4096);
        assert_eq!(agree(Some(16_000), Some(262_144)), 16_000);
        assert_eq!((agree(None, Some(8192)), agree(Some(8192), None), agree(None, None)), (8192, 8192, USUAL));
    }

    #[tokio::test]
    async fn ollama_loads_the_model_first() {
        let loaded = Arc::new(AtomicBool::new(false));
        let (load, known) = (loaded.clone(), loaded.clone());
        let running = move || {
            let models =
                if known.load(Ordering::SeqCst) { json!([{"name": "qwen3:latest", "context_length": 20000}]) } else { json!([]) };
            async move { Json(json!({"models": models})) }
        };
        let generate = move |Json(body): Json<Value>| {
            load.store(body["model"] == "qwen3" && body["prompt"].is_null(), Ordering::SeqCst);
            async { Json(json!({"done": true})) }
        };
        let list = says("/v1/models", json!({"data": [{"id": "qwen3"}]}));
        let app = list.route("/api/ps", routing::get(running)).route("/api/generate", routing::post(generate));
        assert_eq!(asked(app, "qwen3").await, Some(20_000));
        assert!(loaded.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn other_servers_tell_it_in_their_own_way() {
        let vllm = says("/v1/models", json!({"data": [{"id": "a", "max_model_len": 5000}, {"id": "b", "max_model_len": 40960}]}));
        assert_eq!(asked(vllm, "b").await, Some(40_960));
        // What the model was trained with is not what the server gives it.
        let llama = says("/v1/models", json!({"data": [{"id": "a", "meta": {"n_ctx_train": 262144}}]}))
            .merge(says("/props", json!({"default_generation_settings": {"n_ctx": 8192}})));
        assert_eq!(asked(llama, "a").await, Some(8192));
        let studio =
            |entry| says("/v1/models", json!({"data": [{"id": "a"}]})).merge(says("/api/v0/models", json!({"data": [entry]})));
        let on = json!({"id": "a", "max_context_length": 131072, "loaded_context_length": 12000});
        assert_eq!(asked(studio(on), "a").await, Some(12_000));
        assert_eq!(asked(studio(json!({"id": "a", "max_context_length": 131072})), "a").await, None);
        assert_eq!(asked(Router::new(), "a").await, None);
    }
}
