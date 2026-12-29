//! Brings the work of a session to a Git server as a commit on a branch, and opens a pull request for it.
//!
//! The hub does this itself: the login never gets into a VM or to an agent. Nothing on the server is ever
//! overwritten, and the user sees every push before it happens.
use std::{net::IpAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use maisbot_protocol::{Entry, FileState, FolderFile, GitLogin, PublishPlan, Published, PullRequest, Role};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

use crate::{
    ApiError, Hub,
    auth::Caller,
    bad_request,
    db::{Db, now},
    files::{Files, Place, finish},
    own::OwnTool,
};

const TIME: Duration = Duration::from_secs(10 * 60);
const ANSWER: Duration = Duration::from_secs(30);
/// More commits and files than this only make the question longer.
const SHOWN: usize = 50;
pub const NO_ADDRESS: &str = "the project has no Git address yet";
pub const NO_LOGIN: &str = "you have no login for this Git server yet";
pub const PUBLISH: &str = "publish";

/// A login with the key that never leaves the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLogin {
    pub login: GitLogin,
    pub secret: String,
}

/// The address of a repository without anything secret in it. Addresses for SSH become the ones for HTTPS.
pub fn address(text: &str) -> Option<String> {
    let text = text.trim();
    let web = match text.strip_prefix("ssh://") {
        Some(rest) => {
            let (host, path) = rest.split_once('/')?;
            let host = host.rsplit('@').next()?.split(':').next()?;
            format!("https://{host}/{path}")
        }
        None if !text.contains("://") => {
            let (host, path) = text.split_once(':')?;
            format!("https://{}/{}", host.rsplit('@').next()?, path.trim_start_matches('/'))
        }
        None => text.to_owned(),
    };
    let mut url: reqwest::Url = web.parse().ok()?;
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    // Without encryption the login would be open to everybody on the way.
    let near = match url.host_str()?.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback(),
        Err(_) => url.host_str() == Some("localhost"),
    };
    let parts = url.path_segments()?.filter(|part| !part.is_empty()).count();
    let good = (url.scheme() == "https" || url.scheme() == "http" && near) && parts >= 2;
    good.then(|| url.as_str().trim_end_matches('/').to_owned())
}

/// The server of an address, with its port if it is unusual.
pub fn host(address: &str) -> String {
    address.split("://").last().unwrap_or_default().split('/').next().unwrap_or_default().to_owned()
}

/// Where the server takes requests about a repository. Gitea and Forgejo speak the same language as GitHub.
fn api(address: &str) -> String {
    match host(address).as_str() {
        "github.com" => "https://api.github.com".into(),
        host => format!("{}://{host}/api/v1", address.split("://").next().unwrap_or("https")),
    }
}

/// `owner/name`
fn repository(address: &str) -> &str {
    let path = address.split("://").last().and_then(|rest| rest.split_once('/')).map_or("", |(_, path)| path);
    path.strip_suffix(".git").unwrap_or(path)
}

/// A name for a branch from the title of a session. The part of its id keeps equal titles apart.
fn branch_for(title: &str, session: &str) -> String {
    let title = title.to_lowercase().replace('ä', "ae").replace('ö', "oe").replace('ü', "ue").replace('ß', "ss");
    let words: Vec<_> = title.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !word.is_empty()).take(6).collect();
    let id = session.get(..4).unwrap_or(session);
    if words.is_empty() { format!("maisbot/{id}") } else { format!("maisbot/{}-{id}", words.join("-")) }
}

/// The first link in what the server said, for example to open a merge request.
fn link_in(text: &str) -> Option<String> {
    text.split_whitespace().find(|word| word.starts_with("https://") && word.len() > 12).map(Into::into)
}

