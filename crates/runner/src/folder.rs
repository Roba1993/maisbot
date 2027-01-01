//! Copies folders of this device to the hub and writes results back.
//!
//! The folder's own Git repository is only read. All work happens in a temporary repository, so neither its
//! configuration nor its hooks or filters run, and nothing is added to it.
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, PoisonError},
};

use anyhow::{Context, Result, bail};
use maisbot_protocol::{
    Blob, Change, FileState, FolderCall, FolderEntry, FolderFile, FolderInfo, FolderList, FolderPlan, FolderState, LastState,
};
use serde::{Deserialize, Serialize};

/// All contents of one apply.
const MAX_APPLY: u64 = 1024 * 1024 * 1024;
const MAX_HEADER: u64 = 64 * 1024 * 1024;
/// How many applies can be taken back, over all folders.
const KEEP_UNDO: usize = 50;

pub struct Folders {
    /// Data of the runner.
    data: PathBuf,
    /// Only one call writes at a time.
    writing: Mutex<()>,
}

fn random_name() -> String {
    rand::random::<[u8; 8]>().iter().map(|b| format!("{b:02x}")).collect()
}

/// The real place of something, without links. Windows puts `\\?\` in front, which Git does not understand.
pub fn real(path: &Path) -> std::io::Result<PathBuf> {
    let real = fs::canonicalize(path)?;
    #[cfg(windows)]
    if let Some(plain) =
        real.to_str().and_then(|path| path.strip_prefix(r"\\?\")).filter(|path| path.as_bytes().get(1) == Some(&b':'))
    {
        return Ok(plain.into());
    }
    Ok(real)
}

impl Folders {
    pub fn new(data: PathBuf) -> Self {
        Self { data, writing: Mutex::new(()) }
    }

    /// Allows the hub to work in a folder.
    pub fn allow(&self, folder: &Path) -> Result<PathBuf> {
        let folder = real(folder).with_context(|| format!("cannot open {}", folder.display()))?;
        if !folder.is_dir() || folder.parent().is_none() {
            bail!("{} is no folder that can be allowed", folder.display());
        }
        let line = folder.to_str().filter(|path| !path.contains('\n')).context("the name of the folder is not readable")?;
        let mut all = fs::read_to_string(self.list_file()).unwrap_or_default();
        if !all.lines().any(|known| known == line) {
            all.push_str(&format!("{line}\n"));
            fs::create_dir_all(&self.data)?;
            fs::write(self.list_file(), all)?;
        }
        Ok(folder)
    }

    fn list_file(&self) -> PathBuf {
        self.data.join("folders")
    }

    /// Read again for every call, so a change counts at once.
    pub fn allowed(&self) -> Vec<PathBuf> {
        let text = fs::read_to_string(self.list_file()).unwrap_or_default();
        text.lines().filter(|line| !line.is_empty()).filter_map(|line| real(line.as_ref()).ok()).collect()
    }

    /// The real place of a folder, if it is allowed. Hidden folders never are.
    fn find(&self, path: &str) -> Result<PathBuf> {
        let refused = || format!("this device does not allow the folder {path}");
        let real = real(path.as_ref()).with_context(refused)?;
        let open = |root: &PathBuf| {
            real.strip_prefix(root).is_ok_and(|rest| rest.iter().all(|part| !part.to_string_lossy().starts_with('.')))
        };
        if !real.is_dir() || !self.allowed().iter().any(open) {
            bail!(refused());
        }
        Ok(real)
    }

    pub fn run(&self, call: FolderCall, input: impl Read, mut output: impl Write) -> Result<()> {
        match call {
            FolderCall::List { path } => serde_json::to_writer(output, &self.list(path.as_deref())?)?,
            FolderCall::Scan { path } => {
                let copy = Copy::new(&self.data, &self.find(&path)?)?;
                serde_json::to_writer(output, &copy.info)?;
            }
            FolderCall::Read { path, known, last } => {
                Copy::new(&self.data, &self.find(&path)?)?.send(&known, last.as_ref(), &mut output)?;
            }
            FolderCall::Apply { path, id, write } => {
                let _only = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
                let plan = self.apply(&self.find(&path)?, &id, write, input)?;
                serde_json::to_writer(output, &plan)?;
            }
            FolderCall::Undo { path, id, write } => {
                let _only = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
                serde_json::to_writer(output, &self.undo(&self.find(&path)?, &id, write)?)?;
            }
        }
        Ok(())
    }

    fn list(&self, path: Option<&str>) -> Result<FolderList> {
        let entry = |path: PathBuf, name: String| FolderEntry {
            git: path.join(".git").exists(),
            path: path.to_string_lossy().into_owned(),
            name,
        };
        let Some(path) = path else {
            let folders = self.allowed().into_iter().map(|path| entry(path.clone(), path.to_string_lossy().into_owned()));
            return Ok(FolderList { path: None, parent: None, folders: folders.collect() });
        };
        let real = self.find(path)?;
        let mut folders: Vec<_> = fs::read_dir(&real)?
            .filter_map(Result::ok)
            // Links are left out: they could lead out of the allowed folder.
            .filter(|item| item.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|item| (item.path(), item.file_name().to_string_lossy().into_owned()))
            .filter(|(_, name)| !name.starts_with('.'))
            .map(|(path, name)| entry(path, name))
            .collect();
        folders.sort_by_key(|folder| folder.name.to_lowercase());
        let parent = real.parent().map(|parent| parent.to_string_lossy().into_owned());
        let parent = parent.filter(|parent| self.find(parent).is_ok());
        Ok(FolderList { path: Some(real.to_string_lossy().into_owned()), parent, folders })
    }
}

/// Git without settings from outside. `folder` is only the place of the files.
fn git(repo: &Path, folder: Option<&Path>, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command.envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", NOTHING), ("GIT_OPTIONAL_LOCKS", "0"), ("LC_ALL", "C")]);
    command.env("GIT_DIR", repo);
    if let Some(folder) = folder {
        command.env("GIT_WORK_TREE", folder).current_dir(folder);
    }
    command.args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "-c", "core.quotePath=false"]).args(args);
    command
}

