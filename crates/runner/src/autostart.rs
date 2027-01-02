//! Starts the runner with the user's login. The file holds no secrets; the key stays in the data folder.
use std::{env, fs, path::PathBuf, process::Command};

use anyhow::{Context, Result, bail, ensure};

const NAME: &str = "maisbot-runner";
const LABEL: &str = "org.maisbot.runner";
/// Settings that the started runner keeps.
const SETTINGS: [&str; 10] = [
    "PATH",
    "MAISBOT_DEVICE",
    "MAISBOT_ICON",
    "MAISBOT_MAX_VMS",
    "MAISBOT_RUNNER_DATA",
    "MAISBOT_VM_CPUS",
    "MAISBOT_VM_DISK",
    "MAISBOT_VM_MEMORY",
    "MAISBOT_VM_PREFIX",
    "RUST_LOG",
];

enum System {
    Launchd,
    Systemd,
}

fn system() -> Result<System> {
    match env::consts::OS {
        "macos" => Ok(System::Launchd),
        "linux" => Ok(System::Systemd),
        other => bail!("starting by itself is not supported on {other} yet"),
    }
}

fn place(system: &System) -> Result<PathBuf> {
    let home = env::home_dir().context("no home folder")?;
    Ok(match system {
        System::Launchd => home.join(format!("Library/LaunchAgents/{LABEL}.plist")),
        System::Systemd => home.join(format!(".config/systemd/user/{NAME}.service")),
    })
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Quoted, with systemd's own placeholders switched off.
fn unit(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"))
}

/// A blocked device ends without an error, so it is not started again and again.
fn file(system: &System, program: &str, settings: &[(&str, String)], log: &str) -> String {
    match system {
        System::Launchd => {
            let all: String =
                settings.iter().map(|(name, value)| format!("<key>{name}</key><string>{}</string>", xml(value))).collect();
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{LABEL}</string>
<key>ProgramArguments</key><array><string>{}</string></array>
<key>EnvironmentVariables</key><dict>{all}</dict>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ThrottleInterval</key><integer>30</integer>
<key>ProcessType</key><string>Interactive</string>
<key>StandardErrorPath</key><string>{}</string>
</dict></plist>
"#,
                xml(program),
                xml(log)
            )
        }
        System::Systemd => {
            let all: String =
                settings.iter().map(|(name, value)| format!("Environment={}\n", unit(&format!("{name}={value}")))).collect();
            // A program path knows no variables, but `$` has to be doubled.
            let program = unit(program).replace('$', "$$");
            format!(
                "[Unit]\nDescription=Maisbot runner\n\n[Service]\nExecStart={program}\n{all}Restart=on-failure\nRestartSec=30\n\n\
                 [Install]\nWantedBy=default.target\n"
            )
        }
    }
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(program).args(args).status().with_context(|| format!("cannot run {program}"))?;
    ensure!(status.success(), "{program} failed: {status}");
    Ok(())
}

fn launchd_domain() -> Result<String> {
    let id = Command::new("/usr/bin/id").arg("-u").output()?;
    Ok(format!("gui/{}", String::from_utf8(id.stdout)?.trim()))
}

fn current(data: &std::path::Path) -> Result<String> {
    let program = env::current_exe()?.canonicalize()?;
    let program = program.to_str().context("the program has a strange path")?;
    let settings: Vec<_> = SETTINGS.iter().filter_map(|name| Some((*name, env::var(name).ok()?))).collect();
    let log = data.join("runner.log");
    Ok(file(&system()?, program, &settings, log.to_str().context("the data folder has a strange path")?))
}

pub fn show(data: &std::path::Path) -> Result<()> {
    print!("{}", current(data)?);
    Ok(())
}

pub fn on(data: &std::path::Path) -> Result<()> {
    let system = system()?;
    let path = place(&system)?;
    fs::create_dir_all(path.parent().context("no folder")?)?;
    fs::write(&path, current(data)?)?;
    let file = path.to_str().context("strange path")?;
    match system {
        System::Launchd => {
            let domain = launchd_domain()?;
            // Fails if it was not started before, which is fine.
            Command::new("/bin/launchctl").args(["bootout", &format!("{domain}/{LABEL}")]).output()?;
            run("/bin/launchctl", &["bootstrap", &domain, file])?;
        }
        System::Systemd => {
            run("systemctl", &["--user", "daemon-reload"])?;
            run("systemctl", &["--user", "enable", "--now", NAME])?;
            println!("To run it without anybody logged in: loginctl enable-linger");
        }
    }
    println!("The runner now starts by itself: {file}");
    Ok(())
}

/// Whether the runner starts with the next login.
#[cfg(target_os = "macos")]
pub fn is_on() -> bool {
    system().and_then(|system| place(&system)).is_ok_and(|path| path.exists())
}

/// Whether launchd has started this process and looks after it.
#[cfg(target_os = "macos")]
pub fn is_child() -> bool {
    env::var("XPC_SERVICE_NAME").is_ok_and(|name| name == LABEL)
}

/// Changes only what happens with the next login, because the runner that asks for it goes on.
#[cfg(target_os = "macos")]
pub fn set(data: &std::path::Path, on: bool) -> Result<()> {
    let path = place(&system()?)?;
    if on {
        fs::create_dir_all(path.parent().context("no folder")?)?;
        return Ok(fs::write(&path, current(data)?)?);
    }
    match fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

pub fn off() -> Result<()> {
    let system = system()?;
    let path = place(&system)?;
    ensure!(path.exists(), "the runner does not start by itself");
    match system {
        System::Launchd => {
            Command::new("/bin/launchctl").args(["bootout", &format!("{}/{LABEL}", launchd_domain()?)]).output()?;
        }
        System::Systemd => run("systemctl", &["--user", "disable", "--now", NAME])?,
    }
    fs::remove_file(&path)?;
    println!("The runner no longer starts by itself");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strange_names_stay_names() {
        let settings = [("MAISBOT_DEVICE", "a & \"b\" 100%".to_string())];
        let plist = file(&System::Launchd, "/x <y>/r", &settings, "/l");
        assert!(plist.contains("<string>/x &lt;y&gt;/r</string>") && plist.contains("<string>a &amp; \"b\" 100%</string>"));
        let unit = file(&System::Systemd, "/x $y/r", &settings, "/l");
        assert!(
            unit.contains("ExecStart=\"/x $$y/r\"\n") && unit.contains("Environment=\"MAISBOT_DEVICE=a & \\\"b\\\" 100%%\"\n")
        );
    }
}