impl Db {
    /// An empty address stays empty, also if the folder of the project has one.
    pub fn set_git(&self, project: &str, address: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE projects SET git = ?2 WHERE id = ?1", params![project, address])?;
            Ok(())
        })
    }

    pub fn git(&self, project: &str) -> Result<Option<String>> {
        let sql = "SELECT nullif(git, '') FROM projects WHERE id = ?1";
        self.read(|connection| Ok(connection.query_row(sql, [project], |row| row.get(0))?))
    }

    /// Takes the address that the folder of a project has, as long as nobody has chosen one.
    pub fn suggest_git(&self, project: &str, origin: Option<&str>) -> Result<()> {
        let Some(address) = origin.and_then(address) else { return Ok(()) };
        let sql = "SELECT git IS NULL FROM projects WHERE id = ?1";
        let open: bool = self.read(|connection| Ok(connection.query_row(sql, [project], |row| row.get(0))?))?;
        if open { self.set_git(project, &address) } else { Ok(()) }
    }

    pub fn git_logins(&self, user: &str) -> Result<Vec<StoredLogin>> {
        self.read(|connection| {
            let mut statement =
                connection.prepare("SELECT host, name, email, secret FROM git_logins WHERE user = ?1 ORDER BY host")?;
            let read = |row: &rusqlite::Row| {
                let login = GitLogin { host: row.get(0)?, name: row.get(1)?, email: row.get(2)? };
                Ok(StoredLogin { login, secret: row.get(3)? })
            };
            Ok(statement.query_map([user], read)?.collect::<Result<_, _>>()?)
        })
    }

    pub fn set_git_login(&self, user: &str, new: &StoredLogin) -> Result<()> {
        self.write(|tx| {
            let GitLogin { host, name, email } = &new.login;
            tx.execute(
                "INSERT INTO git_logins VALUES (?1, ?2, ?3, ?4, ?5)
                    ON CONFLICT (user, host) DO UPDATE SET name = ?3, email = ?4, secret = ?5",
                params![user, host, name, email, new.secret],
            )?;
            Ok(())
        })
    }

    pub fn delete_git_login(&self, user: &str, host: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM git_logins WHERE user = ?1 AND host = ?2", [user, host])?;
            Ok(())
        })
    }

    fn title(&self, session: &str) -> Result<String> {
        self.read(|connection| Ok(connection.query_row("SELECT title FROM sessions WHERE id = ?1", [session], |row| row.get(0))?))
    }

    fn add_push(&self, session: &str, branch: &str, commit: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("INSERT INTO pushes VALUES (?1, ?2, ?3, ?4)", params![session, branch, commit, now()])?;
            Ok(())
        })
    }

    /// Branch and commit of the last push of the session.
    fn last_push(&self, session: &str, branch: Option<&str>) -> Result<Option<(String, String)>> {
        self.read(|connection| {
            let sql = "SELECT branch, commit_id FROM pushes WHERE session = ?1 AND (?2 IS NULL OR branch = ?2)
                 ORDER BY rowid DESC LIMIT 1";
            Ok(connection.query_row(sql, params![session, branch], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
        })
    }
}

/// A repository on a server and who works with it.
struct Remote {
    address: String,
    login: StoredLogin,
}

impl Remote {
    /// The login goes only to this server, and it stands in no list of programs.
    fn command(&self, mut command: Command) -> Command {
        let key = BASE64_STANDARD.encode(format!("x-access-token:{}", self.login.secret));
        let origin = format!("{}://{}/", self.address.split("://").next().unwrap_or("https"), host(&self.address));
        // Only tests push into a folder.
        let folder = if cfg!(test) { "always" } else { "never" };
        let settings = [
            ("protocol.file.allow".to_owned(), folder.to_owned()),
            ("protocol.allow".to_owned(), "never".to_owned()),
            ("protocol.https.allow".into(), "always".into()),
            ("protocol.http.allow".into(), "always".into()),
            ("http.followRedirects".into(), "false".into()),
            ("credential.helper".into(), String::new()),
            (format!("http.{origin}.extraHeader"), format!("Authorization: Basic {key}")),
        ];
        command.env("GIT_TERMINAL_PROMPT", "0").env("GIT_CONFIG_COUNT", settings.len().to_string());
        for (ix, (name, value)) in settings.into_iter().enumerate() {
            command.env(format!("GIT_CONFIG_KEY_{ix}"), name).env(format!("GIT_CONFIG_VALUE_{ix}"), value);
        }
        command
    }

    async fn run(&self, command: Command) -> Result<String> {
        let output = timeout(TIME, finish(self.command(command), b"")).await.context("the Git server does not answer")??;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    async fn ask(&self, request: reqwest::RequestBuilder) -> Result<(u16, Value)> {
        let request =
            request.bearer_auth(&self.login.secret).header("user-agent", "maisbot").header("accept", "application/json");
        let answer = request.timeout(ANSWER).send().await.map_err(|_| anyhow::anyhow!("the Git server does not answer"))?;
        let status = answer.status().as_u16();
        Ok((status, answer.json().await.unwrap_or_default()))
    }

    /// Opens a pull request, or finds the one that is already open for the branch.
    async fn pull(&self, branch: &str, new: &PullRequest) -> Result<String> {
        let http = http()?;
        let repo = format!("{}/repos/{}", api(&self.address), repository(&self.address));
        let (status, about) = self.ask(http.get(&repo)).await?;
        let base = about["default_branch"].as_str().filter(|_| status == 200);
        let base = base.with_context(|| format!("the server does not show the repository ({status})"))?;
        if base == branch {
            bail!("a pull request needs another branch than {base}");
        }
        let body = json!({"title": new.title, "body": new.text, "head": branch, "base": base});
        let (status, answer) = self.ask(http.post(format!("{repo}/pulls")).json(&body)).await?;
        if let Some(link) = answer["html_url"].as_str().filter(|_| status == 201) {
            return Ok(link.into());
        }
        let (_, open) = self.ask(http.get(format!("{repo}/pulls?state=open&per_page=100&limit=100"))).await?;
        let same = |pull: &&Value| pull["head"]["ref"] == branch && pull["head"]["repo"]["full_name"] == about["full_name"];
        if let Some(link) = open.as_array().into_iter().flatten().find(same).and_then(|pull| pull["html_url"].as_str()) {
            return Ok(link.into());
        }
        let reason = answer["errors"][0]["message"].as_str().or(answer["message"].as_str()).unwrap_or("no reason given");
        bail!("the server refused the pull request ({status}): {reason}")
    }
}

fn http() -> Result<reqwest::Client> {
    // A redirect could carry the key to somebody else.
    Ok(reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?)
}

impl Files {
    async fn text(&self, place: &Place, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&finish(self.git(place, args), b"").await?).trim().to_owned())
    }

    /// Whether everything in `old` is also in `new`.
    async fn holds(&self, place: &Place, new: &str, old: &str) -> Result<bool> {
        Ok(self.git(place, &["merge-base", "--is-ancestor", old, new]).output().await?.status.success())
    }

    async fn commit(&self, place: &Place, name: &str) -> Result<String> {
        self.text(place, &["rev-parse", "-q", "--verify", &format!("{name}^{{commit}}")]).await
    }

    fn ready(place: &Place) -> String {
        format!("refs/maisbot/{}/push/ready", place.session)
    }

    /// Makes the commit for a push and says what it brings to the server.
    async fn prepare_push(&self, place: &Place, remote: &Remote, wish: &Wish<'_>) -> Result<PublishPlan> {
        let Wish { branch, message, head, files, last, base } = wish;
        self.text(place, &["check-ref-format", "--branch", branch]).await.context("this is no name for a branch")?;
        let wanted = format!("refs/heads/{branch}");
        let list = remote.run(self.git(place, &["ls-remote", "--symref", &remote.address, "HEAD", &wanted])).await?;
        let mut main = None;
        let mut names = Vec::new();
        for line in list.lines() {
            let Some((left, name)) = line.split_once('\t') else { continue };
            match left.strip_prefix("ref: ") {
                Some(target) if name == "HEAD" => main = Some(target.to_owned()),
                None if name == wanted => names.push((wanted.clone(), "refs/maisbot/remote/branch")),
                _ => {}
            }
        }
        let has_branch = !names.is_empty();
        // A new repository names a branch that does not exist yet.
        let has_main = list.lines().any(|line| line.ends_with("\tHEAD") && !line.starts_with("ref: "));
        if let Some(main) = main.clone().filter(|_| has_main) {
            names.push((main, "refs/maisbot/remote/main"));
        }
        if !names.is_empty() {
            let refs: Vec<_> = names.iter().map(|(from, to)| format!("+{from}:{to}")).collect();
            let mut args = vec!["fetch", "-q", "--no-tags", "--no-write-fetch-head", &*remote.address];
            args.extend(refs.iter().map(String::as_str));
            remote.run(self.git(place, &args)).await?;
        }
        let there = if has_branch { Some(self.commit(place, "refs/maisbot/remote/branch").await?) } else { None };
        let main_commit =
            if has_main && main.is_some() { Some(self.commit(place, "refs/maisbot/remote/main").await?) } else { None };

        // Work of others on the branch would vanish under our files.
        if let Some(there) = &there
            && last.as_ref() != Some(there)
            && (head.is_empty() || !self.holds(place, head, there).await?)
        {
            bail!("the branch {branch} has commits on the server that this session does not know; choose another name");
        }
        let mut parents = Vec::new();
        if !head.is_empty() && !matches!(&there, Some(there) if self.holds(place, there, head).await?) {
            parents.push(head.to_string());
        }
        if let Some(there) = &there
            && (head.is_empty() || !self.holds(place, head, there).await?)
        {
            parents.insert(0, there.clone());
        }
        // A new branch goes on from the last push, which the VM knows nothing about.
        if let Some(base) = base.as_ref().filter(|_| there.is_none())
            && self.commit(place, base).await.is_ok()
            && (head.is_empty() || !self.holds(place, head, base).await?)
        {
            if !head.is_empty() && self.holds(place, base, head).await? {
                parents.clear();
            }
            parents.insert(0, base.clone());
        }
        let tree = self.tree(place, files).await?;
        let same = match &parents[..] {
            [parent] => self.tree(place, parent).await? == tree,
            _ => false,
        };
        let commit = if same {
            parents.remove(0)
        } else {
            let mut args = vec!["commit-tree", &tree, "-m", message];
            args.extend(parents.iter().flat_map(|parent| ["-p", parent.as_str()]));
            let mut command = self.git(place, &args);
            let GitLogin { name, email, .. } = &remote.login.login;
            for role in ["AUTHOR", "COMMITTER"] {
                command.env(format!("GIT_{role}_NAME"), name).env(format!("GIT_{role}_EMAIL"), email);
            }
            String::from_utf8_lossy(&finish(command, b"").await?).trim().to_owned()
        };
        // A pull request compares with the main branch, a second push with the first one.
        let known = there.as_ref().or(main_commit.as_ref());
        let from = match known {
            Some(known) => match self.text(place, &["merge-base", known, &commit]).await {
                Ok(base) => base,
                Err(_) => bail!("the files of this session do not come from the repository, so they have no common history"),
            },
            None => self.empty(place).await?,
        };
        let mut args = vec!["log", "--format=%s", "-n", "51", &commit, "--not"];
        args.extend(there.iter().chain(&main_commit).map(String::as_str));
        let commits: Vec<String> = self.text(place, &args).await?.lines().map(Into::into).collect();
        let changed = finish(self.git(place, &["diff", "--no-renames", "--name-status", "-z", &from, &commit]), b"").await?;
        let changed = String::from_utf8_lossy(&changed).into_owned();
        let mut words = changed.split('\0');
        let mut list = Vec::new();
        while let (Some(state), Some(path)) = (words.next(), words.next()) {
            let state = match state {
                "A" => FileState::New,
                "D" => FileState::Deleted,
                _ => FileState::Changed,
            };
            list.push(FolderFile { path: path.into(), state });
        }
        finish(self.git(place, &["update-ref", &Self::ready(place), &commit]), b"").await?;
        let main = main.map(|name| name.trim_start_matches("refs/heads/").to_owned()).filter(|_| has_main);
        Ok(PublishPlan {
            address: remote.address.clone(),
            branch: branch.to_string(),
            message: message.to_string(),
            main,
            commit,
            commits,
            files: list,
        })
    }
}

