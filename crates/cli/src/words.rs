//! What the user types, before and while a command runs, and how values are shown.
use std::{
    io::{IsTerminal, Read, Write, stderr, stdin},
    time::SystemTime,
};

use anyhow::{Context, Result, bail};

/// Takes a word such as `--key` out of the arguments and tells whether it was there.
pub fn flag(args: &mut Vec<String>, name: &str) -> bool {
    let before = args.len();
    args.retain(|arg| arg != name);
    args.len() != before
}

/// Takes `--name value` out of the arguments.
pub fn option(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let Some(at) = args.iter().position(|arg| arg == name) else { return Ok(None) };
    if at + 1 == args.len() {
        bail!("a value is missing after {name}");
    }
    args.remove(at);
    Ok(Some(args.remove(at)))
}

/// Asks before something is lost for good.
pub fn confirm(question: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !stdin().is_terminal() {
        bail!("{question} Add --yes to do it without a question.");
    }
    if matches!(ask(&format!("{question} [y/N] "))?.to_lowercase().as_str(), "y" | "yes") {
        return Ok(());
    }
    bail!("nothing was changed")
}

pub fn ask(question: &str) -> Result<String> {
    // The output may go to another program, so questions do not belong there.
    eprint!("{question}");
    stderr().flush()?;
    let mut line = String::new();
    if stdin().read_line(&mut line)? == 0 {
        bail!("no answer");
    }
    Ok(line.trim().into())
}

/// Reads a key without showing it. Other programs hand it over as input. It never is an argument, because every
/// program on the computer can see those.
pub fn secret(question: &str) -> Result<String> {
    let text = if stdin().is_terminal() {
        rpassword::prompt_password(question).context("cannot read the key")?
    } else {
        let mut text = String::new();
        stdin().read_to_string(&mut text)?;
        text
    };
    let text = text.trim();
    if text.is_empty() {
        bail!("the key is missing");
    }
    Ok(text.into())
}

/// Milliseconds since 1970.
pub fn now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

/// A length of time, roughly.
pub fn length(milliseconds: i64) -> String {
    match milliseconds.max(0) / 60_000 {
        minutes @ 0..60 => format!("{minutes} min"),
        minutes @ 60..2880 => format!("{} h", minutes / 60),
        minutes => format!("{} days", minutes / 1440),
    }
}

pub fn size(bytes: u64) -> String {
    match bytes as f64 {
        bytes if bytes < 1e6 => format!("{:.0} kB", bytes / 1e3),
        bytes if bytes < 1e9 => format!("{:.0} MB", bytes / 1e6),
        bytes => format!("{:.1} GB", bytes / 1e9),
    }
}

/// Without characters that could control the terminal. Names, addresses and what agents write come from elsewhere.
pub fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

/// Joins what is not empty.
pub fn line<const N: usize>(parts: [&str; N]) -> String {
    plain(&parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_leave_the_other_words() {
        let mut args: Vec<String> = ["add", "--name", "Box", "x", "--key"].map(Into::into).into();
        assert_eq!(option(&mut args, "--name").unwrap().as_deref(), Some("Box"));
        assert!(flag(&mut args, "--key") && !flag(&mut args, "--key"));
        assert_eq!(args, ["add", "x"]);
        assert!(option(&mut vec!["--name".into()], "--name").is_err());
    }

    #[test]
    fn texts_cannot_control_the_terminal() {
        assert_eq!(plain("a\x1b[2J\rb\nc\u{9b}"), "a[2Jb\nc");
    }

    #[test]
    fn values_are_short() {
        assert_eq!(
            [length(-5), length(59 * 60_000), length(47 * 3_600_000), length(72 * 3_600_000)],
            ["0 min", "59 min", "47 h", "3 days"]
        );
        assert_eq!([size(1200), size(5_000_000), size(2_500_000_000)], ["1 kB", "5 MB", "2.5 GB"]);
    }
}
