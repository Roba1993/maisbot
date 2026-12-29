//! Downloads model files.
//!
//! The files stay `Blob`s, which the browser can keep on disk. The memory of WebAssembly could
//! never be given back, and the recognition alone unpacks to 360 MB.

use std::cell::{Cell, RefCell};

use futures::future::join_all;
use js_sys::{Array, Reflect, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, ReadableStream, ReadableStreamDefaultReader, RequestCache, RequestInit, Response};

use super::storage::Storage;
use super::{File, now, post, scope, text_of};
use crate::compute::{Source, sizes};
use crate::protocol::{FromWorker, Model};

/// Milliseconds between two progress reports.
const REPORT_EVERY: f64 = 150.0;
/// Bytes collected before they are handed to the browser as a blob.
const COLLECT: u32 = 4 << 20;
/// Bytes copied to WebAssembly at a time.
const COPY: usize = 16 << 20;

/// Loads files from the browser's storage or the web server, where they lie in the folder `base`.
pub(crate) async fn load<const N: usize>(
    storage: &str,
    model: Model,
    source: &Source,
    names: &[String; N],
) -> Result<[File; N], String> {
    let base = &source.models_url;
    let storage = Storage::open(storage).await;
    let progress = Progress::new(model, N);
    let files = join_all(names.iter().map(|name| file(&storage, base, name, &progress))).await;
    let files = files.into_iter().map(|file| file.map(File)).collect::<Result<Vec<_>, _>>()?;
    files.try_into().map_err(|_| "files were lost while loading".into())
}

/// Copies a file into WebAssembly.
pub(crate) async fn bytes(File(file): &File) -> Result<Vec<u8>, String> {
    let size = file.size() as usize;
    let mut bytes = Vec::with_capacity(size);
    for start in (0..size).step_by(COPY) {
        let end = (start + COPY).min(size);
        let part = slice(file, start, end)?;
        let part = JsFuture::from(part.array_buffer()).await.map_err(|error| text_of(&error))?;
        bytes.extend_from_slice(&Uint8Array::new(&part).to_vec());
    }
    Ok(bytes)
}

/// A part of a file, without copying it.
pub(super) fn slice(file: &Blob, start: usize, end: usize) -> Result<Blob, String> {
    file.slice_with_f64_and_f64(start as f64, end as f64).map_err(|error| text_of(&error))
}

/// Adds up the downloads of a model.
struct Progress {
    model: Model,
    /// Files whose size is not known yet.
    unknown: Cell<usize>,
    loaded: Cell<f64>,
    total: Cell<f64>,
    reported: Cell<f64>,
}

impl Progress {
    /// Starts for a number of files.
    fn new(model: Model, files: usize) -> Self {
        Self { model, unknown: Cell::new(files), loaded: Cell::new(0.0), total: Cell::new(0.0), reported: Cell::new(0.0) }
    }

    /// Adds the size of a file, zero if nothing has to be downloaded.
    fn expect(&self, size: f64) {
        self.unknown.set(self.unknown.get() - 1);
        self.total.set(self.total.get() + size);
    }

    /// Adds downloaded bytes and reports now and then.
    fn add(&self, size: f64) {
        let total = self.total.get();
        let mut loaded = self.loaded.get() + size;
        self.loaded.set(loaded);
        // Shares of a packed size do not add up exactly.
        if total - loaded < 1.0 {
            loaded = total;
        }
        let due = now() - self.reported.get() > REPORT_EVERY || loaded >= total;
        if self.unknown.get() == 0 && total > 0.0 && due {
            self.reported.set(now());
            post(&FromWorker::Progress { model: self.model, loaded, total });
        }
    }
}

/// Loads one file.
async fn file(storage: &Storage, base: &str, name: &str, progress: &Progress) -> Result<Blob, String> {
    let size = sizes::size(name)?;
    let url = &format!("{base}/{name}");
    if let Some(stored) = storage.get(url).await {
        progress.expect(0.0);
        return Ok(stored);
    }
    let file = download(url, f64::from(size), progress).await.map_err(|reason| format!("Download failed ({reason}): {url}"))?;
    if let Err(error) = storage.put(url, &file).await {
        let text = format!("{url} could not be stored and will be downloaded again: {error}");
        post(&FromWorker::Note { text });
        return Ok(file);
    }
    // The stored file need not stay in memory.
    Ok(storage.get(url).await.unwrap_or(file))
}

/// Downloads a file, which is only published packed. The browser unpacks it. The size reveals an
/// incomplete one.
async fn download(url: &str, size: f64, progress: &Progress) -> Result<Blob, String> {
    let text = |error: JsValue| text_of(&error);
    // The unpacked file is stored here, a second copy in the browser's cache only takes space.
    let options = RequestInit::new();
    options.set_cache(RequestCache::NoStore);
    let response: Response =
        JsFuture::from(scope().fetch_with_str_and_init(&format!("{url}.br"), &options)).await.map_err(text)?.unchecked_into();
    if !response.ok() {
        return Err(format!("HTTP {}", response.status()));
    }
    let packed = response.headers().get("content-length").ok().flatten();
    let packed = packed.and_then(|packed| packed.parse().ok()).unwrap_or(size);
    progress.expect(packed);

    // Rust only has to hold on to the pieces.
    let (parts, fresh, waiting) = (Array::new(), RefCell::new(Array::new()), Cell::new(0));
    let body = response.body().ok_or("empty")?;
    let collect = each(&body, async |bytes| {
        progress.add(f64::from(bytes.length()) / size * packed);
        waiting.set(waiting.get() + bytes.length());
        fresh.borrow().push(&bytes);
        if waiting.get() >= COLLECT {
            waiting.set(0);
            let part = Blob::new_with_u8_array_sequence(&fresh.replace(Array::new()))?;
            parts.push(&part);
        }
        Ok(())
    });
    collect.await.map_err(text)?;
    let last = Blob::new_with_u8_array_sequence(&fresh.take()).map_err(text)?;
    parts.push(&last);
    let file = Blob::new_with_blob_sequence(&parts).map_err(text)?;
    if file.size() != size {
        return Err(format!("{} instead of {size} bytes", file.size()));
    }
    Ok(file)
}

/// Passes on every piece of a stream.
async fn each(stream: &ReadableStream, mut handle: impl AsyncFnMut(Uint8Array) -> Result<(), JsValue>) -> Result<(), JsValue> {
    let reader: ReadableStreamDefaultReader = stream.get_reader().unchecked_into();
    loop {
        let piece = JsFuture::from(reader.read()).await?;
        match Reflect::get(&piece, &"value".into())?.dyn_into::<Uint8Array>() {
            Ok(bytes) => handle(bytes).await?,
            Err(_) => return Ok(()),
        }
    }
}