impl Files {
    /// The next push builds on this commit, so it must stay.
    async fn keep_push(&self, place: &Place, commit: &str) -> Result<()> {
        let name = format!("refs/maisbot/{}/push/last", place.session);
        finish(self.git(place, &["update-ref", &name, commit]), b"").await.map(drop)
    }

    /// Returns what the server said.
    async fn push(&self, place: &Place, remote: &Remote, branch: &str, commit: &str) -> Result<String> {
        let target = format!("{commit}:refs/heads/{branch}");
        let mut command = remote.command(self.git(place, &["push", "--porcelain", &remote.address, &target]));
        let output = timeout(TIME, command.stdin(std::process::Stdio::null()).output());
        let output = output.await.context("the Git server does not answer")?.context("git is not installed")?;
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        if !output.status.success() {
            bail!("the push failed: {}", format!("{}\n{said}", String::from_utf8_lossy(&output.stdout).trim()).trim());
        }
        self.keep_push(place, commit).await?;
        Ok(said)
    }
}

struct Wish<'a> {
    branch: &'a str,
    message: &'a str,
    /// The last commit in the VM, and the state of all files.
    head: &'a str,
    files: &'a str,
    /// What this session has pushed to the branch before.
    last: Option<String>,
    /// The last push of the session to any branch.
    base: Option<String>,
}

