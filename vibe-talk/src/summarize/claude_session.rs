//! A warm persistent Claude session as a summariser. `#1331 claude-session-summarizer`.
//!
//! Uses [`super::session_pool::SessionPoolSummarizer`] with [`claude_stream_session::session::Session`].
//! Tools are fully disabled (`--tools ""`, `--permission-prompts none`, empty sandbox CWD).

use std::time::Duration;

use claude_stream_session::session::{Error as SessionError, Session, SessionConfig};

use crate::config::LlmConfig;

use super::session_pool::{empty_sandbox_dir, SessionFactory, SessionPoolSummarizer, WarmSession};
use super::SummaryError;

/// The slug this backend contributes to the cache key.
pub const BACKEND: &str = "claude_session";

pub(crate) fn map_stream_error(setting: &'static str, error: SessionError) -> SummaryError {
    match error {
        SessionError::Spawn(error) => {
            SummaryError::NotConfigured(Box::leak(format!("{setting} ({error})").into_boxed_str()))
        }
        SessionError::Died => SummaryError::Transport("session ended mid-turn".to_owned()),
        SessionError::Refused(message) => SummaryError::Refused(message),
        SessionError::Shape(message) => SummaryError::Shape(message),
        SessionError::Timeout(limit) => {
            SummaryError::Transport(format!("session timed out after {}s", limit.as_secs()))
        }
    }
}

/// Wrapper implementing [`WarmSession`] over [`claude_stream_session::session::Session`].
pub struct StreamSession {
    inner: Session,
    setting: &'static str,
}

impl StreamSession {
    /// Wrap a spawned [`Session`] with the config key name used in error reporting.
    pub fn new(inner: Session, setting: &'static str) -> Self {
        Self { inner, setting }
    }
}

impl WarmSession for StreamSession {
    fn complete(&mut self, prompt: &str, timeout: Duration) -> Result<String, SummaryError> {
        self.inner
            .complete_with_timeout(prompt, Some(timeout))
            .map(|turn| turn.text)
            .map_err(|error| map_stream_error(self.setting, error))
    }

    fn turns(&self) -> u64 {
        self.inner.turns()
    }

    fn tokens(&self) -> u64 {
        self.inner.tokens()
    }
}

/// Factory spawning warm `claude` sessions with tools completely disabled (`--tools ""`).
pub struct ClaudeFactory {
    program: String,
    effort: Option<String>,
}

impl SessionFactory for ClaudeFactory {
    type Session = StreamSession;

    fn backend(&self) -> &'static str {
        BACKEND
    }

    fn describe(&self) -> &'static str {
        "Claude session"
    }

    fn spawn(&self, model: &str, _timeout: Duration) -> Result<Self::Session, SummaryError> {
        let config = SessionConfig {
            program: self.program.clone(),
            model: Some(model.to_owned()),
            effort: self.effort.clone(),
            arguments: Vec::new(),
            working_dir: Some(empty_sandbox_dir()),
        };
        let session = Session::spawn(config)
            .map_err(|error| map_stream_error("summaries.llm.claude_program", error))?;
        Ok(StreamSession::new(session, "summaries.llm.claude_program"))
    }
}

/// The `claude_session` summariser: a warm pool behind [`super::Summarizer`].
pub type ClaudeSessionSummarizer = SessionPoolSummarizer<ClaudeFactory>;

/// Build a [`ClaudeSessionSummarizer`] from `[summaries.llm]`.
#[must_use]
pub fn new(config: LlmConfig) -> ClaudeSessionSummarizer {
    let factory = ClaudeFactory {
        program: config.claude_program.clone(),
        effort: config.effort.clone(),
    };
    SessionPoolSummarizer::new(config, factory)
}

#[cfg(test)]
mod tests {
    use super::super::{Summarizer, SummaryRequest};
    use super::*;

    fn config(program: String) -> LlmConfig {
        LlmConfig {
            backend: crate::config::LlmBackend::ClaudeSession,
            claude_program: program,
            model: "claude-haiku-5-5".to_owned(),
            ..super::super::tests::llm()
        }
    }

    #[tokio::test]
    async fn missing_program_names_the_setting() {
        let summarizer = new(config("/nonexistent/claude".to_owned()));
        let message = crate::model::Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: crate::model::MessageId("1".to_owned()),
            channel_id: crate::model::ChannelId("100".to_owned()),
            author: "a".to_owned(),
            author_id: crate::model::UserId("2".to_owned()),
            author_is_bot: false,
            content: "a long message that needs a summary".to_owned(),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            timestamp: "2026-01-01T00:00:00Z".to_owned(),
            spoken_time: "midnight".to_owned(),
            reply_to: None,
            reactions: None,
            heading: None,
            mentions: Vec::new(),
            upstream_url: None,
            upstream_app_url: None,
            op_key: None,
            observed_ms: None,
            sent_refs: Vec::new(),
            sent_vestigial: false,
        };
        let error = summarizer
            .summarize(&SummaryRequest::new(&message, &[], 160))
            .await
            .unwrap_err();
        assert!(matches!(error, SummaryError::NotConfigured(_)), "{error}");
    }
}
