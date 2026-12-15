---
title: 'farmd-tray-dashboard: a loopback dashboard in the binary, and a tray that goes red when the farm is broken'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-15T19:51:21+00:00
updated_at: 2026-12-15T19:51:21+00:00
---

# Description

[galaxy-preview] Owner request (145): farmd gets a system tray and a
localhost dashboard, all Rust and typed inside the farmd binary.
The tray goes red when the farm is broken and offers "Open
dashboard" on Linux and Windows. The dashboard shows the health
probe, CPU and GPU caps, jobs and compute donated, storage buckets
and filesystem usage, VM install statistics, and what's running
and queued. Emulation, headless tests, and screenshots prove it
without a live farm. No live farm is mutated and no token is read
to build this.

The governing design is
`ai_docs/plans/2026-12-15-farmd-tray-dashboard.md`, and the first
slice below already rides with it. Under #3008
job-farm-prototype.

# Design

## What the code can and can't say

`farmd health` (`farmd/health/v1`) already carries most of this,
with the hard part done: closed codes instead of free text, named
nulls, counts only. The dashboard extends that snapshot rather
than polling the backend a second way.

Three requested panels have no data behind them today, so the
dashboard says that by name instead of inventing a number:

- **GPU caps** are unavailable as `no-gpu-model`. Nothing in the
  crate models a GPU: no device allowlist entry, no cap, no probe.
- **VM installs** are unavailable as `no-vm-records`. A profile may
  get `/dev/kvm`, but the guest is the profile program's business,
  so farmd records no install, image, or boot. The count of local
  KVM profiles is real and shown.
- **Compute donated** has no CPU-time ledger. Terminal job counts
  survive only inside the retention window, so they're labelled
  `retained-terminal-only` and never called a lifetime total. The
  governor samples cgroup `usage_usec` to price external CPU and
  persists none of it.

## First slice

- `farmd dashboard` serves an embedded page from the binary over
  `std::net::TcpListener`, with no new dependency. It binds
  numeric loopback only, and every source the health command takes
  works here too, plus `--fixture FILE` for replaying a saved
  dashboard snapshot under a banner that says it isn't live.
- `farmd/dashboard/v1` wraps the health snapshot whole and adds
  only what health lacks: the configured local capacity, typed
  doctor storage tiers, and the three honest panels above.
- Rust renders the HTML from the typed model, so tests can prove
  the page without a browser. A small embedded script fetches and
  refreshes, and nothing else.
- The data endpoints want a per-process bearer token that travels
  in the URL fragment, because loopback isn't a boundary on a
  shared machine. Host and origin checks close DNS rebinding, a
  strict CSP covers the page, and one cached snapshot means any
  number of tabs still polls the backend once every five seconds.
- `farmd tray --once` prints the typed tray state — colour,
  tooltip, menu — from one snapshot, which is what an adapter will
  consume. Without `--once` it refuses by name, because neither
  adapter exists yet.

## What remains

1. The Linux tray adapter (StatusNotifierItem over D-Bus) and the
   dependency decision it needs, since the workspace has no D-Bus
   crate today. "Open dashboard" also needs the one-time handoff
   code the design describes, so the bearer token never sits in
   another program's argv.
2. Windows, which is a port before it's a tray. The crate is Linux
   throughout — `std::os::unix`, cgroups, `libc` — so it doesn't
   compile there at all, and a `cfg(windows)` stub would be code
   nobody could build. The design lays out the client-core split
   and the thinner option of a Windows tray reading a dashboard on
   the same machine.
3. The three data models (GPU, VM records, a CPU-time ledger), each
   its own slice with its own proof.
4. A live farm and a real tray adapter. The page and the tray now
   have a healthy reference server behind them in tests, and an
   HTCondor coordinator still hasn't served either.

## Verification, honestly

[galaxy_preview_int] The gate-free passes have run, and they earned
their keep. The final run has all 78 farmd library tests, the 10
dashboard integration tests, and the 7 dashboard shell tests passing,
as do the neighbouring doctor-storage (2) and health (4) suites,
clippy over every farmd target with warnings denied, rustfmt, and
strict mypy on the screenshot script. The 431 test caught a real
server bug first: closing a socket with unread input reset the
connection and could discard the refusal, so the server now
half-closes and drains a bounded amount.

I also took and opened all three fixtures at desktop and narrow
widths, plus the disconnected page at both widths after the script
killed the server under a loaded page. The first pictures showed the
workers and storage tables colliding and clipping their last columns
off the card, a duplicated `farmd` in the header, and progress bars
sitting inline with their labels. Workers and tiers are stacked
entries now, the screenshot script names any element wider than its
box, and the final eight pictures read cleanly: the stale banner
names the snapshot's age over the kept page, and the storage finding
sits beside the bounded sum. No full validation gate has run, no live
farm has served this page, and no tray adapter exists.

# Acceptance Criteria

- A donor opens one page and sees health, caps, jobs, storage,
  and the named gaps, with no job id, path, token, submitter, or
  raw error anywhere in the JSON or the page.
- Another user on the same machine, and a website in the donor's
  browser, each get nothing from the dashboard port.
- The tray is red when the backend doesn't answer, and "Open
  dashboard" lands on the live page, first on Linux and then on
  Windows by whichever route the owner picks.
