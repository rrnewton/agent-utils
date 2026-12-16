---
title: 'launcher-bash-env-toolchain: profile startup restores a stripped toolchain and cargo answers 3 instead of 127'
status: closed
priority: 2
issue_type: bug
labels:
- launcher
- rust
created_at: 2026-12-16T00:26:42Z
updated_at: 2026-12-16T00:26:42Z
---

# Description

Three engine-resolver tests were red on the base in a detached run. The
caller's PATH had no rust compiler, yet the launcher still ran cargo clean
and build, then answered 3 because the linker wasn't there either.

The missing piece is shell startup order. Bash reads `BASH_ENV` before a
script's first line, so a launch profile that prepends its toolchain in that
hook rewrites PATH before the launcher can record the caller's entries.
Everything the earlier stripped-PATH work proved still holds inside the
script; it was simply judging a PATH the caller never sent.

# Acceptance Criteria

- A `BASH_ENV` hook offering a usable rustc and a logging cargo doesn't
  change a caller PATH that has neither. The build refuses 127 naming the
  compiler, the probe still answers 75, and cargo never runs.
- The same refusal holds through the engine resolver, whose startup could
  otherwise pass the restored PATH onward.
- Existing cold-cache, cargo-present, and broken-rustc cases keep their
  answers.

Host details stay redacted here, as they did for the earlier issue.

# Notes

Because `env -u` removes the variable rather than masking it, tools launched
through these scripts no longer pass `BASH_ENV` to their descendants either.
That's the behaviour a launcher needs when it must judge the caller's PATH,
but a profile that set `BASH_ENV` for spawned shells will notice. Invoking a
script as `bash <path>` skips the shebang and isn't covered; nothing in the
tree calls them that way.
