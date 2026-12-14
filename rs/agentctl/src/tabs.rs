//! Planning for fully cultivated workspaces (#1793 agentctl-workspace-cultivation).
//!
//! Pure decisions over observed facts: which tabs a hygiene pass would close,
//! rename, create, or promote, inside the registry's own workspace only.
//! Execution (Herdr calls, record writes) lives in `restore::hygiene_pass` and
//! the `agentctl tabs` command; everything here is decided from values, so
//! fakes prove the safety cases without a terminal: a pass never acts outside
//! the own workspace, never closes anything while its census is incomplete,
//! never closes a pane with a foreground process other than its shell
//! (`idle_shell` not proven true), never closes a pane whose composer holds unsent text
//! (an unreadable screen counts as holding text), never closes a pane a
//! registry record points to, and closes an orphan tab only on positive proof
//! ([`orphan_proof`]). The close-time re-checks ([`recheck_close_pane`],
//! [`recheck_close_tab`]) decide again from fresh reads just before acting.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::idle::Measurement;

/// Grace for a just-created viewer tab before it may be judged blank
/// (#1973): its console may still be starting.
pub const VIEWER_GRACE_SECONDS: f64 = 60.0;

/// Whether a viewer created at `created_at` is still inside its grace
/// at `now` (#2791: a dry run protects it exactly as a real pass does).
/// A creation time in the future is young too: a clock step never makes
/// a new viewer judgeable.
#[must_use]
pub fn viewer_is_young(created_at: Option<f64>, now: f64) -> bool {
    created_at.is_some_and(|at| now - at < VIEWER_GRACE_SECONDS)
}

/// Observed facts about one live pane.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneFacts {
    /// Herdr pane identifier.
    pub pane_id: String,
    /// Herdr tab identifier.
    pub tab_id: String,
    /// Herdr workspace identifier.
    pub workspace_id: String,
    /// The tab's current label, when known.
    pub label: Option<String>,
    /// Kernel proof the pane's only foreground process is its shell:
    /// `Some(true)` proven idle, `Some(false)` proven non-idle, `None`
    /// unprobed or unprovable (#2791). Only `Some(true)` is dead or
    /// closable evidence; `None` is never either.
    pub idle_shell: Option<bool>,
    /// The composer holds unsent text; unknown counts as true (fail-closed).
    pub composer_text: bool,
    /// Foreground process display name, for listings.
    pub foreground: String,
    /// The pane's working directory, when known.
    pub cwd: String,
    /// Herdr terminal the pane holds, when reported (#1971 verified claims).
    pub terminal_id: Option<String>,
}

/// Observed facts about one registered agent.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentFacts {
    /// The agent's registered name.
    pub name: String,
    /// Its record's adapter (`herdr`, `herdr-foreign`, `agentcloud`, ...).
    pub adapter: String,
    /// Its record's terminal backend (`herdr`, `tmux`, ...). The tab
    /// census is Herdr's, so a record of another backend is invisible to
    /// it, never pane-missing (doctor's `backend-mismatch` guard, #2733).
    pub backend: String,
    /// Its registered pane, when it has one.
    pub pane_id: Option<String>,
    /// Its recorded viewer tab, when named.
    pub viewer_tab_id: Option<String>,
    /// Its recorded lifecycle.
    pub lifecycle: String,
    /// Whether it runs headless (no pane of its own).
    pub headless: bool,
    /// Whether the recorded viewer explicitly runs `agentctl tail` (#1879);
    /// only an explicit tail viewer is stale. An older record with no kind
    /// is left untouched until a deliberate turnover.
    pub viewer_is_tail: bool,
    /// When its recorded viewer tab was created, in unix seconds, when
    /// recorded (#2791: a just-created viewer is never judged blank,
    /// in a dry run either).
    pub viewer_created_at: Option<f64>,
    /// Whether the record carries a valid harness anchor from the
    /// current pinning rule (`anchor_rule`): the identity a
    /// dead-adoption retirement proves from. An identity written under
    /// an earlier rule, or none, is no anchor and no retire flag fits.
    pub harness_anchor: bool,
    /// Its recorded working directory.
    pub cwd: String,
    /// The pinned process is proven live as the pane's foreground process.
    pub live_proven: bool,
    /// Its recorded workspace, when it has one (#1971 verified claims).
    pub workspace_id: Option<String>,
    /// Its recorded Herdr terminal, when pinned (#1971 verified claims).
    pub terminal_id: Option<String>,
}

/// Whether a record's claim on `pane` is verified as this registry's own
/// (#1971 cold review): the record's pane id matches, and either its
/// recorded workspace is the pane's workspace or its recorded terminal
/// is the pane's terminal. An unverified claim — a stale record naming
/// a pane another registry drives on the same Herdr server — makes
/// neither the pane claimed nor its workspace managed, so hygiene never
/// renames, reorders or closes on another team's behalf. (A live agent
/// behind such a pane is still never closed: it is no idle shell.)
#[must_use]
pub fn claim_verified(pane: &PaneFacts, agent: &AgentFacts) -> bool {
    agent.pane_id.as_deref() == Some(pane.pane_id.as_str())
        && (agent.workspace_id.as_deref() == Some(pane.workspace_id.as_str())
            || (agent.terminal_id.is_some() && agent.terminal_id == pane.terminal_id))
}

/// The verified claim on `pane`, when one record holds it.
#[must_use]
pub fn claim_of<'a>(pane: &PaneFacts, agents: &'a [AgentFacts]) -> Option<&'a AgentFacts> {
    agents.iter().find(|agent| claim_verified(pane, agent))
}

/// Whether any record names `pane` as its own, verified or not (#1971
/// re-review): an unverified claim confers no ownership, rename or
/// managed-set membership, but it still blocks every close — a claimed
/// pane is never closed, however stale the claim looks.
#[must_use]
pub fn claimed_by_id(pane: &PaneFacts, agents: &[AgentFacts]) -> bool {
    agents
        .iter()
        .any(|agent| agent.pane_id.as_deref() == Some(pane.pane_id.as_str()))
}

/// Whether a record's viewer claim on `pane`'s tab is verified (#1971
/// re-review, #2807): the record names this tab as its viewer, and its
/// recorded workspace is the pane's workspace or its recorded terminal is
/// the pane's terminal. A cwd match alone never verifies a claim: a
/// reused tab id in another workspace whose shell sits in a related
/// directory manages nothing.
#[must_use]
pub fn viewer_claim_verified(pane: &PaneFacts, agent: &AgentFacts) -> bool {
    agent.viewer_tab_id.as_deref() == Some(pane.tab_id.as_str())
        && (agent.workspace_id.as_deref() == Some(pane.workspace_id.as_str())
            || (agent.terminal_id.is_some() && agent.terminal_id == pane.terminal_id))
}

/// The verified viewer claim on `pane`'s tab, when one record holds it.
#[must_use]
pub fn viewer_claim_of<'a>(pane: &PaneFacts, agents: &'a [AgentFacts]) -> Option<&'a AgentFacts> {
    agents
        .iter()
        .find(|agent| viewer_claim_verified(pane, agent))
}

/// Whether a viewer tab's pane runs `agent`'s view (#1971 re-review,
/// rename side of #1973, #2807): a foreground command that is
/// `agentctl` itself (argv0 basename `agentctl`) with a `tail` or
/// `console` subcommand naming this agent. Anything else — a bare idle
/// shell, a plain `tail -F log`, another agent's console, any program
/// whose name merely contains those letters — may be somebody else's
/// process in a reused tab id, and label sync must not rename its tab:
/// a rename would make the viewer replacement take it for this agent's.
#[must_use]
pub fn viewer_pane_is_view(pane: &PaneFacts, agent: &str) -> bool {
    let mut words = pane.foreground.split_whitespace();
    let Some(argv0) = words.next() else {
        return false;
    };
    let basename = argv0.rsplit('/').next().unwrap_or(argv0);
    basename == "agentctl"
        && matches!(words.next(), Some("tail" | "console"))
        && words.next() == Some(agent)
}

/// Why an orphan tab closes: its tab holds no live pane. Shared by the
/// planner, the preview shaping, and the apply close-time re-check.
pub const ORPHAN_TAB_WHY: &str = "orphan tab, no live pane";

/// What Herdr answered for a registered record's pane that the pane
/// census did not hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneFate {
    /// `pane get` answered: the pane is live, in `tab_id` when reported.
    Live {
        /// The tab that holds the pane, when Herdr reported it.
        tab_id: Option<String>,
    },
    /// Herdr positively answered that the pane does not exist.
    Gone,
    /// Any other answer: nothing is known about the pane.
    Unknown,
}

/// One registered record's seat: its recorded tab and pane, and, when
/// the pane census did not hold that pane, what Herdr answered for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeatClaim {
    /// The record's name.
    pub agent: String,
    /// The record's tab.
    pub tab_id: Option<String>,
    /// The record's pane.
    pub pane_id: Option<String>,
    /// Herdr's answer for the pane: live in its listed or
    /// `pane get` tab, gone, or unknown; `None` with no pane.
    pub fate: Option<PaneFate>,
}

impl SeatClaim {
    /// The tab Herdr places this seat's live pane in, when its fate
    /// says so (#2733): the recorded tab can be stale and every pane
    /// listing can miss the pane, so a claim check that reads only
    /// the record and the listing leaves that tab's siblings
    /// closable.
    #[must_use]
    pub fn live_tab(&self) -> Option<&str> {
        match &self.fate {
            Some(PaneFate::Live { tab_id }) => tab_id.as_deref(),
            _ => None,
        }
    }

    /// Whether this seat's live fate places a pane other than
    /// `except` in `tab` (#2733).
    #[must_use]
    pub fn places_live_pane_in(&self, tab: &str, except: Option<&str>) -> bool {
        self.live_tab() == Some(tab)
            && except.is_none_or(|except| self.pane_id.as_deref() != Some(except))
    }
}

/// What one pass knows beyond the pane facts: the registry's own
/// workspace, why the census is incomplete, every record's seat, the own
/// workspace's tab listing, and Herdr's report for each orphan
/// candidate. A pass acts only inside the own workspace, closes nothing
/// while any incompleteness reason stands, and closes an orphan only on
/// positive proof ([`orphan_proof`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    /// The registry's own workspace; `None` lists only and acts nowhere.
    pub own_workspace: Option<String>,
    /// Why there is no own workspace, when there is none.
    pub own_reason: Option<String>,
    /// Why the census is incomplete; any reason means no close at all.
    pub incomplete: Vec<String>,
    /// Every registered record's seat.
    pub seats: Vec<SeatClaim>,
    /// The tabs the own workspace's tab listing names.
    pub listed_tabs: BTreeSet<String>,
    /// Herdr's report for each orphan candidate, or why it is unreadable.
    pub tab_reports: BTreeMap<String, Result<crate::client::TabInfo, String>>,
    /// The protected coordinators (#2733): the designated coordinator
    /// plus `restore.json`'s when the two disagree. Their recorded
    /// tabs are never closed by hygiene; only restore's proven-dead
    /// replacement (#2882) may close one.
    pub protected_coordinators: BTreeSet<String>,
}

/// The recorded tabs of the protected coordinators (#2733): each one's
/// viewer tab, seat tab, and the tab Herdr places its recorded pane
/// in — the pane listing's, or the census fate's when both listings
/// missed a pane `pane get` proved live, so a stale seat tab never
/// leaves that tab's siblings closable. A same-named duplicate none
/// of these names is not the coordinator's tab and keeps the ordinary
/// rules.
#[must_use]
pub fn protected_tabs(
    panes: &[PaneFacts],
    agents: &[AgentFacts],
    evidence: &Evidence,
) -> BTreeSet<String> {
    agents
        .iter()
        .filter(|agent| evidence.protected_coordinators.contains(&agent.name))
        .flat_map(|agent| {
            let pane_tab = agent.pane_id.as_deref().and_then(|pane_id| {
                panes
                    .iter()
                    .find(|pane| pane.pane_id == pane_id)
                    .map(|pane| pane.tab_id.clone())
            });
            let seat = evidence.seats.iter().find(|seat| seat.agent == agent.name);
            let seat_tab = seat.and_then(|seat| seat.tab_id.clone());
            let fate_tab = seat.and_then(|seat| match &seat.fate {
                Some(PaneFate::Live { tab_id }) => tab_id.clone(),
                _ => None,
            });
            [agent.viewer_tab_id.clone(), pane_tab, seat_tab, fate_tab]
                .into_iter()
                .flatten()
        })
        .collect()
}

impl Evidence {
    /// Evidence of a complete census of `own` with no seats, listings or
    /// reports yet.
    #[must_use]
    pub fn complete(own: &str) -> Self {
        Self {
            own_workspace: Some(own.to_owned()),
            ..Self::default()
        }
    }
}

/// Why a close-time re-check refused (#2912): either the fresh evidence
/// positively changed (the action is simply no longer wanted), or it
/// could not be read at all (`unverifiable` — a failed reload or listing,
/// an unreadable pane or report, a failed idle-shell proof), which a
/// pass must name as unprocessed instead of reading as healthy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecheckRefusal {
    /// The reason, in the words reports have always carried.
    pub reason: String,
    /// The evidence could not be read, rather than positively changing.
    pub unverifiable: bool,
}

impl RecheckRefusal {
    pub(crate) fn changed(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            unverifiable: false,
        }
    }

    pub(crate) fn unverifiable(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            unverifiable: true,
        }
    }
}

/// The record seats and viewer claims that bear on closing tab `tab` as
/// an orphan: `Ok` when at least one record names `tab` as its seat and
/// every record naming it, or whose pane Herdr places in it, is
/// positively gone.
fn seats_allow_orphan(
    tab: &str,
    seats: &[SeatClaim],
    viewer_tabs: &[&str],
) -> Result<(), RecheckRefusal> {
    if viewer_tabs.contains(&tab) {
        return Err(RecheckRefusal::changed(
            "a record names this tab as its viewer",
        ));
    }
    if let Some(seat) = seats.iter().find(|seat| {
        matches!(
            seat.fate,
            Some(PaneFate::Live { tab_id: None } | PaneFate::Unknown)
        )
    }) {
        return Err(RecheckRefusal::unverifiable(format!(
            "record {}'s pane has no known tab",
            seat.agent
        )));
    }
    let mut named = false;
    for seat in seats {
        let names_tab = seat.tab_id.as_deref() == Some(tab);
        let placed_here = matches!(
            &seat.fate,
            Some(PaneFate::Live { tab_id: Some(placed) }) if placed == tab
        );
        if !names_tab && !placed_here {
            continue;
        }
        named |= names_tab && seat.pane_id.is_some();
        if seat.fate != Some(PaneFate::Gone) {
            // A pane Herdr places live positively changed the evidence;
            // no fate at all (no recorded pane to ask about) proves
            // neither way. Unknown and live-without-a-tab returned above.
            let reason = format!("record {} may still hold this tab", seat.agent);
            return Err(match seat.fate {
                Some(PaneFate::Live { .. }) => RecheckRefusal::changed(reason),
                _ => RecheckRefusal::unverifiable(reason),
            });
        }
    }
    if named {
        Ok(())
    } else {
        Err(RecheckRefusal::changed("no record of ours names this tab"))
    }
}

/// Whether Herdr's own report proves tab `tab` empty in `own`: zero
/// panes, no agent status, the own workspace. Anything else, a missing
/// field or an unreadable report, refuses.
fn report_allows_orphan(
    report: Option<&Result<crate::client::TabInfo, String>>,
    own: &str,
) -> Result<(), RecheckRefusal> {
    match report {
        Some(Ok(info))
            if info.pane_count == Some(0)
                && info.agent_status.is_none()
                && info.workspace_id.as_deref() == Some(own) =>
        {
            Ok(())
        }
        Some(Ok(info)) => {
            let reason = format!(
                "Herdr reports pane count {:?}, agent status {:?}, workspace {:?}",
                info.pane_count, info.agent_status, info.workspace_id
            );
            // A missing field is unread evidence, not a changed tab.
            Err(
                if info.pane_count.is_none() || info.workspace_id.is_none() {
                    RecheckRefusal::unverifiable(reason)
                } else {
                    RecheckRefusal::changed(reason)
                },
            )
        }
        Some(Err(error)) => Err(RecheckRefusal::unverifiable(format!(
            "tab report unreadable: {error}"
        ))),
        None => Err(RecheckRefusal::unverifiable("no tab report")),
    }
}

