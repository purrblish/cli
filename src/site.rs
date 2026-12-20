use std::fs::File;

use anyhow::{Context, bail};
use base64::{Engine, prelude::BASE64_STANDARD};
use ureq::{Agent, http::StatusCode};

use crate::state::RemoteState;

pub struct Site {
    agent: Agent,
    url: String,
    authorization: String,
}

impl Site {
    pub fn new(url: &str, password: &str) -> Self {
        // we look at the status ourselves, to tell what went wrong, don't
        // have ureq handle that.
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();

        // the server currently ignores the username, so this is easier.
        let credentials = BASE64_STANDARD.encode(format!("purrpush:{password}"));

        Self {
            agent,
            url: format!("{}/", url.trim_end_matches('/')),
            authorization: format!("Basic {credentials}"),
        }
    }

    /// Fetches what is deployed right now. `None` if the site has never
    /// been deployed to.
    pub fn state(&self) -> anyhow::Result<Option<RemoteState>> {
        let response = self
            .agent
            .get(format!("{}purrblish.state.json", self.url))
            .header("authorization", &self.authorization)
            .call()
            .with_context(|| format!("connect to {}", self.url))?;

        match response.status() {
            StatusCode::OK => serde_json::from_reader(response.into_body().into_reader())
                .map(Some)
                .context("the server sent a deploy state that makes no sense"),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(failure(response)),
        }
    }

    /// Sends the archive: as a patch on top of the given revision if the
    /// site has one, as the whole site otherwise. Returns the revision that
    /// is live afterwards.
    pub fn deploy(&self, archive: File, revision: Option<&str>) -> anyhow::Result<String> {
        let request = match revision {
            // always sanity-checking `If-Match`, because a timing issue here
            // would make delta-updates rather broken.
            Some(revision) => self
                .agent
                .patch(&self.url)
                .header("if-match", format!("\"{revision}\"")),
            None => self.agent.put(&self.url),
        };
        let response = request
            .header("authorization", &self.authorization)
            .send(archive)
            .context("upload")?;

        match response.status() {
            StatusCode::NO_CONTENT => response
                .headers()
                .get("etag")
                .and_then(|etag| etag.to_str().ok())
                .map(|etag| etag.trim_matches('"').to_owned())
                .context("the server didn't say which revision is live now"),
            StatusCode::PRECONDITION_FAILED => {
                bail!(
                    "the site was deployed to in the meantime, so the upload was refused; run again"
                )
            }
            _ => Err(failure(response)),
        }
    }
}

fn failure(response: ureq::http::Response<ureq::Body>) -> anyhow::Error {
    let status = response.status();
    let message = match status {
        StatusCode::UNAUTHORIZED => "wrong password".to_owned(),
        StatusCode::PAYLOAD_TOO_LARGE => "the upload is larger than the server accepts".to_owned(),
        _ => response.into_body().read_to_string().unwrap_or_default(),
    };
    anyhow::anyhow!("the server refused ({status}): {}", message.trim())
}
