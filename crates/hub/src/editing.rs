//! What people do with the files of a session themselves: compare them with any earlier point, and change them.
use anyhow::Result;
use maisbot_api::{ChangedFile, FileChange, Moment, MomentKind, Point, Written};
use maisbot_protocol::{Change, ExecSpec, Role};
use sha2::{Digest as _, Sha256};

use crate::{
    ApiError, Hub,
    auth::Caller,
    bad_request,
    db::Db,
    files::{Files, Place, finish},
};

/// Larger files are neither shown nor saved.
pub const FILE_LIMIT: usize = 1024 * 1024;
/// How far back the list of commits goes.
const COMMITS: usize = 100;
/// Longer messages are cut off in the list.
const NAME: usize = 120;

/// Ends with code 4 if the file is not as the user knows it. `$1`: its name, `$2`: the hash of its text, empty if there was no
/// such file. The text goes through a file beside it, so a full disk does not cost the old one.
const WRITE: &str = r#"set -e
now=
if [ -e "$1" ]; then now=$(sha256sum < "$1" | cut -d ' ' -f 1); fi
[ "$now" = "$2" ] || exit 4
mkdir -p "$(dirname "./$1")"
new=$(mktemp "./$1.XXXXXX")
trap 'rm -f -- "$new"' EXIT
cat > "$new"
# This keeps links and permissions.
cat "$new" > "./$1""#;

/// Only files of the project itself.
fn check_path(path: &str) -> Result<(), ApiError> {
    let good = |part: &str| !part.is_empty() && part != "." && part != ".." && !part.eq_ignore_ascii_case(".git");
    if path.len() > 1000 || path.contains(['\n', '\r', '\0']) || !path.split('/').all(good) {
        return Err(bad_request("this is no name of a file in the project"));
    }
    Ok(())
}

fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The first line that says something.
fn short(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    line.chars().take(NAME).collect()
}

impl Db {
    /// The messages whose answers have changed files, with the states before and after them.
    fn answered(&self, session: &str) -> Result<Vec<Moment>> {
        self.read(|connection| {
            let sql = "SELECT s.number, e.entry ->> 'text', e.at,
                    (SELECT max(number) FROM states WHERE session = s.session AND number < s.number)
                FROM states s JOIN events e ON e.seq = (SELECT min(seq) FROM events
                    WHERE turn = s.turn AND NOT gone AND entry ->> 'type' = 'user')
                WHERE s.session = ?1";
            let mut query = connection.prepare(sql)?;
            let moments = query.query_map([session], |row| {
                Ok(Moment {
                    kind: MomentKind::Message,
                    name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    at: row.get(2)?,
                    before: row.get::<_, Option<i64>>(3)?.map_or(Point::Start, Point::State),
                    after: Point::State(row.get(0)?),
                })
            })?;
            Ok(moments.collect::<Result<_, _>>()?)
        })
    }

    fn began(&self, session: &str) -> Result<i64> {
        self.read(|connection| {
            Ok(connection.query_row("SELECT created FROM sessions WHERE id = ?1", [session], |row| row.get(0))?)
        })
    }
}

impl Files {
    /// Id, time and title of the commits that lead to `head`, the newest first.
    async fn commits(&self, place: &Place, head: &str) -> Result<Vec<Moment>> {
        let count = format!("--max-count={COMMITS}");
        let args = ["log", &count, "--no-show-signature", "--format=%H%x00%ct%x00%s", head, "--"];
        let lines = finish(self.git(place, &args), b"").await?;
        let moment = |line: &str| {
            let mut parts = line.splitn(3, '\0');
            let (id, at, name) = (parts.next()?, parts.next()?.parse::<i64>().ok()?, parts.next()?);
            let point = Point::Commit(id.into());
            Some(Moment { kind: MomentKind::Commit, name: short(name), at: at * 1000, before: point.clone(), after: point })
        };
        Ok(String::from_utf8_lossy(&lines).lines().filter_map(moment).collect())
    }
}