impl Hub {
    fn remote(&self, user: &str, project: &str) -> Result<Remote, ApiError> {
        let address = self.db.git(project)?.ok_or_else(|| bad_request(NO_ADDRESS))?;
        let logins = self.db.git_logins(user)?;
        let login = logins.into_iter().find(|login| login.login.host == host(&address));
        Ok(Remote { login: login.ok_or_else(|| bad_request(NO_LOGIN))?, address })
    }

    /// Whether the agent of the session could publish something at all.
    pub fn can_publish(&self, user: &str, project: &str) -> bool {
        self.remote(user, project).is_ok()
    }

    pub fn set_git(&self, who: &Caller, project: &str, text: &str) -> Result<(), ApiError> {
        self.may_project(who, project, Role::Owner)?;
        let address = match text.trim() {
            "" => String::new(),
            text => address(text).ok_or_else(|| bad_request("this is no address of a Git repository"))?,
        };
        Ok(self.db.set_git(project, &address)?)
    }

    /// A session that goes on with the files of another one also goes on with its branch.
    pub async fn follow_push(&self, from: &str, to: &Place) -> Result<()> {
        if let Some((branch, commit)) = self.db.last_push(from, None)? {
            self.files.keep_push(to, &commit).await?;
            self.db.add_push(&to.session, &branch, &commit)?;
        }
        Ok(())
    }

