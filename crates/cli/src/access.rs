//! Who may use the hub.
use anyhow::Result;
use maisbot_protocol::{Access, AccessKind, Call, Reply};

use crate::{
    hub::{Hub, find, unexpected},
    words::{confirm, flag, length, line, now},
};

fn get(hub: &Hub) -> Result<Access> {
    let Reply::Access(access) = hub.call(&Call::Access)? else { return unexpected() };
    Ok(access)
}

fn kind(kind: AccessKind) -> &'static str {
    match kind {
        AccessKind::Browser => "browser",
        AccessKind::App => "app or command line",
        AccessKind::Runner => "device",
        AccessKind::Mcp => "program with tools",
    }
}

pub fn list(hub: &Hub) -> Result<()> {
    let access = get(hub)?;
    let ago = |at| format!("{} ago", length(now() - at));
    println!("Logged in");
    for key in &access.keys {
        let seen = if key.current { "this one".into() } else { ago(key.seen) };
        println!("  {}\n    id {}", line([&key.name, kind(key.kind), &key.address, &seen]), key.id);
    }
    println!("Passkeys (new ones are created in a browser)");
    for passkey in &access.passkeys {
        println!("  {}\n    id {}", line([&passkey.name, "used", &ago(passkey.used)]), passkey.id);
    }
    println!("Unused recovery codes: {}", access.recovery);
    println!("Last events");
    for event in access.events.iter().take(20) {
        println!("  {}", line([&event.what.replace('_', " "), &event.name, &event.address, &ago(event.at)]));
    }
    Ok(())
}

pub fn run(hub: &Hub, mut args: Vec<String>) -> Result<bool> {
    let yes = flag(&mut args, "--yes");
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words[..] {
        ["allow", code] => {
            let code = code.to_owned();
            let Reply::Pair(info) = hub.call(&Call::FindPair { code: code.clone() })? else { return unexpected() };
            let who = line([&info.name, kind(info.kind), &info.address]);
            confirm(&format!("Connect {who}? Only do this if you see the code there yourself."), yes)?;
            hub.call(&Call::AllowPair { code })?;
            println!("Connected");
        }
        ["block", name] => {
            let key = find("login", name, get(hub)?.keys, |key| vec![key.id.clone(), key.name.clone()])?;
            confirm(&format!("Block {}?", line([&key.name, kind(key.kind), &key.address])), yes)?;
            hub.call(&Call::Revoke { id: key.id })?;
        }
        ["remove-passkey", name] => {
            let passkey = find("passkey", name, get(hub)?.passkeys, |key| vec![key.id.clone(), key.name.clone()])?;
            confirm(&format!("Remove the passkey {}?", line([&passkey.name])), yes)?;
            hub.call(&Call::RemovePasskey { id: passkey.id })?;
        }
        ["new-key", name] => {
            let Reply::Key(key) = hub.call(&Call::NewKey { name: name.into() })? else { return unexpected() };
            eprintln!("This key is shown only once. The program sends it as \"Authorization: Bearer\" to {}/mcp", hub.url);
            println!("{key}");
        }
        ["new-recovery"] => {
            confirm("Replace all recovery codes? The old ones stop working.", yes)?;
            let Reply::Recovery(codes) = hub.call(&Call::NewRecovery)? else { return unexpected() };
            eprintln!("Keep these codes in a safe place. Each works once.");
            codes.iter().for_each(|code| println!("{code}"));
        }
        _ => return Ok(false),
    }
    Ok(true)
}