const NOTHING: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Runs Git with `input` and returns its output, or nothing if it ends with another code than 0.
fn try_run(mut command: Command, input: &[u8]) -> Result<Result<Vec<u8>, String>> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Git is not installed on this device")?;
    let mut stdin = child.stdin.take().context("no input")?;
    let output = std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input).ok());
        child.wait_with_output()
    })?;
    Ok(if output.status.success() { Ok(output.stdout) } else { Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()) })
}

fn run(command: Command, input: &[u8]) -> Result<Vec<u8>> {
    try_run(command, input)?.map_err(|error| anyhow::anyhow!("Git: {error}"))
}

fn line(output: Vec<u8>) -> String {
    String::from_utf8_lossy(&output).trim_end().to_owned()
}

/// Names from output with `-z`.
fn names(output: Vec<u8>) -> Result<Vec<String>> {
    let names = output.split(|b| *b == 0).filter(|name| !name.is_empty());
    names.map(|name| String::from_utf8(name.to_vec()).context("a file name is not UTF-8")).collect()
}

/// A folder that is removed again.
struct Temporary(PathBuf);

impl Temporary {
    fn new(data: &Path) -> Result<Self> {
        let path = data.join("tmp").join(random_name());
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// Some people keep a key in the address of a repository.
fn without_login(address: &str) -> String {
    match address.split_once("://") {
        Some((kind, rest)) => {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            format!("{kind}://{}/{path}", host.rsplit('@').next().unwrap_or_default())
        }
        None => address.into(),
    }
}

fn is_secret(path: &str) -> bool {
    let path = path.to_lowercase();
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    if parts.iter().any(|part| [".ssh", ".aws", ".gnupg", ".kube", ".azure"].contains(part)) {
        return true;
    }
    let example = ["example", "sample", "template", "dist", "defaults"].iter().any(|end| name.ends_with(end));
    let key = ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"].iter().any(|start| name.starts_with(start));
    let ends = [".pem", ".key", ".p12", ".pfx", ".p8", ".jks", ".keystore", ".kdbx", ".ppk", ".tfstate", ".tfvars"];
    let exact = [
        ".netrc",
        "_netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
        ".htpasswd",
        ".envrc",
        "credentials",
        "credentials.json",
        "secrets.json",
        "secrets.yml",
        "secrets.yaml",
        "secrets.toml",
        "secret.json",
        "service-account.json",
        "service_account.json",
        "auth.json",
    ];
    (name == ".env" || name.starts_with(".env.")) && !example
        || key && !name.ends_with(".pub")
        || ends.iter().any(|end| name.ends_with(end))
        || exact.contains(&name)
}

/// A temporary repository that sees the files of a folder.
struct Copy {
    repo: Temporary,
    folder: PathBuf,
    /// Last commit, branch, and branches and tags of the folder's own repository.
    head: String,
    branch: String,
    refs: Vec<(String, String)>,
    /// Files that Git does not know yet.
    new: Vec<String>,
    excludes: Option<String>,
    info: FolderInfo,
}

impl Copy {
    fn new(data: &Path, folder: &Path) -> Result<Self> {
        let repo = Temporary::new(data)?;
        run(git(&repo.0, None, &["init", "-q", "--bare"]), b"")?;
        fs::create_dir_all(repo.0.join("info"))?;
        // Files are copied exactly as they are, whatever the project says about line ends or filters.
        fs::write(repo.0.join("info/attributes"), "* -text -eol -filter -ident -working-tree-encoding\n")?;
        let mut copy = Self {
            repo,
            folder: folder.into(),
            head: String::new(),
            branch: String::new(),
            refs: Vec::new(),
            new: Vec::new(),
            excludes: user_excludes(),
            info: FolderInfo::default(),
        };
        if fs::symlink_metadata(folder.join(".git")).is_ok() {
            copy.read_repository()?;
        }
        copy.look()?;
        Ok(copy)
    }

    fn git(&self, args: &[&str]) -> Command {
        let mut command = git(&self.repo.0, Some(&self.folder), &[]);
        if let Some(excludes) = &self.excludes {
            command.arg("-c").arg(format!("core.excludesFile={excludes}"));
        }
        command.args(args);
        command
    }

    /// Takes over history and branches. Its objects are used in place and not copied.
    fn read_repository(&mut self) -> Result<()> {
        self.info.git = true;
        let folder = self.folder.clone();
        let own = |args: &[&str]| {
            let mut command = git(Path::new(""), None, args);
            command.env_remove("GIT_DIR").current_dir(&folder);
            try_run(command, b"")
        };
        let ask = |args: &[&str]| anyhow::Ok(own(args)?.map(line).unwrap_or_default());
        let place = |name: &str| match own(&["rev-parse", "--path-format=absolute", "--git-path", name])? {
            Ok(path) => Ok(line(path)),
            Err(error) => bail!("the Git repository cannot be read: {error}"),
        };
        let origin = ask(&["config", "--get", "remote.origin.url"])?;
        self.info.origin = Some(without_login(&origin)).filter(|origin| !origin.is_empty());
        let objects = place("objects")?;
        if ask(&["rev-parse", "--show-object-format"])? != "sha1" {
            bail!("Git repositories with SHA-256 are not supported yet");
        }
        if objects.contains('\n') || objects.starts_with('"') {
            bail!("the name of the folder is not supported");
        }
        fs::write(self.repo.0.join("objects/info/alternates"), format!("{objects}\n"))?;
        if let Ok(own_excludes) = fs::read(place("info/exclude")?) {
            fs::write(self.repo.0.join("info/exclude"), own_excludes)?;
        }
        let head = ask(&["rev-parse", "-q", "--verify", "HEAD^{commit}"])?;
        if !head.is_empty() {
            run(self.git(&["read-tree", &head]), b"")?;
        }
        // Without all old objects only the files can be copied.
        let partial = !ask(&["config", "--get", "extensions.partialClone"])?.is_empty();
        if partial || ask(&["rev-parse", "--is-shallow-repository"])? == "true" {
            return Ok(());
        }
        let refs = ask(&["for-each-ref", "--format=%(objectname) %(refname)", "refs/heads", "refs/tags"])?;
        self.refs = refs.lines().filter_map(|line| line.split_once(' ')).map(|(id, name)| (id.into(), name.into())).collect();
        self.branch = ask(&["symbolic-ref", "-q", "--short", "HEAD"])?;
        self.head = head;
        Ok(())
    }

    fn count(&mut self, path: &str) {
        if let Ok(data) = fs::symlink_metadata(self.folder.join(path)) {
            self.info.files += 1;
            self.info.bytes += data.len();
        }
    }

    fn look(&mut self) -> Result<()> {
        for entry in names(run(self.git(&["ls-files", "-s", "-z"]), b"")?)? {
            let (kind, path) = entry.split_once('\t').context("unreadable list of files")?;
            if kind.starts_with("160000") {
                self.info.skipped.push(path.into());
                continue;
            }
            self.count(path);
            if is_secret(path) {
                self.info.known_secrets.push(path.into());
            }
        }
        for path in names(run(self.git(&["ls-files", "-o", "--exclude-standard", "-z"]), b"")?)? {
            let place = self.folder.join(&path);
            let readable = || fs::symlink_metadata(&place).is_ok_and(|data| data.is_symlink()) || File::open(&place).is_ok();
            if is_secret(&path) {
                self.info.secrets.push(path);
            } else if path.ends_with('/') || !readable() {
                self.info.skipped.push(path);
            } else {
                self.count(&path);
                self.new.push(path);
            }
        }
        Ok(())
    }

    /// Writes the state and everything that the hub does not have yet.
    fn send(mut self, known: &[String], last: Option<&LastState>, output: &mut impl Write) -> Result<()> {
        // Takes in the contents without filters, exactly as they are.
        run(self.git(&["add", "-u"]), b"")?;
        let new: String = self.new.iter().map(|path| format!("{path}\0")).collect();
        run(self.git(&["update-index", "--add", "--remove", "-z", "--stdin"]), new.as_bytes())?;
        let tree = line(run(self.git(&["write-tree"]), b"")?);
        let plain = !self.info.git;
        let clean = || anyhow::Ok(line(run(self.git(&["rev-parse", &format!("{}^{{tree}}", self.head)]), b"")?) == tree);
        let commit = match last {
            Some(last) if last.tree == tree && (plain || last.head == self.head) => last.commit.clone(),
            _ if !self.head.is_empty() && clean()? => self.head.clone(),
            _ => {
                let mut command = match self.head.as_str() {
                    "" => self.git(&["commit-tree", "-m", "Import", &tree]),
                    head => self.git(&["commit-tree", "-p", head, "-m", "Files that were not committed", &tree]),
                };
                for role in ["AUTHOR", "COMMITTER"] {
                    command
                        .env(format!("GIT_{role}_NAME"), "Maisbot")
                        .env(format!("GIT_{role}_EMAIL"), "maisbot@maisbot.invalid");
                }
                line(run(command, b"")?)
            }
        };
        if plain {
            // The agent starts with a clean repository.
            (self.head, self.branch) = (commit.clone(), "main".into());
            self.refs = vec![(commit.clone(), "refs/heads/main".into())];
        }
        let state = FolderState {
            commit,
            head: self.head.clone(),
            branch: self.branch.clone(),
            refs: self.refs.clone(),
            info: self.info.clone(),
        };
        serde_json::to_writer(&mut *output, &state)?;
        output.write_all(b"\n")?;

        let mut wanted: Vec<String> = state.refs.iter().map(|(id, _)| id.clone()).collect();
        wanted.extend([state.commit.clone(), state.head.clone()]);
        wanted.retain(|id| !id.is_empty() && !known.contains(id));
        let asked: String = known.iter().map(|id| format!("{id}\n")).collect();
        let found = line(run(self.git(&["cat-file", "--batch-check=%(objectname)"]), asked.as_bytes())?);
        let mut ids: String = wanted.iter().map(|id| format!("{id}\n")).collect();
        ids.extend(found.lines().filter(|line| !line.ends_with(" missing")).map(|id| format!("^{id}\n")));
        let mut child = self
            .git(&["pack-objects", "-q", "--revs", "--thin", "--stdout", "--delta-base-offset"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().context("no input")?.write_all(ids.as_bytes())?;
        let copied = std::io::copy(&mut child.stdout.take().context("no output")?, output);
        if copied.is_err() {
            child.kill().ok();
        }
        let done = child.wait_with_output()?;
        copied?;
        if !done.status.success() {
            bail!("Git: {}", String::from_utf8_lossy(&done.stderr).trim());
        }
        Ok(())
    }
}

/// The user's own list of files that Git always ignores.
fn user_excludes() -> Option<String> {
    let output = Command::new("git").args(["config", "--global", "--path", "core.excludesFile"]).output().ok()?;
    let path = line(output.stdout);
    if !path.is_empty() {
        return Some(path);
    }
    let config =
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| Some(std::env::home_dir()?.join(".config")))?;
    let path = config.join("git/ignore");
    path.exists().then(|| path.to_string_lossy().into_owned())
}

/// What is at a path of the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    Missing,
    File(Vec<u8>),
    Link(String),
    /// A folder or something special.
    Other,
}

impl Item {
    fn read(path: &Path) -> Result<Self> {
        let data = match fs::symlink_metadata(path) {
            Ok(data) => data,
            Err(error) if [std::io::ErrorKind::NotFound, std::io::ErrorKind::NotADirectory].contains(&error.kind()) => {
                return Ok(Self::Missing);
            }
            Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
        };
        Ok(if data.is_symlink() {
            fs::read_link(path)?.to_str().map_or(Self::Other, |target| Self::Link(target.into()))
        } else if data.is_file() {
            Self::File(fs::read(path).with_context(|| format!("cannot read {}", path.display()))?)
        } else {
            Self::Other
        })
    }

    fn of(blob: Option<&Blob>, contents: &HashMap<String, Vec<u8>>) -> Result<Self> {
        let Some(blob) = blob else { return Ok(Self::Missing) };
        let data = contents.get(&blob.id).context("a file did not arrive")?.clone();
        Ok(match blob.mode.as_str() {
            "100644" | "100755" => Self::File(data),
            "120000" => String::from_utf8(data).map_or(Self::Other, Self::Link),
            _ => Self::Other,
        })
    }
}

/// The place of a file in the folder. Refuses everything that could reach outside or into Git's own files.
fn place(folder: &Path, path: &str) -> Result<PathBuf> {
    let bad = |part: &str| {
        // Some file systems ignore these characters, or dots and spaces at the end.
        let ignored =
            |c: char| matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}');
        let plain: String = part.chars().filter(|c| !ignored(*c)).collect::<String>().to_lowercase();
        let plain = plain.trim_end_matches(['.', ' ']);
        plain.is_empty()
            || plain == ".git"
            || plain.starts_with("git~")
            || part.contains(['\0', '\\'])
            || cfg!(windows) && part.contains(':')
    };
    if path.split('/').any(bad) || !Path::new(path).components().all(|part| matches!(part, Component::Normal(_))) {
        bail!("the path {path:?} is not allowed");
    }
    Ok(folder.join(path))
}

/// Whether a link stays in the folder. Only its text counts, not where other links lead.
fn stays_inside(path: &str, target: &str) -> bool {
    let mut depth = path.matches('/').count();
    let normal = |part: Component| match part {
        Component::Normal(name) => {
            depth += 1;
            !name.eq_ignore_ascii_case(".git")
        }
        Component::CurDir => true,
        Component::ParentDir if depth > 0 => {
            depth -= 1;
            true
        }
        _ => false,
    };
    !target.is_empty() && !target.contains(['\\', '\0']) && Path::new(target).components().all(normal)
}

/// One file of an apply or of taking it back.
struct Step {
    path: String,
    state: FileState,
    before: Item,
    after: Item,
    /// Set or cleared only if the session changed it.
    executable: Option<bool>,
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|data| data.permissions().mode() & 0o100 != 0)
    }
    #[cfg(not(unix))]
    {
        _ = path;
        false
    }
}