/// Whether tab `tab` may close as an orphan (#2807): `Ok` only when the
/// census is complete; the own workspace's tab listing names the tab; no
/// pane in any pane-list read is in it; no record names it as a viewer;
/// at least one record names it as its seat and every record naming it,
/// or whose pane Herdr places in it, is positively gone; and Herdr's own
/// report shows zero panes, no agent status, in the own workspace. The
/// grace period is judged separately. The error says which proof failed.
///
/// # Errors
///
/// The reason the tab must be kept.
pub fn orphan_proof(
    tab: &str,
    panes: &[PaneFacts],
    agents: &[AgentFacts],
    evidence: &Evidence,
) -> Result<(), String> {
    let Some(own) = evidence.own_workspace.as_deref() else {
        return Err("no own workspace".to_owned());
    };
    if !evidence.incomplete.is_empty() {
        return Err("census incomplete".to_owned());
    }
    // #2733: in the proof itself, so the planner and `tabs check`
    // (which asks the proof directly) cannot disagree. Restore's
    // proven-dead replacement judges by `seats_allow_dead_named`,
    // not this proof, so its carve-out stands.
    if protected_tabs(panes, agents, evidence).contains(tab) {
        return Err("coordinator tab".to_owned());
    }
    if !evidence.listed_tabs.contains(tab) {
        return Err("not in the workspace's tab listing".to_owned());
    }
    if panes.iter().any(|pane| pane.tab_id == tab) {
        return Err("a pane list shows a pane in it".to_owned());
    }
    let viewer_tabs: Vec<&str> = agents
        .iter()
        .filter_map(|agent| agent.viewer_tab_id.as_deref())
        .collect();
    seats_allow_orphan(tab, &evidence.seats, &viewer_tabs).map_err(|refusal| refusal.reason)?;
    report_allows_orphan(evidence.tab_reports.get(tab), own).map_err(|refusal| refusal.reason)
}

/// Fresh reads for one orphan close a pass chose, taken just before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreshTab {
    /// The reloaded records: their seats (with fresh fates) and viewer
    /// tabs, or why the reload failed.
    pub seats: Result<(Vec<SeatClaim>, Vec<String>), String>,
    /// The own workspace's panes from a fresh scoped listing.
    pub scoped_panes: Result<Vec<crate::client::Pane>, String>,
    /// The own workspace's tab listing.
    pub listed: Result<BTreeSet<String>, String>,
    /// Herdr's report on the tab, read last.
    pub report: Result<crate::client::TabInfo, String>,
}

/// The close-time re-check of an orphan close (#2807): every orphan
/// proof again, from fresh reads that are not the census pane list.
///
/// # Errors
///
/// The reason the close must be skipped.
pub fn recheck_close_tab(tab: &str, own: &str, fresh: &FreshTab) -> Result<(), RecheckRefusal> {
    let (seats, viewer_tabs) = fresh.seats.as_ref().map_err(|error| {
        RecheckRefusal::unverifiable(format!("registry reload failed: {error}"))
    })?;
    match &fresh.listed {
        Ok(listed) if listed.contains(tab) => {}
        Ok(_) => {
            return Err(RecheckRefusal::changed(
                "the tab left the workspace's tab listing",
            ))
        }
        Err(error) => {
            return Err(RecheckRefusal::unverifiable(format!(
                "tab listing unreadable: {error}"
            )))
        }
    }
    match &fresh.scoped_panes {
        Ok(panes) if !panes.iter().any(|pane| pane.tab_id == tab) => {}
        Ok(_) => return Err(RecheckRefusal::changed("a pane appeared in the tab")),
        Err(error) => {
            return Err(RecheckRefusal::unverifiable(format!(
                "workspace pane listing unreadable: {error}"
            )))
        }
    }
    let viewer_tabs: Vec<&str> = viewer_tabs.iter().map(String::as_str).collect();
    seats_allow_orphan(tab, seats, &viewer_tabs)?;
    report_allows_orphan(Some(&fresh.report), own)
}

/// Fresh reads for one bare-shell close a pass chose, taken just before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreshPane {
    /// Whether a reloaded record names the pane (or its tab, where the
    /// caller requires that), or why the reload failed.
    pub claimed: Result<bool, String>,
    /// `pane get`: the pane's workspace, tab and terminal, or why it failed.
    pub located: Result<(String, Option<String>, Option<String>), String>,
    /// The kernel idle-shell proof, or why it failed.
    pub idle_shell: Result<bool, String>,
    /// Whether the composer holds text, or why the screen was unreadable
    /// (which still refuses the close, as unverifiable rather than text).
    pub composer_text: Result<bool, String>,
}

/// The close-time re-check of an idle-duplicate close (#2882): the
/// bare-shell re-check, plus a fresh scoped listing still showing the
/// pane as its tab's only pane in the own workspace, as a dead-pane
/// close requires. A sibling pane appearing before the close keeps
/// the target: the tab is no longer the one-pane duplicate the pass
/// classified.
///
/// # Errors
///
/// The reason the close must be skipped.
pub fn recheck_close_idle_duplicate_pane(
    planned: &PaneFacts,
    own: &str,
    fresh: &FreshPane,
    scoped_sole_pane: &Result<bool, String>,
) -> Result<(), RecheckRefusal> {
    match scoped_sole_pane {
        Ok(true) => {}
        Ok(false) => {
            return Err(RecheckRefusal::changed(
                "the pane is no longer its tab's only pane in the workspace",
            ))
        }
        Err(error) => {
            return Err(RecheckRefusal::unverifiable(format!(
                "workspace pane listing unreadable: {error}"
            )))
        }
    }
    recheck_close_pane(planned, own, fresh)
}

/// The close-time re-check of a bare-shell close (#2807): no record
/// names the pane, it is still in the own workspace in the tab and on the
/// terminal the pass saw, the kernel still proves an idle shell, and the
/// composer is still empty.
///
/// # Errors
///
/// The reason the close must be skipped.
pub fn recheck_close_pane(
    planned: &PaneFacts,
    own: &str,
    fresh: &FreshPane,
) -> Result<(), RecheckRefusal> {
    match &fresh.claimed {
        Ok(false) => {}
        Ok(true) => return Err(RecheckRefusal::changed("a record now names the pane")),
        Err(error) => {
            return Err(RecheckRefusal::unverifiable(format!(
                "registry reload failed: {error}"
            )))
        }
    }
    match &fresh.located {
        Ok((workspace, tab, terminal)) => {
            if workspace != own {
                return Err(RecheckRefusal::changed(format!(
                    "the pane moved to workspace {workspace}"
                )));
            }
            match tab.as_deref() {
                None => {
                    return Err(RecheckRefusal::unverifiable(
                        "the pane listing names no tab",
                    ))
                }
                Some(tab) if tab != planned.tab_id => {
                    return Err(RecheckRefusal::changed("the pane moved to another tab"))
                }
                Some(_) => {}
            }
            if planned.terminal_id.is_some() {
                match terminal {
                    None => {
                        return Err(RecheckRefusal::unverifiable(
                            "the pane listing names no terminal",
                        ))
                    }
                    Some(_) if terminal != &planned.terminal_id => {
                        return Err(RecheckRefusal::changed("the pane holds another terminal"))
                    }
                    Some(_) => {}
                }
            }
        }
        Err(error) => {
            return Err(RecheckRefusal::unverifiable(format!(
                "pane unreadable: {error}"
            )))
        }
    }
    match &fresh.idle_shell {
        Ok(true) => {}
        Ok(false) => return Err(RecheckRefusal::changed("a process started in the pane")),
        Err(error) => {
            return Err(RecheckRefusal::unverifiable(format!(
                "idle-shell proof failed: {error}"
            )))
        }
    }
    match &fresh.composer_text {
        Ok(false) => {}
        Ok(true) => return Err(RecheckRefusal::changed("the composer holds text")),
        Err(error) => {
            return Err(RecheckRefusal::unverifiable(format!(
                "composer screen unreadable: {error}"
            )))
        }
    }
    Ok(())
}

/// How one same-named tab classifies at restore time (#2882): the one
/// classification the pre-launch sweep, revive's orphan reuse and the
/// post-launch tidy share, so the three cannot drift.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeadNamedClass {
    /// An agent, a foreground process, or another record's claim is
    /// live in the tab: kept, reported, never touched.
    Live(String),
    /// The composer holds unsent text: kept.
    ComposerText,
    /// One proven idle shell with an empty composer, unclaimed, in the
    /// recorded tab or the record's directory or under it: revive may
    /// relaunch into it; a non-chosen reusable tab is a duplicate
    /// close.
    Reusable,
    /// No agent reported and the shell process positively missing:
    /// close before launch, with no grace.
    DeadPane,
    /// The tab report shows zero panes and no agent status and the
    /// recorded pane is positively gone: close before launch.
    DeadTab,
    /// Anything else: kept, with the reason.
    Unproven(String),
}

impl DeadNamedClass {
    /// The class's report word.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Live(_) => "live",
            Self::ComposerText => "composer-text",
            Self::Reusable => "reusable",
            Self::DeadPane => "dead-pane",
            Self::DeadTab => "dead-tab",
            Self::Unproven(_) => "unproven",
        }
    }

    /// The reason or proof the report names for this class.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::Live(reason) | Self::Unproven(reason) => reason.clone(),
            Self::ComposerText => "the composer holds text".to_owned(),
            Self::Reusable => "proven idle shell with an empty composer".to_owned(),
            Self::DeadPane => "no agent reported; shell process positively missing".to_owned(),
            Self::DeadTab => {
                "tab report shows zero panes and no agent status; no record holds the tab"
                    .to_owned()
            }
        }
    }
}

/// Why restore must not close a protected coordinator's recorded tab
/// in this class (#2733), or `None` when it may. The carve-out is
/// exactly the proven-dead replacement (#2882): a dead pane or a dead
/// tab, each re-checked from fresh reads at close time. A live,
/// composer-holding, reusable-idle or unproven recorded tab is never
/// closed — reuse of the chosen idle shell is a relaunch, decided by
/// the caller before this guard, not a close.
#[must_use]
pub fn protected_restore_close_refusal(
    protected_tab: bool,
    class: &DeadNamedClass,
) -> Option<&'static str> {
    (protected_tab && !matches!(class, DeadNamedClass::DeadPane | DeadNamedClass::DeadTab))
        .then_some("protected coordinator tab; only a proven-dead restore replacement may close it")
}

/// Observed facts about one pane of a same-named tab (#2882).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeadNamedPaneFacts {
    /// Herdr pane identifier.
    pub pane_id: String,
    /// Herdr terminal the pane holds, when reported.
    pub terminal_id: Option<String>,
    /// The pane's working directory, when known.
    pub cwd: String,
    /// Herdr reports an agent in the pane.
    pub agent_reported: bool,
    /// The idle-shell proof: `Ok(false)` means a process other than
    /// the shell runs; `Err` means the proof is unavailable.
    pub idle_shell: Result<bool, String>,
    /// The shell process is positively missing (`pane_not_found`).
    pub process_missing: bool,
    /// The composer holds unsent text; meaningful only when read.
    pub composer_text: bool,
    /// The screen was read; an unreadable screen proves no empty
    /// composer unless the process-missing proof stands.
    pub composer_readable: bool,
}

/// Observed facts about one tab whose label equals the restoring
/// agent's name (#2882).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeadNamedTabFacts {
    /// Herdr tab identifier.
    pub tab_id: String,
    /// The panes the listing shows in the tab (zero, one, or many).
    pub panes: Vec<DeadNamedPaneFacts>,
    /// The tab is the restoring record's recorded tab.
    pub is_recorded_tab: bool,
    /// The restoring record names the tab as its viewer.
    pub is_viewer_tab: bool,
    /// The own workspace's tab listing names the tab.
    pub listed: bool,
    /// Herdr's report on the tab, for a tab holding no pane.
    pub tab_report: Option<Result<crate::client::TabInfo, String>>,
    /// Every record's seat, with fates where known.
    pub seats: Vec<SeatClaim>,
    /// Every record's viewer tab.
    pub viewer_tabs: Vec<String>,
    /// The restoring agent's name.
    pub restoring: String,
    /// The restoring record's working directory.
    pub record_cwd: String,
}

/// The seat evidence against closing tab `tab` as a dead named tab
/// (#2882): every record naming the tab, or whose pane Herdr places
/// in it, must be positively gone, and the restoring agent's seat
/// must be accounted for outside the tab — its recorded pane
/// positively gone before launch, or its live seat placed in another
/// tab after launch. Unlike [`seats_allow_orphan`], no record need
/// name the tab: its label equals the restoring agent's name. Viewer
/// claims block separately.
fn seats_allow_dead_named(
    tab: &str,
    seats: &[SeatClaim],
    viewer_tabs: &[&str],
    restoring: &str,
) -> Result<(), String> {
    if viewer_tabs.contains(&tab) {
        return Err("a record names this tab as its viewer".to_owned());
    }
    if let Some(seat) = seats.iter().find(|seat| {
        matches!(
            seat.fate,
            Some(PaneFate::Live { tab_id: None } | PaneFate::Unknown)
        )
    }) {
        return Err(format!("record {}'s pane has no known tab", seat.agent));
    }
    for seat in seats {
        let names_tab = seat.tab_id.as_deref() == Some(tab);
        let placed_here = matches!(
            &seat.fate,
            Some(PaneFate::Live { tab_id: Some(placed) }) if placed == tab
        );
        if (names_tab || placed_here) && seat.fate != Some(PaneFate::Gone) {
            return Err(format!("record {} may still hold this tab", seat.agent));
        }
    }
    let seat_accounted = seats
        .iter()
        .find(|seat| seat.agent == restoring)
        .is_some_and(|seat| {
            seat.pane_id.is_some()
                && (seat.fate == Some(PaneFate::Gone)
                    || matches!(
                        &seat.fate,
                        Some(PaneFate::Live { tab_id: Some(placed) }) if placed != tab
                    ))
        });
    if seat_accounted {
        Ok(())
    } else {
        Err("the recorded pane is not positively gone".to_owned())
    }
}

/// Classify one same-named tab in the own workspace (#2882). The
/// caller gathers the facts; every doubt keeps the tab.
#[must_use]
pub fn classify_dead_named_tab(tab: &DeadNamedTabFacts, own: &str) -> DeadNamedClass {
    let viewer_by_other =
        !tab.is_viewer_tab && tab.viewer_tabs.iter().any(|viewer| viewer == &tab.tab_id);
    if viewer_by_other {
        return DeadNamedClass::Live("claimed as another agent's viewer tab".to_owned());
    }
    if tab.is_viewer_tab {
        return DeadNamedClass::Unproven(
            "a viewer tab the record names; viewer healing owns it".to_owned(),
        );
    }
    // #2733: a seat whose live fate places a pane the listing missed
    // in this tab keeps the whole tab, whatever the listed sibling
    // looks like. The seat tab can be stale, so neither the recorded
    // tab nor the listed occupants name this claim; without this a
    // sole listed idle or dead sibling classified reusable or
    // proven dead, and the sweep, tidy or revive could close or
    // relaunch it beside the live pane — the proven-dead carve-out
    // included. A tab listing no pane is judged by
    // `seats_allow_dead_named` below, which reads the same fates.
    if let Some(seat) = (!tab.panes.is_empty())
        .then(|| {
            tab.seats.iter().find(|seat| {
                seat.live_tab() == Some(tab.tab_id.as_str())
                    && !tab
                        .panes
                        .iter()
                        .any(|pane| seat.pane_id.as_deref() == Some(pane.pane_id.as_str()))
            })
        })
        .flatten()
    {
        return DeadNamedClass::Live(format!(
            "record {}'s live pane is in this tab; the pane listing missed it",
            seat.agent
        ));
    }
    let claimed_by_other = |pane: &DeadNamedPaneFacts| {
        tab.seats.iter().any(|seat| {
            seat.agent != tab.restoring
                && (seat.pane_id.as_deref() == Some(pane.pane_id.as_str())
                    || seat.tab_id.as_deref() == Some(tab.tab_id.as_str())
                    || seat.live_tab() == Some(tab.tab_id.as_str()))
        })
    };
    let live_reason = |pane: &DeadNamedPaneFacts| -> Option<String> {
        if claimed_by_other(pane) {
            Some("claimed as another agent's seat or viewer".to_owned())
        } else if pane.agent_reported {
            Some("Herdr reports an agent in the pane".to_owned())
        } else if pane.idle_shell == Ok(false) && !pane.process_missing {
            Some("a foreground process other than the shell runs".to_owned())
        } else {
            None
        }
    };
    match tab.panes.as_slice() {
        [] => {
            if !tab.listed {
                return DeadNamedClass::Unproven("not in the workspace's tab listing".to_owned());
            }
            let viewer_tabs: Vec<&str> = tab.viewer_tabs.iter().map(String::as_str).collect();
            if let Err(reason) =
                seats_allow_dead_named(&tab.tab_id, &tab.seats, &viewer_tabs, &tab.restoring)
            {
                return DeadNamedClass::Unproven(reason);
            }
            match report_allows_orphan(tab.tab_report.as_ref(), own) {
                Ok(()) => DeadNamedClass::DeadTab,
                Err(refusal) => DeadNamedClass::Unproven(refusal.reason),
            }
        }
        [pane] => {
            if let Some(reason) = live_reason(pane) {
                return DeadNamedClass::Live(reason);
            }
            let is_recorded_pane = tab.seats.iter().any(|seat| {
                seat.agent == tab.restoring
                    && seat.pane_id.as_deref() == Some(pane.pane_id.as_str())
            });
            if is_recorded_pane && !tab.is_recorded_tab {
                return DeadNamedClass::Unproven(
                    "the recorded pane sits in another tab".to_owned(),
                );
            }
            if pane.composer_readable && pane.composer_text {
                return DeadNamedClass::ComposerText;
            }
            if pane.process_missing {
                return if is_recorded_pane {
                    DeadNamedClass::Unproven(
                        "the recorded pane entry has no process; the gone-entry proof owns it"
                            .to_owned(),
                    )
                } else if !tab.is_recorded_tab && !cwd_related(&pane.cwd, &tab.record_cwd) {
                    // A dead pane closes only with a tie to the record:
                    // the recorded tab, or a directory related to the
                    // record's. An unrelated directory outside the
                    // recorded tab is unproven (#2882).
                    DeadNamedClass::Unproven(
                        "directory unrelated to the record outside the recorded tab".to_owned(),
                    )
                } else {
                    DeadNamedClass::DeadPane
                };
            }
            match &pane.idle_shell {
                Ok(true) => {
                    if !pane.composer_readable {
                        DeadNamedClass::Unproven(
                            "screen unreadable, no process-missing proof".to_owned(),
                        )
                    } else if tab.is_recorded_tab || same_or_under(&pane.cwd, &tab.record_cwd) {
                        DeadNamedClass::Reusable
                    } else {
                        DeadNamedClass::Unproven(
                            "directory unrelated to the record outside the recorded tab".to_owned(),
                        )
                    }
                }
                Ok(false) => DeadNamedClass::Live(
                    "a foreground process other than the shell runs".to_owned(),
                ),
                Err(error) => {
                    DeadNamedClass::Unproven(format!("idle-shell proof unavailable: {error}"))
                }
            }
        }
        panes => match panes.iter().find_map(live_reason) {
            Some(reason) => DeadNamedClass::Live(reason),
            None => DeadNamedClass::Unproven("multi-pane tab".to_owned()),
        },
    }
}

