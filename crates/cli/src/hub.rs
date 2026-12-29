//! Requests to the hub.
use std::{
    io::Read,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use robos_protocol::{
    Call, ExecRequest, ExecResult, ExecSpec, Overview, PROOF_NEEDED, ProjectInfo, Reply, SessionInfo, decode, encode,
};
use serde::de::DeserializeOwned;
use serde_bytes::ByteBuf;

/// The hub forgets a code for a confirmation after this time.
const PROOF_LIFE: Duration = Duration::from_secs(10 * 60);

pub struct Hub {
    pub url: String,
    pub key: String,
}

/// The hub answered something that does not belong to the call.
pub fn unexpected<T>() -> Result<T> {
    bail!("unexpected answer; update this program and the hub to the same version")
}

impl Hub {
    /// The answer, or why the hub refuses.
    fn ask(&self, path: &str, body: Option<(&str, Vec<u8>)>) -> Result<Result<Box<dyn Read>, String>> {
        let url = format!("{}{path}", self.url);
        let auth = format!("Bearer {}", self.key);
        let response = match body {
            Some((kind, data)) => ureq::post(&url)
                .config()
                .http_status_as_error(false)
                .build()
                .header("authorization", &auth)
                .header("content-type", kind)
                .send(&data[..]),
            None => ureq::get(&url).config().http_status_as_error(false).build().header("authorization", &auth).call(),
        }
        .context("the hub does not answer")?;
        let status = response.status();
        let mut reader = response.into_body().into_reader();
        if status.is_success() {
            return Ok(Ok(Box::new(reader)));
        }
        let mut text = String::new();
        reader.read_to_string(&mut text).ok();
        Ok(Err(match (status.as_u16(), text.trim()) {
            (401, _) => "the hub no longer knows this program; run: robos login <address>".into(),
            (_, "") => status.to_string(),
            (_, text) => text.into(),
        }))
    }

    pub fn send(&self, path: &str, body: Option<(&str, Vec<u8>)>) -> Result<Box<dyn Read>> {
        self.ask(path, body)?.map_err(|reason| anyhow!("hub: {reason}"))
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(serde_json::from_reader(self.send(path, None)?)?)
    }

    fn try_call(&self, call: &Call) -> Result<Result<Reply, String>> {
        match self.ask("/api/call", Some(("application/json", serde_json::to_vec(call)?)))? {
            Ok(answer) => Ok(Ok(serde_json::from_reader(answer).context("unreadable answer")?)),
            Err(reason) => Ok(Err(reason)),
        }
    }

    /// Carries out a call. If it needs the passkey, the user confirms it in a browser first.
    pub fn call(&self, call: &Call) -> Result<Reply> {
        let mut answer = self.try_call(call)?;
        if answer.as_ref().is_err_and(|reason| reason == PROOF_NEEDED) {
            self.prove()?;
            answer = self.try_call(call)?;
        }
        answer.map_err(|reason| anyhow!("hub: {reason}"))
    }

    fn prove(&self) -> Result<()> {
        let refused = |reason| anyhow!("hub: {reason}");
        let (code, link) = match self.try_call(&Call::AskProof)?.map_err(refused)? {
            Reply::Proof { code, link } => (code, link),
            Reply::Nothing => return Ok(()),
            _ => return unexpected(),
        };
        // Not into the output, which may go to another program.
        eprintln!("This needs your passkey. Open this page in a browser and confirm it there:\n\n  {link}\n");
        eprintln!("The page must show this code: {code}\nWaiting …");
        let start = Instant::now();
        while start.elapsed() < PROOF_LIFE {
            match self.try_call(&Call::AwaitProof)?.map_err(refused)? {
                Reply::Proven(true) => return Ok(()),
                Reply::Proven(false) => {}
                _ => return unexpected(),
            }
        }
        bail!("there was no confirmation")
    }

    pub fn create(&self, call: &Call) -> Result<()> {
        let Reply::Created(id) = self.call(call)? else { return unexpected() };
        println!("{id}");
        Ok(())
    }

    pub fn overview(&self) -> Result<Overview> {
        let Reply::Overview(overview) = self.call(&Call::Overview)? else { return unexpected() };
        Ok(overview)
    }

    pub fn session(&self, name: &str) -> Result<String> {
        Ok(self.session_info(name)?.id)
    }

    pub fn session_info(&self, name: &str) -> Result<SessionInfo> {
        let Overview { projects, sessions, .. } = self.overview()?;
        let project = |id: &str| projects.iter().find(|project| project.id == id).map_or("", |project| &project.name);
        find("session", name, sessions, |session| {
            let long = format!("{}/{}", project(&session.project), session.title);
            vec![session.id.clone(), session.title.clone(), long]
        })
    }

    pub fn project(&self, name: &str) -> Result<ProjectInfo> {
        find("project", name, self.overview()?.projects, |project| vec![project.id.clone(), project.name.clone()])
    }

    /// Where the web server of the session listens, as set for its project.
    pub fn port_of(&self, session: &str) -> Result<Option<u16>> {
        let Overview { sessions, projects, .. } = self.overview()?;
        let session = sessions.into_iter().find(|info| info.id == session);
        Ok(session.and_then(|session| projects.into_iter().find(|project| project.id == session.project)?.port))
    }

    pub fn device(&self, name: &str) -> Result<String> {
        let device = find("device", name, self.overview()?.devices, |device| vec![device.id.clone(), device.name.clone()])?;
        Ok(device.id)
    }

    pub fn exec(&self, session: &str, spec: ExecSpec, stdin: Vec<u8>) -> Result<ExecResult> {
        let request = ExecRequest { session: session.into(), spec, stdin: ByteBuf::from(stdin) };
        let mut data = Vec::new();
        self.send("/api/exec", Some(("application/msgpack", encode(&request))))?.read_to_end(&mut data)?;
        decode(&data)
    }
}

/// The only thing with this id or name. The first of `names` is the id.
pub fn find<T>(kind: &str, wanted: &str, all: Vec<T>, names: impl Fn(&T) -> Vec<String>) -> Result<T> {
    let same = |name: &String| name.to_lowercase() == wanted.to_lowercase();
    let mut found: Vec<T> = all.into_iter().filter(|item| names(item).iter().any(same)).collect();
    match found.len() {
        0 => bail!("there is no {kind} {wanted}"),
        1 => Ok(found.remove(0)),
        _ => {
            let ids: Vec<_> = found.iter().map(|item| names(item).swap_remove(0)).collect();
            bail!("several have this name, use an id: {}", ids.join(" "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn things_are_found_by_id_and_name() {
        let get = |wanted: &str| {
            let all = vec![("1", "Shop"), ("2", "Blog"), ("3", "blog")];
            find("project", wanted, all, |(id, name)| vec![id.to_string(), name.to_string()])
        };
        assert_eq!(get("shop").unwrap().0, "1");
        assert_eq!(get("3").unwrap().0, "3");
        assert_eq!(get("Blog").unwrap_err().to_string(), "several have this name, use an id: 2 3");
        assert_eq!(get("x").unwrap_err().to_string(), "there is no project x");
    }
}
