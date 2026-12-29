//! Hands out the voice models. The hub loads each file once, when somebody needs it for the first time,
//! so browsers and apps only ever talk to the hub. What is said never leaves the device of the user.
use std::{
    collections::HashMap,
    io,
    path::{Path as FilePath, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt, AsyncWriteExt},
    sync::watch,
};

use crate::{ApiError, Hub};

/// Every file with its checksum. No other file is loaded or handed out.
const SUMS: &str = include_str!("../../voice/models.sha256");
/// Where the files come from, unless `MAISBOT_VOICE_URL` says otherwise.
const SOURCE: &str = "https://blob.exolynk.com/voice";
const PART: u64 = 256 * 1024;

pub struct Models {
    /// Nothing if the voice is turned off.
    source: Option<String>,
    folder: PathBuf,
    /// Downloads in progress.
    loading: Mutex<HashMap<&'static str, watch::Receiver<Progress>>>,
}

/// How far a download is.
#[derive(Clone, Default)]
struct Progress {
    /// Known once the source has answered.
    size: Option<u64>,
    /// Bytes that may be read. The last one only after the checksum was right.
    ready: u64,
    failed: Option<Arc<str>>,
}

/// A file on its way to a client.
struct Reading {
    file: File,
    at: u64,
    size: u64,
    /// Missing if the file is complete.
    progress: Option<watch::Receiver<Progress>>,
}

fn known(name: &str) -> Option<(&'static str, &'static str)> {
    let all = SUMS.lines().filter_map(|line| line.split_once("  "));
    all.map(|(sum, file)| (file, sum)).find(|(file, _)| *file == name)
}

impl Models {
    pub fn new(folder: PathBuf, source: Option<String>) -> Self {
        let source = source.unwrap_or_else(|| SOURCE.into()).trim_end_matches('/').to_owned();
        Self { source: Some(source).filter(|source| !source.is_empty()), folder, loading: Mutex::default() }
    }

    async fn open(self: &Arc<Self>, name: &str) -> Result<Reading> {
        let (name, sum) = known(name).context("there is no such file")?;
        let source = self.source.clone().context("the voice is turned off on this server")?;
        let path = self.folder.join(name);
        if let Ok(file) = File::open(&path).await {
            let size = file.metadata().await?.len();
            return Ok(Reading { file, at: 0, size, progress: None });
        }
        let mut progress = {
            let mut loading = self.loading.lock().unwrap();
            loading.entry(name).or_insert_with(|| {
                let (send, progress) = watch::channel(Progress::default());
                let models = self.clone();
                // Goes on even if the client leaves, the next one will need the file too.
                tokio::spawn(async move {
                    let result = load(&format!("{source}/{name}"), sum, &path, &send).await;
                    models.loading.lock().unwrap().remove(name);
                    if let Err(error) = result {
                        tracing::warn!("voice model {name}: {error:#}");
                        fs::remove_file(part(&path)).await.ok();
                        send.send_modify(|progress| progress.failed = Some(format!("{error:#}").into()));
                    }
                });
                progress
            });
            loading[name].clone()
        };
        let size = {
            let started = progress.wait_for(|progress| progress.size.is_some() || progress.failed.is_some()).await?;
            if let Some(error) = &started.failed {
                bail!("{error}");
            }
            started.size.context("no size")?
        };
        let path = self.folder.join(name);
        // It may have become complete in the meantime.
        let file = match File::open(part(&path)).await {
            Ok(file) => file,
            Err(_) => File::open(&path).await?,
        };
        Ok(Reading { file, at: 0, size, progress: Some(progress) })
    }
}

impl Reading {
    /// The next piece, or nothing at the end.
    async fn next(&mut self) -> io::Result<Option<Bytes>> {
        let ready = match &mut self.progress {
            None => self.size,
            Some(progress) => {
                let at = self.at;
                let state = progress.wait_for(|state| state.ready > at || state.ready == self.size || state.failed.is_some());
                let state = state.await.map_err(io::Error::other)?;
                if let Some(error) = &state.failed {
                    return Err(io::Error::other(error.to_string()));
                }
                state.ready
            }
        };
        if self.at >= self.size {
            return Ok(None);
        }
        let mut piece = vec![0; (ready - self.at).min(PART) as usize];
        self.file.read_exact(&mut piece).await?;
        self.at += piece.len() as u64;
        Ok(Some(piece.into()))
    }
}

/// Where a file is until it is complete.
fn part(path: &FilePath) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".part");
    name.into()
}

