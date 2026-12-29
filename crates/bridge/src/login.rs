//! Logging in at the providers. The unchanged programs of the providers do this themselves: `claude auth login` with its
//! own output and input, and the login of the Codex app-server. The bridge only passes on what they say.
use std::{collections::HashMap, process::Stdio, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use maisbot_protocol::{Account, Agent, AgentEvent, AiLogin, FromBridge, LoginWay};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    task::{AbortHandle, JoinSet},
    time::timeout,
};

use crate::{Settings, claude, codex::Codex};

/// Nobody needs longer to log in.
const LIFE: Duration = Duration::from_secs(20 * 60);
const ANSWER: Duration = Duration::from_secs(30);
/// Longest text of a login that is shown.
const TEXT: usize = 4000;

/// What every login needs.
#[derive(Clone)]
struct Shared {
    settings: Settings,
    codex: Arc<Codex>,
    to: mpsc::UnboundedSender<FromBridge>,
}

/// The logins in progress, one for each agent.
pub struct Logins {
    context: Shared,
    open: HashMap<Agent, (mpsc::UnboundedSender<String>, AbortHandle)>,
    /// Dropping it ends them.
    tasks: JoinSet<()>,
}

impl Logins {
    /// Also tells the hub who is logged in now.
    pub fn new(settings: Settings, codex: Arc<Codex>, to: mpsc::UnboundedSender<FromBridge>) -> Self {
        let mut this = Self { context: Shared { settings, codex, to }, open: HashMap::new(), tasks: JoinSet::new() };
        for agent in [Agent::Claude, Agent::Codex] {
            let context = this.context.clone();
            this.tasks.spawn(async move { context.report(agent).await });
        }
        this
    }

    pub fn start(&mut self, agent: Agent, way: LoginWay) {
        self.cancel(agent);
        let (input, inputs) = mpsc::unbounded_channel();
        let context = self.context.clone();
        let task = self.tasks.spawn(async move { context.log_in(agent, way, inputs).await });
        self.open.insert(agent, (input, task));
    }

    pub fn input(&self, agent: Agent, text: String) {
        if let Some((input, _)) = self.open.get(&agent) {
            input.send(text).ok();
        }
    }

    pub fn cancel(&mut self, agent: Agent) {
        if let Some((_, task)) = self.open.remove(&agent) {
            task.abort();
        }
        self.context.show(agent, None);
        // Ended tasks are of no use any more.
        while self.tasks.try_join_next().is_some() {}
    }

    pub fn log_out(&mut self, agent: Agent) {
        self.cancel(agent);
        let context = self.context.clone();
        self.tasks.spawn(async move {
            let result = match agent {
                Agent::Claude => claude_log_out(&context.settings).await,
                Agent::Codex => context.codex.log_out().await,
            };
            if let Err(error) = result {
                context.show(agent, Some(AiLogin { text: format!("{error:#}"), failed: true, ..Default::default() }));
            }
            context.report(agent).await;
        });
    }
}

impl Shared {
    fn send(&self, event: AgentEvent) {
        self.to.send(FromBridge { turn: 0, event }).ok();
    }

    fn show(&self, agent: Agent, login: Option<AiLogin>) {
        self.send(AgentEvent::Login { agent, login });
    }

    /// Tells the hub what depends on the login.
    async fn report(&self, agent: Agent) {
        let account = match agent {
            Agent::Claude => claude_account(&self.settings).await,
            Agent::Codex => self.codex.account().await,
        };
        let account = account.unwrap_or_else(|error| {
            tracing::warn!("account of {agent:?}: {error:#}");
            Account::Unknown
        });
        let logged_in = matches!(account, Account::LoggedIn { .. });
        self.send(AgentEvent::Account { agent, account });
        // They depend on the subscription.
        let models = match agent {
            Agent::Claude => claude::models(&self.settings).await,
            Agent::Codex => self.codex.models().await,
        };
        match models {
            Ok((models, usual)) => self.send(AgentEvent::Models { agent, models, usual }),
            Err(error) => tracing::warn!("models of {agent:?}: {error:#}"),
        }
        // An API key has no limits.
        if agent == Agent::Codex
            && logged_in
            && let Ok(limits) = self.codex.limits().await
        {
            self.send(AgentEvent::Limits { limits });
        }
    }

