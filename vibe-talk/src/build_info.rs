//! `#3212 vt-semver-about`: which commit this binary is, when it was made,
//! and how long this server instance has been up. The commit is embedded by
//! build.rs (git in a checkout, the packager's env in an archive, absent
//! honestly otherwise); uptime is this process's own clock.

use std::sync::OnceLock;
use std::time::Instant;

/// Short git sha, absent when the build could not know it.
#[must_use]
pub fn sha() -> Option<&'static str> {
    present(option_env!("VIBE_TALK_BUILD_SHA"))
}

/// Commit date, ISO day, absent likewise.
#[must_use]
pub fn date() -> Option<&'static str> {
    present(option_env!("VIBE_TALK_BUILD_DATE"))
}

fn present(value: Option<&'static str>) -> Option<&'static str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn started() -> Instant {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    *STARTED.get_or_init(Instant::now)
}

/// Note the process start; called first in main.
pub fn note_start() {
    let _ = started();
}

/// Seconds this instance has been up.
#[must_use]
pub fn uptime_seconds() -> u64 {
    started().elapsed().as_secs()
}

#[cfg(test)]
mod tests {
    #[test]
    fn uptime_is_this_process_and_metadata_is_honest() {
        super::note_start();
        assert!(super::uptime_seconds() < 3600);
        if let Some(sha) = super::sha() {
            assert!(sha.chars().all(|c| c.is_ascii_hexdigit()), "{sha}");
        }
        if let Some(date) = super::date() {
            assert_eq!(date.len(), 10, "{date}");
        }
    }
}
