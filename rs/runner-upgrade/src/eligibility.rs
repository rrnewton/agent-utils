//! Which runners may move, and how. The table here is the survey's
//! conclusion in code, and it fails closed: a runner nobody has
//! judged refuses, exactly the way agentctl's services census leaves
//! a unit it can't classify alone.
//!
//! "Eligible" names the move that's safe for a runner, not a claim
//! that anything drives it today. This crate is dark, no adapter
//! exists for any runner, and writing one is the reviewable step
//! that turns a table entry into behaviour. "Refuse" is stronger: the
//! move itself isn't safe yet, so an adapter must not be written
//! until the named blocker lands.

/// How an eligible runner moves to its candidate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    /// Stop taking new work, finish what's in flight, then flip and
    /// restart. Merge-queue's `drain-for-upgrade` is the worked
    /// example in this tree.
    DrainThenRestart,
    /// The candidate takes the listening socket from the old process,
    /// so no connection is refused between them. Nothing in the tree
    /// does this today, and the survey found the obvious candidate
    /// can't overlap its own state lock, so no runner holds this mode
    /// yet. The engine keeps the state because the transaction shape
    /// shouldn't change the day one does.
    ListenerHandoff,
    /// A plain restart loses only caches or durable-and-replayed
    /// state.
    RestartOnly,
    /// Nothing is running between invocations. A timer or a caller
    /// starts the next run fresh, so the swap only has to be atomic
    /// and must never signal the invocation already in progress.
    ReplaceBetweenRuns,
}

/// The inventory's judgement of one runner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Eligibility {
    /// The named move is safe for this runner.
    Eligible(Mode),
    /// The move isn't safe yet, or nobody has judged this runner.
    /// The reason names the blocker, not just the verdict.
    Refuse(&'static str),
}

/// Judge a runner by its stable slug. Unknown slugs refuse, which
/// covers unrecognized service units, new daemons nobody surveyed,
/// and typos alike.
#[must_use]
pub fn builtin_eligibility(runner: &str) -> Eligibility {
    use Eligibility::{Eligible, Refuse};
    use Mode::{DrainThenRestart, ReplaceBetweenRuns, RestartOnly};
    match runner {
        // The one real upgrade drain in the tree. Its donors are a
        // separate entry below, because revision matching makes the
        // queue and its donors one fleet in practice.
        "merge-queue" => Eligible(DrainThenRestart),
        "merge-queue-donor" => Refuse(
            "a draining donor stays alive on purpose, and revision matching means queue and donors move as one fleet, which no adapter coordinates yet",
        ),

        // The farm. An ungoverned worker has no singleton lock, and
        // a second worker on one state directory reaps the first
        // one's live jobs; a governed one refuses a live predecessor
        // and kills only a dead one's attempts. Neither adopts
        // anything. The governor isn't a process at all — it's a
        // thread inside the worker — so it can only move with one.
        "farmd-worker" => Refuse(
            "worker startup reaps a predecessor's jobs instead of adopting them, and the ungoverned path doesn't even ask whether the predecessor is alive; a singleton lock and adoption have to land first",
        ),
        "farmd-launcher" => Refuse(
            "the launcher refuses a live socket but adopts no wrapper, claim or custody, and a crash leaves the node refusing work until a person proves containers gone",
        ),
        "farmd-governor" => Refuse(
            "the governor is a thread inside the worker, holding cgroup scope and ramp state no successor can take over",
        ),
        "farmd-server" => Refuse(
            "durable state and retrying clients make a restart plausible, but there's no accept-stop, connection drain or maintenance verb, and the wire is exact",
        ),
        "farmd-coordinator" | "farmd-portal" | "farmd-tunnel" => Refuse(
            "coordinator clients reconcile and resubmit as they read, the portal has no request drain and serves the very binaries an upgrade replaces, and the tunnel is part of the worker's lease story rather than a runner of its own",
        ),
        // The tray is a typed state and a `--once` printer; no
        // platform adapter exists, and the crate doesn't compile on
        // Windows at all. The Windows installer puts the worker in a
        // Linux environment, so there is no Windows worker either.
        // The pointer-file layout waits for the client that needs it.
        "farmd-tray" | "farmd-dashboard" => Refuse(
            "no tray adapter or Windows client exists yet, and a dashboard restart mints a new token and port, so neither has a runner to move",
        ),

        // agentctl's long-running units, as its services census
        // classifies them. The bridge replays durable cursors and the
        // watchers recompute their passes, while a headless wrapper
        // restart kills the harness turn it supervises.
        "agentctl-chat-bridge" | "agentctl-watch" | "agentctl-watch-agents" => {
            Eligible(RestartOnly)
        }
        "agentctl-headless" => Refuse(
            "refresh waits for the wrapper to report idle, but nothing fences a new turn out between that answer and the restart; a quiesce verb has to come first",
        ),
        "agentctl-restore" => Eligible(ReplaceBetweenRuns),

        // The chat server is where handoff would pay most and where
        // overlap is least safe: a second process that finds the
        // message-cache lock held degrades to cacheless and keeps
        // serving, providers get double-polled, and tickets minted by
        // one process don't redeem at the other.
        "vibe-talk" => Refuse(
            "two processes cannot overlap the message-cache lock, there's no drain verb, and an open voice call should defer an upgrade rather than die in one",
        ),

        // Pollers and static servers whose restart costs a sample or
        // a page load.
        "agent-usage-daemon" | "wrkviz-serve" | "agent-teams-link" => Eligible(RestartOnly),

        // One-shots. These aren't daemons at all, and that's the good
        // news: nothing needs draining, provided the swap never
        // signals the invocation already running. A validator or a
        // gate in progress is a reason to wait for the next window,
        // which ReplaceBetweenRuns does by construction.
        "tick-hub" | "dagrun" | "gh-paced" | "herdr-run" | "agent-teams"
        | "wrkslotsd" | "wrkviz" | "agentctl" => Eligible(ReplaceBetweenRuns),

        // Chat plugins are children of a supervisor. Handing the
        // bridge a new manifest and letting its Close-then-restart
        // path work is the upgrade; replacing a plugin under it
        // isn't.
        "chat-subscription-plugin" | "chat-subscription-warm-worker" => Refuse(
            "a supervisor owns this process, so the upgrade goes through the supervisor's manifest rather than around it",
        ),

        // Source in a checkout, not a binary. A Python daemon needs
        // its interpreter, environment and code replaced together,
        // which is a different transaction from this one.
        "local-ci-hub" => Refuse(
            "the primary edition is a long-lived Python runner with no drain verb or heartbeat, however one-shot its Rust read core looks",
        ),
        "wrkslots" | "gate" | "experiment-runner" | "vibe-talk-tts-sidecar" => Refuse(
            "this ships as Python source with an environment, not as a binary a version directory can hold",
        ),

        _ => Refuse("nobody has surveyed this runner, and unrecognized runners don't move"),
    }
}