    async fn log_in(self, agent: Agent, way: LoginWay, inputs: mpsc::UnboundedReceiver<String>) {
        self.show(agent, Some(AiLogin::default()));
        let mut last = AiLogin::default();
        let work = async {
            match agent {
                Agent::Claude => {
                    claude_log_in(&self.settings, &way, inputs, &mut last, |login| self.show(agent, Some(login))).await
                }
                Agent::Codex => self.codex.log_in(&way, |login| self.show(agent, Some(login))).await,
            }
        };
        let result = timeout(LIFE, work).await.unwrap_or_else(|_| Err(anyhow::anyhow!("the login took too long")));
        match result {
            Ok(()) => {
                self.report(agent).await;
                self.show(agent, None);
            }
            Err(error) => {
                let text = if last.text.is_empty() { format!("{error:#}") } else { last.text };
                self.show(agent, Some(AiLogin { text, failed: true, ..Default::default() }));
            }
        }
    }
}

/// The last address in a text that the program printed.
fn link(text: &str) -> Option<String> {
    let start = text.rfind("https://")?;
    let end = text[start..].find(|c: char| c.is_whitespace() || c.is_control());
    // Without an end the rest may still be on its way.
    Some(text[start..start + end?].to_owned())
}

async fn claude_log_in(
    settings: &Settings,
    way: &LoginWay,
    mut inputs: mpsc::UnboundedReceiver<String>,
    login: &mut AiLogin,
    show: impl Fn(AiLogin),
) -> Result<()> {
    let mut command = claude::command(settings);
    command.args(["auth", "login"]);
    match way {
        LoginWay::Subscription => {}
        LoginWay::Console => drop(command.arg("--console")),
        LoginWay::Key(_) => bail!("Claude Code has no such login"),
    }
    // The user's browser is somewhere else.
    command.env("BROWSER", "true").current_dir(&settings.work).kill_on_drop(true);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Claude Code could not start")?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let (mut stdout, mut stderr) = (child.stdout.take().context("no stdout")?, child.stderr.take().context("no stderr")?);
    let mut printed = Vec::new();
    let (mut out, mut err) = ([0; 4096], [0; 4096]);
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        tokio::select! {
            Some(text) = inputs.recv() => {
                stdin.write_all(format!("{text}\n").as_bytes()).await.ok();
                continue;
            }
            count = stdout.read(&mut out), if out_open => match count? {
                0 => out_open = false,
                count => printed.extend_from_slice(&out[..count]),
            },
            count = stderr.read(&mut err), if err_open => match count? {
                0 => err_open = false,
                count => printed.extend_from_slice(&err[..count]),
            },
        }
        let all = String::from_utf8_lossy(&printed);
        let link = link(&all);
        let text = all.chars().take(TEXT).collect();
        *login = AiLogin { text, input: link.is_some(), link, code: None, failed: false };
        show(login.clone());
    }
    let status = child.wait().await?;
    if status.success() { Ok(()) } else { bail!("Claude Code ended ({status})") }
}

async fn claude_auth(settings: &Settings, action: &str) -> Result<std::process::Output> {
    let mut command = claude::command(settings);
    command.args(["auth", action]).current_dir(&settings.work).stdin(Stdio::null()).kill_on_drop(true);
    Ok(timeout(ANSWER, command.output()).await.context("Claude Code gave no answer")??)
}

async fn claude_log_out(settings: &Settings) -> Result<()> {
    let output = claude_auth(settings, "logout").await?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// Without a login the program ends with an error, but its answer is the same.
async fn claude_account(settings: &Settings) -> Result<Account> {
    let output = claude_auth(settings, "status").await?;
    account(&serde_json::from_slice(&output.stdout).context("unreadable answer of Claude Code")?)
}

fn account(state: &Value) -> Result<Account> {
    let text = |name: &str| state[name].as_str().unwrap_or_default().to_owned();
    match state["loggedIn"].as_bool().context("unknown answer of Claude Code")? {
        true if state["subscriptionType"].is_string() => {
            Ok(Account::LoggedIn { name: text("email"), plan: text("subscriptionType") })
        }
        true => Ok(Account::LoggedIn { name: text("email"), plan: "API".into() }),
        false => Ok(Account::LoggedOut),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn finds_the_whole_address() {
        assert_eq!(link("visit:\nhttps://a.example/x?y=1\nPaste"), Some("https://a.example/x?y=1".into()));
        assert_eq!(link("visit:\nhttps://a.example/x?y"), None);
        assert_eq!(link("http://a.example "), None);
    }

    #[test]
    fn reads_the_account_of_claude() {
        let state = json!({"loggedIn": true, "email": "a@example.com", "subscriptionType": "max"});
        assert_eq!(account(&state).unwrap(), Account::LoggedIn { name: "a@example.com".into(), plan: "max".into() });
        assert_eq!(account(&json!({"loggedIn": false})).unwrap(), Account::LoggedOut);
        assert!(account(&json!({})).is_err());
    }
}
