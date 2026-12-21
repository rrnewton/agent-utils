//! A warm persistent Antigravity (`agy`) session as a summariser.
//!
//! Directly reuses [`claude_stream_session::session::Session`] (via [`super::claude_session::StreamSession`])
//! and [`super::session_pool::SessionPoolSummarizer`] — zero duplicated stream-json framing,
//! pool, timeout, or rate-limit code.
//!
//! Runs `agy` in sandboxed plan mode with slash commands and MCP servers disabled, no
//! auto-approved permissions, and an empty non-writable working directory (`--sandbox --mode plan
//! --disable-slash-commands --no-server --settings '{"mcpServers":{},"disableAllTools":true}'`).

use std::time::Duration;

use claude_stream_session::session::{Session, SessionConfig};

use crate::config::LlmConfig;

use super::claude_session::{map_stream_error, StreamSession};
use super::session_pool::{empty_sandbox_dir, SessionFactory, SessionPoolSummarizer};
use super::SummaryError;

/// The slug this backend contributes to the cache key.
pub const BACKEND: &str = "agy_session";

/// Factory spawning warm `agy` stream-json sessions in sandboxed plan mode with tools restricted.
pub struct AgyFactory {
    program: String,
    effort: Option<String>,
}

impl SessionFactory for AgyFactory {
    type Session = StreamSession;

    fn backend(&self) -> &'static str {
        BACKEND
    }

    fn describe(&self) -> &'static str {
        "Antigravity session"
    }

    fn spawn(&self, model: &str, _timeout: Duration) -> Result<Self::Session, SummaryError> {
        let mut argv = vec![
            "-p".to_owned(),
            "--input-format".to_owned(),
            "stream-json".to_owned(),
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--disable-slash-commands".to_owned(),
            "--sandbox".to_owned(),
            "--mode".to_owned(),
            "plan".to_owned(),
            "--no-server".to_owned(),
            "--settings".to_owned(),
            r#"{"mcpServers":{},"disableAllTools":true}"#.to_owned(),
            "--model".to_owned(),
            model.to_owned(),
        ];
        if let Some(effort) = &self.effort {
            argv.push("--effort".to_owned());
            argv.push(effort.clone());
        }
        let config = SessionConfig {
            program: self.program.clone(),
            model: Some(model.to_owned()),
            effort: self.effort.clone(),
            arguments: Vec::new(),
            raw_argv: Some(argv),
            working_dir: Some(empty_sandbox_dir()),
        };
        let session = Session::spawn(config)
            .map_err(|error| map_stream_error("summaries.llm.agy_program", error))?;
        Ok(StreamSession::new(session, "summaries.llm.agy_program"))
    }
}

/// The `agy_session` summariser: a warm pool of `agy` sessions behind [`super::Summarizer`].
pub type AgySessionSummarizer = SessionPoolSummarizer<AgyFactory>;

/// Build an [`AgySessionSummarizer`] from `[summaries.llm]`.
#[must_use]
pub fn new(config: LlmConfig) -> AgySessionSummarizer {
    let factory = AgyFactory {
        program: config.agy_program.clone(),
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
            backend: crate::config::LlmBackend::AgySession,
            agy_program: program,
            model: crate::config::DEFAULT_AGY_SESSION_MODEL.to_owned(),
            ..super::super::tests::llm()
        }
    }

    fn sample_message() -> crate::model::Message {
        crate::model::Message {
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
        }
    }

    #[tokio::test]
    async fn missing_program_names_the_setting() {
        let summarizer = new(config("/nonexistent/agy".to_owned()));
        let error = summarizer
            .summarize(&SummaryRequest::new(&sample_message(), &[], 160))
            .await
            .unwrap_err();
        assert!(matches!(error, SummaryError::NotConfigured(_)), "{error}");
    }

    #[tokio::test]
    async fn warm_session_serves_multiple_turns_surfaces_quota_and_enforces_timeout() {
        let dir = std::env::temp_dir().join(format!("vibe-talk-fake-agy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("fake-agy.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             count=0\n\
             while IFS= read -r _line; do\n\
               count=$((count + 1))\n\
               if [ \"$count\" -eq 1 ]; then\n\
                 printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Warm agy summary.\"}]}}\\n'\n\
                 printf '{\"type\":\"result\",\"is_error\":false,\"usage\":{\"total_tokens\":42}}\\n'\n\
               elif [ \"$count\" -eq 2 ]; then\n\
                 printf '{\"type\":\"result\",\"is_error\":true,\"result\":\"out of tokens: weekly limit reached\"}\\n'\n\
               else\n\
                 sleep 5\n\
               fi\n\
             done\n",
        )
        .expect("write fake agy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let mut cfg = config(script.to_string_lossy().into_owned());
        cfg.timeout_secs = 1;
        let summarizer = new(cfg);
        let first = summarizer
            .summarize(&SummaryRequest::new(&sample_message(), &[], 160))
            .await
            .expect("first turn succeeds");
        assert_eq!(first.text, "Warm agy summary.");
        let second = summarizer
            .complete_prompt("sys", "prompt")
            .await
            .unwrap_err();
        assert!(matches!(second, SummaryError::Refused(_)), "{second}");
        assert!(second.to_string().contains("out of tokens"));
    }
}
