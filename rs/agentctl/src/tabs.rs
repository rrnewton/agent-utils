//! Planning for fully cultivated workspaces (#1793 agentctl-workspace-cultivation).
//!
//! Pure decisions over observed facts: which workspaces this registry manages,
//! which tabs a hygiene pass would close, rename, create, or promote. Execution
//! (Herdr calls, record writes) lives in `restore::hygiene_pass` and the
//! `agentctl tabs` command; everything here is decided from values, so fakes
//! prove the safety cases without a terminal: a pass never closes a pane with
//! a foreground process other than its shell (`idle_shell` false), never closes
//! a pane whose composer holds unsent text (an unreadable screen counts as
//! holding text), and never closes a pane a registry record points to.

use std::collections::{BTreeMap, BTreeSet};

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
    /// Kernel proof the pane's only foreground process is its shell.
    pub idle_shell: bool,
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
/// re-review): the record names this tab as its viewer, and its recorded
/// workspace is the pane's workspace, its recorded terminal is the
/// pane's terminal, or the pane's cwd is the record's cwd or inside it
/// (where a viewer is created). Anything else may be a reused tab id
/// and manages nothing.
#[must_use]
pub fn viewer_claim_verified(pane: &PaneFacts, agent: &AgentFacts) -> bool {
    agent.viewer_tab_id.as_deref() == Some(pane.tab_id.as_str())
        && (agent.workspace_id.as_deref() == Some(pane.workspace_id.as_str())
            || (agent.terminal_id.is_some() && agent.terminal_id == pane.terminal_id)
            || cwd_related(&pane.cwd, &agent.cwd))
}

/// The verified viewer claim on `pane`'s tab, when one record holds it.
#[must_use]
pub fn viewer_claim_of<'a>(pane: &PaneFacts, agents: &'a [AgentFacts]) -> Option<&'a AgentFacts> {
    agents
        .iter()
        .find(|agent| viewer_claim_verified(pane, agent))
}