/// The reusable tab revive relaunches into (#2882): the recorded tab
/// first, then the order the tabs are given (shown order). `None`
/// when no tab is reusable.
#[must_use]
pub fn choose_reusable<'a>(
    classified: &[(&'a DeadNamedTabFacts, &DeadNamedClass)],
) -> Option<&'a str> {
    let reusable = |tab: &&DeadNamedTabFacts, class: &&DeadNamedClass| {
        **class == DeadNamedClass::Reusable && tab.panes.len() == 1
    };
    classified
        .iter()
        .find(|(tab, class)| reusable(tab, class) && tab.is_recorded_tab)
        .or_else(|| classified.iter().find(|(tab, class)| reusable(tab, class)))
        .map(|(tab, _)| tab.tab_id.as_str())
}

/// Fresh reads for one dead-pane close a pass chose, taken just
/// before it (#2882).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreshDeadPane {
    /// Whether a reloaded record (other than the restoring agent's
    /// own recorded-tab naming, judged by the caller) names the pane
    /// or tab, or why the reload failed.
    pub claimed: Result<bool, String>,
    /// A fresh scoped listing shows the pane as its tab's only pane
    /// in the own workspace.
    pub scoped_sole_pane: Result<bool, String>,
    /// `pane get`: workspace, tab, terminal and agent-reported, or
    /// why it failed.
    pub located: Result<(String, Option<String>, Option<String>, bool), String>,
    /// The process-missing proof, freshly read.
    pub process_missing: Result<bool, String>,
    /// Whether the composer holds text; meaningful only when read.
    pub composer_text: bool,
    /// The screen was read.
    pub composer_readable: bool,
}

/// The close-time re-check of a dead-pane close (#2882): no record
/// names the pane, a fresh scoped listing still shows it alone in
/// its tab, `pane get` agrees on workspace, tab and terminal and
/// reports no agent (or fails with a missing-target error while the
/// process-missing proof stands), the process is still positively
/// missing, and no readable
/// screen shows composer text.
///
/// # Errors
///
/// The reason the close must be skipped.
pub fn recheck_close_dead_pane(
    planned: &PaneFacts,
    own: &str,
    fresh: &FreshDeadPane,
) -> Result<(), String> {
    match &fresh.claimed {
        Ok(false) => {}
        Ok(true) => return Err("a record now names the pane or its tab".to_owned()),
        Err(error) => return Err(format!("registry reload failed: {error}")),
    }
    match &fresh.scoped_sole_pane {
        Ok(true) => {}
        Ok(false) => {
            return Err("the pane is no longer its tab's only pane in the workspace".to_owned())
        }
        Err(error) => return Err(format!("workspace pane listing unreadable: {error}")),
    }
    match &fresh.process_missing {
        Ok(true) => {}
        Ok(false) => return Err("the shell process is present again".to_owned()),
        Err(error) => return Err(format!("process-missing proof failed: {error}")),
    }
    match &fresh.located {
        Ok((workspace, tab, terminal, agent_reported)) => {
            if workspace != own {
                return Err(format!("the pane moved to workspace {workspace}"));
            }
            if tab.as_deref() != Some(planned.tab_id.as_str()) {
                return Err("the pane moved to another tab".to_owned());
            }
            if planned.terminal_id.is_some() && terminal != &planned.terminal_id {
                return Err("the pane holds another terminal".to_owned());
            }
            if *agent_reported {
                return Err("Herdr now reports an agent in the pane".to_owned());
            }
        }
        Err(error) if error.contains("pane_not_found") => {
            // Only a missing-target `pane get` failure is stood in
            // for by the process-missing proof above; any other
            // `pane get` error refuses the close.
        }
        Err(error) => return Err(format!("pane unreadable: {error}")),
    }
    if fresh.composer_readable && fresh.composer_text {
        return Err("the composer holds text".to_owned());
    }
    Ok(())
}

/// The close-time re-check of a dead-tab close (#2882): every dead-tab
/// proof again, from fresh reads that are not the sweep's listing,
/// with Herdr's tab report last.
///
/// # Errors
///
/// The reason the close must be skipped.
pub fn recheck_close_dead_named_tab(
    tab: &str,
    own: &str,
    restoring: &str,
    fresh: &FreshTab,
) -> Result<(), String> {
    let (seats, viewer_tabs) = fresh
        .seats
        .as_ref()
        .map_err(|error| format!("registry reload failed: {error}"))?;
    match &fresh.listed {
        Ok(listed) if listed.contains(tab) => {}
        Ok(_) => return Err("the tab left the workspace's tab listing".to_owned()),
        Err(error) => return Err(format!("tab listing unreadable: {error}")),
    }
    match &fresh.scoped_panes {
        Ok(panes) if !panes.iter().any(|pane| pane.tab_id == tab) => {}
        Ok(_) => return Err("a pane appeared in the tab".to_owned()),
        Err(error) => return Err(format!("workspace pane listing unreadable: {error}")),
    }
    let viewer_tabs: Vec<&str> = viewer_tabs.iter().map(String::as_str).collect();
    seats_allow_dead_named(tab, seats, &viewer_tabs, restoring)?;
    report_allows_orphan(Some(&fresh.report), own).map_err(|refusal| refusal.reason)
}

/// A duplicate of one of our agents outside the own workspace: reported,
/// never acted on (#2807).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideDuplicate {
    /// The agent the pane duplicates.
    pub agent: String,
    /// The pane's workspace.
    pub workspace_id: String,
    /// The pane's tab.
    pub tab_id: String,
    /// The pane.
    pub pane_id: String,
}

/// Every duplicate ([`duplicate_of`]: an agent's name as the tab label
/// and a related cwd) outside `own`, except panes a record names as its
/// own. Empty when there is no own workspace.
#[must_use]
pub fn outside_duplicates(
    panes: &[PaneFacts],
    agents: &[AgentFacts],
    own: Option<&str>,
) -> Vec<OutsideDuplicate> {
    let Some(own) = own else {
        return Vec::new();
    };
    panes
        .iter()
        .filter(|pane| pane.workspace_id != own && !claimed_by_id(pane, agents))
        .filter_map(|pane| {
            duplicate_of(pane, agents).map(|agent| OutsideDuplicate {
                agent: agent.name.clone(),
                workspace_id: pane.workspace_id.clone(),
                tab_id: pane.tab_id.clone(),
                pane_id: pane.pane_id.clone(),
            })
        })
        .collect()
}

/// The retire flag that fits one record kind, when a dead-record retire
/// form applies at all (#2733, shapes from #2716/#2662 as the stop code
/// accepts them): an owned native record (`herdr`, `herdr-pane` or
/// `herdr-relay` adapter, running, stopping or launch-failed, interactive) takes
/// `--retire-dead-native`; an adopted record (`herdr-foreign`, running,
/// interactive) with a valid current-rule harness anchor takes
/// `--retire-dead-adoption`. Anything else — another lifecycle, a
/// headless or cloud record, another backend, an adopted record with no
/// such identity (whose form is a different proof) — has no such form,
/// and its row names none rather than a command that would refuse.
fn pane_missing_retire_flag(agent: &AgentFacts) -> Option<&'static str> {
    if agent.backend != "herdr" || agent.headless {
        return None;
    }
    match agent.adapter.as_str() {
        "herdr" | "herdr-pane" | "herdr-relay"
            if matches!(
                agent.lifecycle.as_str(),
                "running" | "stopping" | "launch_failed"
            ) =>
        {
            Some("--retire-dead-native")
        }
        "herdr-foreign" if agent.lifecycle == "running" && agent.harness_anchor => {
            Some("--retire-dead-adoption")
        }
        _ => None,
    }
}

/// The retire command shape for a pane-missing record (#2733): command
/// shape only, with placeholders — a listing never prints a record's
/// token or digest values.
#[must_use]
pub fn pane_missing_retire_command(name: &str, flag: &str) -> String {
    format!(
        "agentctl stop {name} {flag} --expected-token <token> \
         --expected-record-sha256 <sha256-of-agent.json>"
    )
}

/// One pane-missing record for an `agentctl tabs` listing (#2733): a
/// Herdr-backend record of this registry whose recorded pane is absent
/// from the live census. The caller keeps only rows Herdr itself proves
/// gone. Listing only: hygiene never retires a record; the named stop
/// form does, and plans no action from a row.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneMissingRow {
    /// The registered agent whose pane is missing.
    pub name: String,
    /// Its recorded pane, absent from the census.
    pub pane_id: String,
    /// Its recorded lifecycle.
    pub lifecycle: String,
    /// The exact retire command shape for this record's kind, with
    /// placeholders in place of its token and digest; `None` when no
    /// dead-record retire form applies, and for a coordinator, which is
    /// revived, not retired.
    pub retire_command: Option<String>,
    /// Whether this record is a coordinator candidate (the designated
    /// coordinator, or restore.json's when the two disagree): its row
    /// is marked and names no retire command, because acting on one
    /// would archive the coordinator instead of reviving it with
    /// `restore` (#2733).
    pub designated_coordinator: bool,
}

/// The pane-missing rows of one listing, by agent name: every agent in
/// `agents` (this registry's records only) whose recorded pane no live
/// pane in `panes` carries. A record of another terminal backend is
/// never a row: this census is Herdr's and cannot see its pane, so it is
/// backend-mismatched, not missing (doctor's guard). Records with no
/// recorded pane hold no pane that could be missing. A coordinator
/// candidate's row (`coordinators`) is marked and names no command.
#[must_use]
pub fn pane_missing_rows(
    agents: &[AgentFacts],
    panes: &[PaneFacts],
    coordinators: &BTreeSet<String>,
) -> Vec<PaneMissingRow> {
    let live: BTreeSet<&str> = panes.iter().map(|pane| pane.pane_id.as_str()).collect();
    let mut rows: Vec<PaneMissingRow> = agents
        .iter()
        .filter(|agent| agent.backend == "herdr")
        .filter_map(|agent| {
            let pane_id = agent.pane_id.as_ref()?;
            if live.contains(pane_id.as_str()) {
                return None;
            }
            let designated_coordinator = coordinators.contains(&agent.name);
            Some(PaneMissingRow {
                name: agent.name.clone(),
                pane_id: pane_id.clone(),
                lifecycle: agent.lifecycle.clone(),
                retire_command: if designated_coordinator {
                    None
                } else {
                    pane_missing_retire_flag(agent)
                        .map(|flag| pane_missing_retire_command(&agent.name, flag))
                },
                designated_coordinator,
            })
        })
        .collect();
    rows.sort_by(|left, right| left.name.cmp(&right.name));
    rows
}

/// One row of an `agentctl tabs` listing.
#[derive(Clone, Debug, PartialEq)]
pub struct TabRow {
    /// Herdr workspace identifier.
    pub workspace_id: String,
    /// Herdr tab identifier.
    pub tab_id: String,
    /// The pane this row describes, when it describes one (an orphan
    /// tab's row describes none). Rows are per pane: two panes in one
    /// tab are two rows.
    pub pane_id: Option<String>,
    /// The tab's current label.
    pub label: String,
    /// The registered agent owning the tab, when one does.
    pub owner: Option<String>,
    /// Foreground process display name.
    pub foreground: String,
    /// Seconds the pane has been a bare shell, when tracked.
    pub idle_seconds: Option<f64>,
    /// `keep`, or the reason a pass would close the tab.
    pub verdict: String,
}

/// One action a hygiene pass takes (or, under `--dry-run`, only reports).
#[derive(Clone, Debug, PartialEq)]
pub enum TabAction {
    /// Close one proven bare-shell pane.
    ClosePane {
        /// The pane to close.
        pane_id: String,
        /// Its tab (for the closure record).
        tab_id: String,
        /// Why it closes, in the listing's words.
        why: String,
    },
    /// Close one tab holding no live pane.
    CloseTab {
        /// The tab to close.
        tab_id: String,
        /// Why it closes.
        why: String,
    },
    /// Rename one tab to its agent's name.
    RenameTab {
        /// The tab to rename.
        tab_id: String,
        /// The agent's name it must carry.
        to: String,
    },
    /// Create a missing headless viewer tab.
    CreateViewer {
        /// The headless agent it views.
        agent: String,
        /// The managed workspace it opens in.
        workspace_id: String,
    },
    /// Promote a proven-live `launch_failed` record to `running`.
    Promote {
        /// The agent whose record is corrected.
        agent: String,
    },
}

/// Whether an action closes only because a grace period elapsed
/// (#2741): every `ClosePane` (a bare shell idle past its grace), and an
/// orphan `CloseTab` (a tab with no live pane, first seen past its
/// grace). A stale-tail-viewer `CloseTab` is not grace-driven: it closes
/// on sight in apply and stays an apply verdict in a preview.
#[must_use]
pub fn is_grace_close(action: &TabAction) -> bool {
    match action {
        TabAction::ClosePane { .. } => true,
        TabAction::CloseTab { why, .. } => why == ORPHAN_TAB_WHY,
        _ => false,
    }
}

/// One listing row after preview shaping (#2741): the planner's row plus
/// whether its close rests on an assumed grace, and the grace remaining
/// when a recorded first-seen clock makes it known.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewRow {
    /// The planner's row, with a preview verdict when shaped.
    pub row: TabRow,
    /// The row's close assumes the grace period has elapsed.
    pub grace_assumed: bool,
    /// Seconds of grace left from the recorded clock, when known.
    pub grace_remaining_seconds: Option<f64>,
}

/// The grace remaining a recorded first-seen clock proves at `now`
/// (clamped to the grace); no recorded clock proves any.
fn clock_knowledge(since: Option<f64>, grace_seconds: f64, now: f64) -> Option<f64> {
    since.map(|since| (grace_seconds - (now - since)).clamp(0.0, grace_seconds))
}