/// Loads a file from the source and checks it.
async fn load(url: &str, sum: &str, path: &FilePath, progress: &watch::Sender<Progress>) -> Result<()> {
    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).read_timeout(Duration::from_secs(30));
    // The clients unpack the files.
    let answer = client.no_brotli().build()?.get(url).send().await;
    let mut answer = answer.and_then(reqwest::Response::error_for_status).map_err(reqwest::Error::without_url)?;
    let size = answer.content_length().filter(|size| *size > 0).context("the source does not tell the size")?;
    fs::create_dir_all(path.parent().context("no folder")?).await?;
    let mut file = File::create(part(path)).await?;
    progress.send_modify(|progress| progress.size = Some(size));
    let (mut hash, mut written) = (Sha256::new(), 0);
    while let Some(piece) = answer.chunk().await.map_err(reqwest::Error::without_url)? {
        hash.update(&piece);
        file.write_all(&piece).await?;
        // Others only see what has really been written.
        file.flush().await?;
        written += piece.len() as u64;
        ensure!(written <= size, "the source sent too much");
        progress.send_modify(|progress| progress.ready = written.min(size - 1));
    }
    let found: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    ensure!(found == sum, "wrong checksum");
    file.sync_all().await?;
    fs::rename(part(path), path).await?;
    progress.send_modify(|progress| progress.ready = size);
    Ok(())
}

/// Only for users of this hub, so that strangers cannot fill its line and disk.
pub async fn serve(State(hub): State<Arc<Hub>>, headers: HeaderMap, Path(name): Path<String>) -> Result<Response, ApiError> {
    if !hub.logged_in(&headers) {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "log in first".into()));
    }
    if known(&name).is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND, "there is no such file".into()));
    }
    let reading = hub.models.open(&name).await?;
    let size = reading.size;
    let body = futures_util::stream::try_unfold(reading, async |mut reading| {
        let piece = reading.next().await?;
        io::Result::Ok(piece.map(|piece| (piece, reading)))
    });
    let mut response = Body::from_stream(body).into_response();
    let packed = name.ends_with(".br");
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, size.into());
    let kind = if packed { "application/octet-stream" } else { "text/plain; charset=utf-8" };
    headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(kind));
    if packed {
        headers.insert(header::CONTENT_ENCODING, header::HeaderValue::from_static("br"));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use axum::{Router, routing::get};
    use futures_util::StreamExt;

    use super::*;

    const NAME: &str = "pocket-de-1/LICENSE.txt";

    async fn all(mut reading: Reading) -> io::Result<Vec<u8>> {
        let mut found = Vec::new();
        while let Some(piece) = reading.next().await? {
            found.extend(piece);
        }
        assert_eq!(found.len() as u64, reading.size);
        Ok(found)
    }

    /// A source that sends in two halves, and how often it was asked.
    async fn source(data: &'static [u8]) -> (String, Arc<AtomicU32>) {
        let count = Arc::new(AtomicU32::new(0));
        let asked = count.clone();
        let answer = async move || {
            asked.fetch_add(1, Ordering::Relaxed);
            let (first, second) = data.split_at(data.len() / 2);
            let pieces = futures_util::stream::iter([first, second]);
            let body = pieces.then(|piece| async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                io::Result::Ok(Bytes::from_static(piece))
            });
            ([(header::CONTENT_LENGTH, data.len())], Body::from_stream(body))
        };
        let app = Router::new().fallback(get(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(axum::serve(listener, app).into_future());
        (address, count)
    }

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("maisbot-voice-{name}-{}", std::process::id()))
    }

    #[tokio::test]
    async fn a_file_is_loaded_once_and_checked() {
        let data = b"not the license";
        let (address, count) = source(data).await;
        let place = folder("good");
        let sum = Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let (send, progress) = watch::channel(Progress::default());
        load(&address, &sum, &place.join("a/b"), &send).await.unwrap();
        assert_eq!((progress.borrow().ready, progress.borrow().size), (15, Some(15)));
        assert_eq!(std::fs::read(place.join("a/b")).unwrap(), data);
        assert!(!part(&place.join("a/b")).exists());

        // Two clients at once share a download. Its checksum is wrong, so neither gets the whole file.
        let models = Arc::new(Models::new(place.clone(), Some(address)));
        let (first, second) = tokio::join!(models.open(NAME), models.open(NAME));
        assert_eq!(count.load(Ordering::Relaxed), 2);
        let (first, second) = tokio::join!(all(first.unwrap()), all(second.unwrap()));
        assert!(first.unwrap_err().to_string().contains("checksum") && second.is_err());
        assert!(!place.join(NAME).exists() && !part(&place.join(NAME)).exists());

        std::fs::create_dir_all(place.join("pocket-de-1")).unwrap();
        std::fs::write(place.join(NAME), "stored").unwrap();
        assert_eq!(all(models.open(NAME).await.unwrap()).await.unwrap(), b"stored");
        assert_eq!(count.load(Ordering::Relaxed), 2);
        std::fs::remove_dir_all(place).unwrap();
    }

    #[tokio::test]
    async fn only_known_files_are_loaded() {
        let models = Arc::new(Models::new(folder("none"), Some("http://127.0.0.1:1".into())));
        assert!(models.open("../maisbot.db").await.is_err());
        assert!(models.open(NAME).await.is_err());
        let off = Arc::new(Models::new(folder("none"), Some(String::new())));
        assert!(off.open(NAME).await.err().unwrap().to_string().contains("turned off"));
        assert!(SUMS.lines().count() > 20 && SUMS.lines().all(|line| line.find("  ") == Some(64)));
    }
}