/// The contents of all blobs, after a look at their size.
fn contents(repo: &Path, changes: &[Change]) -> Result<HashMap<String, Vec<u8>>> {
    let ids: HashSet<&str> =
        changes.iter().flat_map(|change| [&change.old, &change.new]).flatten().map(|b| b.id.as_str()).collect();
    if ids.iter().any(|id| id.len() != 40 || !id.bytes().all(|b| b.is_ascii_hexdigit())) {
        bail!("unreadable list of changes");
    }
    let ids: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let sizes = line(run(git(repo, None, &["cat-file", "--batch-check=%(objecttype) %(objectsize)"]), ids.as_bytes())?);
    let mut sum = 0;
    for size in sizes.lines() {
        let size = size.strip_prefix("blob ").context("a file did not arrive")?;
        sum += size.parse::<u64>()?;
    }
    if sum > MAX_APPLY {
        bail!("the changed files are larger than 1 GB");
    }
    let output = run(git(repo, None, &["cat-file", "--batch=%(objectname) %(objectsize)"]), ids.as_bytes())?;
    let (mut rest, mut all) = (&output[..], HashMap::new());
    while !rest.is_empty() {
        let end = rest.iter().position(|b| *b == b'\n').context("unreadable answer of Git")?;
        let head = std::str::from_utf8(&rest[..end])?;
        let (id, size) = head.split_once(' ').context("unreadable answer of Git")?;
        let (start, size) = (end + 1, size.parse::<usize>()?);
        all.insert(id.to_owned(), rest.get(start..start + size).context("unreadable answer of Git")?.to_vec());
        rest = &rest[start + size + 1..];
    }
    Ok(all)
}

