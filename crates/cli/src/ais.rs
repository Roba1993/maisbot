//! The AIs of the hub.
use std::time::Duration;

use anyhow::{Context, Result, bail};
use maisbot_protocol::{Account, Agent, Ai, AiLogin, CLAUDE, CODEX, Call, Limit, LoginWay, Model, Overview, Reply};

use crate::{
    hub::{Hub, find, unexpected},
    words::{ask, confirm, flag, length, line, now, option, plain, secret},
};

/// So many models are offered at once if a server has more.
const FEW: usize = 20;

pub fn limits(limits: &[Limit], id: &str) -> Vec<String> {
    let agent = match id {
        CLAUDE => Agent::Claude,
        CODEX => Agent::Codex,
        _ => return Vec::new(),
    };
    let shown = |limit: &Limit| {
        let window = length(limit.minutes as i64 * 60_000);
        format!("{}% of {window} used, new in {}", limit.percent, length(limit.resets - now()))
    };
    limits.iter().filter(|limit| limit.agent == agent).map(shown).collect()
}

pub fn state(ai: &Ai) -> String {
    match &ai.account {
        _ if !ai.enabled => "off".into(),
        Account::LoggedOut => format!("not logged in; run: maisbot ai login {}", ai.id),
        Account::LoggedIn { name, plan } => line(["logged in", name, plan]),
        Account::Unknown if ai.is_own() => plain(ai.address.as_deref().unwrap_or_default()),
        Account::Unknown => "the agents are starting".into(),
    }
}

pub fn list(hub: &Hub) -> Result<()> {
    let Overview { ais, limits: all, .. } = hub.overview()?;
    for ai in &ais {
        println!("{}: {}", plain(&ai.name), state(ai));
        println!("  id {}", ai.id);
        if ai.is_own() {
            let context =
                ai.context.map_or("context as the server says".into(), |count| format!("context at most {count} tokens"));
            println!("  {context}{}", if ai.secret { ", with key" } else { "" });
        }
        limits(&all, &ai.id).iter().for_each(|limit| println!("  {limit}"));
        for model in &ai.models {
            let standard = if ai.preferred() == Some(model) { "  (standard)" } else { "" };
            let label = if model.label == model.name { String::new() } else { format!("  {}", plain(&model.label)) };
            println!("  {} {}{label}{standard}", if model.shown { "+" } else { "-" }, plain(&model.name));
        }
    }
    println!("\n+ is offered for tasks, - is hidden");
    Ok(())
}

fn get(hub: &Hub, name: &str) -> Result<Ai> {
    find("AI", name, hub.overview()?.ais, |ai| vec![ai.id.clone(), ai.name.clone()])
}

fn save(hub: &Hub, ai: Ai, secret: Option<String>) -> Result<()> {
    hub.call(&Call::SaveAi { ai, secret }).map(drop)
}

/// Asks the server for its models. Those that it no longer has are dropped.
fn find_models(hub: &Hub, ai: &mut Ai, secret: Option<&String>) -> Result<()> {
    let Reply::Models(names) = hub.call(&Call::FindModels { ai: ai.clone(), secret: secret.cloned() })? else {
        return unexpected();
    };
    let few = names.len() <= FEW;
    let old = std::mem::take(&mut ai.models);
    let shown = |name: &String| old.iter().find(|model| model.name == *name).map_or(few, |model| model.shown);
    ai.models = names.into_iter().map(|name| Model { shown: shown(&name), label: name.clone(), name, added: true }).collect();
    if !ai.models.iter().any(|model| Some(&model.name) == ai.standard.as_ref()) {
        ai.standard = ai.models.first().filter(|_| few).map(|model| model.name.clone());
    }
    println!("{} models found", ai.models.len());
    if !few {
        println!("Choose which ones to offer: maisbot ai show <AI> <model>");
    }
    Ok(())
}

/// A key from the user, or an empty one that removes the old.
fn key(args: &mut Vec<String>) -> Result<Option<String>> {
    if flag(args, "--no-key") {
        return Ok(Some(String::new()));
    }
    Ok(if flag(args, "--key") { Some(secret("Key of the server: ")?) } else { None })
}

/// An upper limit, or `auto` for what the server has.
fn context(args: &mut Vec<String>) -> Result<Option<Option<u32>>> {
    let read = |text: String| match &*text {
        "auto" => Ok(None),
        text => text.parse().map(Some).context("the context is a number of tokens, or auto"),
    };
    option(args, "--context")?.map(read).transpose()
}