/// Whether a viewer tab's pane plausibly runs `agent`'s view (#1971
/// re-review, rename side of #1973): an idle shell, or a foreground
/// command that is `agentctl` itself (argv0 basename `agentctl`) with
/// a `tail` or `console` subcommand naming this agent. Anything else —
/// a plain `tail -F log`, another agent's console, any program whose
/// name merely contains those letters — is somebody else's process in
/// a possibly reused tab, and label sync must not rename its tab.
#[must_use]
pub fn viewer_pane_is_view(pane: &PaneFacts, agent: &str) -> bool {
    if pane.idle_shell {
        return true;
    }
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

/// Workspaces this registry manages: holding a verified claimed pane
/// ([`claim_of`]), a verified viewer tab ([`viewer_claim_of`]), or a
/// corroborated duplicate pane (name + cwd, never label alone).
#[must_use]
pub fn managed_workspaces(panes: &[PaneFacts], agents: &[AgentFacts]) -> BTreeSet<String> {
    panes
        .iter()
        .filter(|pane| {
            claim_of(pane, agents).is_some()
                || viewer_claim_of(pane, agents).is_some()
                || duplicate_of(pane, agents).is_some()
        })
        .map(|pane| pane.workspace_id.clone())
        .collect()
}

/// Plan one pass. `order_tabs` lists every tab of every workspace (from the
/// workspace tab order, snapshotted before the pane census by the caller);
/// `bare_since`/`now`/`grace_seconds` drive the idle grace with injected
/// time (no wall clock). `tab_since` is the first-seen clock for orphan
/// tabs (#1918): an orphan closes only when first seen strictly before
/// `now` and at least `grace_seconds` ago, so a tab first seen this pass —
/// including one created between the census and the order read on the old
/// code path — is never closed. `viewer_workspace` is where a missing
/// headless viewer is created.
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
    viewer_workspace: Option<&str>,
) -> (Vec<TabRow>, Vec<TabAction>) {
    let managed = managed_workspaces(panes, agents);
    let by_viewer: BTreeMap<&str, &AgentFacts> = agents
        .iter()
        .filter_map(|a| Some((a.viewer_tab_id.as_deref()?, a)))
        .collect();
    let live_tabs: BTreeSet<&str> = panes.iter().map(|p| p.tab_id.as_str()).collect();

    let mut rows = Vec::new();
    let mut actions = Vec::new();
    for pane in panes {
        // Ownership counts only verified claims (#1971 re-review): an
        // unverified pane or viewer claim confers no owner here.
        let owner = claim_of(pane, agents).or_else(|| viewer_claim_of(pane, agents));
        let idle = bare_since.get(&pane.pane_id).map(|since| now - since);
        let mut verdict = "keep".to_owned();
        if !managed.contains(&pane.workspace_id) {
            verdict = "keep (unmanaged workspace)".to_owned();
        } else if owner.is_none() && claimed_by_id(pane, agents) {
            // #1971 re-review (1): an unverified claim blocks every
            // close, even inside a managed workspace.
            verdict = "keep (unverified claim)".to_owned();
        } else if owner.is_none() {
            // Unclaimed: a duplicate only with name+cwd corroboration.
            let duplicate = duplicate_of(pane, agents).is_some();
            if !pane.idle_shell {
                verdict = "keep (foreground process)".to_owned();
            } else if pane.composer_text {
                verdict = "keep (composer text)".to_owned();
            } else if idle.is_some_and(|idle| idle >= grace_seconds) {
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
            } else {
                verdict = "keep (idle grace)".to_owned();
            }
        }
        // Label sync: a claimed or viewer tab carries its agent's name.
        // A viewer tab is renamed only when its pane plausibly runs
        // that agent's view (#1973 rename side, #1971 re-review (3)):
        // an idle shell, or an `agentctl` tail/console foreground. A
        // pane running anything else may be a reused tab id, and
        // renaming it would make it look ours.
        if let Some(agent) = owner {
            let via_viewer = agent.viewer_tab_id.as_deref() == Some(pane.tab_id.as_str())
                && agent.pane_id.as_deref() != Some(pane.pane_id.as_str());
            if pane.label.as_deref() != Some(agent.name.as_str())
                && managed.contains(&pane.workspace_id)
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
    // Orphan tabs: in a managed workspace's order, holding no live pane.
    let managed_tabs: BTreeSet<&str> = order_tabs
        .iter()
        .filter(|(workspace, _)| managed.contains(workspace))
        .map(|(_, tab)| tab.as_str())
        .collect();
    for tab in managed_tabs {
        if !live_tabs.contains(tab) {
            // #1918: only an orphan first seen strictly before this pass
            // and at least `grace_seconds` ago may close. A tab first seen
            // this pass (no entry, or an entry stamped `now`) is kept.
            let aged = tab_since
                .get(tab)
                .is_some_and(|since| *since < now && now - since >= grace_seconds);
            let workspace_id = order_tabs
                .iter()
                .find(|(_, t)| t == tab)
                .map_or_else(String::new, |(w, _)| w.clone());
            if aged {
                rows.push(TabRow {
                    workspace_id,
                    tab_id: tab.to_owned(),
                    pane_id: None,
                    label: String::new(),
                    owner: by_viewer.get(tab).map(|agent| agent.name.clone()),
                    foreground: String::new(),
                    idle_seconds: tab_since.get(tab).map(|since| now - since),
                    verdict: format!("close ({ORPHAN_TAB_WHY})"),
                });
                actions.push(TabAction::CloseTab {
                    tab_id: tab.to_owned(),
                    why: ORPHAN_TAB_WHY.to_owned(),
                });
            } else {
                rows.push(TabRow {
                    workspace_id,
                    tab_id: tab.to_owned(),
                    pane_id: None,
                    label: String::new(),
                    owner: by_viewer.get(tab).map(|agent| agent.name.clone()),
                    foreground: String::new(),
                    idle_seconds: tab_since.get(tab).map(|since| now - since),
                    verdict: "keep (orphan grace)".to_owned(),
                });
            }
        }
    }
    for agent in agents {
        if agent.lifecycle == "launch_failed" && agent.live_proven {
            actions.push(TabAction::Promote {
                agent: agent.name.clone(),
            });
        }
        // One console viewer per live headless agent (#1879): missing,
        // closed, pane-dead, or a stale tail viewer heals as console.
        let viewer_alive = agent
            .viewer_tab_id
            .as_deref()
            .is_some_and(|tab| live_tabs.contains(tab));
        let stale_tail = viewer_alive && agent.viewer_is_tail;
        if agent.headless && (agent.lifecycle == "running" || agent.live_proven) && stale_tail {
            if let Some(tab) = agent.viewer_tab_id.clone() {
                actions.push(TabAction::CloseTab {
                    tab_id: tab,
                    why: "stale tail viewer (console is the paved view)".to_owned(),
                });
            }
            if let Some(workspace) = viewer_workspace {
                actions.push(TabAction::CreateViewer {
                    agent: agent.name.clone(),
                    workspace_id: workspace.to_owned(),
                });
            }
        } else if agent.headless
            && (agent.lifecycle == "running" || agent.live_proven)
            && !viewer_alive
        {
            if let Some(workspace) = viewer_workspace {
                actions.push(TabAction::CreateViewer {
                    agent: agent.name.clone(),
                    workspace_id: workspace.to_owned(),
                });
            }
        }
    }
    (rows, actions)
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
            idle_shell: idle,
            composer_text: composer,
            foreground: if idle { "bash".into() } else { "muse".into() },
            cwd: "/work/slot".into(),
            terminal_id: None,
        }
    }
    fn agent(name: &str, pane: Option<&str>) -> AgentFacts {
        AgentFacts {
            name: name.into(),
            pane_id: pane.map(str::to_owned),
            viewer_tab_id: None,
            lifecycle: "running".into(),
            headless: false,
            viewer_is_tail: false,
            cwd: "/work/slot".into(),
            live_proven: pane.is_some(),
            workspace_id: Some("w1".into()),
            terminal_id: None,
        }
    }
    fn since(pane: &str, at: f64) -> BTreeMap<String, f64> {
        BTreeMap::from([(pane.to_owned(), at)])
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
            None,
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
    fn a_duplicate_idle_shell_in_an_unclaimed_workspace_is_managed_and_closed() {
        // Live-proof shape: the real pane lives in w1; w2 holds only a
        // duplicate-labelled bare shell. w2 joins the managed set by that
        // label alone, and the duplicate closes past grace — within grace it keeps.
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
            None,
        );
        assert_eq!(actions.len(), 1);
        let (_, actions) = plan(
            &panes,
            &order,
            &agents,
            &since("w2:p9", 9_900.0),
            &BTreeMap::new(),
            10_000.0,
            600.0,
            None,
        );
        assert!(actions.is_empty(), "within grace: {actions:?}");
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
            None,
        );
        assert!(actions.is_empty(), "{actions:?}");
        assert!(rows
            .iter()
            .find(|r| r.tab_id == "w9:t1")
            .is_some_and(|r| r.verdict.contains("unmanaged")));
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
            None,
        );
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(rows[0].owner, None);
        assert!(rows[0].verdict.contains("unmanaged"), "{}", rows[0].verdict);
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
            None,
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
            None,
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
                None,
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
            None,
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
            Some("w1"),
        );
        assert!(actions.contains(&TabAction::CloseTab {
            tab_id: "w1:t9".into(),
            why: "orphan tab, no live pane".into()
        }));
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
                None,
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
                None,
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
            None,
        );
        assert!(actions.contains(&TabAction::CloseTab {
            tab_id: "w1:t9".into(),
            why: "orphan tab, no live pane".into()
        }));
    }

    #[test]
    fn a_stale_tail_viewer_is_recreated_as_a_console_viewer() {
        // #1879 D: a live headless agent whose viewer runs tail (not
        // console) is stale: close it and create the console viewer. A
        // console viewer is left alone.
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
            Some("w1"),
        );
        assert!(actions.contains(&TabAction::CloseTab {
            tab_id: "w1:t5".into(),
            why: "stale tail viewer (console is the paved view)".into()
        }));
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
            Some("w1"),
        );
        assert!(actions.is_empty(), "{actions:?}");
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
            None,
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
            Some("w1"),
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
        assert!(
            would_do.iter().any(|a| matches!(
                a,
                TabAction::CloseTab { tab_id, why }
                    if tab_id == "w1:t5" && why.starts_with("stale tail viewer")
            )),
            "stale-tail close is not grace-assumed: {would_do:?}"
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
            Some("w1"),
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
            None,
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
}