/// Both changes together if they are in different places of a text.
fn merge(repo: &Path, ours: &[u8], base: &[u8], theirs: &[u8]) -> Result<Option<Vec<u8>>> {
    if [ours, base, theirs].iter().any(|data| data.contains(&0)) {
        return Ok(None);
    }
    let files = Temporary::new(repo)?;
    let (a, b, c) = (files.0.join("ours"), files.0.join("base"), files.0.join("theirs"));
    for (path, data) in [(&a, ours), (&b, base), (&c, theirs)] {
        fs::write(path, data)?;
    }
    let mut command = git(repo, None, &["merge-file", "-p", "-q"]);
    command.args([a, b, c]);
    Ok(try_run(command, b"")?.ok())
}

/// Whether the folders above the path are real ones. Those that a step removes do not count.
fn way_is_free(folder: &Path, path: &str, removed: &HashSet<&str>) -> Result<bool> {
    for (end, _) in path.match_indices('/') {
        let above = &path[..end];
        match fs::symlink_metadata(folder.join(above)) {
            Ok(data) if data.is_dir() => {}
            Ok(_) if removed.contains(above) => return Ok(true),
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

/// Whether a folder has nothing but files that will be removed.
fn only_holds(folder: &Path, path: &str, removed: &HashSet<&str>) -> Result<bool> {
    for item in fs::read_dir(folder.join(path))? {
        let item = item?;
        let Some(name) = item.file_name().to_str().map(|name| format!("{path}/{name}")) else { return Ok(false) };
        let fine = if item.file_type()?.is_dir() { only_holds(folder, &name, removed)? } else { removed.contains(name.as_str()) };
        if !fine {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What will be at the path once the files in `removed` are gone.
fn look(folder: &Path, path: &str, removed: &HashSet<&str>) -> Result<Item> {
    let place = place(folder, path)?;
    if !way_is_free(folder, path, removed)? {
        return Ok(Item::Other);
    }
    let item = Item::read(&place)?;
    let is_folder = || fs::symlink_metadata(&place).is_ok_and(|data| data.is_dir());
    Ok(if item == Item::Other && is_folder() && only_holds(folder, path, removed)? { Item::Missing } else { item })
}

fn decide(folder: &Path, repo: &Path, changes: &[Change]) -> Result<Vec<Step>> {
    let contents = contents(repo, changes)?;
    let removed: HashSet<&str> = changes.iter().filter(|change| change.new.is_none()).map(|c| c.path.as_str()).collect();
    let added: HashSet<&str> = changes.iter().filter(|change| change.new.is_some()).map(|c| c.path.as_str()).collect();
    let mut steps = Vec::new();
    for change in changes {
        let place = place(folder, &change.path)?;
        let (old, new) = (Item::of(change.old.as_ref(), &contents)?, Item::of(change.new.as_ref(), &contents)?);
        if let Item::Link(target) = &new
            && (!stays_inside(&change.path, target) || cfg!(not(unix)))
        {
            bail!("{} is a link that leads out of the folder", change.path);
        }
        if new == Item::Other {
            // Another repository inside this one; there is nothing to write.
            continue;
        }
        if change.path.match_indices('/').any(|(end, _)| added.contains(&change.path[..end])) {
            bail!("{} is a file and a folder at the same time", change.path);
        }
        let current = look(folder, &change.path, &removed)?;
        let mode = |blob: &Option<Blob>| blob.as_ref().map(|blob| blob.mode == "100755");
        let executable = mode(&change.new).filter(|_| mode(&change.old) != mode(&change.new));
        let mode_differs =
            executable.is_some_and(|wanted| cfg!(unix) && current != Item::Missing && wanted != self::executable(&place));
        let (state, after) = if current == new && !mode_differs {
            (FileState::Same, new)
        } else if current == old || current == new {
            let state = match (&current, &new) {
                (Item::Missing, _) => FileState::New,
                (_, Item::Missing) => FileState::Deleted,
                _ => FileState::Changed,
            };
            (state, new)
        } else {
            match (&current, &old, &new) {
                (Item::File(ours), Item::File(base), Item::File(theirs)) => match merge(repo, ours, base, theirs)? {
                    Some(both) => (FileState::Merged, Item::File(both)),
                    None => (FileState::Conflict, new),
                },
                _ => (FileState::Conflict, new),
            }
        };
        steps.push(Step { path: change.path.clone(), state, before: current, after, executable });
    }
    same_file_twice(folder, &mut steps)?;
    Ok(steps)
}

/// Where upper and lower case are the same, two names can mean one file. Then one step would undo the other.
fn same_file_twice(folder: &Path, steps: &mut [Step]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut seen = HashMap::<(u64, u64), usize>::new();
        for index in 0..steps.len() {
            let Ok(data) = fs::symlink_metadata(folder.join(&steps[index].path)) else { continue };
            // Two real names of one file are fine unless they differ in writing only.
            if let Some(other) = seen.insert((data.dev(), data.ino()), index)
                && steps[index].path.to_lowercase() == steps[other].path.to_lowercase()
            {
                steps[index].state = FileState::Conflict;
                steps[other].state = FileState::Conflict;
            }
        }
    }
    #[cfg(not(unix))]
    {
        _ = folder;
        let mut seen = HashMap::<String, usize>::new();
        for index in 0..steps.len() {
            if let Some(other) = seen.insert(steps[index].path.to_lowercase(), index) {
                steps[index].state = FileState::Conflict;
                steps[other].state = FileState::Conflict;
            }
        }
    }
    Ok(())
}

fn plan(steps: &[Step], written: bool) -> FolderPlan {
    let files = steps.iter().map(|step| FolderFile { path: step.path.clone(), state: step.state }).collect();
    FolderPlan { files, written }
}

/// Puts an item in place in one step, so nobody ever sees half a file.
fn put(folder: &Path, path: &str, expected: &Item, item: &Item, set_executable: Option<bool>) -> Result<()> {
    let place = place(folder, path)?;
    if Item::read(&place)? != *expected {
        bail!("{path} has just been changed by another program");
    }
    let above = place.parent().context("no folder")?;
    if *item == Item::Missing {
        fs::remove_file(&place)?;
        // Folders that are empty now go too, but never the project folder itself.
        let mut empty = above;
        while empty != folder && fs::remove_dir(empty).is_ok() {
            empty = empty.parent().context("no folder")?;
        }
        return Ok(());
    }
    if !way_is_free(folder, path, &HashSet::new())? {
        bail!("the folder of {path} has just been changed by another program");
    }
    fs::create_dir_all(above)?;
    let new = above.join(format!(".maisbot-{}", random_name()));
    let write = || -> Result<()> {
        match item {
            Item::File(data) => {
                let mut file = File::create_new(&new)?;
                file.write_all(data)?;
                file.sync_all()?;
                if let Item::File(_) = expected {
                    fs::set_permissions(&new, fs::metadata(&place)?.permissions())?;
                }
                #[cfg(unix)]
                if let Some(on) = set_executable {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(&new)?.permissions().mode();
                    // Whoever may read it may run it.
                    let mode = if on { mode | (mode & 0o444) >> 2 } else { mode & !0o111 };
                    fs::set_permissions(&new, fs::Permissions::from_mode(mode))?;
                }
                #[cfg(not(unix))]
                let _ = set_executable;
            }
            #[cfg(unix)]
            Item::Link(target) => std::os::unix::fs::symlink(target, &new)?,
            _ => bail!("{path} cannot be written"),
        }
        fs::rename(&new, &place)?;
        Ok(())
    };
    write().inspect_err(|_| _ = fs::remove_file(&new)).with_context(|| format!("cannot write {path}"))
}

/// A stored item: its kind and the name of the file with its contents.
#[derive(Debug, Serialize, Deserialize)]
struct Stored {
    kind: String,
    name: String,
    executable: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredStep {
    path: String,
    before: Stored,
    after: Stored,
}

#[derive(Debug, Serialize, Deserialize)]
struct Backup {
    folder: PathBuf,
    steps: Vec<StoredStep>,
}

fn store(folder: &Path, name: String, item: &Item, executable: bool) -> Result<Stored> {
    let (kind, data) = match item {
        Item::Missing => ("missing", None),
        Item::File(data) => ("file", Some(&data[..])),
        Item::Link(target) => ("link", Some(target.as_bytes())),
        Item::Other => bail!("this cannot be backed up"),
    };
    if let Some(data) = data {
        let mut file = File::create_new(folder.join(&name))?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    Ok(Stored { kind: kind.into(), name, executable })
}

fn load(folder: &Path, stored: &Stored) -> Result<Item> {
    let read = || fs::read(folder.join(&stored.name)).context("the backup is incomplete");
    Ok(match stored.kind.as_str() {
        "missing" => Item::Missing,
        "file" => Item::File(read()?),
        "link" => Item::Link(String::from_utf8(read()?)?),
        _ => bail!("the backup is not readable"),
    })
}

impl Folders {
    fn backup(&self, id: &str) -> Result<PathBuf> {
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("invalid number of an apply");
        }
        Ok(self.data.join("undo").join(id))
    }

    fn apply(&self, folder: &Path, id: &str, write: bool, input: impl Read) -> Result<FolderPlan> {
        let mut input = BufReader::new(input);
        let mut header = Vec::new();
        (&mut input).take(MAX_HEADER).read_until(b'\n', &mut header)?;
        let changes: Vec<Change> = serde_json::from_slice(&header).context("unreadable list of changes")?;
        let repo = Temporary::new(&self.data)?;
        run(git(&repo.0, None, &["init", "-q", "--bare"]), b"")?;
        let mut child = git(&repo.0, None, &["index-pack", "--stdin", "--strict"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        std::io::copy(&mut input.take(MAX_APPLY), &mut child.stdin.take().context("no input")?).ok();
        let done = child.wait_with_output()?;
        if !done.status.success() {
            bail!("the changes did not arrive: {}", String::from_utf8_lossy(&done.stderr).trim());
        }
        let mut steps = decide(folder, &repo.0, &changes)?;
        let blocked = steps.iter().any(|step| step.state == FileState::Conflict);
        if !write || blocked || steps.iter().all(|step| step.state == FileState::Same) {
            return Ok(plan(&steps, false));
        }
        // Deletions first, so a file can make way for a folder with its name.
        steps.sort_by_key(|step| step.after != Item::Missing);
        self.write(folder, id, &steps)?;
        steps.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(plan(&steps, true))
    }

    /// Stores what is there now, then writes. If something fails, everything is taken back.
    fn write(&self, folder: &Path, id: &str, steps: &[Step]) -> Result<()> {
        let backup = self.backup(id)?;
        fs::create_dir_all(backup.parent().context("no folder")?)?;
        fs::create_dir(&backup).context("this was already applied")?;
        let real = || steps.iter().filter(|step| step.state != FileState::Same);
        let mut stored = Vec::new();
        for (number, step) in real().enumerate() {
            let now = executable(&folder.join(&step.path));
            let before = store(&backup, format!("{number}.before"), &step.before, now)?;
            let after = store(&backup, format!("{number}.after"), &step.after, step.executable.unwrap_or(now))?;
            stored.push(StoredStep { path: step.path.clone(), before, after });
        }
        let mut file = File::create_new(backup.join("backup.json"))?;
        serde_json::to_writer(&mut file, &Backup { folder: folder.into(), steps: stored })?;
        file.sync_all()?;
        for step in real() {
            if let Err(error) = put(folder, &step.path, &step.before, &step.after, step.executable) {
                return Err(match self.undo(folder, id, true) {
                    Ok(undone) if undone.files.iter().all(|file| file.state != FileState::Conflict) => {
                        error.context("nothing was changed")
                    }
                    _ => error.context(format!("only some files were written; the old ones are in {}", backup.display())),
                });
            }
        }
        self.clean_up();
        Ok(())
    }

    /// Removes the oldest backups.
    fn clean_up(&self) {
        let Ok(all) = fs::read_dir(self.data.join("undo")) else { return };
        let mut all: Vec<_> =
            all.filter_map(Result::ok).filter_map(|item| Some((item.metadata().ok()?.modified().ok()?, item.path()))).collect();
        all.sort();
        for (_, old) in all.iter().take(all.len().saturating_sub(KEEP_UNDO)) {
            fs::remove_dir_all(old).ok();
        }
    }

    fn undo(&self, folder: &Path, id: &str, write: bool) -> Result<FolderPlan> {
        let place_of_backup = self.backup(id)?;
        let backup = File::open(place_of_backup.join("backup.json")).context("there is no backup for this any more")?;
        let backup: Backup = serde_json::from_reader(BufReader::new(backup))?;
        if backup.folder != folder {
            bail!("the backup belongs to another folder");
        }
        let added = backup.steps.iter().filter(|step| step.before.kind == "missing");
        let removed: HashSet<&str> = added.map(|step| step.path.as_str()).collect();
        let mut steps = Vec::new();
        for stored in &backup.steps {
            let (before, after) = (load(&place_of_backup, &stored.before)?, load(&place_of_backup, &stored.after)?);
            let current = look(folder, &stored.path, &removed)?;
            let mode = (stored.before.executable != stored.after.executable).then_some(stored.before.executable);
            let state = if current == before && (before != after || mode.is_none()) {
                FileState::Same
            } else if current != after {
                FileState::Conflict
            } else if before == Item::Missing {
                FileState::Deleted
            } else if after == Item::Missing {
                FileState::New
            } else {
                FileState::Changed
            };
            let mode = if after == Item::Missing { Some(stored.before.executable) } else { mode };
            steps.push(Step { path: stored.path.clone(), state, before: current, after: before, executable: mode });
        }
        let blocked = steps.iter().any(|step| step.state == FileState::Conflict);
        if !write || blocked {
            return Ok(plan(&steps, false));
        }
        steps.sort_by_key(|step| step.after != Item::Missing);
        for step in steps.iter().filter(|step| step.state != FileState::Same) {
            put(folder, &step.path, &step.before, &step.after, step.executable)?;
        }
        steps.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(plan(&steps, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lab {
        folders: Folders,
        folder: PathBuf,
        _all: Temporary,
    }

    /// Changes as the hub sends them, made from two states of the same folder.
    impl Lab {
        fn new() -> Self {
            let all = Temporary::new(&std::env::temp_dir().join("maisbot-folder-test")).unwrap();
            let root = real(&all.0).unwrap();
            let (data, folder) = (root.join("data"), root.join("project"));
            fs::create_dir_all(&folder).unwrap();
            let folders = Folders::new(data);
            folders.allow(&folder).unwrap();
            Self { folders, folder, _all: all }
        }

        fn write(&self, path: &str, text: &str) {
            let place = self.folder.join(path);
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            fs::write(place, text).unwrap();
        }

        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.folder.join(path)).ok()
        }

        /// The input for an apply that turns `old` into `new`.
        fn input(&self, changes: &[(&str, Option<&str>, Option<&str>)]) -> Vec<u8> {
            let repo = Temporary::new(&self.folders.data).unwrap();
            run(git(&repo.0, None, &["init", "-q", "--bare"]), b"").unwrap();
            let mut ids = String::new();
            let mut blob = |text: Option<&str>| {
                let text = text?;
                // A test text can name its mode.
                let (mode, text) = text.strip_prefix("x!").map_or(("100644", text), |rest| ("100755", rest));
                let (mode, text) = text.strip_prefix("->").map_or((mode, text), |rest| ("120000", rest));
                let id = line(run(git(&repo.0, None, &["hash-object", "-w", "--stdin"]), text.as_bytes()).unwrap());
                ids.push_str(&format!("{id}\n"));
                Some(Blob { mode: mode.into(), id })
            };
            let list: Vec<Change> = changes
                .iter()
                .map(|(path, old, new)| Change { path: (*path).into(), old: blob(*old), new: blob(*new) })
                .collect();
            let mut all = serde_json::to_vec(&list).unwrap();
            all.push(b'\n');
            all.extend(run(git(&repo.0, None, &["pack-objects", "-q", "--stdout"]), ids.as_bytes()).unwrap());
            all
        }

        fn apply(&self, id: char, write: bool, changes: &[(&str, Option<&str>, Option<&str>)]) -> Result<Vec<FileState>> {
            let plan = self.folders.apply(&self.folder, &id.to_string().repeat(32), write, &self.input(changes)[..])?;
            assert_eq!(plan.written, write && plan.files.iter().all(|f| f.state != FileState::Conflict));
            Ok(plan.files.iter().map(|file| file.state).collect())
        }

        fn undo(&self, id: char) -> FolderPlan {
            self.folders.undo(&self.folder, &id.to_string().repeat(32), true).unwrap()
        }

        fn git(&self, args: &[&str]) -> String {
            let mut command = Command::new("git");
            command.current_dir(&self.folder).args(["-c", "user.name=a", "-c", "user.email=a@b"]).args(args);
            line(run(command, b"").unwrap())
        }

        fn send(&self, known: &[String], last: Option<&LastState>) -> (FolderState, Vec<u8>) {
            let mut output = Vec::new();
            Copy::new(&self.folders.data, &self.folder).unwrap().send(known, last, &mut output).unwrap();
            let end = output.iter().position(|b| *b == b'\n').unwrap();
            (serde_json::from_slice(&output[..end]).unwrap(), output[end + 1..].to_vec())
        }
    }

    #[test]
    fn own_changes_survive_every_apply() {
        use FileState::*;
        let lab = Lab::new();
        let long = "a\nb\nc\nd\ne\nf\n";
        lab.write("same", "old");
        lab.write("merge", &long.replace('a', "mine"));
        lab.write("gone", "old");
        let good = [
            ("dir/new", None, Some("new")),
            ("gone", Some("old"), None),
            ("merge", Some(long), Some("a\nb\nc\nd\ne\ntheirs\n")),
            ("same", Some("old"), Some("new")),
        ];
        assert_eq!(lab.apply('a', false, &good).unwrap(), [New, Deleted, Merged, Changed]);
        assert_eq!(lab.read("same").unwrap(), "old");
        assert_eq!(lab.apply('a', true, &good).unwrap(), [New, Deleted, Merged, Changed]);
        assert_eq!(lab.read("merge").unwrap(), "mine\nb\nc\nd\ne\ntheirs\n");
        assert_eq!((lab.read("dir/new").as_deref(), lab.read("gone")), (Some("new"), None));

        // Each of these was changed by the user meanwhile, so nothing at all is written.
        for (path, old, new) in [("same", Some("old"), Some("other")), ("dir/new", None, Some("x")), ("same", Some("old"), None)]
        {
            let changes = [("fine", None, Some("fine")), (path, old, new)];
            assert_eq!(lab.apply('b', true, &changes).unwrap(), [New, Conflict], "{path}");
            assert_eq!(lab.read("fine"), None);
        }

        assert!(lab.undo('a').written);
        assert_eq!((lab.read("dir/new"), lab.read("gone").as_deref()), (None, Some("old")));
        assert!(!lab.folder.join("dir").exists());
        assert_eq!(lab.read("merge").unwrap(), long.replace('a', "mine"));
        assert_eq!(lab.read("same").unwrap(), "old");
        assert!(fs::read_dir(lab.folders.data.join("tmp")).unwrap().next().is_none());
    }

    #[test]
    fn undo_never_overwrites_later_work() {
        let lab = Lab::new();
        lab.write("a", "old");
        lab.apply('a', true, &[("a", Some("old"), Some("new")), ("b", None, Some("new"))]).unwrap();
        lab.write("a", "later");
        let plan = lab.undo('a');
        assert!(!plan.written && plan.files[0].state == FileState::Conflict);
        assert_eq!((lab.read("a").unwrap(), lab.read("b").unwrap()), ("later".into(), "new".into()));
    }

    #[test]
    #[cfg(unix)]
    fn nothing_leaves_the_folder() {
        let lab = Lab::new();
        let outside = lab.folder.parent().unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, lab.folder.join("link")).unwrap();
        for path in
            ["../x", "/x", "a/../../x", ".git/hooks/pre-commit", "a/.GIT/config", ".g\u{200c}it/x", "git~1/x", "a//b", "", "./x"]
        {
            assert!(lab.apply('a', true, &[(path, None, Some("x"))]).is_err(), "{path}");
        }
        for target in ["->/etc/passwd", "->../outside", "->a/../../outside", "->.git/config", "->"] {
            assert!(lab.apply('a', true, &[("d", None, Some(target))]).is_err(), "{target}");
        }
        // Through a link that is already there.
        assert_eq!(lab.apply('a', true, &[("link/x", None, Some("x"))]).unwrap(), [FileState::Conflict]);
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
        // A link and then a file behind it, both from the session.
        let both = [("in", None, Some("->sub")), ("in/x", None, Some("x")), ("sub/y", None, Some("y"))];
        assert!(lab.apply('b', true, &both).is_err());
        assert!(lab.read("sub/y").is_none() && fs::symlink_metadata(lab.folder.join("in")).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn kinds_and_modes_change() {
        use std::os::unix::fs::PermissionsExt;
        let lab = Lab::new();
        lab.write("run", "a");
        lab.write("way", "a");
        fs::set_permissions(lab.folder.join("run"), fs::Permissions::from_mode(0o640)).unwrap();
        let changes =
            [("run", Some("a"), Some("x!a")), ("way", Some("a"), None), ("way/in", None, Some("b")), ("z", None, Some("->run"))];
        lab.apply('a', true, &changes).unwrap();
        let mode = || fs::metadata(lab.folder.join("run")).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(), lab.read("way/in").unwrap(), lab.read("z").unwrap()), (0o750, "b".into(), "a".into()));
        assert!(lab.undo('a').written);
        assert_eq!((mode(), lab.read("way").unwrap()), (0o640, "a".into()));
        assert!(fs::symlink_metadata(lab.folder.join("z")).is_err());
    }

    #[test]
    fn names_that_mean_the_same_file_do_not_destroy_it() {
        let lab = Lab::new();
        lab.write("readme", "a");
        let state = lab.apply('a', true, &[("README", None, Some("a")), ("readme", Some("a"), None)]);
        assert_eq!(lab.read("README").or(lab.read("readme")).unwrap(), "a", "{state:?}");
    }

    #[test]
    fn only_allowed_folders_are_open() {
        let lab = Lab::new();
        let path = |name: &str| lab.folder.join(name).to_string_lossy().into_owned();
        for name in [".ssh", "sub/deep"] {
            fs::create_dir_all(lab.folder.join(name)).unwrap();
        }
        let list = lab.folders.list(None).unwrap();
        assert_eq!(list.folders.iter().map(|f| &f.path).collect::<Vec<_>>(), [&lab.folder.to_string_lossy()]);
        let inside = lab.folders.list(Some(&path("sub"))).unwrap();
        assert_eq!((inside.folders[0].name.as_str(), inside.parent), ("deep", Some(path("")[..path("").len() - 1].into())));
        assert_eq!(lab.folders.list(Some(&path(""))).unwrap().parent, None);
        for bad in ["..", ".ssh", "missing"] {
            assert!(lab.folders.find(&path(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_folder_with_git_brings_its_history_and_stays_untouched() {
        let lab = Lab::new();
        lab.git(&["init", "-q", "-b", "main"]);
        lab.git(&["remote", "add", "origin", "https://me:secret@example.org/a/b.git"]);
        lab.write("a.txt", "eins\r\n");
        lab.write(".gitattributes", "* text=auto\n");
        lab.write(".gitignore", "ignored\n");
        lab.git(&["add", "-A"]);
        lab.git(&["commit", "-qm", "first"]);
        lab.git(&["tag", "v1"]);
        lab.write("a.txt", "zwei\r\n");
        lab.write("café.txt", "new");
        lab.write("ignored", "x");
        lab.write(".env", "x");
        lab.write(".env.example", "x");
        let hook = lab.folder.join(".git/hooks/post-index-change");
        fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let all = || {
            let (mut open, mut files) = (vec![lab.folder.clone()], HashMap::new());
            while let Some(folder) = open.pop() {
                for item in fs::read_dir(folder).unwrap() {
                    let path = item.unwrap().path();
                    if path.is_dir() { open.push(path) } else { _ = files.insert(path.clone(), fs::read(path).unwrap()) }
                }
            }
            files
        };
        let before = all();
        let (state, pack) = lab.send(&[], None);
        assert_eq!(all(), before);
        assert_eq!((state.info.files, &state.info.secrets), (5, &vec![".env".to_owned()]));
        assert_eq!((state.head.as_str(), state.branch.as_str()), (lab.git(&["rev-parse", "HEAD"]).as_str(), "main"));
        assert_eq!(state.refs.len(), 2);
        assert_eq!(state.info.origin.as_deref(), Some("https://example.org/a/b.git"));

        // Like the hub: everything is there and has the exact contents.
        let hub = Temporary::new(&lab.folders.data).unwrap();
        run(git(&hub.0, None, &["init", "-q", "--bare"]), b"").unwrap();
        let show = |what: &str| run(git(&hub.0, None, &["show", &format!("{}:{what}", state.commit)]), b"").unwrap();
        run(git(&hub.0, None, &["index-pack", "--stdin", "--strict"]), &pack).unwrap();
        run(git(&hub.0, None, &["rev-list", "--objects", &state.commit]), b"").unwrap();
        assert_eq!(show("a.txt"), b"zwei\r\n");
        assert_eq!(show("café.txt"), b"new");

        // Unchanged: the same commit and nothing new to send.
        let tree = line(run(git(&hub.0, None, &["rev-parse", &format!("{}^{{tree}}", state.commit)]), b"").unwrap());
        let last = LastState { commit: state.commit.clone(), head: state.head.clone(), tree };
        let (again, pack) = lab.send(&[state.commit.clone(), state.head.clone()], Some(&last));
        assert_eq!((again.commit, pack.len()), (state.commit, 32));
    }

    #[test]
    fn a_folder_without_git_gets_a_first_commit() {
        let lab = Lab::new();
        lab.write("a", "x");
        let (state, _) = lab.send(&[], None);
        assert_eq!((&state.head, state.branch.as_str(), state.info.git), (&state.commit, "main", false));
        assert!(!lab.folder.join(".git").exists());
        // An empty folder works too.
        fs::remove_file(lab.folder.join("a")).unwrap();
        assert_eq!(lab.send(&[], None).0.info.files, 0);
    }
}
