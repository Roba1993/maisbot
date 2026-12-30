//! Keeps the files of all sessions as Git objects and brings them back into a new VM. Each project has
//! one bare repository; every session has its own references in it.
//!
//! The VM is not trusted: the hub only stores its objects in a bare repository after Git has checked
//! them. It never checks files out and never runs anything from the repository.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use maisbot_api::Total;
use maisbot_protocol::{Blob, Change, ExecOutput, ExecSpec, FolderState};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use crate::{
    db::Snapshot,
    runner_link::{Exec, Link},
};

const MAX_PACK: usize = 1024 * 1024 * 1024;
const MAX_REFS: usize = 5000;

/// Ends with code 3 if there are no files. `$1` and `$2`: commit and head of the last snapshot.
/// Uses its own index, so what the agent has staged stays as it is.
const SNAPSHOT: &str = r#"set -e
[ -e .git ] || { [ -n "$(ls -A)" ] || exit 3; git init -q; }
head=$(git rev-parse -q --verify 'HEAD^{commit}' || true)
branch=$(git symbolic-ref -q --short HEAD || true)
work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT
cp "$(git rev-parse --git-path index)" "$work/index" 2>/dev/null || true
export GIT_INDEX_FILE="$work/index"
git add -A --ignore-errors >&2 || true
tree=$(git write-tree)
commit= last=
if [ -n "$1" ] && git cat-file -e "$1^{commit}" 2>/dev/null; then
  last=$1
  if [ "$(git rev-parse "$1^{tree}")" = "$tree" ] && [ "$2" = "$head" ]; then commit=$1; fi
fi
if [ -z "$commit" ]; then
  export GIT_AUTHOR_NAME=maisbot GIT_AUTHOR_EMAIL=agent@maisbot.invalid GIT_COMMITTER_NAME=maisbot GIT_COMMITTER_EMAIL=agent@maisbot.invalid
  commit=$(git commit-tree ${head:+-p "$head"} ${last:+-p "$last"} -m 'maisbot snapshot' "$tree")
fi
git update-ref refs/maisbot/last "$commit"
sync
echo "commit $commit"
# Repositories inside the project are not part of it for Git.
{ git ls-files -s | sed -n 's/^160000 [^\t]*\t//p'; git ls-files -o --exclude-standard --directory; } | head -n 20 | sed 's/^/skipped /'
echo "head $head"
echo "branch $branch"
git for-each-ref --format='ref %(objectname) %(refname)' refs/heads refs/tags"#;

/// Objects of the ids on the standard input that are not yet part of the snapshot `$1`.
const PACK: &str = r#"{
  cat
  if [ -n "$1" ] && git cat-file -e "$1^{commit}" 2>/dev/null; then echo "^$1"; fi
} | git pack-objects -q --revs --thin --stdout --delta-base-offset"#;

const IS_EMPTY: &str = r#"[ ! -e repo ] || [ -z "$(ls -A repo)" ]"#;

/// Unpacks into a fresh folder and prints its name.
const UNPACK: &str = r#"set -e
new=$(mktemp -d /work/restore.XXXXXX)
git init -q "$new"
git -C "$new" index-pack --stdin >/dev/null
echo "$new""#;

/// `$1` folder, `$2` commit, `$3` head, `$4` branch. The folder replaces the empty project folder
/// in the last step, so a restore is either complete or did not happen.
const CHECK_OUT: &str = r#"set -e
git -C "$1" update-ref --stdin
git -C "$1" update-ref refs/maisbot/last "$2"
if [ -n "$4" ]; then git -C "$1" symbolic-ref HEAD "refs/heads/$4"; fi
if [ -z "$4" ] && [ -n "$3" ]; then git -C "$1" update-ref --no-deref HEAD "$3"; fi
git -C "$1" read-tree --reset -u "$2"
if [ -n "$3" ]; then git -C "$1" read-tree "$3"; else git -C "$1" read-tree --empty; fi
git -C "$1" update-index -q --refresh || true
if [ -e repo ]; then rmdir repo; fi
mv "$1" repo"#;