impl Hub {
    /// The commit of a point. Empty if there were no files then.
    async fn commit_at(&self, session: &str, point: &Point) -> Result<String, ApiError> {
        let missing = || bad_request("there is no such state");
        Ok(match point {
            Point::Start => self.db.base(session)?,
            Point::State(number) => self.db.numbered_snapshot(session, *number)?.ok_or_else(missing)?.commit,
            Point::Now => self.db.live(session)?.map(|live| live.commit).unwrap_or_default(),
            Point::Head => match self.db.live(session)? {
                Some(live) if !live.head.is_empty() => live.head,
                _ => self.db.base(session)?,
            },
            Point::Commit(id) => {
                if !matches!(id.len(), 40 | 64) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(missing());
                }
                let known = self.files.git(&self.place(session)?, &["cat-file", "-e", &format!("{id}^{{commit}}")]);
                finish(known, b"").await.map_err(|_| missing())?;
                id.clone()
            }
        })
    }

    /// What the files can be compared with, the newest first.
    pub async fn moments(&self, who: &Caller, session: &str) -> Result<Vec<Moment>, ApiError> {
        self.may_session(who, session, Role::Viewer)?;
        let mut moments: Vec<Moment> = self.db.answered(session)?;
        for moment in &mut moments {
            moment.name = short(&moment.name);
        }
        if let Some(live) = self.db.live(session)?.filter(|live| !live.head.is_empty()) {
            moments.extend(self.files.commits(&self.place(session)?, &live.head).await?);
        }
        moments.sort_by_key(|moment| std::cmp::Reverse(moment.at));
        let at = self.db.began(session)?;
        moments.push(Moment { kind: MomentKind::Start, name: String::new(), at, before: Point::Start, after: Point::Start });
        Ok(moments)
    }

    pub async fn changed(&self, who: &Caller, session: &str, from: &Point, to: &Point) -> Result<Vec<ChangedFile>, ApiError> {
        self.may_session(who, session, Role::Viewer)?;
        let (from, to) = (self.commit_at(session, from).await?, self.commit_at(session, to).await?);
        if to.is_empty() {
            return Ok(Vec::new());
        }
        let changes = self.files.changes(&self.place(session)?, &from, &to).await?;
        let file = |change: Change| {
            let kind = match (&change.old, &change.new) {
                (None, _) => FileChange::Added,
                (_, None) => FileChange::Removed,
                _ => FileChange::Changed,
            };
            ChangedFile { path: change.path, change: kind }
        };
        Ok(changes.into_iter().map(file).collect())
    }

    pub async fn files_at(&self, who: &Caller, session: &str, at: &Point) -> Result<Vec<String>, ApiError> {
        self.may_session(who, session, Role::Viewer)?;
        let commit = self.commit_at(session, at).await?;
        if commit.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self.files.list(&self.place(session)?, &commit).await?)
    }

    /// The text of a file, or nothing if it is no text, too large or not there.
    pub async fn file_at(&self, who: &Caller, session: &str, path: &str, at: &Point) -> Result<Option<String>, ApiError> {
        self.may_session(who, session, Role::Viewer)?;
        let commit = self.commit_at(session, at).await?;
        if commit.is_empty() {
            return Ok(None);
        }
        Ok(self.files.read(&self.place(session)?, &commit, path, FILE_LIMIT).await?)
    }

    /// Writes a file in the VM, but only if it is still the one that the user has changed.
    pub async fn save_file(
        &self,
        who: &Caller,
        session: &str,
        path: &str,
        text: &str,
        known: Option<&str>,
    ) -> Result<Written, ApiError> {
        self.may_session(who, session, Role::Editor)?;
        check_path(path)?;
        if text.len() > FILE_LIMIT {
            return Err(bad_request("the file is too large to save"));
        }
        let link = self.machine_now(session).await?;
        let lock = self.sync_lock(session);
        let _only = lock.lock().await;
        let known = known.map(hash).unwrap_or_default();
        let exec = link.open(session, ExecSpec::sh(WRITE, [path, &known])).await?;
        let done = exec.collect(text.as_bytes(), 64 * 1024).await?;
        // Also after a refusal, so that the user can see what is there now.
        let synced = self.sync_files(&link, session).await;
        match done.code {
            0 => {
                synced?;
                Ok(Written::Saved)
            }
            4 => {
                synced?;
                Ok(Written::Differs(self.file_at(who, session, path, &Point::Now).await?))
            }
            _ => {
                let reason = String::from_utf8_lossy(&done.stderr);
                Err(anyhow::anyhow!("the file could not be saved: {}", reason.trim()).into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_of_the_project_can_be_written() {
        for good in ["a", "src/a b.rs", ".gitignore", "a/.github/x", "-x", "größe.md"] {
            assert!(check_path(good).is_ok(), "{good}");
        }
        for bad in ["", "/etc/passwd", "../a", "a/../../b", "a//b", "a/", "./a", ".git/config", "a/.GIT/hooks/x", "a\nb"] {
            assert!(check_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_file_is_only_replaced_if_it_is_the_known_one() {
        let folder = std::env::temp_dir().join(format!("maisbot-write-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let write = |path: &str, text: &str, known: Option<&str>| {
            use std::io::Write as _;
            let known = known.map(hash).unwrap_or_default();
            let mut child = std::process::Command::new("sh")
                .args(["-c", WRITE, "sh", path, &known])
                .current_dir(&folder)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            // It may end without reading.
            child.stdin.take().unwrap().write_all(text.as_bytes()).ok();
            child.wait().unwrap().code().unwrap()
        };
        let read = |path: &str| std::fs::read_to_string(folder.join(path)).unwrap();
        assert_eq!(write("new/-a b.txt", "one\n", None), 0);
        assert_eq!(write("new/-a b.txt", "two", Some("one\n")), 0);
        assert_eq!(read("new/-a b.txt"), "two");
        for known in [None, Some("one\n")] {
            assert_eq!(write("new/-a b.txt", "three", known), 4);
        }
        assert_eq!(write("missing", "x", Some("was here")), 4);
        assert_eq!((read("new/-a b.txt"), std::fs::read_dir(folder.join("new")).unwrap().count()), ("two".into(), 1));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn commits_are_listed_with_their_titles() {
        let folder = std::env::temp_dir().join(format!("maisbot-commits-{}", std::process::id()));
        let files = Files::new(&folder).unwrap();
        let place = Place { project: "p".into(), session: "s".into() };
        let run = async |args: &[&str]| {
            let mut command = files.git(&place, args);
            command.envs([("GIT_AUTHOR_NAME", "a"), ("GIT_AUTHOR_EMAIL", "a@b"), ("GIT_COMMITTER_NAME", "a")]);
            command.envs([("GIT_COMMITTER_EMAIL", "a@b"), ("GIT_COMMITTER_DATE", "1700000000 +0000")]);
            String::from_utf8(finish(command, b"").await.unwrap()).unwrap().trim().to_owned()
        };
        run(&["init", "-q", "--bare"]).await;
        let tree = run(&["mktree"]).await;
        let first = run(&["commit-tree", "-m", "First", &tree]).await;
        let second = run(&["commit-tree", "-p", &first, "-m", "Second: a b\n\nmore", &tree]).await;
        let found = files.commits(&place, &second).await.unwrap();
        let found: Vec<_> = found.into_iter().map(|moment| (moment.name, moment.at, moment.before)).collect();
        let time = 1_700_000_000_000;
        assert_eq!(found, [("Second: a b".into(), time, Point::Commit(second)), ("First".into(), time, Point::Commit(first))]);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