    /// Who may push in the user's name matters as much as a login to Maisbot, so this needs the passkey.
    pub async fn save_git_login(&self, who: &Caller, mut new: GitLogin, secret: &str) -> Result<(), ApiError> {
        self.proven(who)?;
        let secret = secret.trim().to_owned();
        if secret.is_empty() || secret.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(bad_request("the key has characters that are not possible"));
        }
        let bad = |text: &str| text.len() > 200 || text.contains(|c: char| c.is_control() || matches!(c, '<' | '>'));
        (new.name, new.email) = (new.name.trim().into(), new.email.trim().into());
        if new.host.is_empty() || bad(&new.name) || bad(&new.email) {
            return Err(bad_request("the name or the address is not possible"));
        }
        if new.host == "github.com" {
            let remote = Remote { address: "https://github.com/x/x".into(), login: StoredLogin { login: new.clone(), secret } };
            let (status, user) = remote.ask(http()?.get("https://api.github.com/user")).await?;
            if status != 200 {
                return Err(bad_request("the server refuses the key"));
            }
            let login = user["login"].as_str().unwrap_or("maisbot");
            if new.name.is_empty() {
                new.name = user["name"].as_str().unwrap_or(login).into();
            }
            if new.email.is_empty() {
                new.email = format!("{}+{login}@users.noreply.github.com", user["id"]);
            }
            return Ok(self.db.set_git_login(&who.user, &StoredLogin { login: new, secret: remote.login.secret })?);
        }
        if new.name.is_empty() || new.email.is_empty() {
            return Err(bad_request("commits need a name and an e-mail address"));
        }
        Ok(self.db.set_git_login(&who.user, &StoredLogin { login: new, secret })?)
    }

    /// What a push would bring to the server. Nothing gets there yet.
    pub async fn prepare_push(
        &self,
        who: &Caller,
        session: &str,
        branch: Option<&str>,
        message: Option<&str>,
    ) -> Result<PublishPlan, ApiError> {
        self.may_session(who, session, Role::Editor)?;
        let place = self.place(session)?;
        let remote = self.remote(&who.user, &place.project)?;
        let live = self.db.live(session)?.ok_or_else(|| bad_request("the session has no files yet"))?;
        let title = self.db.title(session)?;
        let given = |text: Option<&str>| text.map(str::trim).filter(|text| !text.is_empty()).map(ToOwned::to_owned);
        let own = branch_for(&title, session);
        let chosen = given(branch);
        let message = given(message).unwrap_or(title);
        let lock = self.sync_lock(&format!("{}:git", place.project));
        let _only = lock.lock().await;
        let base = self.db.last_push(session, None)?;
        let prepare = async |branch: &str| {
            let last = self.db.last_push(session, Some(branch))?.map(|(_, commit)| commit);
            let base = base.as_ref().map(|(_, commit)| commit.clone());
            let wish = Wish { branch, message: &message, head: &live.head, files: &live.commit, last, base };
            self.files.prepare_push(&place, &remote, &wish).await
        };
        let usual = chosen.clone().or_else(|| base.as_ref().map(|(branch, _)| branch.clone())).unwrap_or_else(|| own.clone());
        let plan = prepare(&usual).await?;
        // Only somebody who names the main branch gets it.
        if chosen.is_none() && plan.main.as_ref() == Some(&plan.branch) {
            return Ok(prepare(&own).await?);
        }
        Ok(plan)
    }

    /// Pushes exactly the commit that the user has seen, and never over the work of others.
    pub async fn publish(
        &self,
        who: &Caller,
        session: &str,
        branch: &str,
        commit: &str,
        pull: Option<PullRequest>,
    ) -> Result<Published, ApiError> {
        self.may_session(who, session, Role::Editor)?;
        let place = self.place(session)?;
        let remote = self.remote(&who.user, &place.project)?;
        let lock = self.sync_lock(&format!("{}:git", place.project));
        let _only = lock.lock().await;
        self.files.text(&place, &["check-ref-format", "--branch", branch]).await.context("this is no name for a branch")?;
        if self.files.text(&place, &["rev-parse", "--verify", &Files::ready(&place)]).await.ok().as_deref() != Some(commit) {
            return Err(bad_request("the files of the session have changed; look at them again"));
        }
        let said = self.files.push(&place, &remote, branch, commit).await?;
        self.db.add_push(session, branch, commit)?;
        let mut done = Published { branch: branch.into(), link: link_in(&said), pull: false, problem: None };
        if let Some(pull) = pull {
            match remote.pull(branch, &pull).await {
                Ok(link) => (done.link, done.pull) = (Some(link), true),
                Err(error) => done.problem = Some(format!("{error:#}")),
            }
        }
        let link = done.link.as_ref().map(|link| format!(": {link}")).unwrap_or_default();
        self.db.append(session, None, &Entry::Note { text: format!("pushed to the branch {branch}{link}") })?;
        Ok(done)
    }

    /// The agent's own way to publish. The user is asked every single time and sees what goes out.
    pub async fn publish_for_agent(
        self: &Arc<Self>,
        who: &Caller,
        session: &str,
        args: &Value,
        ask: impl AsyncFnOnce(String) -> Result<bool>,
    ) -> Result<String> {
        let link = self.machine_now(session).await?;
        {
            let lock = self.sync_lock(session);
            let _only = lock.lock().await;
            self.sync_files(&link, session).await?;
        }
        let failed = |error: ApiError| anyhow::anyhow!(error.1);
        let message = args["message"].as_str().context("message is missing")?;
        let plan = self.prepare_push(who, session, args["branch"].as_str(), Some(message)).await.map_err(failed)?;
        let title = args["pull_request"].as_str().map(str::trim).filter(|title| !title.is_empty());
        let pull =
            title.map(|title| PullRequest { title: title.into(), text: args["description"].as_str().unwrap_or_default().into() });
        if pull.is_some() && plan.main.as_ref() == Some(&plan.branch) {
            bail!("a pull request needs another branch than {}", plan.branch);
        }
        if plan.commits.is_empty() && pull.is_none() {
            bail!("the branch {} already has everything", plan.branch);
        }
        if !ask(describe(&plan, pull.as_ref())).await? {
            bail!("the user did not allow this push");
        }
        let done = self.publish(who, session, &plan.branch, &plan.commit, pull).await.map_err(failed)?;
        let link = done.link.map(|link| format!(": {link}")).unwrap_or_default();
        let problem = done.problem.map(|problem| format!("\nThere is no pull request: {problem}")).unwrap_or_default();
        Ok(format!("pushed to the branch {}{link}{problem}", done.branch))
    }
}