/// `$1` commit, or nothing for no files; `$2` head, `$3` branch. The project gets these files, but ignored ones stay. Commits
/// made since are no longer on the branch, but snapshots still hold them.
const RESET: &str = r#"set -e
[ -e .git ] || git init -q
work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT
target=$1
[ -n "$target" ] || target=$(git hash-object -t tree -w /dev/null)
git cat-file -e "$target"
cp "$(git rev-parse --git-path index)" "$work/index" 2>/dev/null || true
export GIT_INDEX_FILE="$work/index"
git add -A --ignore-errors >&2 || true
git read-tree --reset -u "$target"
unset GIT_INDEX_FILE
folder=$(git rev-parse --git-dir)
rm -rf "$folder/MERGE_HEAD" "$folder/CHERRY_PICK_HEAD" "$folder/REVERT_HEAD" "$folder/rebase-merge" "$folder/rebase-apply"
branch=$3
if [ -z "$1" ]; then branch=$(git symbolic-ref -q --short HEAD || true); fi
if [ -n "$branch" ]; then
  git symbolic-ref HEAD "refs/heads/$branch"
  if [ -n "$2" ]; then git update-ref "refs/heads/$branch" "$2"; else git update-ref -d "refs/heads/$branch"; fi
elif [ -n "$2" ]; then git update-ref --no-deref HEAD "$2"; fi
if [ -n "$2" ]; then git read-tree "$2"; else git read-tree --empty; fi
git update-index -q --refresh || true
sync"#;

/// Where the files of a session are stored.
#[derive(Debug, Clone)]
pub struct Place {
    pub project: String,
    pub session: String,
}

pub struct Files {
    folder: PathBuf,
}

/// A stored state and paths that Git could not take in.
pub struct Saved {
    pub snapshot: Snapshot,
    pub skipped: Vec<String>,
}

struct State {
    snapshot: Snapshot,
    skipped: Vec<String>,
    refs: Vec<(String, String)>,
}

fn is_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn check_refs(refs: &[(String, String)]) -> Result<()> {
    if refs.len() > MAX_REFS {
        bail!("more than {MAX_REFS} branches and tags");
    }
    for (id, name) in refs {
        let known = name.starts_with("refs/heads/") || name.starts_with("refs/tags/");
        if !is_id(id) || !known || name.contains(|c: char| c.is_whitespace() || c.is_control()) {
            bail!("unexpected branch or tag");
        }
    }
    Ok(())
}

/// Reads the answer of `SNAPSHOT`. It comes from the VM, so only expected values pass.
fn parse(text: &str) -> Result<State> {
    let mut state = State { snapshot: Snapshot::default(), skipped: Vec::new(), refs: Vec::new() };
    for line in text.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "commit" if is_id(value) => state.snapshot.commit = value.into(),
            "head" if value.is_empty() || is_id(value) => state.snapshot.head = value.into(),
            "branch" if !value.starts_with('-') => state.snapshot.branch = value.into(),
            "skipped" => state.skipped.push(value.into()),
            "ref" => {
                let (id, name) = value.split_once(' ').context("unreadable ref")?;
                state.refs.push((id.into(), name.into()));
            }
            _ => bail!("unexpected answer from the VM"),
        }
    }
    if state.snapshot.commit.is_empty() {
        bail!("the VM named no commit");
    }
    check_refs(&state.refs)?;
    Ok(state)
}

/// Adds up what `git diff --numstat` prints. Binary files have a line instead of numbers.
fn count(text: &str) -> Total {
    text.lines().fold(Total::default(), |all, line| {
        let mut numbers = line.split('\t').map(|number| number.parse().unwrap_or(0));
        let mut next = || numbers.next().unwrap_or(0);
        Total { files: all.files + 1, added: all.added + next(), removed: all.removed + next() }
    })
}

