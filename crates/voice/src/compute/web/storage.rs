//! Keeps unpacked model files in the browser, so that they are downloaded only once.

use js_sys::Array;
use serde::{Deserialize, Serialize};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, Cache, CacheStorage, Response};

use super::files::slice;
use super::{scope, text_of};

/// The storage of the voices. Raise the number when a model file changes, older storages are
/// deleted.
pub(crate) const VOICE: &str = "maisbot-voice-1";
/// The storage of the recognition. The number works in the same way.
pub(crate) const HEARING: &str = "maisbot-hearing-1";
/// Bytes per entry. Some browsers refuse entries from about 256 MB.
const PART: usize = 128 << 20;

/// Describes a stored file. Written last, so a file without it is incomplete.
#[derive(Serialize, Deserialize)]
struct Info {
    parts: usize,
    size: usize,
}

/// The browser's storage, or nothing where the browser offers none (private windows, no HTTPS).
pub(super) struct Storage(Option<Cache>);

impl Storage {
    /// Opens a storage and removes its older versions.
    pub(super) async fn open(name: &str) -> Self {
        Self(open(name).await.ok())
    }

    /// Returns a stored file if it is complete.
    pub(super) async fn get(&self, url: &str) -> Option<Blob> {
        let cache = self.0.as_ref()?;
        let info = JsFuture::from(entry(cache, &key(url, "info")).await?.text().ok()?);
        let info: Info = serde_json::from_str(&info.await.ok()?.as_string()?).ok()?;
        let parts = Array::new();
        for part in 0..info.parts {
            let response = entry(cache, &key(url, &part.to_string())).await?;
            parts.push(&JsFuture::from(response.blob().ok()?).await.ok()?);
        }
        let file = Blob::new_with_blob_sequence(&parts).ok()?;
        (file.size() as usize == info.size).then_some(file)
    }

    /// Stores a file. An incomplete one is removed again.
    pub(super) async fn put(&self, url: &str, file: &Blob) -> Result<(), String> {
        let Some(cache) = &self.0 else {
            return Err("this browser has no storage here".into());
        };
        let info = Info { parts: (file.size() as usize).div_ceil(PART), size: file.size() as usize };
        let result = put(cache, url, file, &info).await;
        if result.is_err() {
            for part in 0..info.parts {
                let _ = JsFuture::from(cache.delete_with_str(&key(url, &part.to_string()))).await;
            }
        }
        result
    }
}

/// Opens the storage `name`.
async fn open(name: &str) -> Result<Cache, JsValue> {
    // Missing without HTTPS, which the generated binding does not expect.
    let caches = js_sys::Reflect::get(&scope(), &"caches".into())?;
    let caches: CacheStorage = caches.dyn_into()?;
    let family = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let names: Array = JsFuture::from(caches.keys()).await?.unchecked_into();
    for other in names.iter().filter_map(|other| other.as_string()) {
        if other.starts_with(family) && other != name {
            JsFuture::from(caches.delete(&other)).await?;
        }
    }
    Ok(JsFuture::from(caches.open(name)).await?.unchecked_into())
}

/// Writes a file in parts.
async fn put(cache: &Cache, url: &str, file: &Blob, info: &Info) -> Result<(), String> {
    let text = |error: JsValue| text_of(&error);
    for part in 0..info.parts {
        let start = part * PART;
        let bytes = slice(file, start, (start + PART).min(info.size))?;
        let response = Response::new_with_opt_blob(Some(&bytes)).map_err(text)?;
        let stored = cache.put_with_str(&key(url, &part.to_string()), &response);
        JsFuture::from(stored).await.map_err(text)?;
    }
    let info = serde_json::to_string(info).map_err(|error| error.to_string())?;
    let response = Response::new_with_opt_str(Some(&info)).map_err(text)?;
    let stored = cache.put_with_str(&key(url, "info"), &response);
    JsFuture::from(stored).await.map_err(text).map(drop)
}

/// The address under which a part of a file is stored.
fn key(url: &str, part: &str) -> String {
    format!("{url}?part={part}")
}

/// Looks up an entry.
async fn entry(cache: &Cache, key: &str) -> Option<Response> {
    let found = JsFuture::from(cache.match_with_str(key)).await.ok()?;
    found.dyn_into().ok()
}