/// What the user reads before allowing a push.
fn describe(plan: &PublishPlan, pull: Option<&PullRequest>) -> String {
    let mut text = format!("{}\n→ {}\n", plan.address, plan.branch);
    if let Some(pull) = pull {
        text.push_str(&format!("Pull Request: {}\n", pull.title));
    }
    let mut list = |lines: Vec<String>| {
        text.push('\n');
        lines.iter().take(SHOWN).for_each(|line| text.push_str(&format!("{line}\n")));
        if lines.len() > SHOWN {
            text.push_str(&format!("+ {}\n", lines.len() - SHOWN));
        }
    };
    list(plan.commits.iter().map(|commit| format!("• {commit}")).collect());
    let sign = |state| match state {
        FileState::New => '+',
        FileState::Deleted => '−',
        _ => '~',
    };
    list(plan.files.iter().map(|file| format!("{} {}", sign(file.state), file.path)).collect());
    text.trim_end().into()
}

pub fn tool() -> OwnTool {
    let text = |hint: &str| json!({"type": "string", "description": hint});
    OwnTool {
        name: PUBLISH,
        description: "Commits all files of the project and pushes them to its Git server, with a pull request if you name a \
                      title for it. Use this and not git push, because the machine has no login. The user is asked first.",
        schema: json!({"type": "object", "required": ["message"], "additionalProperties": false, "properties": {
            "message": text("Commit message"),
            "branch": text("Name of the branch; otherwise the one of this session"),
            "pull_request": text("Title of a pull request"),
            "description": text("Text of the pull request")}}),
        reads: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_lose_their_secrets() {
        let good = [
            ("git@github.com:a/b.git", "https://github.com/a/b.git"),
            ("ssh://git@git.example.org:2222/a/b.git", "https://git.example.org/a/b.git"),
            ("https://me:secret@github.com/a/b/", "https://github.com/a/b"),
            ("http://192.168.1.5:3000/a/b", "http://192.168.1.5:3000/a/b"),
        ];
        for (from, to) in good {
            assert_eq!(address(from).as_deref(), Some(to));
        }
        for bad in ["", "http://github.com/a/b", "/home/me/repo", "file:///a/b", "https://github.com/a", "ext::sh -c x"] {
            assert_eq!(address(bad), None, "{bad}");
        }
        assert_eq!(repository("https://github.com/a/b.git"), "a/b");
        assert_eq!((host("http://10.0.0.1:3000/a/b"), api("http://10.0.0.1:3000/a/b")).1, "http://10.0.0.1:3000/api/v1");
        assert_eq!(branch_for("Größe der Knöpfe: ändern!", "12345"), "maisbot/groesse-der-knoepfe-aendern-1234");
        assert_eq!(branch_for("你好", "12345"), "maisbot/1234");
    }

    #[tokio::test]
    async fn pushes_build_on_what_is_there() {
        let folder = std::env::temp_dir().join(format!("maisbot-git-{}", std::process::id()));
        std::fs::remove_dir_all(&folder).ok();
        let files = Files::new(&folder).unwrap();
        let (place, server) =
            (Place { project: "p".into(), session: "s".into() }, Place { project: "server".into(), session: "s".into() });
        for place in [&place, &server] {
            finish(files.git(place, &["init", "-q", "--bare", "-b", "main"]), b"").await.unwrap();
        }
        let login = GitLogin { host: "x".into(), name: "Me".into(), email: "me@example.org".into() };
        let remote = Remote {
            address: folder.join("server.git").to_string_lossy().into_owned(),
            login: StoredLogin { login, secret: "geheim".into() },
        };
        let commit = async |place: &Place, names: &[&str], parent: Option<&str>| {
            let blob = finish(files.git(place, &["hash-object", "-w", "--stdin"]), b"x").await.unwrap();
            let blob = String::from_utf8(blob).unwrap();
            let tree: String = names.iter().map(|name| format!("100644 blob {}\t{name}\n", blob.trim())).collect();
            let tree = String::from_utf8(finish(files.git(place, &["mktree"]), tree.as_bytes()).await.unwrap()).unwrap();
            let mut args = vec!["commit-tree", tree.trim(), "-m", "agent"];
            args.extend(parent.iter().flat_map(|parent| ["-p", *parent]));
            let mut command = files.git(place, &args);
            command.envs(["AUTHOR", "COMMITTER"].map(|role| (format!("GIT_{role}_NAME"), "a")));
            command.envs(["AUTHOR", "COMMITTER"].map(|role| (format!("GIT_{role}_EMAIL"), "a@a")));
            String::from_utf8(finish(command, b"").await.unwrap()).unwrap().trim().to_owned()
        };
        let plan = async |branch: &str, head: &str, state: &str, last: Option<&String>| {
            let wish = Wish { branch, message: "work", head, files: state, last: last.cloned(), base: last.cloned() };
            files.prepare_push(&place, &remote, &wish).await
        };
        let names = |plan: &PublishPlan| plan.files.iter().map(|file| file.path.clone()).collect::<Vec<_>>();

        // Into an empty repository, with a file that nobody has committed.
        let head = commit(&place, &["a"], None).await;
        let state = commit(&place, &["a", "b"], Some(&head)).await;
        let first = plan("main", &head, &state, None).await.unwrap();
        assert_eq!(
            (&first.main, &first.commits[..], names(&first)),
            (&None, &["work".into(), "agent".into()][..], vec!["a".into(), "b".into()])
        );
        files.push(&place, &remote, "main", &first.commit).await.unwrap();

        // A second branch only brings what is new, and the same again brings nothing.
        let state = commit(&place, &["a", "b", "c"], Some(&head)).await;
        let second = plan("next", &first.commit, &state, None).await.unwrap();
        assert_eq!((second.main.as_deref(), names(&second)), (Some("main"), vec!["c".into()]));
        files.push(&place, &remote, "next", &second.commit).await.unwrap();
        let again = plan("next", &first.commit, &state, Some(&second.commit)).await.unwrap();
        assert!(again.commits.is_empty() && again.commit == second.commit);
        // The VM does not know the pushed commit, but the next one follows it.
        let state = commit(&place, &["a", "d"], Some(&head)).await;
        let third = plan("next", &first.commit, &state, Some(&second.commit)).await.unwrap();
        assert_eq!((third.commits.len(), names(&third)), (1, vec!["b".into(), "c".into(), "d".into()]));
        files.push(&place, &remote, "next", &third.commit).await.unwrap();

        // An agent that never commits can still use a new branch.
        let state = commit(&place, &["a", "b", "x"], None).await;
        let fourth = plan("new", "", &state, Some(&second.commit)).await.unwrap();
        assert_eq!((fourth.commits.len(), names(&fourth)), (2, vec!["x".into()]));

        // Others were faster, or the files come from somewhere else.
        let theirs = commit(&server, &["z"], Some(&third.commit)).await;
        finish(files.git(&server, &["update-ref", "refs/heads/next", &theirs]), b"").await.unwrap();
        let error = plan("next", &first.commit, &state, Some(&third.commit)).await.unwrap_err();
        assert!(error.to_string().contains("does not know"), "{error}");
        assert!(files.push(&place, &remote, "next", &second.commit).await.is_err());
        let error = plan("other", "", &commit(&place, &["q"], None).await, None).await.unwrap_err();
        assert!(error.to_string().contains("no common history"), "{error}");
        assert!(plan("--force", &head, &state, None).await.is_err() && plan("a b", &head, &state, None).await.is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