pub async fn finish(mut command: Command, stdin: &[u8]) -> Result<Vec<u8>> {
    let mut child =
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("git is not installed")?;
    let mut input = child.stdin.take().context("no stdin")?;
    let feed = async {
        input.write_all(stdin).await.ok();
        drop(input);
    };
    let ((), output) = tokio::join!(feed, child.wait_with_output());
    let output = output?;
    if !output.status.success() {
        bail!("git: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output.stdout)
}

impl Files {
    pub fn new(folder: &Path) -> Result<Self> {
        std::fs::create_dir_all(folder)?;
        Ok(Self { folder: folder.into() })
    }

    /// Git without any configuration from outside the repository.
    pub fn git(&self, place: &Place, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null"), ("LC_ALL", "C")])
            .arg("--git-dir")
            .arg(self.folder.join(format!("{}.git", place.project)))
            .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsync=all", "-c", "gc.autoDetach=false"])
            .args(args)
            .kill_on_drop(true);
        command
    }

    /// Copies the current files of the VM to the hub. `last` is what the hub already has. Without files
    /// there is nothing to store.
    pub async fn sync(&self, link: &Arc<Link>, place: &Place, last: Option<&Snapshot>) -> Result<Option<Saved>> {
        let none = Snapshot::default();
        let last = last.unwrap_or(&none);
        let spec = ExecSpec::sh(SNAPSHOT, [last.commit.as_str(), &last.head]);
        let answer = link.open(&place.session, spec).await?.collect(&[][..], 4 * 1024 * 1024).await?;
        match answer.code {
            0 => {}
            3 => return Ok(None),
            _ => bail!("{}", String::from_utf8_lossy(&answer.stderr).trim()),
        }
        let State { snapshot, skipped, refs } = parse(&String::from_utf8_lossy(&answer.stdout))?;
        // Harmless if the repository exists.
        finish(self.git(place, &["init", "-q", "--bare"]), b"").await?;

        let mut ids: Vec<&str> = refs.iter().map(|(id, _)| id.as_str()).chain([snapshot.commit.as_str()]).collect();
        ids.sort_unstable();
        ids.dedup();
        let ids = ids.join("\n") + "\n";
        let pack = link.open(&place.session, ExecSpec::sh(PACK, [last.commit.as_str()])).await?;
        pack.feed(ids.as_bytes()).await?;
        self.receive(pack, &[], place, &ids).await?;
        self.point(place, "live", &snapshot, &refs).await?;
        Ok(Some(Saved { snapshot, skipped }))
    }

    /// Makes the references under `name` equal to the state, so nothing of it is ever cleaned up.
    async fn point(&self, place: &Place, name: &str, snapshot: &Snapshot, refs: &[(String, String)]) -> Result<()> {
        let folder = format!("refs/maisbot/{}/{name}", place.session);
        let mut wanted: BTreeMap<String, &str> =
            refs.iter().map(|(id, name)| (format!("{folder}/{}", name.trim_start_matches("refs/")), id.as_str())).collect();
        wanted.insert(format!("{folder}/snapshot"), &snapshot.commit);
        let current = finish(self.git(place, &["for-each-ref", "--format=%(refname)", &format!("{folder}/")]), b"").await?;
        let current = String::from_utf8_lossy(&current);
        let old: String = current.lines().filter(|n| !wanted.contains_key(*n)).map(|n| format!("delete {n}\n")).collect();
        // Deleted first: a branch `a` and a branch `a/b` cannot exist at the same time.
        if !old.is_empty() {
            finish(self.git(place, &["update-ref", "--stdin"]), old.as_bytes()).await?;
        }
        let new: String = wanted.iter().map(|(name, id)| format!("update {name} {id}\n")).collect();
        finish(self.git(place, &["update-ref", "--stdin"]), new.as_bytes()).await?;
        Ok(())
    }

    /// Keeps the synchronized state for good under its number. Returns how many files changed since `last`.
    pub async fn keep(&self, place: &Place, last: Option<&Snapshot>, new: &Snapshot) -> Result<usize> {
        let refs = self.refs(place, "live").await?;
        let refs: Vec<_> = refs.into_iter().filter(|(_, name)| name != "refs/snapshot").collect();
        self.point(place, &new.number.to_string(), new, &refs).await?;
        let changed = match last {
            Some(last) => self.git(place, &["diff-tree", "-r", "--name-only", "-z", &last.commit, &new.commit]),
            None => self.git(place, &["ls-tree", "-r", "--name-only", "-z", &new.commit]),
        };
        let files = finish(changed, b"").await?.iter().filter(|b| **b == 0).count();
        finish(self.git(place, &["gc", "-q", "--auto"]), b"").await?;
        Ok(files)
    }

    /// Drops everything that only the session needs.
    pub async fn forget(&self, place: &Place) -> Result<()> {
        if !self.folder.join(format!("{}.git", place.project)).exists() {
            return Ok(());
        }
        let folder = format!("refs/maisbot/{}/", place.session);
        let refs = finish(self.git(place, &["for-each-ref", "--format=delete %(refname)", &folder]), b"").await?;
        finish(self.git(place, &["update-ref", "--stdin"]), &refs).await?;
        finish(self.git(place, &["gc", "-q"]), b"").await?;
        Ok(())
    }

    pub async fn forget_project(&self, project: &str) -> Result<()> {
        match tokio::fs::remove_dir_all(self.folder.join(format!("{project}.git"))).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// The references of a state with the names that they have in the VM.
    async fn refs(&self, place: &Place, name: &str) -> Result<Vec<(String, String)>> {
        let folder = format!("refs/maisbot/{}/{name}/", place.session);
        let refs = finish(self.git(place, &["for-each-ref", "--format=%(objectname) %(refname)", &folder]), b"").await?;
        let refs = String::from_utf8_lossy(&refs);
        let split = |line: &str| {
            let (id, name) = line.split_once(' ').context("unreadable ref")?;
            Ok((id.to_owned(), format!("refs/{}", name.trim_start_matches(&folder))))
        };
        refs.lines().map(split).collect()
    }

    /// Takes in a pack that begins with `start` and makes sure that nothing is broken or left out.
    async fn receive(&self, mut pack: Exec, start: &[u8], place: &Place, ids: &str) -> Result<()> {
        let mut child = self
            .git(place, &["index-pack", "--stdin", "--fix-thin", "--strict"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("git is not installed")?;
        let mut input = child.stdin.take().context("no stdin")?;
        input.write_all(start).await.ok();
        let (mut size, mut errors) = (start.len(), Vec::new());
        loop {
            match pack.next().await {
                ExecOutput::Stdout(data) => {
                    size += data.len();
                    if size > MAX_PACK {
                        bail!("the files are larger than 1 GB");
                    }
                    if input.write_all(&data).await.is_err() {
                        break;
                    }
                }
                ExecOutput::Stderr(data) => errors.extend_from_slice(&data[..data.len().min(4096)]),
                ExecOutput::Exit(0) => break,
                ExecOutput::Exit(_) => bail!("the files could not be packed: {}", String::from_utf8_lossy(&errors).trim()),
                ExecOutput::Failed(error) => bail!(error),
            }
        }
        drop(input);
        let output = child.wait_with_output().await?;
        if !output.status.success() {
            bail!("the files were refused: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        finish(self.git(place, &["rev-list", "--objects", "--quiet", "--stdin", "--not", "--all"]), ids.as_bytes())
            .await
            .context("the files are incomplete")?;
        Ok(())
    }

    /// Fills the VM with the synchronized files if its project folder is empty. Returns whether it did.
    pub async fn restore(&self, link: &Arc<Link>, place: &Place, snapshot: &Snapshot) -> Result<bool> {
        let run = async |spec: ExecSpec, stdin: &[u8]| {
            let answer = link.open(&place.session, spec.cwd("/work")).await?.collect(stdin, 1024 * 1024).await?;
            anyhow::Ok(answer)
        };
        if run(ExecSpec::sh(IS_EMPTY, []), b"").await?.code != 0 {
            return Ok(false);
        }
        let (mut ids, mut updates) = (String::new(), String::new());
        for (id, name) in self.refs(place, "live").await? {
            ids.push_str(&format!("{id}\n"));
            if name != "refs/snapshot" {
                updates.push_str(&format!("create {name} {id}\n"));
            }
        }
        let mut child = self
            .git(place, &["pack-objects", "-q", "--revs", "--stdout", "--delta-base-offset"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("git is not installed")?;
        child.stdin.take().context("no stdin")?.write_all(ids.as_bytes()).await?;
        let pack = child.stdout.take().context("no stdout")?.take(2 * MAX_PACK as u64);
        let unpacked = link.open(&place.session, ExecSpec::sh(UNPACK, []).cwd("/work")).await?.collect(pack, 1024 * 1024).await?;
        if unpacked.code != 0 || !child.wait().await?.success() {
            bail!("the VM could not unpack the files: {}", String::from_utf8_lossy(&unpacked.stderr).trim());
        }
        let folder = String::from_utf8_lossy(&unpacked.stdout).trim().to_owned();
        let spec = ExecSpec::sh(CHECK_OUT, [folder.as_str(), &snapshot.commit, &snapshot.head, &snapshot.branch]);
        let done = run(spec, updates.as_bytes()).await?;
        if done.code != 0 {
            bail!("the VM could not restore the files: {}", String::from_utf8_lossy(&done.stderr).trim());
        }
        Ok(true)
    }

    /// Brings the project in the VM back to an earlier state of the session. Without one it had no files.
    pub async fn reset(&self, link: &Arc<Link>, place: &Place, wanted: Option<&Snapshot>) -> Result<()> {
        let none = Snapshot::default();
        let wanted = wanted.unwrap_or(&none);
        let spec = ExecSpec::sh(RESET, [wanted.commit.as_str(), &wanted.head, &wanted.branch]);
        let answer = link.open(&place.session, spec).await?.collect(&[][..], 1024 * 1024).await?;
        if answer.code != 0 {
            bail!("the files could not be brought back: {}", String::from_utf8_lossy(&answer.stderr).trim());
        }
        Ok(())
    }

    /// Takes in the answer to `FolderCall::Read`.
    pub async fn take_in(&self, mut exec: Exec, place: &Place) -> Result<FolderState> {
        let mut data = Vec::new();
        let end = loop {
            match exec.next().await {
                ExecOutput::Stdout(part) => {
                    let end = part.iter().position(|b| *b == b'\n').map(|end| data.len() + end);
                    data.extend_from_slice(&part);
                    if let Some(end) = end {
                        break end;
                    }
                }
                ExecOutput::Stderr(_) => {}
                ExecOutput::Exit(_) => bail!("the device sent no files"),
                ExecOutput::Failed(error) => bail!(error),
            }
            if data.len() > 64 * 1024 * 1024 {
                bail!("the device sent an unreadable list of files");
            }
        };
        let state: FolderState = serde_json::from_slice(&data[..end]).context("unreadable answer of the device")?;
        check_refs(&state.refs)?;
        if !is_id(&state.commit) || !(state.head.is_empty() || is_id(&state.head)) || state.branch.starts_with('-') {
            bail!("unexpected answer of the device");
        }
        finish(self.git(place, &["init", "-q", "--bare"]), b"").await?;
        let ids: String = state.refs.iter().map(|(id, _)| id).chain([&state.commit]).map(|id| format!("{id}\n")).collect();
        self.receive(exec, &data[end + 1..], place, &ids).await?;
        let snapshot =
            Snapshot { number: 0, commit: state.commit.clone(), head: state.head.clone(), branch: state.branch.clone() };
        self.point(place, "live", &snapshot, &state.refs).await?;
        Ok(state)
    }

    /// Commits that the hub has from this place.
    pub async fn known(&self, place: &Place) -> Result<Vec<String>> {
        let mut ids: Vec<String> = self.refs(place, "live").await?.into_iter().map(|(id, _)| id).collect();
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    pub async fn tree(&self, place: &Place, commit: &str) -> Result<String> {
        let tree = finish(self.git(place, &["rev-parse", &format!("{commit}^{{tree}}")]), b"").await?;
        Ok(String::from_utf8_lossy(&tree).trim().to_owned())
    }

    /// Gives another session of the project the same files. `name` is `live` or the number of a state.
    pub async fn copy(&self, from: &Place, to: &Place, snapshot: &Snapshot, name: &str) -> Result<()> {
        let refs = self.refs(from, name).await?;
        let refs: Vec<_> = refs.into_iter().filter(|(_, name)| name != "refs/snapshot").collect();
        self.point(to, "live", snapshot, &refs).await
    }

    /// The changed files between two commits. An empty `from` means that there were no files.
    pub async fn changes(&self, place: &Place, from: &str, to: &str) -> Result<Vec<Change>> {
        let from = if from.is_empty() { self.empty(place).await? } else { from.to_owned() };
        let output = finish(self.git(place, &["diff-tree", "-r", "-z", "--no-renames", &from, to]), b"").await?;
        let mut words = output.split(|b| *b == 0).filter(|word| !word.is_empty());
        let mut changes = Vec::new();
        while let Some(head) = words.next() {
            // :100644 100644 <old id> <new id> M
            let head = std::str::from_utf8(head)?.trim_start_matches(':');
            let [old_mode, new_mode, old, new, _] = head.split(' ').collect::<Vec<_>>()[..] else {
                bail!("unreadable list of changes")
            };
            let path = String::from_utf8(words.next().context("unreadable list of changes")?.to_vec())
                .context("a file name in the session is not UTF-8")?;
            // Other repositories are only named in Git; their files are not here.
            let blob =
                |mode: &str, id: &str| (mode != "000000" && mode != "160000").then(|| Blob { mode: mode.into(), id: id.into() });
            let change = Change { path, old: blob(old_mode, old), new: blob(new_mode, new) };
            if change.old.is_some() || change.new.is_some() {
                changes.push(change);
            }
        }
        Ok(changes)
    }

    /// The contents of the changed files as a Git pack.
    pub fn pack(&self, place: &Place, changes: &[Change]) -> Result<impl AsyncRead + Unpin + use<>> {
        let ids: String = changes.iter().flat_map(|c| [&c.old, &c.new]).flatten().map(|blob| format!("{}\n", blob.id)).collect();
        let mut child = self
            .git(place, &["pack-objects", "-q", "--stdout"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("git is not installed")?;
        let (mut input, output) = (child.stdin.take().context("no stdin")?, child.stdout.take().context("no stdout")?);
        tokio::spawn(async move {
            input.write_all(ids.as_bytes()).await.ok();
            drop(input);
            // An incomplete pack is noticed by its reader.
            child.wait().await.ok();
        });
        Ok(output)
    }

    /// The id of the tree without files.
    pub async fn empty(&self, place: &Place) -> Result<String> {
        let id = finish(self.git(place, &["hash-object", "-w", "-t", "tree", "--stdin"]), b"").await?;
        Ok(String::from_utf8_lossy(&id).trim().to_owned())
    }

    /// Changes between two commits as a patch. An empty `from` means that there were no files.
    pub async fn diff(&self, place: &Place, from: &str, to: &str) -> Result<Vec<u8>> {
        self.compare(place, "--patch", from, to).await
    }

    /// How much differs between two commits.
    pub async fn total(&self, place: &Place, from: &str, to: &str) -> Result<Total> {
        let lines = self.compare(place, "--numstat", from, to).await?;
        Ok(count(&String::from_utf8_lossy(&lines)))
    }

    async fn compare(&self, place: &Place, how: &str, from: &str, to: &str) -> Result<Vec<u8>> {
        let nothing;
        let from = if from.is_empty() {
            nothing = self.empty(place).await?;
            &nothing
        } else {
            from
        };
        finish(self.git(place, &["diff", how, "--no-color", "--no-ext-diff", "--no-textconv", from, to]), b"").await
    }

    pub async fn list(&self, place: &Place, commit: &str) -> Result<Vec<String>> {
        let names = finish(self.git(place, &["ls-tree", "-r", "--name-only", "-z", commit]), b"").await?;
        Ok(names.split(|b| *b == 0).filter(|n| !n.is_empty()).map(|n| String::from_utf8_lossy(n).into_owned()).collect())
    }

    /// Lines with this text, as `path:line:text`.
    pub async fn search(&self, place: &Place, commit: &str, text: &str) -> Result<String> {
        const LINES: usize = 100;
        let args = ["grep", "-n", "-I", "-i", "-F", "--max-count=20", "-e", text, commit];
        let output = self.git(place, &args).stdin(Stdio::null()).output().await.context("git is not installed")?;
        // Code 1: there is no such line.
        if output.status.code().is_none_or(|code| code > 1) {
            bail!("git: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let start = format!("{commit}:");
        let mut lines: Vec<String> =
            text.lines().take(LINES).map(|line| line.trim_start_matches(&start).chars().take(300).collect()).collect();
        match text.lines().count() {
            0 => lines.push("nothing found".into()),
            count if count > LINES => lines.push(format!("[{} more]", count - LINES)),
            _ => {}
        }
        Ok(lines.join("\n"))
    }

    /// The text of a file, or nothing if it is no text or larger than `limit`.
    pub async fn read(&self, place: &Place, commit: &str, path: &str, limit: usize) -> Result<Option<String>> {
        // The name goes through the standard input, so it cannot be taken for an option.
        // Git takes names that start with a dot folder relative to a working folder, which does not exist.
        if path.contains('\n') || path.starts_with("./") || path.starts_with("../") {
            return Ok(None);
        }
        let name = format!("{commit}:{path}\n");
        let found =
            finish(self.git(place, &["cat-file", "--batch-check=%(objecttype) %(objectsize) %(objectname)"]), name.as_bytes());
        let found = found.await?;
        let found = String::from_utf8_lossy(&found);
        let mut words = found.split_whitespace();
        let (Some("blob"), Some(size), Some(id)) = (words.next(), words.next(), words.next()) else { return Ok(None) };
        if size.parse::<usize>()? > limit {
            return Ok(None);
        }
        let data = finish(self.git(place, &["cat-file", "blob", id]), b"").await?;
        Ok(String::from_utf8(data).ok().filter(|text| !text.contains('\0')))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_lines_add_up() {
        assert_eq!(count("3\t1\ta b.rs\n-\t-\tlogo.png\n0\t2\tc\n"), Total { files: 3, added: 3, removed: 3 });
        assert_eq!(count(""), Total::default());
    }

    #[test]
    fn answers_of_the_vm_are_checked() {
        let id = "a".repeat(40);
        let good = format!("commit {id}\nhead \nbranch main\nref {id} refs/heads/a/b\n");
        assert_eq!(parse(&good).unwrap().refs, [(id.clone(), "refs/heads/a/b".into())]);
        for bad in [
            String::new(),
            "commit --output=x\n".into(),
            format!("commit {id}\nbranch --x\n"),
            format!("commit {id}\nref {id} refs/maisbot/1/snapshot\n"),
            format!("commit {id}\nref {id} refs/heads/a b\n"),
            format!("commit {id}\nref --x refs/heads/a\n"),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn files_are_compared_and_read_without_a_checkout() {
        let folder = std::env::temp_dir().join(format!("maisbot-files-{}", std::process::id()));
        let files = Files::new(&folder).unwrap();
        let place = Place { project: "p".into(), session: "s".into() };
        let run = async |args: &[&str], input: &[u8]| {
            String::from_utf8(finish(files.git(&place, args), input).await.unwrap()).unwrap().trim().to_owned()
        };
        run(&["init", "-q", "--bare"], b"").await;
        let text = run(&["hash-object", "-w", "--stdin"], "größer\n".as_bytes()).await;
        let binary = run(&["hash-object", "-w", "--stdin"], b"a\0b").await;
        let tree = run(&["mktree"], format!("100644 blob {text}\t--a b.txt\n100644 blob {binary}\tb\n").as_bytes()).await;
        assert_eq!(files.list(&place, &tree).await.unwrap(), ["--a b.txt", "b"]);
        assert_eq!(files.read(&place, &tree, "--a b.txt", 100).await.unwrap().as_deref(), Some("größer\n"));
        for (path, limit) in [("--a b.txt", 3), ("b", 100), ("missing", 100), ("../x", 100)] {
            assert_eq!(files.read(&place, &tree, path, limit).await.unwrap(), None, "{path}");
        }
        assert!(String::from_utf8(files.diff(&place, "", &tree).await.unwrap()).unwrap().contains("+größer"));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