/// Shape a listing that assumed every grace had elapsed (#2741) into an
/// honest preview: grace closes leave the apply list for a separate
/// preview list, their rows read `preview: would close after grace`, and
/// each shaped row states `grace_assumed`. `bare_since`/`tab_since` are
/// the recorded first-seen clocks and `now` the listing time, all
/// injected so tests use fake clocks; a close with no recorded clock
/// reports its remaining grace as unknown rather than inventing one.
/// Apply never calls this: it plans with its real clocks and executes
/// the planner's actions unchanged.
#[must_use]
pub fn shape_preview(
    rows: Vec<TabRow>,
    actions: Vec<TabAction>,
    agents: &[AgentFacts],
    grace_seconds: f64,
    bare_since: &BTreeMap<String, f64>,
    tab_since: &BTreeMap<String, f64>,
    now: f64,
) -> (Vec<PreviewRow>, Vec<TabAction>, Vec<TabAction>) {
    // Keyed per pane (an orphan tab's row, which names no pane, by its
    // tab): (grace remaining, real idle seconds), each known only when
    // the recorded first-seen clock names that pane or tab. Keying by
    // tab alone would reshape every row of a shared tab — including a
    // live claimed seat's `keep` row — into a would-close preview.
    let mut preview_by_pane: BTreeMap<String, Option<f64>> = BTreeMap::new();
    let mut preview_orphan_by_tab: BTreeMap<String, Option<f64>> = BTreeMap::new();
    for action in actions.iter().filter(|action| is_grace_close(action)) {
        match action {
            TabAction::ClosePane { pane_id, .. } => {
                preview_by_pane.insert(
                    pane_id.clone(),
                    clock_knowledge(bare_since.get(pane_id).copied(), grace_seconds, now),
                );
            }
            TabAction::CloseTab { tab_id, .. } => {
                preview_orphan_by_tab.insert(
                    tab_id.clone(),
                    clock_knowledge(tab_since.get(tab_id).copied(), grace_seconds, now),
                );
            }
            _ => unreachable!("filtered by is_grace_close"),
        }
    }
    // Split first, so the seat rule below can see which tabs this
    // same plan closes in apply: a "the tab keeps X's live seat"
    // preview must never appear for a tab `would_do` closes (#2741,
    // liaison 1711).
    let (preview, would_do): (Vec<TabAction>, Vec<TabAction>) =
        actions.into_iter().partition(is_grace_close);
    let closed_tabs: BTreeSet<&str> = would_do
        .iter()
        .filter_map(|action| match action {
            TabAction::CloseTab { tab_id, .. } => Some(tab_id.as_str()),
            _ => None,
        })
        .collect();
    // The live claimed seat of each surviving tab: a row counts only
    // when its owner record's own pane is the pane it describes (a
    // viewer-claimed pane is that agent's viewer, not its seat). A
    // shaped pane row names its pane and its tab's seat (liaison
    // 1694/1722), never the seat itself as would-close.
    let live_seat_by_tab: BTreeMap<String, String> = rows
        .iter()
        .filter(|row| !closed_tabs.contains(row.tab_id.as_str()))
        .filter_map(|row| {
            let owner = row.owner.as_ref()?;
            agents
                .iter()
                .find(|agent| {
                    &agent.name == owner && agent.pane_id.as_deref() == row.pane_id.as_deref()
                })
                .map(|_| (row.tab_id.clone(), owner.clone()))
        })
        .collect();
    let shaped = rows
        .into_iter()
        .map(|mut row| {
            // Every row's idle time comes from the recorded clocks, or
            // is unknown: the assumed plan's idle (the full grace) is
            // not a fact about any pane.
            row.idle_seconds = match row.pane_id.as_deref() {
                Some(pane_id) => bare_since.get(pane_id).map(|since| now - since),
                None => tab_since.get(&row.tab_id).map(|since| now - since),
            };
            // Only the closing pane's own row (or the orphan tab's own
            // row) is reshaped, and only when its verdict is a close: a
            // claimed seat sharing the tab keeps its `keep` verdict and
            // never reads as would-close.
            let knowledge = if !row.verdict.starts_with("close (") {
                None
            } else if let Some(pane_id) = row.pane_id.as_deref() {
                preview_by_pane.get(pane_id).copied()
            } else {
                preview_orphan_by_tab.get(&row.tab_id).copied()
            };
            let Some(remaining) = knowledge else {
                return PreviewRow {
                    row,
                    grace_assumed: false,
                    grace_remaining_seconds: None,
                };
            };
            let reason = row
                .verdict
                .strip_prefix("close (")
                .and_then(|rest| rest.strip_suffix(')'))
                .unwrap_or(&row.verdict)
                .to_owned();
            let mut parts = vec![reason];
            if let Some(pane_id) = row.pane_id.clone() {
                if let Some(remaining) = remaining {
                    parts.push(format!("{}s of grace remaining", remaining.ceil() as u64));
                }
                // The verdict names the pane (and `pane_id` carries
                // it); `label` stays the tab's label as documented. A
                // tab with a live seat says so outside the reason, so
                // a reader who sees the seat's tab label never reads
                // the row as closing that seat (liaison 1722).
                row.verdict = match live_seat_by_tab.get(&row.tab_id) {
                    Some(seat) => format!(
                        "preview: would close pane {pane_id} after grace ({}); \
                         the tab keeps {seat}'s live seat",
                        parts.join("; ")
                    ),
                    None => format!(
                        "preview: would close pane {pane_id} after grace ({})",
                        parts.join("; ")
                    ),
                };
            } else {
                if let Some(remaining) = remaining {
                    parts.push(format!("{}s of grace remaining", remaining.ceil() as u64));
                }
                row.verdict = format!("preview: would close after grace ({})", parts.join("; "));
            }
            PreviewRow {
                row,
                grace_assumed: true,
                grace_remaining_seconds: remaining,
            }
        })
        .collect();
    (shaped, would_do, preview)
}

/// Whether a screen's last nonblank line proves an empty composer: it is a
/// bare prompt (ends with a prompt character) with nothing typed after it.
/// Anything else — text after a prompt, or no prompt at all — counts as
/// holding text, so an unrecognised shell is never closed under its owner.
/// The screen may carry SGR styling (the watch reads styled rows); styling
/// is dropped first, so a coloured prompt that ends in a reset sequence is
/// still recognised as a bare prompt.
#[must_use]
pub fn composer_holds_text(screen: &str) -> bool {
    let plain = crate::submission::join_rows(&crate::submission::render_screen(screen));
    let Some(line) = plain.lines().rev().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let line = line.trim_end();
    !matches!(line.chars().last(), Some('$' | '#' | '%' | '>' | '❯' | '»'))
}

/// Whether `cwd` is `record_cwd` itself or sits under it (#2882): a
/// reusable shell relaunches the harness in its own directory, so a
/// parent of the record's directory never qualifies — only the
/// recorded tab waives the directory tie.
fn same_or_under(cwd: &str, record_cwd: &str) -> bool {
    !cwd.is_empty()
        && !record_cwd.is_empty()
        && (cwd == record_cwd || cwd.starts_with(&format!("{record_cwd}/")))
}

/// Whether two directories are the same or nested either way: the only
/// corroboration, beyond an exact name match, that ties an unclaimed pane
/// to a registered agent (its recorded cwd, a parent of it, or inside it).
fn cwd_related(left: &str, right: &str) -> bool {
    !left.is_empty()
        && !right.is_empty()
        && (left == right
            || left.starts_with(&format!("{right}/"))
            || right.starts_with(&format!("{left}/")))
}

/// The registered agent a pane duplicates: its tab label is the agent's
/// name AND its cwd is related to the agent's recorded cwd. A label alone
/// never does (#1793 check (1)): an owner's own shell tab that merely
/// shares a label, in an unrelated directory, is not a duplicate.
#[must_use]
pub fn duplicate_of<'a>(pane: &PaneFacts, agents: &'a [AgentFacts]) -> Option<&'a AgentFacts> {
    let label = pane.label.as_deref()?;
    agents
        .iter()
        .find(|agent| agent.name == label && cwd_related(&pane.cwd, &agent.cwd))
}

/// Plan one pass (#2807). `order_tabs` lists the own workspace's tabs (in
/// shown order, snapshotted before the pane census by the caller);
/// `bare_since`/`now`/`grace_seconds` drive the idle grace with injected
/// time (no wall clock). `tab_since` is the first-seen clock for orphan
/// tabs (#1918): an orphan closes only when first seen strictly before
/// `now` and at least `grace_seconds` ago, and only on [`orphan_proof`].
/// Every action stays inside `evidence.own_workspace`; with none, the
/// plan only lists. While any incompleteness reason stands, nothing
/// closes. A stale tail viewer is never closed here: the viewer
/// replacement ([`TabAction::CreateViewer`]) proves and closes it.
/// A protected coordinator's recorded tabs
/// ([`Evidence::protected_coordinators`]) are never a close candidate
/// however idle or orphaned, and its stale tail viewer is never
/// healed away (#2733): health reports it and a deliberate turnover
/// (`repair`) replaces it. A missing or proven-dead viewer still
/// creates, because creation closes nothing; the execution paths
/// withhold the close half for a protected name.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn plan(
    panes: &[PaneFacts],
    order_tabs: &[(String, String)],
    agents: &[AgentFacts],
    bare_since: &BTreeMap<String, f64>,
    tab_since: &BTreeMap<String, f64>,
    now: f64,
    grace_seconds: f64,
    evidence: &Evidence,
) -> (Vec<TabRow>, Vec<TabAction>) {
    let own = evidence.own_workspace.as_deref();
    let complete = evidence.incomplete.is_empty();
    let protected = protected_tabs(panes, agents, evidence);
    let by_viewer: BTreeMap<&str, &AgentFacts> = agents
        .iter()
        .filter_map(|a| Some((a.viewer_tab_id.as_deref()?, a)))
        .collect();
    let live_tabs: BTreeSet<&str> = panes.iter().map(|p| p.tab_id.as_str()).collect();
    // A tab any record names as its seat or viewer tab (#2807), or
    // Herdr places a record's live pane in (#2733: the seat tab can
    // be stale and the listing can miss that pane): no bare shell in
    // it is closed, verified claim or not, so a headless agent's
    // blank viewer is left to the viewer path and its proofs.
    let tab_named = |tab: &str| {
        agents
            .iter()
            .any(|agent| agent.viewer_tab_id.as_deref() == Some(tab))
            || evidence
                .seats
                .iter()
                .any(|seat| seat.tab_id.as_deref() == Some(tab) || seat.live_tab() == Some(tab))
    };

    let mut rows = Vec::new();
    let mut actions = Vec::new();
    for pane in panes {
        // Ownership counts only verified claims (#1971 re-review): an
        // unverified pane or viewer claim confers no owner here.
        let owner = claim_of(pane, agents).or_else(|| viewer_claim_of(pane, agents));
        let idle = bare_since.get(&pane.pane_id).map(|since| now - since);
        let inside = own == Some(pane.workspace_id.as_str());
        let mut verdict = "keep".to_owned();
        if own.is_none() {
            verdict = "keep (no own workspace: listing only)".to_owned();
        } else if !inside {
            verdict = "keep (outside the registry's workspace)".to_owned();
        } else if protected.contains(&pane.tab_id) {
            verdict = "keep (coordinator tab)".to_owned();
        } else if owner.is_none() && claimed_by_id(pane, agents) {
            // #1971 re-review (1): an unverified claim blocks every close.
            verdict = "keep (unverified claim)".to_owned();
        } else if owner.is_none() && tab_named(&pane.tab_id) {
            verdict = "keep (a record names this tab)".to_owned();
        } else if owner.is_none() {
            // Unclaimed: a duplicate only with name+cwd corroboration.
            let duplicate = duplicate_of(pane, agents).is_some();
            if pane.idle_shell.is_none() {
                verdict = "keep (unprobed)".to_owned();
            } else if pane.idle_shell != Some(true) {
                verdict = "keep (foreground process)".to_owned();
            } else if pane.composer_text {
                verdict = "keep (composer text)".to_owned();
            } else if !idle.is_some_and(|idle| idle >= grace_seconds) {
                verdict = "keep (idle grace)".to_owned();
            } else if !complete {
                verdict = "keep (census incomplete)".to_owned();
            } else {
                verdict = if duplicate {
                    "close (duplicate idle shell)".to_owned()
                } else {
                    "close (bare idle shell)".to_owned()
                };
                actions.push(TabAction::ClosePane {
                    pane_id: pane.pane_id.clone(),
                    tab_id: pane.tab_id.clone(),
                    why: verdict.clone(),
                });
            }
        }
        // Label sync, inside the own workspace only: a claimed or viewer
        // tab carries its agent's name. A viewer tab is renamed only when
        // its pane runs that agent's view (#1973 rename side, #2807): a
        // pane running anything else, a bare shell included, may be a
        // reused tab id, and renaming it would make it look ours.
        if let Some(agent) = owner.filter(|_| inside) {
            let via_viewer = agent.viewer_tab_id.as_deref() == Some(pane.tab_id.as_str())
                && agent.pane_id.as_deref() != Some(pane.pane_id.as_str());
            if pane.label.as_deref() != Some(agent.name.as_str())
                && (!via_viewer || viewer_pane_is_view(pane, &agent.name))
            {
                actions.push(TabAction::RenameTab {
                    tab_id: pane.tab_id.clone(),
                    to: agent.name.clone(),
                });
            }
        }
        rows.push(TabRow {
            workspace_id: pane.workspace_id.clone(),
            tab_id: pane.tab_id.clone(),
            pane_id: Some(pane.pane_id.clone()),
            label: pane.label.clone().unwrap_or_default(),
            owner: owner.map(|agent| agent.name.clone()),
            foreground: pane.foreground.clone(),
            idle_seconds: idle,
            verdict,
        });
    }
    // Orphan candidates: the own workspace's tabs holding no live pane.
    if let Some(own) = own {
        let candidates: BTreeSet<&str> = order_tabs
            .iter()
            .filter(|(workspace, _)| workspace == own)
            .map(|(_, tab)| tab.as_str())
            .collect();
        for tab in candidates
            .into_iter()
            .filter(|tab| !live_tabs.contains(tab))
        {
            // #1918: only an orphan first seen strictly before this pass
            // and at least `grace_seconds` ago may close. A tab first seen
            // this pass (no entry, or an entry stamped `now`) is kept.
            let aged = tab_since
                .get(tab)
                .is_some_and(|since| *since < now && now - since >= grace_seconds);
            let verdict = if protected.contains(tab) {
                "keep (coordinator tab)".to_owned()
            } else if !aged {
                "keep (orphan grace)".to_owned()
            } else {
                match orphan_proof(tab, panes, agents, evidence) {
                    Ok(()) => {
                        actions.push(TabAction::CloseTab {
                            tab_id: tab.to_owned(),
                            why: ORPHAN_TAB_WHY.to_owned(),
                        });
                        format!("close ({ORPHAN_TAB_WHY})")
                    }
                    Err(reason) => format!("keep ({reason})"),
                }
            };
            rows.push(TabRow {
                workspace_id: own.to_owned(),
                tab_id: tab.to_owned(),
                pane_id: None,
                label: String::new(),
                owner: by_viewer.get(tab).map(|agent| agent.name.clone()),
                foreground: String::new(),
                idle_seconds: tab_since.get(tab).map(|since| now - since),
                verdict,
            });
        }
    }
    for agent in agents {
        if agent.lifecycle == "launch_failed" && agent.live_proven {
            actions.push(TabAction::Promote {
                agent: agent.name.clone(),
            });
        }
        // One console viewer per live headless agent (#1879): a missing,
        // closed or pane-dead viewer, or a stale tail viewer, heals as a
        // console in the own workspace. Replacing a stale viewer is the
        // viewer path's to prove and close (#2807), never a direct close.
        // A listed tab is not a live viewer (#2791): the recorded tab
        // counts as alive only while a pane in it is proven non-idle, so
        // any non-idle pane of a split keeps it, a tab whose panes are
        // all proven idle shells is dead, and an unprobed pane proves
        // neither. A just-created viewer is never judged blank.
        let viewer_panes: Vec<&PaneFacts> = agent
            .viewer_tab_id
            .as_deref()
            .map(|tab| panes.iter().filter(|pane| pane.tab_id == tab).collect())
            .unwrap_or_default();
        let viewer_alive = viewer_panes
            .iter()
            .any(|pane| pane.idle_shell == Some(false));
        let viewer_dead = viewer_panes.is_empty()
            || (!viewer_is_young(agent.viewer_created_at, now)
                && viewer_panes
                    .iter()
                    .all(|pane| pane.idle_shell == Some(true)));
        let stale_tail = viewer_alive && agent.viewer_is_tail;
        // #2733: a protected coordinator's live stale tail is exempt
        // from automatic close-and-replace; a dead viewer still heals.
        let protected_stale_tail =
            stale_tail && evidence.protected_coordinators.contains(&agent.name);
        if agent.headless
            && (agent.lifecycle == "running" || agent.live_proven)
            && (stale_tail || viewer_dead)
            && !protected_stale_tail
        {
            // Not while the census is incomplete (#2807 S3).
            if let Some(workspace) = own.filter(|_| complete) {
                actions.push(TabAction::CreateViewer {
                    agent: agent.name.clone(),
                    workspace_id: workspace.to_owned(),
                });
            }
        }
    }
    (rows, actions)
}

/// One record's tab claims, for the idle join (#2990).
#[derive(Clone, Debug, PartialEq)]
pub struct IdleClaim {
    /// The agent's registered name.
    pub name: String,
    /// Its registered pane, when it has one.
    pub pane_id: Option<String>,
    /// Its recorded viewer tab, when named.
    pub viewer_tab_id: Option<String>,
}

/// The agent whose clock each listing row may inherit, parallel to
/// `rows` (#2990 agentctl-idle-measurement). A row's `owner` already
/// counts only verified claims ([`plan`]); inheritance additionally
/// requires the tab to hold exactly that one pane row, the owner to
/// own no other row, and the claim to be unique — the record's own
/// seat pane, or its viewer tab with the pane provably running its
/// view ([`viewer_pane_is_view`]). Splits, duplicate claims,
/// unclaimed, duplicate-labelled and orphan rows inherit nothing.
#[must_use]
pub fn tab_idle_owners(rows: &[Value], claims: &[IdleClaim]) -> Vec<Option<String>> {
    let mut tab_rows: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut owner_rows: BTreeMap<String, usize> = BTreeMap::new();
    for row in rows {
        *tab_rows
            .entry((
                row["workspace_id"].as_str().unwrap_or_default().to_owned(),
                row["tab_id"].as_str().unwrap_or_default().to_owned(),
            ))
            .or_default() += 1;
        if let Some(owner) = row["owner"].as_str() {
            *owner_rows.entry(owner.to_owned()).or_default() += 1;
        }
    }
    rows.iter()
        .map(|row| {
            let pane = row["pane_id"].as_str()?;
            let tab = row["tab_id"].as_str().unwrap_or_default();
            let workspace = row["workspace_id"].as_str().unwrap_or_default();
            let owner = row["owner"].as_str()?;
            if tab_rows.get(&(workspace.to_owned(), tab.to_owned())) != Some(&1)
                || owner_rows.get(owner) != Some(&1)
            {
                return None;
            }
            let claim = claims.iter().find(|claim| claim.name == owner)?;
            let seat = claim.pane_id.as_deref() == Some(pane)
                && claims
                    .iter()
                    .filter(|other| other.pane_id.as_deref() == Some(pane))
                    .count()
                    == 1;
            let viewer = claim.pane_id.as_deref() != Some(pane)
                && claim.viewer_tab_id.as_deref() == Some(tab)
                && claims
                    .iter()
                    .filter(|other| other.viewer_tab_id.as_deref() == Some(tab))
                    .count()
                    == 1
                && viewer_pane_is_view(
                    &PaneFacts {
                        pane_id: pane.to_owned(),
                        tab_id: tab.to_owned(),
                        workspace_id: workspace.to_owned(),
                        label: None,
                        idle_shell: None,
                        composer_text: false,
                        foreground: row["foreground"].as_str().unwrap_or_default().to_owned(),
                        cwd: String::new(),
                        terminal_id: None,
                    },
                    owner,
                );
            (seat || viewer).then(|| owner.to_owned())
        })
        .collect()
}

