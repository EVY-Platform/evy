//! Downloading the model into the Ollama of this computer.

use anyhow::{Context as _, Result, anyhow, bail};
use evy_contracts::OLLAMA;
use evy_contracts::parts::REPAIR_TEXT;
use futures::StreamExt as _;

use super::Worker;
use super::answers::PullProgress;
use crate::api::model::ModelState;
use crate::config::Component;
use crate::deps::progress::ProgressSink;

/// What a download said last.
#[derive(Default)]
struct Told {
    /// Ollama's own words.
    status: String,
    /// As I read it.
    step: String,
}

impl Worker {
    /// `POST /api/pull`, publishing every progress line as `ModelState::Pulling` and each new step to
    /// `progress`. Dropping it closes the request, which ends the download: Ollama keeps what is there.
    pub(super) async fn pull(&self, progress: &ProgressSink) -> Result<()> {
        let path = &OLLAMA.paths.pull;
        let resp = self
            .http
            .post(self.url(path))
            .json(&serde_json::json!({ "model": self.config.model, "stream": OLLAMA.pull_stream }))
            .send()
            .await
            .map_err(|e| self.pull_error(e, &format!("POST {path}")))?
            .error_for_status()
            .with_context(|| format!("POST {path}"))?;
        let mut body = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut told = Told::default();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| self.pull_error(e, "reading pull progress"))?;
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                if self.pull_line(&line, &mut told, progress)? {
                    return Ok(());
                }
            }
        }
        if !buf.is_empty() && self.pull_line(&buf, &mut told, progress)? {
            return Ok(());
        }
        bail!(
            "the pull ended without success (last status: {:?})",
            told.status
        )
    }

    /// The client's read timeout firing during a pull means Ollama sent nothing for
    /// `pull_idle_timeout` (a connect timeout is reported as is).
    fn pull_error(&self, e: reqwest::Error, what: &str) -> anyhow::Error {
        if e.is_timeout() && !e.is_connect() {
            let idle = self.config.timing.pull_idle_timeout.as_secs();
            anyhow!("no progress for {idle} s")
        } else {
            anyhow::Error::new(e).context(what.to_owned())
        }
    }

    /// Handle one NDJSON progress line. `Ok(true)` on `success`.
    fn pull_line(&self, line: &[u8], told: &mut Told, progress: &ProgressSink) -> Result<bool> {
        let line = line.trim_ascii();
        if line.is_empty() {
            return Ok(false);
        }
        let p: PullProgress = serde_json::from_slice(line).context("parsing pull progress")?;
        if let Some(error) = p.error {
            return Err(anyhow!(error));
        }
        let status = p.status.unwrap_or_default();
        if status == OLLAMA.pull_success {
            return Ok(true);
        }
        if status != told.status {
            self.log.info(Component::Model, format!("pull: {status}"));
            told.status.clone_from(&status);
        }
        let step = REPAIR_TEXT.steps.download(p.completed, p.total);
        if step != told.step {
            progress.report(&step);
            told.step = step;
        }
        self.update(|s| {
            s.state = ModelState::Pulling {
                status,
                completed: p.completed,
                total: p.total,
            }
        });
        Ok(false)
    }
}
