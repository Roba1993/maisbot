//! Exchangeable VM runtime. Only this crate knows microsandbox.
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use robos_protocol::ExecSpec;
use tokio::process::Command;

#[async_trait::async_trait]
pub trait VmRuntime: Send + Sync {
    /// Prepares what all VMs share. Slow the first time only.
    async fn prepare(&self) -> Result<()>;
    /// Creates the VM or starts it again with its files intact. Returns whether it is new.
    async fn ensure(&self, name: &str, internet: bool) -> Result<bool>;
    /// Deletes the VM with its files. Fine if there is none.
    async fn remove(&self, name: &str) -> Result<()>;
    async fn stop(&self, name: &str) -> Result<()>;
    /// Names of the running VMs that belong to robos.
    async fn running(&self) -> Result<Vec<String>>;
    /// A command that runs `spec` in the VM. Killing it also ends the process in the VM.
    fn command(&self, name: &str, spec: &ExecSpec) -> Command;
}

pub struct Limits {
    pub cpus: u32,
    pub memory: String,
}

pub struct Microsandbox {
    pub limits: Limits,
}

const IMAGE: &str = "debian:13-slim";
/// Change the number whenever base.sh or a file in guest/ changes.
const BASE: &str = "robos-base-3";
const PREFIX: &str = "robos-s-";

/// The setup of the base VM with the programs that it installs.
fn base_script() -> String {
    include_str!("base.sh")
        .replace("@browser@", include_str!("guest/browser.py"))
        .replace("@console@", include_str!("guest/console.py"))
}

fn valid(name: &str) -> Result<String> {
    if name.is_empty() || name.len() > 40 || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
        bail!("invalid VM name");
    }
    Ok(format!("{PREFIX}{name}"))
}

async fn msb(args: &[&str]) -> Result<String> {
    let out =
        Command::new("msb").args(args).stdin(Stdio::null()).kill_on_drop(true).output().await.context("msb is not installed")?;
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        bail!("msb {}: {}", args[0], error.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Reads `NAME ... STATUS` tables of `msb ls`.
fn parse_list(table: &str) -> Vec<(String, bool)> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?.to_string();
            Some((name, words.any(|w| w == "running")))
        })
        .collect()
}

#[async_trait::async_trait]
impl VmRuntime for Microsandbox {
    async fn prepare(&self) -> Result<()> {
        if msb(&["snapshot", "list"]).await?.lines().any(|l| l.split_whitespace().next() == Some(BASE)) {
            return Ok(());
        }
        tracing::info!("preparing the base VM, this takes a few minutes once");
        msb(&["create", "--name", BASE, "--replace", "--cpus", "4", "--memory", "2G", "--net", "public", IMAGE]).await?;
        msb(&["exec", "-q", BASE, "--", "sh", "-c", &base_script()]).await.context("base VM setup failed")?;
        msb(&["stop", BASE]).await?;
        msb(&["snapshot", "create", BASE, "--sandbox", BASE, "--name", "ready"]).await?;
        tracing::info!("base VM is ready");
        Ok(())
    }

    async fn remove(&self, name: &str) -> Result<()> {
        let vm = valid(name)?;
        let Some((_, running)) = parse_list(&msb(&["ls"]).await?).into_iter().find(|(n, _)| *n == vm) else { return Ok(()) };
        if running {
            msb(&["stop", &vm]).await?;
        }
        msb(&["rm", &vm]).await.map(drop)
    }

    async fn ensure(&self, name: &str, internet: bool) -> Result<bool> {
        let vm = valid(name)?;
        match parse_list(&msb(&["ls"]).await?).into_iter().find(|(n, _)| *n == vm) {
            Some((_, true)) => {}
            Some((_, false)) => drop(msb(&["start", &vm]).await?),
            None => {
                let cpus = self.limits.cpus.to_string();
                // "public" allows the internet only: no home network, host or other VMs.
                msb(&[
                    "create",
                    "--name",
                    &vm,
                    // The long name would fill half of every prompt.
                    "--hostname",
                    "vm",
                    "--cpus",
                    &cpus,
                    "--memory",
                    &self.limits.memory,
                    "--net",
                    if internet { "public" } else { "none" },
                    "--from-snapshot",
                    BASE,
                ])
                .await?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn stop(&self, name: &str) -> Result<()> {
        msb(&["stop", &valid(name)?]).await.map(drop)
    }

    async fn running(&self) -> Result<Vec<String>> {
        let list = parse_list(&msb(&["ls"]).await?);
        Ok(list.into_iter().filter(|(_, up)| *up).filter_map(|(n, _)| n.strip_prefix(PREFIX).map(Into::into)).collect())
    }

    fn command(&self, name: &str, spec: &ExecSpec) -> Command {
        let mut command = Command::new("msb");
        // An invalid name cannot match any VM, so msb reports the error.
        let vm = valid(name).unwrap_or_else(|_| format!("{PREFIX}invalid"));
        command.args(["exec", "-q", "--stream", "-u", "agent", "-w", &spec.cwd, &vm, "--"]).args(&spec.argv).kill_on_drop(true);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_smuggle_options() {
        assert!(valid("abc123").is_ok());
        for bad in ["", "--help", "a b", "../x", "A"] {
            assert!(valid(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn list_reads_name_and_state() {
        let table = "NAME   IMAGE   STATUS   CREATED\nrobos-s-a  debian:13-slim  running  2026-12-28 19:47:03\nrobos-s-b  debian:13-slim  stopped  2026-12-28 19:47:03\n";
        assert_eq!(parse_list(table), [("robos-s-a".into(), true), ("robos-s-b".into(), false)]);
    }
}