/// Write the four idle fields on every listing row (#2990): a joined
/// agent measurement with a turn end wins whole (its `idle_seconds`
/// may be null while working); otherwise the bare-shell or orphan clock keeps its
/// seconds under source `bare-shell` or `orphan`, with null turn-end
/// fields, so it can never be read as agent idle. Rows with neither
/// carry explicit nulls.
pub fn apply_tab_idle(
    rows: &mut [Value],
    owners: &[Option<String>],
    measurements: &BTreeMap<String, Measurement>,
) {
    for (row, owner) in rows.iter_mut().zip(owners) {
        let legacy = row["idle_seconds"].as_f64();
        if let Some(measurement) = owner
            .as_ref()
            .and_then(|owner| measurements.get(owner))
            .filter(|measurement| measurement.last_turn_end_at.is_some())
        {
            measurement.apply_to(row);
            continue;
        }
        row["last_turn_end_at"] = Value::Null;
        row["last_turn_end_outcome"] = Value::Null;
        row["idle_seconds"] = json!(legacy);
        row["idle_source"] = json!(match legacy {
            Some(_) if row["pane_id"].is_null() => "orphan",
            Some(_) => "bare-shell",
            None => "unknown",
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str, tab: &str, ws: &str, label: &str, idle: bool, composer: bool) -> PaneFacts {
        PaneFacts {
            pane_id: id.into(),
            tab_id: tab.into(),
            workspace_id: ws.into(),
            label: Some(label.into()),
            idle_shell: Some(idle),
            composer_text: composer,
            foreground: if idle { "bash".into() } else { "muse".into() },
            cwd: "/work/slot".into(),
            terminal_id: None,
        }
    }
    fn agent(name: &str, pane: Option<&str>) -> AgentFacts {
        AgentFacts {
            name: name.into(),
            adapter: "herdr".into(),
            backend: "herdr".into(),
            pane_id: pane.map(str::to_owned),
            viewer_tab_id: None,
            lifecycle: "running".into(),
            headless: false,
            viewer_is_tail: false,
            viewer_created_at: None,
            harness_anchor: false,
            cwd: "/work/slot".into(),
            live_proven: pane.is_some(),
            workspace_id: Some("w1".into()),
            terminal_id: None,
        }
    }
    fn since(pane: &str, at: f64) -> BTreeMap<String, f64> {
        BTreeMap::from([(pane.to_owned(), at)])
    }
    fn report(own: &str, panes: u64, status: Option<&str>) -> crate::client::TabInfo {
        crate::client::TabInfo {
            workspace_id: Some(own.to_owned()),
            pane_count: Some(panes),
            agent_status: status.map(str::to_owned),
        }
    }
    /// Complete evidence in w1 that proves `tab` an orphan: listed, a
    /// dead seat of ours names it, and Herdr reports it empty.
    fn orphan_evidence(tab: &str) -> Evidence {
        let mut evidence = Evidence::complete("w1");
        evidence.listed_tabs.insert(tab.to_owned());
        evidence.seats.push(SeatClaim {
            agent: "dead-lane".into(),
            tab_id: Some(tab.to_owned()),
            pane_id: Some("w1:p99".into()),
            fate: Some(PaneFate::Gone),
        });
        evidence
            .tab_reports
            .insert(tab.to_owned(), Ok(report("w1", 0, None)));
        evidence
    }

    #[test]
    fn never_closes_a_foreground_process_composer_text_or_registered_pane() {
        // #345's four fakes: foreground process, composer text, registered
        // pane — all kept; only the unregistered idle shell closes.
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false), // registered, live harness
            pane("w1:p2", "w1:t2", "w1", "scratch", false, false), // foreground process
            pane("w1:p3", "w1:t3", "w1", "scratch", true, true),   // composer text
            pane("w1:p4", "w1:t4", "w1", "scratch", true, false),  // unregistered idle shell
        ];
        let agents = vec![agent("agent-a", Some("w1:p1"))];
        let order: Vec<(String, String)> = panes
            .iter()
            .map(|p| (p.workspace_id.clone(), p.tab_id.clone()))
            .collect();
        let mut bare = BTreeMap::new();
        for p in &panes {
            bare.insert(p.pane_id.clone(), 0.0);
        }
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &bare,
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert_eq!(
            actions,
            vec![TabAction::ClosePane {
                pane_id: "w1:p4".into(),
                tab_id: "w1:t4".into(),
                why: "close (bare idle shell)".into()
            }]
        );
        assert!(rows
            .iter()
            .all(|r| r.verdict.starts_with("keep") || r.tab_id == "w1:t4"));
    }

    #[test]
    fn a_duplicate_idle_shell_in_another_workspace_is_reported_not_acted_on() {
        // Live-proof shape: the real pane lives in w1 (the own workspace);
        // w2 holds only a duplicate-labelled bare shell. #2807: nothing
        // outside the own workspace is acted on, past grace or not; the
        // duplicate is reported instead.
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            pane("w2:p9", "w2:t9", "w2", "agent-a", true, false),
        ];
        let agents = vec![agent("agent-a", Some("w1:p1"))];
        let order: Vec<(String, String)> = panes
            .iter()
            .map(|p| (p.workspace_id.clone(), p.tab_id.clone()))
            .collect();
        let (_, actions) = plan(
            &panes,
            &order,
            &agents,
            &since("w2:p9", 0.0),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(
            outside_duplicates(&panes, &agents, Some("w1")),
            vec![OutsideDuplicate {
                agent: "agent-a".into(),
                workspace_id: "w2".into(),
                tab_id: "w2:t9".into(),
                pane_id: "w2:p9".into(),
            }]
        );
        // No own workspace: nothing to report against, nothing acted on.
        assert!(outside_duplicates(&panes, &agents, None).is_empty());
    }

    #[test]
    fn a_label_alone_never_makes_a_duplicate() {
        // #1793 check (1): an owner's own shell whose tab merely shares an
        // agent's name, in an unrelated directory, is never cultivated.
        let mut foreign = pane("w9:p1", "w9:t1", "w9", "agent-a", true, false);
        foreign.cwd = "/elsewhere".into();
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            foreign,
        ];
        let agents = vec![agent("agent-a", Some("w1:p1"))];
        let order: Vec<(String, String)> = panes
            .iter()
            .map(|p| (p.workspace_id.clone(), p.tab_id.clone()))
            .collect();
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &since("w9:p1", 0.0),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(actions.is_empty(), "{actions:?}");
        assert!(rows
            .iter()
            .find(|r| r.tab_id == "w9:t1")
            .is_some_and(|r| r.verdict == "keep (outside the registry's workspace)"));
        assert!(outside_duplicates(&panes, &agents, Some("w1")).is_empty());
    }

    #[test]
    fn a_stale_claim_from_another_workspace_never_manages_or_owns_the_pane() {
        // #1971 cold review: a record in w9 naming a live pane in w1 (a
        // stale record on a shared Herdr server) neither owns that pane
        // nor pulls w1 into this registry's managed set; a terminal
        // match would verify the same claim.
        let panes = vec![pane("w1:p1", "w1:t1", "w1", "scratch", true, false)];
        let mut stale = agent("agent-a", Some("w1:p1"));
        stale.workspace_id = Some("w9".into());
        let order = vec![("w1".to_owned(), "w1:t1".to_owned())];
        let (rows, actions) = plan(
            &panes,
            &order,
            &[stale.clone()],
            &since("w1:p1", 0.0),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &Evidence::complete("w9"),
        );
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(rows[0].owner, None);
        assert_eq!(rows[0].verdict, "keep (outside the registry's workspace)");
        stale.terminal_id = Some("term-1".into());
        let mut verified_pane = panes[0].clone();
        verified_pane.terminal_id = Some("term-1".into());
        assert!(claim_verified(&verified_pane, &stale));
    }

    #[test]
    fn an_unverified_claim_in_a_managed_workspace_still_blocks_the_close() {
        // #1971 re-review (1): w1 is managed by agent-a's verified pane;
        // the second pane is named by a stale record from w9. Unverified
        // means no ownership and no rename — but never a close.
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            pane("w1:p2", "w1:t2", "w1", "scratch", true, false),
        ];
        let mut stale = agent("stale", Some("w1:p2"));
        stale.workspace_id = Some("w9".into());
        let agents = vec![agent("agent-a", Some("w1:p1")), stale];
        let order: Vec<(String, String)> = panes
            .iter()
            .map(|p| (p.workspace_id.clone(), p.tab_id.clone()))
            .collect();
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &since("w1:p2", 0.0),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(actions.is_empty(), "{actions:?}");
        let row = rows.iter().find(|r| r.tab_id == "w1:t2").unwrap();
        assert_eq!(row.owner, None);
        assert_eq!(row.verdict, "keep (unverified claim)");
    }

    #[test]
    fn a_viewer_tab_is_renamed_only_when_its_pane_runs_the_view() {
        // #1971 re-review (3) / #1973 rename side: the viewer tab's
        // label has drifted, but its pane foreground is another
        // process (a reused tab id) — no rename. An `agentctl`
        // foreground is the view, and renames as before.
        let mut viewer = pane("w1:p9", "w1:t9", "w1", "drifted", false, false);
        viewer.foreground = "muse".into();
        let mut headless = agent("coord", None);
        headless.headless = true;
        headless.viewer_tab_id = Some("w1:t9".into());
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            viewer.clone(),
        ];
        let agents = vec![agent("agent-a", Some("w1:p1")), headless.clone()];
        let order: Vec<(String, String)> = panes
            .iter()
            .map(|p| (p.workspace_id.clone(), p.tab_id.clone()))
            .collect();
        let (_, actions) = plan(
            &panes,
            &order,
            &agents,
            &BTreeMap::new(),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, TabAction::RenameTab { .. })),
            "{actions:?}"
        );
        // A plain log tail (the #1975 recovery tab) and another
        // agent's console are not this agent's view either.
        for foreground in ["tail -F /some/log", "agentctl console other-agent"] {
            viewer.foreground = foreground.into();
            let panes = vec![
                pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
                viewer.clone(),
            ];
            let (_, actions) = plan(
                &panes,
                &order,
                &agents,
                &BTreeMap::new(),
                &BTreeMap::new(),
                10_000.0,
                600.0,
                &Evidence::complete("w1"),
            );
            assert!(
                !actions
                    .iter()
                    .any(|a| matches!(a, TabAction::RenameTab { .. })),
                "{foreground}: {actions:?}"
            );
        }
        viewer.foreground = "agentctl console coord".into();
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            viewer,
        ];
        let (_, actions) = plan(
            &panes,
            &order,
            &agents,
            &BTreeMap::new(),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(
            actions.iter().any(|a| matches!(
                a,
                TabAction::RenameTab { tab_id, to } if tab_id == "w1:t9" && to == "coord"
            )),
            "{actions:?}"
        );
    }

    #[test]
    fn an_orphan_tab_closes_and_a_missing_headless_viewer_is_created() {
        let panes = vec![pane("w1:p1", "w1:t1", "w1", "agent-a", false, false)];
        let mut headless = agent("coord", None);
        headless.headless = true;
        let agents = vec![agent("agent-a", Some("w1:p1")), headless];
        let order = vec![
            ("w1".to_owned(), "w1:t1".to_owned()),
            ("w1".to_owned(), "w1:t9".to_owned()), // no pane: orphan
        ];
        // The orphan has been seen since t=0; at t=10_000 it is past grace.
        let tab_since = BTreeMap::from([("w1:t9".to_owned(), 0.0)]);
        let (_, actions) = plan(
            &panes,
            &order,
            &agents,
            &BTreeMap::new(),
            &tab_since,
            10_000.0,
            600.0,
            &orphan_evidence("w1:t9"),
        );
        assert!(actions.contains(&TabAction::CloseTab {
            tab_id: "w1:t9".into(),
            why: "orphan tab, no live pane".into()
        }));
        // #2807: the same tab with no positive proof is kept, saying why.
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &BTreeMap::new(),
            &tab_since,
            10_000.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, TabAction::CloseTab { .. })),
            "{actions:?}"
        );
        let row = rows.iter().find(|r| r.tab_id == "w1:t9").unwrap();
        assert_eq!(row.verdict, "keep (not in the workspace's tab listing)");
        assert!(actions.contains(&TabAction::CreateViewer {
            agent: "coord".into(),
            workspace_id: "w1".into()
        }));
    }

    #[test]
    fn a_tab_created_between_the_census_and_the_order_read_is_not_closed() {
        // #1918 regression (fails on the old code, which closed every
        // order tab with no live pane): the census saw only t1; t9 was
        // created afterwards and appears only in the order snapshot's
        // successor read. First seen this pass — whether the caller has
        // just stamped it `now` or has no entry for it yet — it is kept.
        let panes = vec![pane("w1:p1", "w1:t1", "w1", "agent-a", false, false)];
        let agents = vec![agent("agent-a", Some("w1:p1"))];
        let order = vec![
            ("w1".to_owned(), "w1:t1".to_owned()),
            ("w1".to_owned(), "w1:t9".to_owned()),
        ];
        for tab_since in [
            BTreeMap::new(),
            BTreeMap::from([("w1:t9".to_owned(), 10_000.0)]),
        ] {
            let (rows, actions) = plan(
                &panes,
                &order,
                &agents,
                &BTreeMap::new(),
                &tab_since,
                10_000.0,
                600.0,
                &Evidence::complete("w1"),
            );
            assert!(
                !actions
                    .iter()
                    .any(|a| matches!(a, TabAction::CloseTab { tab_id, .. } if tab_id == "w1:t9")),
                "new tab must not close: {actions:?}"
            );
            assert!(rows
                .iter()
                .find(|r| r.tab_id == "w1:t9")
                .is_some_and(|r| r.verdict == "keep (orphan grace)"));
        }
    }

    #[test]
    fn an_orphan_tab_closes_only_past_grace_across_passes() {
        // #1918: pass sequence with a controllable clock. First seen at
        // t=1000: kept that pass and within grace; closed once past it.
        let panes = vec![pane("w1:p1", "w1:t1", "w1", "agent-a", false, false)];
        let agents = vec![agent("agent-a", Some("w1:p1"))];
        let order = vec![
            ("w1".to_owned(), "w1:t1".to_owned()),
            ("w1".to_owned(), "w1:t9".to_owned()),
        ];
        let tab_since = BTreeMap::from([("w1:t9".to_owned(), 1_000.0)]);
        for now in [1_000.0, 1_599.0] {
            let (_, actions) = plan(
                &panes,
                &order,
                &agents,
                &BTreeMap::new(),
                &tab_since,
                now,
                600.0,
                &Evidence::complete("w1"),
            );
            assert!(actions.is_empty(), "now={now}: {actions:?}");
        }
        let (_, actions) = plan(
            &panes,
            &order,
            &agents,
            &BTreeMap::new(),
            &tab_since,
            1_600.0,
            600.0,
            &orphan_evidence("w1:t9"),
        );
        assert!(actions.contains(&TabAction::CloseTab {
            tab_id: "w1:t9".into(),
            why: "orphan tab, no live pane".into()
        }));
    }

    #[test]
    fn a_stale_tail_viewer_is_recreated_as_a_console_viewer() {
        // #1879 D: a live headless agent whose viewer runs tail (not
        // console) is stale: the console viewer is created, and the viewer
        // path proves and closes the stale tab itself; the planner never
        // closes it directly (#2807 M1). A console viewer is left alone.
        let viewer_pane = pane("w1:p5", "w1:t5", "w1", "coord", false, false);
        let panes = vec![viewer_pane];
        let mut stale = agent("coord", None);
        stale.headless = true;
        stale.viewer_tab_id = Some("w1:t5".into());
        stale.viewer_is_tail = true;
        let order = vec![("w1".to_owned(), "w1:t5".to_owned())];
        let (_, actions) = plan(
            &panes,
            &order,
            &[stale],
            &BTreeMap::new(),
            &BTreeMap::new(),
            0.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, TabAction::CloseTab { .. })),
            "{actions:?}"
        );
        assert!(actions.contains(&TabAction::CreateViewer {
            agent: "coord".into(),
            workspace_id: "w1".into()
        }));

        let mut fresh = agent("coord", None);
        fresh.headless = true;
        fresh.viewer_tab_id = Some("w1:t5".into());
        fresh.viewer_is_tail = false;
        let (_, actions) = plan(
            &panes,
            &order,
            &[fresh],
            &BTreeMap::new(),
            &BTreeMap::new(),
            0.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(actions.is_empty(), "{actions:?}");
    }

    #[test]
    fn a_viewer_is_alive_only_on_a_proven_non_idle_pane() {
        // #2791: a listed viewer tab holding only an idle shell yields a
        // viewer-creation action, a non-idle pane (one pane of a split
        // included) keeps it alive, an unprobed pane proves neither, and
        // a just-created viewer is not judged blank in a dry run either.
        let mut headless = agent("coord", None);
        headless.headless = true;
        headless.viewer_tab_id = Some("w1:t5".into());
        let order = vec![("w1".to_owned(), "w1:t5".to_owned())];
        let creates = |panes: &[PaneFacts], agent: &AgentFacts, now: f64| {
            plan(
                panes,
                &order,
                std::slice::from_ref(agent),
                &BTreeMap::new(),
                &BTreeMap::new(),
                now,
                600.0,
                &Evidence::complete("w1"),
            )
            .1
            .iter()
            .any(|action| matches!(action, TabAction::CreateViewer { .. }))
        };
        let idle = pane("w1:p5", "w1:t5", "w1", "coord", true, false);
        let busy = pane("w1:p5", "w1:t5", "w1", "coord", false, false);
        assert!(creates(std::slice::from_ref(&idle), &headless, 10_000.0));
        assert!(!creates(&[busy], &headless, 10_000.0));
        // A split: any proven non-idle pane keeps the viewer alive.
        let mut split = idle.clone();
        split.pane_id = "w1:p6".into();
        split.idle_shell = Some(false);
        assert!(!creates(&[idle.clone(), split], &headless, 10_000.0));
        // Unprobed is neither dead nor alive: nothing is created.
        let mut unprobed = idle.clone();
        unprobed.idle_shell = None;
        assert!(!creates(&[unprobed], &headless, 10_000.0));
        // Young, then past grace: the creation time decides.
        let mut young = headless.clone();
        young.viewer_created_at = Some(10_000.0 - 30.0);
        assert!(!creates(std::slice::from_ref(&idle), &young, 10_000.0));
        assert!(creates(&[idle], &young, 10_000.0 + 60.0));
    }

    #[test]
    fn promotion_needs_proven_liveness_and_labels_sync() {
        let panes = vec![pane("w1:p1", "w1:t1", "w1", "old-name", false, false)];
        let mut live = agent("agent-a", Some("w1:p1"));
        live.lifecycle = "launch_failed".into();
        let mut dead = agent("agent-b", None);
        dead.lifecycle = "launch_failed".into();
        dead.live_proven = false;
        let order = vec![("w1".to_owned(), "w1:t1".to_owned())];
        let (_, actions) = plan(
            &panes,
            &order,
            &[live, dead],
            &BTreeMap::new(),
            &BTreeMap::new(),
            0.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(actions.contains(&TabAction::Promote {
            agent: "agent-a".into()
        }));
        assert!(!actions
            .iter()
            .any(|a| matches!(a, TabAction::Promote { agent } if agent == "agent-b")));
        assert!(actions.contains(&TabAction::RenameTab {
            tab_id: "w1:t1".into(),
            to: "agent-a".into()
        }));
    }

    #[test]
    fn a_dry_run_preview_keeps_a_seat_still_in_grace_out_of_would_do() {
        // #2741: the listing plans with every grace assumed elapsed
        // (first-seen 0, now = grace), so the planner names a bare-shell
        // close and an orphan close; apply with real clocks keeps both
        // (first seen 10 s ago of a 600 s grace). Shaping must move the
        // assumed closes out of the apply list, label them previews with
        // the grace remaining, and state grace_assumed per row, while a
        // stale-tail close (not grace-driven) stays an apply verdict.
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            pane("w1:p4", "w1:t4", "w1", "scratch", true, false),
        ];
        let mut headless = agent("coord", None);
        headless.headless = true;
        headless.viewer_tab_id = Some("w1:t5".into());
        headless.viewer_is_tail = true;
        let viewer_pane = pane("w1:p5", "w1:t5", "w1", "coord", false, false);
        let panes = [panes, vec![viewer_pane]].concat();
        let agents = vec![agent("agent-a", Some("w1:p1")), headless];
        let order: Vec<(String, String)> = [
            ("w1".to_owned(), "w1:t1".to_owned()),
            ("w1".to_owned(), "w1:t4".to_owned()),
            ("w1".to_owned(), "w1:t5".to_owned()),
            ("w1".to_owned(), "w1:t9".to_owned()),
        ]
        .into();
        // The listing's assumed clocks: every grace judged elapsed.
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &BTreeMap::from([("w1:p4".to_owned(), 0.0)]),
            &BTreeMap::from([("w1:t9".to_owned(), 0.0)]),
            600.0,
            600.0,
            &orphan_evidence("w1:t9"),
        );
        // Apply's planner output is unchanged: the closes are really there.
        assert!(actions
            .iter()
            .any(|a| matches!(a, TabAction::ClosePane { pane_id, .. } if pane_id == "w1:p4")));
        assert!(actions.iter().any(|a| matches!(
            a,
            TabAction::CloseTab { tab_id, why }
                if tab_id == "w1:t9" && why == "orphan tab, no live pane"
        )));
        // Recorded clocks at listing time: both first seen 10 s ago.
        let now = 10_000.0;
        let known_bare = BTreeMap::from([("w1:p4".to_owned(), now - 10.0)]);
        let known_tabs = BTreeMap::from([("w1:t9".to_owned(), now - 10.0)]);
        let (shaped, would_do, preview) =
            shape_preview(rows, actions, &agents, 600.0, &known_bare, &known_tabs, now);
        assert!(preview
            .iter()
            .any(|a| matches!(a, TabAction::ClosePane { pane_id, .. } if pane_id == "w1:p4")));
        assert!(preview
            .iter()
            .any(|a| matches!(a, TabAction::CloseTab { tab_id, .. } if tab_id == "w1:t9")));
        assert!(
            !would_do
                .iter()
                .any(|a| matches!(a, TabAction::ClosePane { .. })
                    || matches!(a, TabAction::CloseTab { tab_id, .. } if tab_id == "w1:t9")),
            "assumed closes must stay out of would_do: {would_do:?}"
        );
        // #2807 M1: a stale tail viewer heals through the viewer path,
        // which proves and closes it itself; the plan never closes it.
        assert!(
            would_do.iter().any(|a| matches!(
                a,
                TabAction::CreateViewer { agent, .. } if agent == "coord"
            )) && !would_do
                .iter()
                .any(|a| matches!(a, TabAction::CloseTab { tab_id, .. } if tab_id == "w1:t5")),
            "stale-tail viewer heals as a console, never a direct close: {would_do:?}"
        );
        for tab in ["w1:t4", "w1:t9"] {
            let row = shaped.iter().find(|r| r.row.tab_id == tab).unwrap();
            assert!(row.grace_assumed, "{tab}: {row:?}");
            assert_eq!(row.grace_remaining_seconds, Some(590.0), "{tab}");
            assert!(
                row.row.verdict.starts_with("preview: would close"),
                "{tab}: {}",
                row.row.verdict
            );
        }
        // Liaison 1694 as replaced by 1722: the check is by owner -
        // no row owned by a live agent reads as would-close.
        assert!(shaped
            .iter()
            .filter(|r| r.row.owner.as_deref() == Some("agent-a"))
            .all(|r| !r.row.verdict.contains("would close")));
        let kept = shaped.iter().find(|r| r.row.tab_id == "w1:t1").unwrap();
        assert!(!kept.grace_assumed);
        assert_eq!(kept.grace_remaining_seconds, None);
        // Apply with the recorded clocks still keeps both seats.
        let (_, apply_actions) = plan(
            &panes,
            &order,
            &agents,
            &known_bare,
            &known_tabs,
            now,
            600.0,
            &orphan_evidence("w1:t9"),
        );
        assert!(
            !apply_actions
                .iter()
                .any(|a| matches!(a, TabAction::ClosePane { pane_id, .. } if pane_id == "w1:p4")),
            "within grace, apply closes nothing: {apply_actions:?}"
        );
        assert!(
            !apply_actions
                .iter()
                .any(|a| matches!(a, TabAction::CloseTab { tab_id, .. } if tab_id == "w1:t9")),
            "within grace, apply closes nothing: {apply_actions:?}"
        );
    }

    #[test]
    fn a_live_seat_sharing_a_tab_with_an_idle_split_never_reads_would_close() {
        // #2741 review MUST: rows are per pane. A claimed live seat and
        // an unclaimed idle split share tab w1:t1; only the split's own
        // row becomes a preview — the seat's row keeps `keep`, is not
        // grace-assumed, and keeps its own idle time.
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            pane("w1:p2", "w1:t1", "w1", "agent-a", true, false),
        ];
        let agents = vec![agent("agent-a", Some("w1:p1"))];
        let order = vec![("w1".to_owned(), "w1:t1".to_owned())];
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &BTreeMap::from([("w1:p2".to_owned(), 0.0)]),
            &BTreeMap::new(),
            600.0,
            600.0,
            &orphan_evidence("w1:t9"),
        );
        assert!(actions
            .iter()
            .any(|a| matches!(a, TabAction::ClosePane { pane_id, .. } if pane_id == "w1:p2")));
        let now = 10_000.0;
        let known_bare = BTreeMap::from([("w1:p2".to_owned(), now - 10.0)]);
        let (shaped, would_do, preview) = shape_preview(
            rows,
            actions,
            &agents,
            600.0,
            &known_bare,
            &BTreeMap::new(),
            now,
        );
        assert!(would_do.is_empty(), "{would_do:?}");
        assert_eq!(preview.len(), 1);
        let seat = shaped
            .iter()
            .find(|r| r.row.pane_id.as_deref() == Some("w1:p1"))
            .unwrap();
        assert_eq!(seat.row.verdict, "keep");
        assert!(!seat.grace_assumed);
        assert_eq!(seat.grace_remaining_seconds, None);
        let split = shaped
            .iter()
            .find(|r| r.row.pane_id.as_deref() == Some("w1:p2"))
            .unwrap();
        assert!(split.grace_assumed);
        assert_eq!(split.grace_remaining_seconds, Some(590.0));
        assert_eq!(split.row.idle_seconds, Some(10.0));
        // The split's verdict names the pane (its `pane_id` field
        // carries it; `label` stays the tab's label), and the verdict
        // says the tab keeps the live seat (liaison 1694).
        assert_eq!(split.row.pane_id.as_deref(), Some("w1:p2"));
        assert_eq!(split.row.label, "agent-a");
        assert_eq!(
            split.row.verdict,
            "preview: would close pane w1:p2 after grace \
             (duplicate idle shell; 590s of grace remaining); the tab keeps agent-a's live seat"
        );
        assert!(shaped
            .iter()
            .filter(|r| r.row.owner.as_deref() == Some("agent-a"))
            .all(|r| !r.row.verdict.contains("would close")));
    }

    #[test]
    fn a_seat_preview_never_names_a_tab_the_same_plan_closes() {
        // #2741, liaison 1711: coord's stale tail viewer tab is closed
        // by this plan's would_do, so an idle split previewed in that
        // tab must not read "the tab keeps coord's live seat".
        let rows = vec![
            TabRow {
                workspace_id: "w1".into(),
                tab_id: "w1:t5".into(),
                pane_id: Some("w1:p5".into()),
                label: "coord".into(),
                owner: Some("coord".into()),
                foreground: "agentctl tail coord".into(),
                idle_seconds: None,
                verdict: "keep".into(),
            },
            TabRow {
                workspace_id: "w1".into(),
                tab_id: "w1:t5".into(),
                pane_id: Some("w1:p6".into()),
                label: "coord".into(),
                owner: None,
                foreground: "bash".into(),
                idle_seconds: Some(600.0),
                verdict: "close (bare idle shell)".into(),
            },
        ];
        let actions = vec![
            TabAction::CloseTab {
                tab_id: "w1:t5".into(),
                why: "stale tail viewer (console is the paved view)".into(),
            },
            TabAction::ClosePane {
                pane_id: "w1:p6".into(),
                tab_id: "w1:t5".into(),
                why: "close (bare idle shell)".into(),
            },
        ];
        let (shaped, would_do, _preview) = shape_preview(
            rows,
            actions,
            &[],
            600.0,
            &BTreeMap::new(),
            &BTreeMap::new(),
            10_000.0,
        );
        assert!(would_do
            .iter()
            .any(|a| matches!(a, TabAction::CloseTab { tab_id, .. } if tab_id == "w1:t5")));
        let split = shaped
            .iter()
            .find(|r| r.row.pane_id.as_deref() == Some("w1:p6"))
            .unwrap();
        assert!(
            !split.row.verdict.contains("keeps coord's live seat"),
            "{}",
            split.row.verdict
        );
        assert!(
            split
                .row
                .verdict
                .starts_with("preview: would close pane w1:p6 after grace"),
            "{}",
            split.row.verdict
        );
    }

    #[test]
    fn a_preview_without_a_recorded_clock_reports_unknown_remaining() {
        // #2741: no recorded first-seen clock -> the close is still a
        // preview out of would_do, but its remaining grace is unknown,
        // never invented as elapsed or as a full grace.
        let rows = vec![TabRow {
            workspace_id: "w1".into(),
            tab_id: "w1:t9".into(),
            pane_id: None,
            label: String::new(),
            owner: None,
            foreground: String::new(),
            idle_seconds: Some(600.0),
            verdict: format!("close ({ORPHAN_TAB_WHY})"),
        }];
        let actions = vec![TabAction::CloseTab {
            tab_id: "w1:t9".into(),
            why: ORPHAN_TAB_WHY.into(),
        }];
        let (shaped, would_do, preview) = shape_preview(
            rows,
            actions,
            &[],
            600.0,
            &BTreeMap::new(),
            &BTreeMap::new(),
            10_000.0,
        );
        assert!(would_do.is_empty(), "{would_do:?}");
        assert_eq!(preview.len(), 1);
        assert!(shaped[0].grace_assumed);
        assert_eq!(shaped[0].grace_remaining_seconds, None);
        // The assumed idle time (the full grace) is not a fact either.
        assert_eq!(shaped[0].row.idle_seconds, None);
        assert_eq!(
            shaped[0].row.verdict,
            "preview: would close after grace (orphan tab, no live pane)"
        );
    }

    #[test]
    fn a_viewer_claim_never_verifies_on_a_cwd_match_alone() {
        // #2807: a record naming w2:t3 as its viewer, whose pane
        // there merely sits in a related directory, verifies nothing.
        let foreign = pane("w2:p3", "w2:t3", "w2", "coord", true, false);
        let mut headless = agent("coord", None);
        headless.headless = true;
        headless.viewer_tab_id = Some("w2:t3".into());
        assert!(!viewer_claim_verified(&foreign, &headless));
        headless.workspace_id = Some("w2".into());
        assert!(viewer_claim_verified(&foreign, &headless));
    }

    #[test]
    fn a_bare_shell_in_a_viewer_tab_is_not_renamed() {
        // #2807 S8: an idle shell in a recorded viewer tab (a recycled id)
        // is no proof of this agent's view; renaming it would make the
        // viewer replacement take it for ours.
        let viewer = pane("w1:p9", "w1:t9", "w1", "drifted", true, false);
        let mut headless = agent("coord", None);
        headless.headless = true;
        headless.viewer_tab_id = Some("w1:t9".into());
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            viewer,
        ];
        let order: Vec<(String, String)> = panes
            .iter()
            .map(|p| (p.workspace_id.clone(), p.tab_id.clone()))
            .collect();
        let (_, actions) = plan(
            &panes,
            &order,
            &[agent("agent-a", Some("w1:p1")), headless],
            &BTreeMap::new(),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &Evidence::complete("w1"),
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, TabAction::RenameTab { tab_id, .. } if tab_id == "w1:t9")),
            "{actions:?}"
        );
    }

    #[test]
    fn nothing_closes_while_the_census_is_incomplete_or_without_an_own_workspace() {
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            pane("w1:p4", "w1:t4", "w1", "scratch", true, false),
        ];
        let agents = vec![agent("agent-a", Some("w1:p1"))];
        let mut order: Vec<(String, String)> = panes
            .iter()
            .map(|p| (p.workspace_id.clone(), p.tab_id.clone()))
            .collect();
        order.push(("w1".into(), "w1:t9".into()));
        let tab_since = BTreeMap::from([("w1:t9".to_owned(), 0.0)]);
        let mut incomplete = orphan_evidence("w1:t9");
        incomplete
            .incomplete
            .push("pane census budget reached".into());
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &since("w1:p4", 0.0),
            &tab_since,
            10_000.0,
            600.0,
            &incomplete,
        );
        assert!(actions.is_empty(), "{actions:?}");
        assert!(rows
            .iter()
            .any(|r| r.tab_id == "w1:t4" && r.verdict == "keep (census incomplete)"));
        assert!(rows
            .iter()
            .any(|r| r.tab_id == "w1:t9" && r.verdict == "keep (census incomplete)"));
        let mut listing_only = orphan_evidence("w1:t9");
        listing_only.own_workspace = None;
        listing_only.own_reason = Some("no workspace policy".into());
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &since("w1:p4", 0.0),
            &tab_since,
            10_000.0,
            600.0,
            &listing_only,
        );
        assert!(actions.is_empty(), "{actions:?}");
        assert!(rows
            .iter()
            .all(|r| r.verdict == "keep (no own workspace: listing only)"));
    }

    #[test]
    fn an_orphan_needs_every_positive_proof() {
        // #2807 C.1-C.7: each missing proof keeps the tab, naming why.
        let check = |evidence: &Evidence| orphan_proof("w1:t9", &[], &[], evidence);
        assert_eq!(check(&orphan_evidence("w1:t9")), Ok(()));
        let live = |fate: PaneFate| {
            let mut e = orphan_evidence("w1:t9");
            e.seats[0].fate = Some(fate);
            e
        };
        assert!(check(&live(PaneFate::Live {
            tab_id: Some("w1:t9".into())
        }))
        .is_err());
        assert!(check(&live(PaneFate::Unknown)).is_err());
        assert!(check(&live(PaneFate::Live { tab_id: None })).is_err());
        // A legacy record (no tab field) whose live pane Herdr places in it.
        let mut legacy = orphan_evidence("w1:t9");
        legacy.seats.push(SeatClaim {
            agent: "legacy".into(),
            tab_id: None,
            pane_id: Some("w1:p6".into()),
            fate: Some(PaneFate::Live {
                tab_id: Some("w1:t9".into()),
            }),
        });
        assert!(check(&legacy).is_err());
        let mut unnamed = orphan_evidence("w1:t9");
        unnamed.seats.clear();
        assert_eq!(
            check(&unnamed),
            Err("no record of ours names this tab".to_owned())
        );
        for bad in [
            Ok(report("w1", 1, None)),
            Ok(report("w1", 0, Some("working"))),
            Ok(report("w2", 0, None)),
            Ok(crate::client::TabInfo::default()),
            Err("tab get failed".to_owned()),
        ] {
            let mut e = orphan_evidence("w1:t9");
            e.tab_reports.insert("w1:t9".into(), bad.clone());
            assert!(check(&e).is_err(), "{bad:?}");
        }
        let viewer = {
            let mut headless = agent("coord", None);
            headless.viewer_tab_id = Some("w1:t9".into());
            headless
        };
        assert!(orphan_proof("w1:t9", &[], &[viewer], &orphan_evidence("w1:t9")).is_err());
    }

    #[test]
    fn close_time_rechecks_refuse_any_changed_evidence() {
        // #2807 §5.E: a target whose evidence changed between plan and act
        // is skipped; fresh reads that still hold let it close. #2912:
        // evidence that could not be read at all (a failed reload or
        // listing, an unreadable pane, screen or report, a failed
        // idle-shell proof, a pane with no known fate) is `unverifiable`,
        // never folded into the healthy changed-evidence skip.
        let planned = pane("w1:p4", "w1:t4", "w1", "scratch", true, false);
        let good = FreshPane {
            claimed: Ok(false),
            located: Ok(("w1".into(), Some("w1:t4".into()), None)),
            idle_shell: Ok(true),
            composer_text: Ok(false),
        };
        assert_eq!(recheck_close_pane(&planned, "w1", &good), Ok(()));
        for (bad, unverifiable) in [
            (
                FreshPane {
                    claimed: Ok(true),
                    ..good.clone()
                },
                false,
            ),
            (
                FreshPane {
                    claimed: Err("x".into()),
                    ..good.clone()
                },
                true,
            ),
            (
                FreshPane {
                    located: Ok(("w2".into(), Some("w2:t4".into()), None)),
                    ..good.clone()
                },
                false,
            ),
            (
                FreshPane {
                    located: Ok(("w1".into(), Some("w1:t5".into()), None)),
                    ..good.clone()
                },
                false,
            ),
            (
                FreshPane {
                    located: Ok(("w1".into(), None, None)),
                    ..good.clone()
                },
                true,
            ),
            (
                FreshPane {
                    located: Err("gone".into()),
                    ..good.clone()
                },
                true,
            ),
            (
                FreshPane {
                    idle_shell: Ok(false),
                    ..good.clone()
                },
                false,
            ),
            (
                FreshPane {
                    idle_shell: Err("no kernel proof".into()),
                    ..good.clone()
                },
                true,
            ),
            (
                FreshPane {
                    composer_text: Ok(true),
                    ..good.clone()
                },
                false,
            ),
            (
                FreshPane {
                    composer_text: Err("screen gone".into()),
                    ..good.clone()
                },
                true,
            ),
        ] {
            let refusal = recheck_close_pane(&planned, "w1", &bad).unwrap_err();
            assert_eq!(refusal.unverifiable, unverifiable, "{bad:?}: {refusal:?}");
        }
        let mut with_terminal = planned.clone();
        with_terminal.terminal_id = Some("term-1".into());
        for (terminal, unverifiable) in [(None, true), (Some("term-2".into()), false)] {
            let bad = FreshPane {
                located: Ok(("w1".into(), Some("w1:t4".into()), terminal)),
                ..good.clone()
            };
            assert_eq!(
                recheck_close_pane(&with_terminal, "w1", &bad)
                    .unwrap_err()
                    .unverifiable,
                unverifiable
            );
        }
        let dead = SeatClaim {
            agent: "dead-lane".into(),
            tab_id: Some("w1:t9".into()),
            pane_id: Some("w1:p99".into()),
            fate: Some(PaneFate::Gone),
        };
        let tab_ok = FreshTab {
            seats: Ok((vec![dead.clone()], Vec::new())),
            scoped_panes: Ok(Vec::new()),
            listed: Ok(BTreeSet::from(["w1:t9".to_owned()])),
            report: Ok(report("w1", 0, None)),
        };
        assert_eq!(recheck_close_tab("w1:t9", "w1", &tab_ok), Ok(()));
        let back = SeatClaim {
            fate: Some(PaneFate::Live {
                tab_id: Some("w1:t9".into()),
            }),
            ..dead.clone()
        };
        let unknown = SeatClaim {
            fate: Some(PaneFate::Unknown),
            ..dead
        };
        for (bad, unverifiable) in [
            (
                FreshTab {
                    seats: Ok((vec![back], Vec::new())),
                    ..tab_ok.clone()
                },
                false,
            ),
            (
                FreshTab {
                    seats: Ok((vec![unknown], Vec::new())),
                    ..tab_ok.clone()
                },
                true,
            ),
            (
                FreshTab {
                    seats: Err("reload".into()),
                    ..tab_ok.clone()
                },
                true,
            ),
            (
                FreshTab {
                    scoped_panes: Ok(vec![crate::client::Pane {
                        pane_id: "w1:p7".into(),
                        tab_id: "w1:t9".into(),
                        workspace_id: "w1".into(),
                    }]),
                    ..tab_ok.clone()
                },
                false,
            ),
            (
                FreshTab {
                    scoped_panes: Err("listing".into()),
                    ..tab_ok.clone()
                },
                true,
            ),
            (
                FreshTab {
                    listed: Ok(BTreeSet::new()),
                    ..tab_ok.clone()
                },
                false,
            ),
            (
                FreshTab {
                    listed: Err("listing".into()),
                    ..tab_ok.clone()
                },
                true,
            ),
            (
                FreshTab {
                    report: Ok(report("w1", 1, None)),
                    ..tab_ok.clone()
                },
                false,
            ),
            (
                FreshTab {
                    report: Ok(report("w1", 0, Some("idle"))),
                    ..tab_ok.clone()
                },
                false,
            ),
            (
                FreshTab {
                    report: Ok(crate::client::TabInfo::default()),
                    ..tab_ok.clone()
                },
                true,
            ),
            (
                FreshTab {
                    report: Err("tab get".into()),
                    ..tab_ok
                },
                true,
            ),
        ] {
            let refusal = recheck_close_tab("w1:t9", "w1", &bad).unwrap_err();
            assert_eq!(refusal.unverifiable, unverifiable, "{bad:?}: {refusal:?}");
        }
    }

    #[test]
    fn a_bare_shell_in_a_recorded_tab_is_kept_and_no_viewer_is_created_while_incomplete() {
        // #2807 S1: an idle shell in a tab a record names as its viewer or
        // seat tab is never closed by the bare-shell path. S3: while the
        // census is incomplete, no viewer is created either.
        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "agent-a", false, false),
            pane("w1:p5", "w1:t5", "w1", "drifted", true, false),
            pane("w1:p6", "w1:t6", "w1", "scratch", true, false),
        ];
        let mut headless = agent("coord", None);
        headless.headless = true;
        headless.workspace_id = None;
        headless.viewer_tab_id = Some("w1:t5".into());
        let agents = vec![agent("agent-a", Some("w1:p1")), headless];
        let order: Vec<(String, String)> = panes
            .iter()
            .map(|p| (p.workspace_id.clone(), p.tab_id.clone()))
            .collect();
        let mut bare = since("w1:p5", 0.0);
        bare.insert("w1:p6".into(), 0.0);
        let mut evidence = Evidence::complete("w1");
        evidence.seats.push(SeatClaim {
            agent: "lane".into(),
            tab_id: Some("w1:t6".into()),
            pane_id: Some("w1:p60".into()),
            fate: Some(PaneFate::Gone),
        });
        let (rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &bare,
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &evidence,
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, TabAction::ClosePane { .. })),
            "{actions:?}"
        );
        assert!(rows
            .iter()
            .filter(|r| r.tab_id == "w1:t5" || r.tab_id == "w1:t6")
            .all(|r| r.verdict == "keep (a record names this tab)"));
        // With the viewer gone and the census incomplete, no viewer is
        // created either.
        let mut incomplete = Evidence::complete("w1");
        incomplete
            .incomplete
            .push("pane census budget reached".into());
        let (_, actions) = plan(
            &panes[..1],
            &order,
            &agents,
            &BTreeMap::new(),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &incomplete,
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, TabAction::CreateViewer { .. })),
            "{actions:?}"
        );
    }

    #[test]
    fn pane_missing_rows_name_the_record_and_the_retire_shape_without_a_token() {
        // #2733: the retire shape fits the record kind (#2716/#2662), a
        // kind no form fits names none, and shapes carry placeholders.
        // A live pane, no pane, and another backend are not rows; both
        // coordinator candidates are marked and name no command.
        let panes = vec![pane("w1:p1", "w1:t1", "w1", "live", false, false)];
        let mut adopted = agent("adopted", Some("w1:p7"));
        adopted.adapter = "herdr-foreign".into();
        adopted.harness_anchor = true;
        let mut identityless = agent("identityless", Some("w1:p4"));
        identityless.adapter = "herdr-foreign".into();
        let mut headless = agent("headless", Some("w1:p3"));
        headless.headless = true;
        let mut stopped = agent("stopped", Some("w1:p6"));
        stopped.lifecycle = "stopped".into();
        let mut beta = agent("beta", Some("w1:p2"));
        beta.lifecycle = "launch_failed".into();
        let mut half_stopped = agent("half-stopped", Some("w1:p10"));
        half_stopped.lifecycle = "stopping".into();
        let mut tmux_lane = agent("tmux-lane", Some("w1:p5"));
        tmux_lane.adapter = "tmux".into();
        tmux_lane.backend = "tmux".into();
        let agents = vec![
            agent("zeta", Some("w1:p9")),
            agent("alpha", Some("w1:p8")),
            beta,
            half_stopped,
            adopted,
            identityless,
            headless,
            stopped,
            tmux_lane,
            agent("live", Some("w1:p1")),
            agent("paneless", None),
        ];
        let rows = pane_missing_rows(
            &agents,
            &panes,
            &BTreeSet::from(["alpha".to_owned(), "zeta".to_owned()]),
        );
        let shape = |name: &str| {
            rows.iter()
                .find(|row| row.name == name)
                .unwrap()
                .retire_command
                .clone()
        };
        assert_eq!(
            rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            [
                "adopted",
                "alpha",
                "beta",
                "half-stopped",
                "headless",
                "identityless",
                "stopped",
                "zeta"
            ]
        );
        assert_eq!(
            shape("adopted").as_deref(),
            Some(
                "agentctl stop adopted --retire-dead-adoption --expected-token <token> \
                 --expected-record-sha256 <sha256-of-agent.json>"
            )
        );
        assert!(shape("beta").unwrap().contains("--retire-dead-native"));
        // #3050: as the stop code accepts it, on the same proof.
        assert!(shape("half-stopped")
            .unwrap()
            .contains("--retire-dead-native"));
        for name in ["alpha", "headless", "identityless", "stopped", "zeta"] {
            assert_eq!(shape(name), None, "{name}");
        }
        assert!(rows
            .iter()
            .filter(|row| row.designated_coordinator)
            .map(|row| row.name.as_str())
            .eq(["alpha", "zeta"]));
    }

    #[test]
    fn composer_detection_fails_closed() {
        assert!(!composer_holds_text("work $ \n"));
        assert!(!composer_holds_text("❯ \n"));
        assert!(composer_holds_text("❯ half-typed message\n"));
        assert!(composer_holds_text("some unrecognised screen\n"));
        assert!(!composer_holds_text(""));
        // A styled two-line bash prompt whose last row ends in an SGR reset.
        assert!(!composer_holds_text(
            "\u{1b}[0m\u{1b}[38;5;4m[user@host /work (main)] \u{1b}[0m\r\n\u{1b}[0m\u{1b}[1m\u{1b}[38;5;6m$ \u{1b}[0m\n"
        ));
        assert!(composer_holds_text(
            "\u{1b}[1m\u{1b}[38;5;6m$ \u{1b}[0mhalf-typed\u{1b}[0m\n"
        ));
    }

    fn dead_named_pane(id: &str) -> DeadNamedPaneFacts {
        DeadNamedPaneFacts {
            pane_id: id.into(),
            terminal_id: Some(format!("term-{id}")),
            cwd: "/work".into(),
            agent_reported: false,
            idle_shell: Ok(true),
            process_missing: false,
            composer_text: false,
            composer_readable: true,
        }
    }

    fn dead_named_tab(tab: &str, panes: Vec<DeadNamedPaneFacts>) -> DeadNamedTabFacts {
        DeadNamedTabFacts {
            tab_id: tab.into(),
            panes,
            is_recorded_tab: false,
            is_viewer_tab: false,
            listed: true,
            tab_report: None,
            seats: vec![SeatClaim {
                agent: "lane".into(),
                tab_id: Some("w1:t1".into()),
                pane_id: Some("w1:p1".into()),
                fate: Some(PaneFate::Gone),
            }],
            viewer_tabs: Vec::new(),
            restoring: "lane".into(),
            record_cwd: "/work".into(),
        }
    }

    #[test]
    fn dead_named_classification_covers_every_class() {
        // #2882: live, composer, reusable, dead pane, dead tab and
        // unproven each classify from their proofs alone.
        let mut live = dead_named_pane("w1:p2");
        live.agent_reported = true;
        assert_eq!(
            classify_dead_named_tab(&dead_named_tab("w1:t2", vec![live]), "w1").name(),
            "live"
        );
        let mut composer = dead_named_pane("w1:p2");
        composer.composer_text = true;
        assert_eq!(
            classify_dead_named_tab(&dead_named_tab("w1:t2", vec![composer]), "w1"),
            DeadNamedClass::ComposerText
        );
        assert_eq!(
            classify_dead_named_tab(
                &dead_named_tab("w1:t2", vec![dead_named_pane("w1:p2")]),
                "w1"
            ),
            DeadNamedClass::Reusable
        );
        let mut dead = dead_named_pane("w1:p2");
        dead.process_missing = true;
        dead.idle_shell = Err("no process".into());
        dead.composer_readable = false;
        assert_eq!(
            classify_dead_named_tab(&dead_named_tab("w1:t2", vec![dead]), "w1"),
            DeadNamedClass::DeadPane
        );
        let mut empty = dead_named_tab("w1:t9", Vec::new());
        empty.tab_report = Some(Ok(report("w1", 0, None)));
        assert_eq!(
            classify_dead_named_tab(&empty, "w1"),
            DeadNamedClass::DeadTab
        );
        // Unreadable screen, no process proof: unproven, never closed.
        let mut unreadable = dead_named_pane("w1:p2");
        unreadable.composer_readable = false;
        assert_eq!(
            classify_dead_named_tab(&dead_named_tab("w1:t2", vec![unreadable]), "w1").name(),
            "unproven"
        );
        // Multi-pane and viewer tabs stay whole.
        let multi = dead_named_tab(
            "w1:t2",
            vec![dead_named_pane("w1:p2"), dead_named_pane("w1:p3")],
        );
        assert_eq!(classify_dead_named_tab(&multi, "w1").name(), "unproven");
        let mut viewer = dead_named_tab("w1:t2", vec![dead_named_pane("w1:p2")]);
        viewer.is_viewer_tab = true;
        assert_eq!(classify_dead_named_tab(&viewer, "w1").name(), "unproven");
        // A related directory reuses; an unrelated one outside the
        // recorded tab does not.
        let mut nested = dead_named_pane("w1:p2");
        nested.cwd = "/work/sub".into();
        assert_eq!(
            classify_dead_named_tab(&dead_named_tab("w1:t2", vec![nested]), "w1"),
            DeadNamedClass::Reusable
        );
        let mut elsewhere = dead_named_pane("w1:p2");
        elsewhere.cwd = "/elsewhere".into();
        assert_eq!(
            classify_dead_named_tab(&dead_named_tab("w1:t2", vec![elsewhere]), "w1").name(),
            "unproven"
        );
        // A parent of the record's directory never reuses (#2882):
        // the harness would relaunch above its recorded directory.
        // The sweep keeps an unproven tab.
        let mut parent_tab = dead_named_tab("w1:t2", vec![dead_named_pane("w1:p2")]);
        parent_tab.record_cwd = "/work/sub".into();
        let parent = classify_dead_named_tab(&parent_tab, "w1");
        assert_eq!(parent.name(), "unproven");
        assert!(
            parent.reason().contains("directory unrelated"),
            "{parent:?}"
        );
        // A dead pane in an unrelated directory outside the recorded
        // tab is likewise unproven; the process-missing proof alone
        // does not tie it to the record.
        let mut dead_elsewhere = dead_named_pane("w1:p2");
        dead_elsewhere.cwd = "/elsewhere".into();
        dead_elsewhere.process_missing = true;
        dead_elsewhere.idle_shell = Err("no process".into());
        dead_elsewhere.composer_readable = false;
        let dead_elsewhere =
            classify_dead_named_tab(&dead_named_tab("w1:t2", vec![dead_elsewhere]), "w1");
        assert_eq!(dead_elsewhere.name(), "unproven");
        assert!(
            dead_elsewhere.reason().contains("directory unrelated"),
            "{dead_elsewhere:?}"
        );
    }

    #[test]
    fn a_live_seat_fate_keeps_a_tab_whose_listing_missed_it() {
        // #2733: the coordinator's seat tab is stale, the listing
        // missed its live pane, and `pane get` places that pane in a
        // tab carrying the restoring lane's label beside a sole
        // listed idle or dead sibling. Neither sibling is reusable
        // or proven dead; in the restoring record's own recorded
        // tab the dead sibling does not pass the proven-dead
        // carve-out either.
        for dead in [false, true] {
            let mut sibling = dead_named_pane("w1:p2");
            if dead {
                sibling.process_missing = true;
                sibling.idle_shell = Err("no process".into());
                sibling.composer_readable = false;
            }
            let mut tab = dead_named_tab("w1:t2", vec![sibling]);
            tab.seats.push(SeatClaim {
                agent: "coord".into(),
                tab_id: Some("w1:t0".into()),
                pane_id: Some("w1:p9".into()),
                fate: Some(PaneFate::Live {
                    tab_id: Some("w1:t2".into()),
                }),
            });
            let class = classify_dead_named_tab(&tab, "w1");
            assert_eq!(class.name(), "live", "dead={dead}: {class:?}");
            assert!(class.reason().contains("listing missed"), "{class:?}");
            assert_eq!(choose_reusable(&[(&tab, &class)]), None);
        }
        let mut sibling = dead_named_pane("w1:p2");
        sibling.process_missing = true;
        sibling.idle_shell = Err("no process".into());
        sibling.composer_readable = false;
        let mut recorded = dead_named_tab("w1:t1", vec![sibling]);
        recorded.is_recorded_tab = true;
        recorded.seats[0].fate = Some(PaneFate::Live {
            tab_id: Some("w1:t1".into()),
        });
        let class = classify_dead_named_tab(&recorded, "w1");
        assert_eq!(class.name(), "live", "{class:?}");
        assert!(protected_restore_close_refusal(true, &class).is_some());
    }

    #[test]
    fn reusable_choice_prefers_the_recorded_tab() {
        // #2882: among two reusable tabs the recorded one is chosen,
        // whatever the shown order.
        let first = dead_named_tab("w1:t2", vec![dead_named_pane("w1:p2")]);
        let mut recorded = dead_named_tab("w1:t1", vec![dead_named_pane("w1:p9")]);
        recorded.is_recorded_tab = true;
        let reusable = DeadNamedClass::Reusable;
        let classified = vec![(&first, &reusable), (&recorded, &reusable)];
        assert_eq!(choose_reusable(&classified), Some("w1:t1"));
        let classified = vec![(&first, &reusable)];
        assert_eq!(choose_reusable(&classified), Some("w1:t2"));
    }

    #[test]
    fn dead_named_rechecks_refuse_changed_evidence() {
        // #2882: a dead pane whose process is present again, and a
        // dead tab whose report gains a pane, are both kept.
        let planned = pane("w1:p2", "w1:t2", "w1", "lane", false, false);
        let fresh = FreshDeadPane {
            claimed: Ok(false),
            scoped_sole_pane: Ok(true),
            located: Err("pane_not_found".into()),
            process_missing: Ok(true),
            composer_text: false,
            composer_readable: false,
        };
        assert!(recheck_close_dead_pane(&planned, "w1", &fresh).is_ok());
        let mut changed = fresh.clone();
        changed.process_missing = Ok(false);
        assert!(recheck_close_dead_pane(&planned, "w1", &changed).is_err());
        // A `pane get` failure that is not a missing target refuses,
        // process-missing proof notwithstanding (#2882).
        let mut unreadable = fresh.clone();
        unreadable.located = Err("connection reset".into());
        assert!(recheck_close_dead_pane(&planned, "w1", &unreadable).is_err());
        // An idle-duplicate close refuses when a sibling pane has
        // appeared in the tab since classification (#2882).
        let idle = FreshPane {
            claimed: Ok(false),
            located: Ok(("w1".into(), Some("w1:t2".into()), None)),
            idle_shell: Ok(true),
            composer_text: Ok(false),
        };
        assert!(recheck_close_idle_duplicate_pane(&planned, "w1", &idle, &Ok(true)).is_ok());
        assert!(recheck_close_idle_duplicate_pane(&planned, "w1", &idle, &Ok(false)).is_err());
        assert!(recheck_close_idle_duplicate_pane(
            &planned,
            "w1",
            &idle,
            &Err("listing failed".into())
        )
        .is_err());
        let tab = FreshTab {
            seats: Ok((
                vec![SeatClaim {
                    agent: "lane".into(),
                    tab_id: Some("w1:t1".into()),
                    pane_id: Some("w1:p1".into()),
                    fate: Some(PaneFate::Gone),
                }],
                Vec::new(),
            )),
            scoped_panes: Ok(Vec::new()),
            listed: Ok(["w1:t9".to_owned()].into_iter().collect()),
            report: Ok(report("w1", 0, None)),
        };
        assert!(recheck_close_dead_named_tab("w1:t9", "w1", "lane", &tab).is_ok());
        let mut changed = tab;
        changed.report = Ok(report("w1", 1, None));
        assert!(recheck_close_dead_named_tab("w1:t9", "w1", "lane", &changed).is_err());
    }

    #[test]
    fn only_a_verified_single_row_owner_inherits_the_agent_clock() {
        // #2990: seat and proven viewer inherit; a split, a duplicate
        // pane claim, an unclaimed duplicate label and an orphan do
        // not, and legacy clocks keep their own sources.
        let row =
            |tab: &str, pane: Option<&str>, owner: Option<&str>, fg: &str, idle: Option<f64>| {
                json!({"workspace_id": "w1", "tab_id": tab, "pane_id": pane,
                   "label": owner.unwrap_or("worker"), "owner": owner,
                   "foreground": fg, "idle_seconds": idle, "verdict": "keep"})
            };
        let mut rows = vec![
            row("w1:t1", Some("w1:p1"), Some("worker"), "muse", Some(9.0)),
            row(
                "w1:t2",
                Some("w1:p2"),
                Some("headless"),
                "agentctl console headless",
                None,
            ),
            row("w1:t3", Some("w1:p3"), Some("split"), "muse", None),
            row("w1:t3", Some("w1:p4"), None, "bash", Some(30.0)),
            row("w1:t4", Some("w1:p5"), Some("dup"), "muse", None),
            row("w1:t5", Some("w1:p6"), None, "bash", Some(40.0)),
            row("w1:t6", None, Some("headless"), "", Some(50.0)),
        ];
        let claim = |name: &str, pane: Option<&str>, viewer: Option<&str>| IdleClaim {
            name: name.into(),
            pane_id: pane.map(str::to_owned),
            viewer_tab_id: viewer.map(str::to_owned),
        };
        let claims = vec![
            claim("worker", Some("w1:p1"), None),
            claim("headless", None, Some("w1:t2")),
            claim("split", Some("w1:p3"), None),
            claim("dup", Some("w1:p5"), None),
            claim("other", Some("w1:p5"), None),
        ];
        // The orphan names headless too, so its owner owns two rows:
        // neither inherits. Drop it to prove the viewer, then check it.
        let owners = tab_idle_owners(&rows[..6], &claims);
        assert_eq!(
            owners,
            vec![
                Some("worker".to_owned()),
                Some("headless".to_owned()),
                None,
                None,
                None,
                None
            ]
        );
        let measured = |source: &str| Measurement {
            last_turn_end_at: Some(400.0),
            last_turn_end_outcome: Some("completed".into()),
            idle_seconds: Some(600.0),
            idle_source: Some(source.into()),
            ends: Vec::new(),
        };
        let measurements = BTreeMap::from([
            ("worker".to_owned(), measured("transcript")),
            ("headless".to_owned(), measured("headless-events")),
            ("split".to_owned(), measured("transcript")),
        ]);
        let mut owners = owners;
        owners.push(None);
        apply_tab_idle(&mut rows, &owners, &measurements);
        assert_eq!(rows[0]["idle_seconds"], 600.0);
        assert_eq!(rows[0]["idle_source"], "transcript");
        assert_eq!(rows[1]["idle_source"], "headless-events");
        for row in &rows[2..7] {
            assert!(row["last_turn_end_at"].is_null(), "{row}");
            assert!(row["last_turn_end_outcome"].is_null());
        }
        assert!(rows[2]["idle_seconds"].is_null() && rows[2]["idle_source"] == "unknown");
        assert_eq!(rows[3]["idle_source"], "bare-shell");
        assert_eq!(rows[5]["idle_seconds"], 40.0);
        assert_eq!(rows[5]["idle_source"], "bare-shell");
        assert_eq!(rows[6]["idle_seconds"], 50.0);
        assert_eq!(rows[6]["idle_source"], "orphan");
        // Whole-listing join: the orphan's owner claim blocks the viewer.
        assert_eq!(tab_idle_owners(&rows, &claims)[1], None);
        assert_eq!(tab_idle_owners(&rows, &claims)[6], None);
    }

    #[test]
    fn protected_coordinator_tabs_never_close_and_its_stale_tail_never_heals() {
        // #2733: seat orphan, a bare shell sharing the coordinator's
        // tab, and a live stale tail are all kept; the same shapes
        // unprotected close or heal, and a proven-dead protected
        // viewer still creates.
        let mut evidence = orphan_evidence("w1:t9");
        evidence.seats[0].agent = "coord".into();
        evidence.protected_coordinators.insert("coord".into());
        let agents = vec![agent("coord", Some("w1:p99"))];
        assert_eq!(
            orphan_proof("w1:t9", &[], &agents, &evidence),
            Err("coordinator tab".to_owned())
        );
        let order = vec![("w1".to_owned(), "w1:t9".to_owned())];
        let (rows, actions) = plan(
            &[],
            &order,
            &agents,
            &BTreeMap::new(),
            &since("w1:t9", 0.0),
            10_000.0,
            600.0,
            &evidence,
        );
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(rows[0].verdict, "keep (coordinator tab)");
        evidence.protected_coordinators.clear();
        let (_, actions) = plan(
            &[],
            &order,
            &agents,
            &BTreeMap::new(),
            &since("w1:t9", 0.0),
            10_000.0,
            600.0,
            &evidence,
        );
        assert!(matches!(actions[..], [TabAction::CloseTab { .. }]));

        let panes = vec![
            pane("w1:p1", "w1:t1", "w1", "coord", false, false),
            pane("w1:p2", "w1:t1", "w1", "coord", true, false),
            pane("w1:p3", "w1:t3", "w1", "scratch", true, false),
        ];
        let mut evidence = Evidence::complete("w1");
        evidence.protected_coordinators.insert("coord".into());
        let bare = BTreeMap::from([("w1:p2".to_owned(), 0.0), ("w1:p3".to_owned(), 0.0)]);
        let (_, actions) = plan(
            &panes,
            &[],
            &[agent("coord", Some("w1:p1"))],
            &bare,
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &evidence,
        );
        assert!(
            matches!(
                actions[..],
                [TabAction::ClosePane { ref pane_id, .. }] if pane_id == "w1:p3"
            ),
            "{actions:?}"
        );

        let headless = |name: &str, tab: &str| {
            let mut facts = agent(name, None);
            facts.headless = true;
            facts.viewer_tab_id = Some(tab.into());
            facts.viewer_is_tail = true;
            facts
        };
        let agents = vec![headless("coord", "w1:t5"), headless("lane", "w1:t6")];
        let panes = vec![
            pane("w1:p5", "w1:t5", "w1", "coord", false, false),
            pane("w1:p6", "w1:t6", "w1", "lane", false, false),
        ];
        let (_, actions) = plan(
            &panes,
            &[],
            &agents,
            &BTreeMap::new(),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &evidence,
        );
        assert!(
            matches!(
                actions[..],
                [TabAction::CreateViewer { ref agent, .. }] if agent == "lane"
            ),
            "{actions:?}"
        );
        // Proven dead (only an idle shell): creation closes nothing.
        let dead = vec![pane("w1:p5", "w1:t5", "w1", "coord", true, false)];
        let (_, actions) = plan(
            &dead,
            &[],
            &agents[..1],
            &BTreeMap::new(),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            &evidence,
        );
        assert!(
            matches!(
                actions[..],
                [TabAction::CreateViewer { ref agent, .. }] if agent == "coord"
            ),
            "{actions:?}"
        );
    }

    #[test]
    fn a_live_pane_both_listings_missed_still_protects_its_tab() {
        // #2733 review: the coordinator's seat tab is stale and its
        // live pane is in no listing, but the census fate (`pane get`)
        // places it in a tab holding a graced idle sibling. That
        // sibling is kept, protected or not: a live fate names its
        // tab for every seat. A `Gone` or absent fate, which
        // names no live tab, lets the same shape close it.
        let panes = vec![
            pane("w1:p2", "w1:t1", "w1", "scratch", true, false),
            pane("w1:p3", "w1:t3", "w1", "scratch", true, false),
        ];
        let mut evidence = Evidence::complete("w1");
        evidence.protected_coordinators.insert("coord".into());
        evidence.seats.push(SeatClaim {
            agent: "coord".into(),
            tab_id: Some("w1:t-stale".into()),
            pane_id: Some("w1:p1".into()),
            fate: Some(PaneFate::Live {
                tab_id: Some("w1:t1".into()),
            }),
        });
        let bare = BTreeMap::from([("w1:p2".to_owned(), 0.0), ("w1:p3".to_owned(), 0.0)]);
        let plan_it = |evidence: &Evidence| {
            plan(
                &panes,
                &[],
                &[agent("coord", Some("w1:p1"))],
                &bare,
                &BTreeMap::new(),
                10_000.0,
                600.0,
                evidence,
            )
        };
        let (rows, actions) = plan_it(&evidence);
        assert_eq!(rows[0].verdict, "keep (coordinator tab)");
        assert!(
            matches!(
                actions[..],
                [TabAction::ClosePane { ref pane_id, .. }] if pane_id == "w1:p3"
            ),
            "{actions:?}"
        );
        // Unprotected, the live fate alone still keeps the sibling;
        // only the verdict differs.
        evidence.protected_coordinators.clear();
        let (rows, actions) = plan_it(&evidence);
        assert_eq!(rows[0].verdict, "keep (a record names this tab)");
        assert!(
            matches!(
                actions[..],
                [TabAction::ClosePane { ref pane_id, .. }] if pane_id == "w1:p3"
            ),
            "{actions:?}"
        );
        // The contrast: with no live tab in the fate, nothing else
        // in the same shape keeps it, so both idle panes close.
        for fate in [Some(PaneFate::Gone), None] {
            evidence.seats[0].fate = fate;
            let (_, actions) = plan_it(&evidence);
            assert_eq!(actions.len(), 2, "{actions:?}");
        }
    }

    #[test]
    fn the_restore_carve_out_is_exactly_the_proven_dead_classes() {
        // #2733/#2882: protected live, composer, idle and unproven
        // recorded tabs never close; dead pane and dead tab may, and
        // an unprotected tab is this guard's business not at all.
        for class in [
            DeadNamedClass::Live("live".into()),
            DeadNamedClass::ComposerText,
            DeadNamedClass::Reusable,
            DeadNamedClass::Unproven("unknown".into()),
        ] {
            assert!(
                protected_restore_close_refusal(true, &class).is_some(),
                "{class:?}"
            );
            assert_eq!(protected_restore_close_refusal(false, &class), None);
        }
        for class in [DeadNamedClass::DeadPane, DeadNamedClass::DeadTab] {
            assert_eq!(protected_restore_close_refusal(true, &class), None);
        }
    }
}