pub fn run(hub: &Hub, mut args: Vec<String>) -> Result<bool> {
    let yes = flag(&mut args, "--yes");
    let word = args.first().cloned().unwrap_or_default();
    if word == "login" {
        let console = flag(&mut args, "--console");
        let way = match flag(&mut args, "--key") {
            _ if console => LoginWay::Console,
            true => LoginWay::Key(secret("API key: ")?),
            false => LoginWay::Subscription,
        };
        let [_, name] = &args[..] else { return Ok(false) };
        return log_in(hub, get(hub, name)?, way).map(|()| true);
    }
    if word == "add" {
        let (secret, context) = (key(&mut args)?, context(&mut args)?.flatten());
        let [_, name, address] = &args[..] else { return Ok(false) };
        let address = Some(address.clone());
        let mut ai = Ai { name: name.clone(), enabled: true, address, context, ..Default::default() };
        find_models(hub, &mut ai, secret.as_ref())?;
        return save(hub, ai, secret).map(|()| true);
    }
    if word == "change" {
        let (name, address) = (option(&mut args, "--name")?, option(&mut args, "--address")?);
        let (secret, context) = (key(&mut args)?, context(&mut args)?);
        let [_, old] = &args[..] else { return Ok(false) };
        let mut ai = get(hub, old)?;
        if !ai.is_own() {
            bail!("only an added AI has a name and an address to change");
        }
        ai.name = name.unwrap_or(ai.name);
        ai.address = address.or(ai.address);
        ai.context = context.unwrap_or(ai.context);
        return save(hub, ai, secret).map(|()| true);
    }
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words[..] {
        ["logout", name] => {
            let ai = get(hub, name)?;
            confirm(&format!("Log out {} on the hub?", plain(&ai.name)), yes)?;
            hub.call(&Call::LogOutAi { id: ai.id })?;
        }
        ["cancel", name] => drop(hub.call(&Call::CancelLogin { id: get(hub, name)?.id })?),
        ["models", name] => {
            let mut ai = get(hub, name)?;
            if !ai.is_own() {
                bail!("the hub learns the models of {} by itself, see: maisbot ais", plain(&ai.name));
            }
            find_models(hub, &mut ai, None)?;
            save(hub, ai, None)?;
        }
        ["show" | "hide", name, model] => {
            let mut ai = get(hub, name)?;
            let shown = words[0] == "show";
            match ai.models.iter_mut().find(|known| known.name == model) {
                Some(model) => model.shown = shown,
                // Providers often know more models than they list.
                None if shown => ai.models.push(Model { name: model.into(), label: model.into(), shown, added: true }),
                None => bail!("there is no model {model}"),
            }
            save(hub, ai, None)?;
        }
        ["standard", name] => save(hub, Ai { standard: None, ..get(hub, name)? }, None)?,
        ["standard", name, model] => save(hub, Ai { standard: Some(model.into()), ..get(hub, name)? }, None)?,
        ["on" | "off", name] => save(hub, Ai { enabled: words[0] == "on", ..get(hub, name)? }, None)?,
        ["delete", name] => {
            let ai = get(hub, name)?;
            confirm(&format!("Delete the AI {}?", plain(&ai.name)), yes)?;
            hub.call(&Call::DeleteAi { id: ai.id })?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Shows what the provider's own program says, until the login has ended.
fn log_in(hub: &Hub, ai: Ai, way: LoginWay) -> Result<()> {
    let id = ai.id;
    hub.call(&Call::LogInAi { id: id.clone(), way })?;
    let mut shown = AiLogin::default();
    // The program needs a moment to start.
    let mut begun = false;
    for _ in 0..1200 {
        std::thread::sleep(Duration::from_millis(500));
        let ai = get(hub, &id)?;
        let Some(login) = ai.login else {
            if matches!(ai.account, Account::LoggedIn { .. }) {
                println!("{}", state(&Ai { login: None, ..ai }));
                return Ok(());
            }
            if begun {
                bail!("the login was cancelled");
            }
            continue;
        };
        begun = true;
        if login.failed {
            hub.call(&Call::CancelLogin { id })?;
            bail!("the login failed: {}", plain(login.text.trim()));
        }
        if let Some(link) = login.link.as_ref().filter(|link| shown.link.as_ref() != Some(link)) {
            println!("Open this page in a browser:\n\n  {}\n", plain(link));
        }
        if let Some(code) = login.code.as_ref().filter(|code| shown.code.as_ref() != Some(code)) {
            println!("Enter this code there: {}", plain(code));
        }
        let asks = login.input && !shown.input;
        shown = login;
        if asks {
            let text = ask("The code from that page: ")?;
            hub.call(&Call::LoginInput { id: id.clone(), text })?;
        }
    }
    bail!("the login took too long; maisbot ai cancel {id} ends it")
}
