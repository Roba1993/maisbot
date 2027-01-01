//! The two addresses of the hub, from the settings of the container.
use std::env;

use anyhow::{Context, Result};
use webauthn_rs::prelude::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addresses {
    /// Where people open Maisbot. Passkeys belong to it.
    pub url: String,
    /// Where the pages of the VMs are. It has to be another name, because browsers separate pages by it.
    pub web: Option<String>,
    /// Whether a reverse proxy in front tells the addresses of visitors.
    pub proxy: bool,
}

/// Address without a path, and its name. The error says what is wrong.
fn parse(address: &str) -> Result<(String, String), &'static str> {
    let url = Url::parse(address.trim()).map_err(|_| "an address looks like https://maisbot.example.com")?;
    let host =
        url.domain().ok_or("an address needs a name such as maisbot.example.com; passkeys do not work with numbers")?.to_owned();
    let local = host == "localhost" || host.ends_with(".localhost");
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        _ => return Err("both addresses must begin with https, except on localhost"),
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() || !url.username().is_empty() {
        return Err("an address must have no path");
    }
    Ok((url.origin().ascii_serialization(), host))
}

impl Addresses {
    pub fn new(url: &str, web: Option<&str>, proxy: bool) -> Result<Self, &'static str> {
        let (url, host) = parse(url)?;
        let web = web.map(str::trim).filter(|web| !web.is_empty()).map(parse).transpose()?;
        // Cookies do not care about ports, so another port is not enough.
        if web.as_ref().is_some_and(|(_, other)| *other == host) {
            return Err("both addresses need different names; another port is not enough");
        }
        // With one of them unprotected, browsers block the frame.
        if web.as_ref().is_some_and(|(web, _)| web.starts_with("https:") != url.starts_with("https:")) {
            return Err("both addresses must begin with https, except on localhost");
        }
        Ok(Self { url, web: web.map(|(web, _)| web), proxy })
    }

    /// On one computer everything works by itself, because names below `localhost` always lead to it.
    fn local(url: &str) -> Option<String> {
        let mut url = Url::parse(url).ok().filter(|url| url.host_str() == Some("localhost"))?;
        url.set_host(Some("web.localhost")).ok()?;
        Some(url.origin().ascii_serialization())
    }

    /// From the surroundings. Without any the hub is for one computer.
    pub fn load() -> Result<Self> {
        let given = |name| env::var(name).ok().filter(|value| !value.trim().is_empty());
        let url = given("MAISBOT_URL").unwrap_or_else(|| "http://localhost:8470".into());
        let web = given("MAISBOT_WEB_URL").or_else(|| Self::local(&url));
        let proxy = given("MAISBOT_BEHIND_PROXY").is_some_and(|value| value.trim() == "1");
        Self::new(&url, web.as_deref(), proxy).map_err(anyhow::Error::msg).context("MAISBOT_URL or MAISBOT_WEB_URL")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_addresses_have_to_fit() {
        let new = |url, web| Addresses::new(url, web, true);
        let good = new(" https://Maisbot.example.com/ ", Some("https://maisbot-web.example.com")).unwrap();
        assert_eq!(good.url, "https://maisbot.example.com");
        assert_eq!(good.web.as_deref(), Some("https://maisbot-web.example.com"));
        assert_eq!(new("https://a.example", Some(" ")).unwrap().web, None);
        assert!(new("http://localhost:8470", Some("http://web.localhost:8470")).is_ok());
        for (url, web, error) in [
            ("a.example", None, "looks like"),
            ("https://1.2.3.4", None, "needs a name"),
            ("http://a.example", None, "begin with https"),
            ("https://a.example/x", None, "no path"),
            ("https://a.example", Some("https://a.example:8443"), "different names"),
            ("https://a.example", Some("http://web.localhost"), "begin with https"),
        ] {
            assert!(new(url, web).unwrap_err().contains(error), "{url} {web:?}");
        }
        assert_eq!(Addresses::local("http://localhost:81").as_deref(), Some("http://web.localhost:81"));
        assert_eq!(Addresses::local("https://a.example"), None);
    }
}
