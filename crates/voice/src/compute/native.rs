//! The thread around the computing in the native app.

use std::cell::RefCell;
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::executor::{LocalPool, LocalSpawner};
use futures::task::LocalSpawnExt;

use super::{Source, State, handle, hear, listen, sizes};
use crate::protocol::{FromWorker, In, Model, Out};

/// The folders of the models. The names only matter in browsers.
pub(super) const VOICE: &str = "voice";
pub(super) const HEARING: &str = "hearing";
/// Time between two progress reports.
const REPORT_EVERY: Duration = Duration::from_millis(150);

thread_local! {
    static OUT: RefCell<Option<UnboundedSender<Out>>> = const { RefCell::new(None) };
    static TASKS: RefCell<Option<LocalSpawner>> = const { RefCell::new(None) };
}

/// Starts a thread. It ends when nobody can send to it any more.
pub(crate) fn start() -> (UnboundedSender<In>, UnboundedReceiver<Out>) {
    let (to, mut messages) = unbounded();
    let (out, from) = unbounded();
    thread::spawn(move || {
        let mut pool = LocalPool::new();
        TASKS.set(Some(pool.spawner()));
        OUT.set(Some(out));
        let state = Rc::new(State::default());
        pool.run_until(async {
            while let Some(message) = messages.next().await {
                match message {
                    In::Message(message) => handle(&state, message),
                    In::Sound(id, samples) => listen(&state, hear::Job::Sound(id, samples)),
                }
            }
        });
    });
    (to, from)
}

pub(super) fn spawn(task: impl Future<Output = ()> + 'static) {
    TASKS.with_borrow(|tasks| tasks.as_ref().and_then(|tasks| tasks.spawn_local(task).ok()));
}

fn send(out: Out) {
    OUT.with_borrow(|sender| sender.as_ref().and_then(|sender| sender.unbounded_send(out).ok()));
}

pub(super) fn post(message: &FromWorker) {
    send(Out::Message(message.clone()));
}

pub(super) fn post_sound(id: u32, work_ms: f64, samples: &[f32]) {
    send(Out::Sound(id, work_ms, samples.to_vec()));
}

/// The time in milliseconds.
pub(crate) fn now() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

/// A number that differs every time.
pub(super) fn random() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(0)
}

/// Lets other messages through.
pub(super) struct Pause;

impl Pause {
    pub(super) fn new() -> Result<Self, String> {
        Ok(Self)
    }

    pub(super) async fn wait(&self) {
        let mut waited = false;
        std::future::poll_fn(|context: &mut Context<'_>| {
            if std::mem::replace(&mut waited, true) {
                return Poll::Ready(());
            }
            context.waker().wake_by_ref();
            Poll::Pending
        })
        .await;
    }
}

/// A stored file.
#[derive(Clone)]
pub(crate) struct File(Arc<Mutex<fs::File>>);

impl File {
    /// Copies the part that begins at `start`.
    pub(super) fn read(&self, start: usize, target: &mut [u8]) -> Result<(), String> {
        let mut file = self.0.lock().map_err(|_| "the file cannot be used")?;
        let read = file.seek(SeekFrom::Start(start as u64)).and_then(|_| file.read_exact(target));
        read.map_err(|error| error.to_string())
    }
}

pub(super) async fn bytes(file: &File) -> Result<Vec<u8>, String> {
    let size = file.0.lock().map_err(|_| "the file cannot be used")?.metadata().map_err(|error| error.to_string())?.len();
    let mut bytes = vec![0; size as usize];
    file.read(0, &mut bytes)?;
    Ok(bytes)
}

/// The folder where models stay, so that they are downloaded only once.
fn folder() -> Result<PathBuf, String> {
    let folder = env::var_os("MAISBOT_VOICE_DATA").map(PathBuf::from);
    folder.or_else(|| Some(env::home_dir()?.join(".maisbot/voice"))).ok_or_else(|| "there is no home folder".into())
}

/// Loads files from the disk or from the hub.
pub(super) async fn load<const N: usize>(
    _: &str,
    model: Model,
    source: &Source,
    names: &[String; N],
) -> Result<[File; N], String> {
    let folder = folder()?;
    let mut missing = Vec::new();
    for name in names {
        let size = u64::from(sizes::size(name)?);
        if fs::metadata(folder.join(name)).map_or(true, |file| file.len() != size) {
            missing.push((name, size));
        }
    }
    let total: u64 = missing.iter().map(|(_, size)| size).sum();
    let mut loaded = 0;
    for (name, size) in missing {
        let path = folder.join(name);
        let result = download(source, name, size, &path, |bytes| {
            loaded += bytes;
            post(&FromWorker::Progress { model, loaded: loaded as f64, total: total as f64 });
        });
        result.map_err(|reason| format!("Download failed ({reason}): {name}"))?;
    }
    let mut files = Vec::with_capacity(N);
    for name in names {
        let file = fs::File::open(folder.join(name)).map_err(|error| error.to_string())?;
        files.push(File(Arc::new(Mutex::new(file))));
    }
    files.try_into().map_err(|_| "files were lost while loading".into())
}

/// Downloads a packed file and unpacks it. The size reveals an incomplete one.
fn download(source: &Source, name: &str, size: u64, path: &PathBuf, mut progress: impl FnMut(u64)) -> Result<(), String> {
    let text = |error: reqwest::Error| error.without_url().to_string();
    let client = reqwest::blocking::Client::builder().timeout(None).connect_timeout(Duration::from_secs(10)).build();
    let mut request = client.map_err(text)?.get(format!("{}/{name}.br", source.models_url));
    if let Some(key) = &source.key {
        request = request.bearer_auth(key);
    }
    let mut response = request.send().and_then(reqwest::blocking::Response::error_for_status).map_err(text)?;
    let disk = |error: std::io::Error| error.to_string();
    fs::create_dir_all(path.parent().ok_or("no folder")?).map_err(disk)?;
    // Two programs may load at the same time.
    let part = path.with_extension(format!("part{}", std::process::id()));
    let mut file = fs::File::create(&part).map_err(disk)?;
    let (mut buffer, mut written, mut unreported, mut reported) = (vec![0; 1 << 20], 0, 0, Instant::now());
    let result = loop {
        let count = match response.read(&mut buffer) {
            Ok(0) if written == size => break Ok(()),
            Ok(0) => break Err(format!("{written} instead of {size} bytes")),
            Ok(count) => count,
            Err(error) => break Err(error.to_string()),
        };
        if let Err(error) = file.write_all(&buffer[..count]) {
            break Err(error.to_string());
        }
        (written, unreported) = (written + count as u64, unreported + count as u64);
        if reported.elapsed() > REPORT_EVERY || written == size {
            progress(std::mem::take(&mut unreported));
            reported = Instant::now();
        }
    };
    if result.is_err() {
        fs::remove_file(&part).ok();
        return result;
    }
    fs::rename(&part, path).map_err(disk)
}
