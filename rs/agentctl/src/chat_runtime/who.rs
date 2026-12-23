//! Scoped org-chart rendering for `!who` (#2841 chat-who-subteam-chart).
//!
//! Placement, scope, report and collapse counts, and the detail
//! view all read one display-parent map (#3127
//! chat-who-effective-tree): the role-effective tree decides
//! where every lane nests, so an unclassified edge rolls up to
//! the nearest manager who is real, a lane nobody proved hangs
//! under the designated coordinator, and an authorized cycle is
//! cut at its first member before the chart ever sees it. Sibling
//! order reads the same ordering facts. A scoped chart
//! is the current agent's subtree alone (#3197 chat-who-subtree):
//! the thread's bound agent when one is bound, else the bridge's
//! own target, with nothing above or beside that agent. The chart
//! is built and truncated before any live probe runs, so the
//! injected probe is asked only for registered agents whose lines
//! will actually be posted. Record lifecycle is never rendered as
//! live status.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use super::bang::{display_parents, near_matches, BangAgent, BangSnapshot};

/// Whether verified working status may be shown as `running`.
///
/// #2838 is still open: a withdrawn-model lane can verify as working.
/// Until its repair lands, working and turn-error lanes read
/// `unverified`, while idle, staged, stalled, lifecycle-failed, and
/// stopped keep their designed categories.
const VERIFIED_STATUS_TRUSTED: bool = false;
const MAX_BODY_LINES: usize = 50;
/// Under the 30,000-byte outbound cap by the bridge tag and a pair of
/// italic markers a line, which the send adds (#2817).
const MAX_BODY_BYTES: usize = 30_000 - 200;

/// Whose subtree a chart shows, as admission computed it (#3197
/// chat-who-subtree). Admission always names one: the agent an
/// ordinary message in that thread would have gone to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WhoScope {
    /// A bound thread's stored identity. Resolution follows the
    /// token, and a binding nothing answers to never widens to the
    /// whole registry.
    Bound {
        /// Agent name when the thread was bound.
        name: String,
        /// Generation token when the thread was bound.
        token: String,
    },
    /// The bridge's own target, for a channel message or a thread
    /// nobody bound. The bridge records that agent by name alone,
    /// which is also where it would deliver the next message.
    Current {
        /// The bridge's configured agent name.
        name: String,
    },
}

/// One registered agent a live probe may inspect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WhoProbeAgent {
    /// Current registered name.
    pub name: String,
    /// Current generation token; facts for another token are discarded.
    pub token: String,
}

/// Why a live probe could not produce trusted status.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WhoProbeFailure {
    /// The per-agent deadline expired.
    TimedOut,
    /// The pane, wrapper, or cloud session could not be reached.
    Unreachable(String),
    /// The record changed or could not be read again.
    RecordError(String),
    /// A workspace move is incomplete.
    MovePending(String),
}

/// A transcript turn error, capped by the probe for display.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WhoTurnError {
    /// Human-readable error detail.
    pub detail: String,
}

/// Live facts for one shown agent. Absence means unverified.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct WhoProbeFacts {
    /// Verified agent status, when the probe produced one.
    pub verified_status: Option<String>,
    /// Host report before correction, when it disagreed and was kept.
    pub reported_status: Option<String>,
    /// Probe failure, when one occurred.
    pub failure: Option<WhoProbeFailure>,
    /// Latest transcript turn error, when one is open.
    pub turn_error: Option<WhoTurnError>,
    /// Whether a blank-working episode is open.
    pub blank_working: bool,
}

/// Process-local live status probe injected by the chat service.
///
/// Implementations must be read-only, bounded, and infallible at this
/// seam: an agent they cannot judge is absent or carries a failure.
pub(crate) trait WhoStatusProbe: Send + Sync + Debug {
    /// Probe exactly `agents`, keyed by current registered name.
    fn probe(&self, agents: &[WhoProbeAgent]) -> BTreeMap<String, WhoProbeFacts>;
}

#[derive(Clone, Debug)]
enum NodeKind {
    Forest,
    Agent {
        name: String,
        this_thread: bool,
    },
    MissingCoordinator(String),
    CycleHeader,
    CycleLeaf(String),
    Collapsed {
        text: String,
        manager: Option<String>,
        hidden: usize,
    },
}

#[derive(Clone, Debug)]
struct Node {
    kind: NodeKind,
    children: Vec<Node>,
}

impl Node {
    fn agent(name: &str) -> Self {
        Self::new(NodeKind::Agent {
            name: name.to_owned(),
            this_thread: false,
        })
    }

    fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            children: Vec::new(),
        }
    }
}

struct Chart<'a> {
    snapshot: &'a BangSnapshot,
    by_name: BTreeMap<&'a str, &'a BangAgent>,
    /// Display parents (#3127): every placement and count below.
    parents: BTreeMap<String, String>,
    children: BTreeMap<String, Vec<String>>,
    /// Report counts of the display tree, as printed.
    counts: BTreeMap<String, crate::tab_order::ReportCounts>,
    /// Report counts of the ordering facts' role-effective
    /// parents, for sibling order (#2950). They part from the
    /// display counts only where the reader claimed no parents
    /// at all, as malformed departure markers make it do.
    order_counts: BTreeMap<String, crate::tab_order::ReportCounts>,
    cycle_members: BTreeSet<String>,
}

impl<'a> Chart<'a> {
    fn new(snapshot: &'a BangSnapshot) -> Self {
        let names: Vec<String> = snapshot
            .agents
            .iter()
            .map(|agent| agent.name.clone())
            .collect();
        let parents = display_parents(
            snapshot.coordinator.as_deref(),
            &names,
            &snapshot.facts.parents,
        );
        let counts = crate::tab_order::report_counts(&parents);
        let order_counts = snapshot.facts.counts();
        let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for agent in &snapshot.agents {
            if let Some(parent) = parents.get(&agent.name) {
                children
                    .entry(parent.clone())
                    .or_default()
                    .push(agent.name.clone());
            }
        }
        for list in children.values_mut() {
            list.sort_by(|left, right| {
                snapshot
                    .facts
                    .key_for(left, &order_counts)
                    .cmp(&snapshot.facts.key_for(right, &order_counts))
            });
        }
        let mut cycle_members = BTreeSet::new();
        for agent in &snapshot.agents {
            let mut path: Vec<String> = Vec::new();
            let mut current = agent.name.clone();
            loop {
                if let Some(index) = path.iter().position(|name| name == &current) {
                    cycle_members.extend(path[index..].iter().cloned());
                    break;
                }
                path.push(current.clone());
                match parents.get(&current) {
                    Some(parent) => current = parent.clone(),
                    None => break,
                }
            }
        }
        Self {
            snapshot,
            by_name: snapshot
                .agents
                .iter()
                .map(|agent| (agent.name.as_str(), agent))
                .collect(),
            parents,
            children,
            counts,
            order_counts,
            cycle_members,
        }
    }

    fn sort_names(&self, names: &mut [String]) {
        names.sort_by(|left, right| {
            self.snapshot
                .facts
                .key_for(left, &self.order_counts)
                .cmp(&self.snapshot.facts.key_for(right, &self.order_counts))
        });
    }

    fn build_agent(&self, name: &str, path: &mut Vec<String>) -> Node {
        let mut node = Node::agent(name);
        path.push(name.to_owned());
        if let Some(children) = self.children.get(name) {
            for child in children {
                if path.contains(child) {
                    node.children
                        .push(Node::new(NodeKind::CycleLeaf(child.clone())));
                } else {
                    node.children.push(self.build_agent(child, path));
                }
            }
        }
        path.pop();
        node
    }

    fn tree(&self, name: &str) -> Node {
        self.build_agent(name, &mut Vec::new())
    }
}

fn collect_agents(node: &Node, out: &mut Vec<String>) {
    if let NodeKind::Agent { name, .. } = &node.kind {
        if !out.contains(name) {
            out.push(name.clone());
        }
    }
    for child in &node.children {
        collect_agents(child, out);
    }
}

fn agent_names(node: &Node) -> Vec<String> {
    let mut out = Vec::new();
    collect_agents(node, &mut out);
    out
}

fn line_count(node: &Node) -> usize {
    let own = usize::from(!matches!(node.kind, NodeKind::Forest));
    own + node.children.iter().map(line_count).sum::<usize>()
}

fn status_category(
    agent: &BangAgent,
    facts: Option<&WhoProbeFacts>,
    trusted: bool,
) -> &'static str {
    match agent.lifecycle.as_str() {
        "launch_failed" | "adopt_failed" => return "failed",
        "stopping" | "stopped" => return "stopped",
        "running" | "starting" => {}
        _ => return "unverified",
    }
    let Some(facts) = facts else {
        return "unverified";
    };
    match &facts.failure {
        Some(WhoProbeFailure::Unreachable(_)) => return "stalled",
        Some(WhoProbeFailure::MovePending(_)) => return "stalled",
        Some(WhoProbeFailure::TimedOut | WhoProbeFailure::RecordError(_)) => {
            return "unverified";
        }
        None => {}
    }
    let Some(status) = facts.verified_status.as_deref() else {
        return "unverified";
    };
    if status == "blocked" || status == "waiting" || status.starts_with("waiting:") {
        return "stalled";
    }
    if matches!(status, "dead" | "unreachable") {
        return "stalled";
    }
    if facts.turn_error.is_some() && matches!(status, "idle" | "done" | "working") {
        return if trusted { "failed" } else { "unverified" };
    }
    match status {
        "working" if facts.blank_working => "stalled",
        "working" => {
            if trusted {
                "running"
            } else {
                "unverified"
            }
        }
        "idle" | "done" => "idle",
        // A draft in the editor holds input (#2838
        // agentctl-model-failure-idle makes the headerless proof reach
        // here), so it is never presented as an idle lane.
        "staged" => "staged",
        _ => "unverified",
    }
}

impl Chart<'_> {
    fn agent_line(
        &self,
        agent: &BangAgent,
        depth: usize,
        facts: Option<&WhoProbeFacts>,
        this_thread: bool,
    ) -> String {
        let reports = if !self.cycle_members.contains(&agent.name) {
            self.counts
                .get(&agent.name)
                .map_or(0, |count| count.transitive)
        } else {
            0
        };
        let mut line = format!("{}- {}", "  ".repeat(depth), agent.name);
        if reports > 0 {
            line.push_str(&format!(
                " ({reports} report{})",
                if reports == 1 { "" } else { "s" }
            ));
        }
        line.push_str(&format!(" — {}/{}", agent.harness, agent.model));
        if facts.is_some_and(|facts| facts.turn_error.is_some()) {
            line.push_str(" (unavailable)");
        }
        line.push_str(&format!(
            " — {}",
            status_category(agent, facts, VERIFIED_STATUS_TRUSTED)
        ));
        if agent.pinned {
            line.push_str(" · pinned");
        }
        if agent.departing {
            line.push_str(" · departing");
        }
        if let Some(finished) = &agent.finished {
            line.push_str(&format!(" · finished ({})", finished.kind));
        }
        if this_thread {
            line.push_str(" · this thread");
        }
        line
    }

    fn render_node(
        &self,
        node: &Node,
        depth: usize,
        facts: &BTreeMap<String, WhoProbeFacts>,
        lines: &mut Vec<String>,
    ) {
        let child_depth = match &node.kind {
            NodeKind::Forest => depth,
            NodeKind::Agent { name, this_thread } => {
                if let Some(agent) = self.by_name.get(name.as_str()) {
                    lines.push(self.agent_line(agent, depth, facts.get(name), *this_thread));
                }
                depth + 1
            }
            NodeKind::MissingCoordinator(name) => {
                lines.push(format!(
                    "{}- {name} — designated coordinator (not registered)",
                    "  ".repeat(depth)
                ));
                depth + 1
            }
            NodeKind::CycleHeader => {
                lines.push(format!("{}- (managed_by cycle)", "  ".repeat(depth)));
                depth + 1
            }
            NodeKind::CycleLeaf(name) => {
                lines.push(format!(
                    "{}- {name} (cycle: already shown above)",
                    "  ".repeat(depth)
                ));
                depth + 1
            }
            NodeKind::Collapsed { text, .. } => {
                lines.push(format!("{}- {text}", "  ".repeat(depth)));
                depth + 1
            }
        };
        for child in &node.children {
            self.render_node(child, child_depth, facts, lines);
        }
    }

    fn chart_lines(&self, forest: &Node, facts: &BTreeMap<String, WhoProbeFacts>) -> Vec<String> {
        let mut lines = Vec::new();
        self.render_node(forest, 0, facts, &mut lines);
        lines
    }

    fn estimated_bytes(&self, forest: &Node) -> usize {
        // Reserve the turn-error mark and status-word growth on every
        // line, so probing after truncation cannot break the budget.
        self.chart_lines(forest, &BTreeMap::new())
            .iter()
            .map(|line| line.len() + 24)
            .sum()
    }
}

fn collapsed_text(manager: Option<&str>, hidden: usize) -> String {
    match manager {
        Some(manager) => format!("+{hidden} more under {manager}"),
        None => format!("+{hidden} more agents at top level"),
    }
}

fn node_manager(node: &Node) -> (Option<String>, Option<String>) {
    match &node.kind {
        NodeKind::Agent { name, .. } => (Some(name.clone()), Some(name.clone())),
        NodeKind::MissingCoordinator(name) => (Some(name.clone()), None),
        NodeKind::CycleHeader => (Some("managed_by cycle".to_owned()), None),
        _ => (None, None),
    }
}

fn hidden_agents(node: &Node) -> usize {
    let own = match &node.kind {
        NodeKind::Agent { .. } => 1,
        NodeKind::Collapsed { hidden, .. } => *hidden,
        _ => 0,
    };
    own + node.children.iter().map(hidden_agents).sum::<usize>()
}

fn collect_candidates(
    node: &Node,
    depth: usize,
    path: &mut Vec<usize>,
    protected: &BTreeSet<String>,
    out: &mut Vec<(usize, Vec<usize>)>,
) {
    if node.children.iter().any(|child| {
        !matches!(child.kind, NodeKind::Collapsed { .. })
            && agent_names(child)
                .iter()
                .all(|name| !protected.contains(name))
    }) {
        out.push((depth, path.clone()));
    }
    for (index, child) in node.children.iter().enumerate() {
        path.push(index);
        collect_candidates(child, depth + 1, path, protected, out);
        path.pop();
    }
}

fn node_at_mut<'a>(mut node: &'a mut Node, path: &[usize]) -> &'a mut Node {
    for index in path {
        node = &mut node.children[*index];
    }
    node
}

fn hide_one(forest: &mut Node, protected: &BTreeSet<String>) -> bool {
    let mut candidates = Vec::new();
    collect_candidates(forest, 0, &mut Vec::new(), protected, &mut candidates);
    candidates.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    let Some((_, path)) = candidates.into_iter().next() else {
        return false;
    };
    let node = node_at_mut(forest, &path);
    let Some(index) = node.children.iter().rposition(|child| {
        !matches!(child.kind, NodeKind::Collapsed { .. })
            && agent_names(child)
                .iter()
                .all(|name| !protected.contains(name))
    }) else {
        return false;
    };
    let hidden_node = node.children.remove(index);
    let hidden = hidden_agents(&hidden_node);
    if hidden == 0 {
        return true;
    }
    let (label, manager) = node_manager(node);
    if let Some(NodeKind::Collapsed {
        text,
        hidden: total,
        ..
    }) = node
        .children
        .iter_mut()
        .find_map(|child| match &mut child.kind {
            kind @ NodeKind::Collapsed { .. } => Some(kind),
            _ => None,
        })
    {
        *total += hidden;
        *text = collapsed_text(label.as_deref(), *total);
    } else {
        node.children.push(Node::new(NodeKind::Collapsed {
            text: collapsed_text(label.as_deref(), hidden),
            manager,
            hidden,
        }));
    }
    true
}

fn truncate(
    chart: &Chart<'_>,
    forest: &mut Node,
    max_lines: usize,
    max_bytes: usize,
    protected: &BTreeSet<String>,
) {
    while line_count(forest) > max_lines || chart.estimated_bytes(forest) > max_bytes {
        if !hide_one(forest, protected) {
            break;
        }
    }
}

fn collapsed_managers(node: &Node, out: &mut Vec<String>) {
    if let NodeKind::Collapsed {
        manager: Some(manager),
        ..
    } = &node.kind
    {
        if manager != "managed_by cycle" && !out.contains(manager) {
            out.push(manager.clone());
        }
    }
    for child in &node.children {
        collapsed_managers(child, out);
    }
}

impl Chart<'_> {
    fn unscoped(&self) -> Node {
        let mut forest = Node::new(NodeKind::Forest);
        let mut reached: BTreeSet<String> = BTreeSet::new();
        let push = |forest: &mut Node, reached: &mut BTreeSet<String>, node: Node| {
            reached.extend(agent_names(&node));
            forest.children.push(node);
        };
        if let Some(coordinator) = &self.snapshot.coordinator {
            if self.by_name.contains_key(coordinator.as_str()) {
                let node = self.tree(coordinator);
                push(&mut forest, &mut reached, node);
            }
        } else if let Some((name, token)) = &self.snapshot.designation {
            let mut direct: Vec<String> = self
                .snapshot
                .agents
                .iter()
                .filter(|agent| {
                    agent
                        .managed_by
                        .as_ref()
                        .is_some_and(|(_, edge_token, registry)| {
                            edge_token == token
                                && std::path::Path::new(registry) == self.snapshot.registry
                        })
                })
                .map(|agent| agent.name.clone())
                .collect();
            self.sort_names(&mut direct);
            let mut root = Node::new(NodeKind::MissingCoordinator(name.clone()));
            for child in direct {
                root.children.push(self.tree(&child));
            }
            push(&mut forest, &mut reached, root);
        }
        let mut roots: Vec<String> = self
            .snapshot
            .agents
            .iter()
            .filter(|agent| {
                !reached.contains(&agent.name) && !self.parents.contains_key(&agent.name)
            })
            .map(|agent| agent.name.clone())
            .collect();
        self.sort_names(&mut roots);
        for root in roots {
            if !reached.contains(&root) {
                let node = self.tree(&root);
                push(&mut forest, &mut reached, node);
            }
        }
        let mut cycles: Vec<(String, Node)> = Vec::new();
        loop {
            let remaining: Vec<String> = self
                .snapshot
                .agents
                .iter()
                .map(|agent| agent.name.clone())
                .filter(|name| !reached.contains(name))
                .collect();
            let Some(start) = remaining.first().cloned() else {
                break;
            };
            // Follow parents to the cycle this component hangs from,
            // then enter it at its first member in shared order.
            let mut path: Vec<String> = Vec::new();
            let mut current = start;
            let cycle: Vec<String> = loop {
                if let Some(index) = path.iter().position(|name| name == &current) {
                    break path[index..].to_vec();
                }
                path.push(current.clone());
                match self.parents.get(&current) {
                    Some(parent) if !reached.contains(parent) => current = parent.clone(),
                    _ => break vec![current],
                }
            };
            let mut entries = cycle;
            self.sort_names(&mut entries);
            let entry = entries.into_iter().next().expect("cycle entry");
            let mut header = Node::new(NodeKind::CycleHeader);
            header.children.push(self.tree(&entry));
            reached.extend(agent_names(&header));
            cycles.push((entry, header));
        }
        cycles.sort_by(|left, right| {
            self.snapshot
                .facts
                .key_for(&left.0, &self.order_counts)
                .cmp(&self.snapshot.facts.key_for(&right.0, &self.order_counts))
        });
        forest
            .children
            .extend(cycles.into_iter().map(|(_, node)| node));
        forest
    }

    /// One agent's subtree, and nothing else (#3197
    /// chat-who-subtree). The ancestor chain a bound chart used to
    /// carry left the agent the owner asked about buried under
    /// everyone above it, and a channel chart showed the whole
    /// registry for the same reason. A cycle the root sits inside
    /// keeps its header, since the back-edge leaf inside the
    /// subtree needs it; a cycle above the root is outside the
    /// subtree and doesn't print.
    fn scoped(&self, root_name: &str, this_thread: bool) -> (Node, usize, BTreeSet<String>) {
        let mut node = self.tree(root_name);
        if let NodeKind::Agent {
            this_thread: marker,
            ..
        } = &mut node.kind
        {
            *marker = this_thread;
        }
        let count = agent_names(&node).len();
        if self.cycle_members.contains(root_name) {
            let mut header = Node::new(NodeKind::CycleHeader);
            header.children.push(node);
            node = header;
        }
        let mut forest = Node::new(NodeKind::Forest);
        forest.children.push(node);
        (forest, count, BTreeSet::from([root_name.to_owned()]))
    }

    /// The registered designated coordinator, when one roots the chart.
    fn coordinator(&self) -> Option<&str> {
        self.snapshot
            .coordinator
            .as_deref()
            .filter(|name| self.by_name.contains_key(name))
    }

    /// Why a recorded edge gave `agent` no usable parent (#3127).
    /// A token and a foreign registry's path never print, and a
    /// same-name record is named as a different generation rather
    /// than treated as proof the edge meant it.
    fn unusable_edge(&self, agent: &BangAgent) -> Option<String> {
        if agent.managed_by_malformed {
            return Some(
                "the recorded managed_by edge is malformed or missing its proof, \
                 so it does not count"
                    .to_owned(),
            );
        }
        let (manager, token, registry) = agent.managed_by.as_ref()?;
        if std::path::Path::new(registry) != self.snapshot.registry {
            return Some(format!(
                "the recorded managed_by names {manager} in another registry"
            ));
        }
        if agent.token == *token || agent.former_tokens.contains(token) {
            return Some("the recorded managed_by names this agent itself".to_owned());
        }
        if self.coordinator().is_none() {
            if let Some((designated, designated_token)) = &self.snapshot.designation {
                if designated_token == token {
                    return Some(format!(
                        "the recorded managed_by names {designated}, the designated \
                         coordinator, who is not registered here"
                    ));
                }
            }
        }
        if self.by_name.contains_key(manager.as_str()) {
            return Some(format!(
                "the recorded managed_by names {manager} in this registry, but no \
                 record answers to its token; the {manager} registered here is a \
                 different generation"
            ));
        }
        Some(format!(
            "the recorded managed_by names {manager} in this registry, but no \
             registered record answers to its token"
        ))
    }

    /// The detail view's `managed by` line, from the display map
    /// the chart itself uses (#3127). A proved parent prints as
    /// itself, the coordinator prints as the root whatever its edge
    /// says, and a fallback names both the reason and where the
    /// chart shows the agent instead.
    ///
    /// Placement alone can't answer this any more. The
    /// role-effective tree hangs a free or manager-not-here lane
    /// under the coordinator, so its parent map names the
    /// coordinator for a lane nobody proved a report of, and
    /// printing that as `managed by` would make the fallback the
    /// delegation the derivation exists to refuse. The note is
    /// what separates the two, exactly as `proved_parent` reads
    /// it: those two notes prove nobody, while a park, a
    /// deliberate-unowned marker, and a resolved edge — an
    /// unclassified roll-up and a cycle cut included — prove the
    /// parent the derivation landed on, with the control line
    /// below saying which of those it was.
    fn managed_by_line(&self, agent: &BangAgent) -> String {
        let resolved = self
            .snapshot
            .facts
            .parents
            .get(&agent.name)
            .filter(|parent| *parent != &agent.name && self.by_name.contains_key(parent.as_str()));
        if self.coordinator() == Some(agent.name.as_str()) {
            // The tree gives the root no parent, so its own edge
            // survives only as the recorded manager. Reading the
            // parent map here would call a perfectly resolved edge
            // a different generation.
            let recorded = agent
                .recorded_parent
                .as_ref()
                .filter(|parent| {
                    *parent != &agent.name && self.by_name.contains_key(parent.as_str())
                })
                .or(resolved);
            return match (recorded, self.unusable_edge(agent)) {
                (Some(parent), _) => format!(
                    "- managed by: (none — the designated coordinator roots the \
                     chart; its recorded managed_by resolves to {parent})\n"
                ),
                (None, Some(reason)) => format!(
                    "- managed by: (none usable — {reason}; the designated \
                     coordinator roots the chart in any case)\n"
                ),
                (None, None) => "- managed by: (none recorded — the designated \
                                  coordinator roots the chart)\n"
                    .to_owned(),
            };
        }
        let proved = resolved
            .filter(|_| !matches!(agent.control.as_str(), "unmanaged" | "manager-not-here"));
        if let Some(parent) = proved.filter(|parent| self.parents.get(&agent.name) == Some(parent))
        {
            let mut notes: Vec<&str> = Vec::new();
            if self.cycle_members.contains(&agent.name) {
                notes.push("managed_by cycle");
            }
            match self.by_name[parent.as_str()].lifecycle.as_str() {
                "stopping" | "stopped" => notes.push("stopped; its record is still registered"),
                "launch_failed" | "adopt_failed" => {
                    notes.push("failed; its record is still registered")
                }
                _ => {}
            }
            if notes.is_empty() {
                return format!("- managed by: {parent}\n");
            }
            return format!("- managed by: {parent} ({})\n", notes.join("; "));
        }
        let placement = if let Some(parent) = self.parents.get(&agent.name) {
            format!("; shown under {parent}, the designated coordinator")
        } else if self.coordinator().is_none()
            && self
                .snapshot
                .designation
                .as_ref()
                .is_some_and(|(_, token)| {
                    agent
                        .managed_by
                        .as_ref()
                        .is_some_and(|(_, edge_token, registry)| {
                            edge_token == token
                                && std::path::Path::new(registry) == self.snapshot.registry
                        })
                })
        {
            "; the channel chart nests it under that missing coordinator".to_owned()
        } else {
            "; shown at the top level".to_owned()
        };
        match self.unusable_edge(agent) {
            Some(reason) => format!("- managed by: (none usable — {reason}{placement})\n"),
            None => format!("- managed by: (none recorded{placement})\n"),
        }
    }

    fn probe(
        &self,
        forest: &Node,
        extra: Option<&str>,
        probe: Option<&dyn WhoStatusProbe>,
    ) -> BTreeMap<String, WhoProbeFacts> {
        let Some(probe) = probe else {
            return BTreeMap::new();
        };
        let mut names = agent_names(forest);
        if let Some(extra) = extra {
            if !names.iter().any(|name| name == extra) {
                names.push(extra.to_owned());
            }
        }
        let agents: Vec<WhoProbeAgent> = names
            .iter()
            .filter_map(|name| self.by_name.get(name.as_str()))
            .filter(|agent| {
                !matches!(
                    agent.lifecycle.as_str(),
                    "stopping" | "stopped" | "launch_failed" | "adopt_failed"
                )
            })
            .map(|agent| WhoProbeAgent {
                name: agent.name.clone(),
                token: agent.token.clone(),
            })
            .collect();
        if agents.is_empty() {
            return BTreeMap::new();
        }
        probe.probe(&agents)
    }

    /// The chart lines, then every footnote as its own paragraph.
    /// The blank line before them isn't decoration: prose written
    /// straight after a list is that list's last item continuing,
    /// so a Markdown or Slack renderer folded `Details:` into the
    /// final agent's line, and the collapsed and unchecked lines
    /// went the same way when they stood there (#3197
    /// chat-who-subtree).
    fn finish(
        &self,
        mut out: String,
        forest: &Node,
        facts: &BTreeMap<String, WhoProbeFacts>,
        footer: &str,
    ) -> String {
        for line in self.chart_lines(forest, facts) {
            out.push_str(&line);
            out.push('\n');
        }
        let mut footnotes = String::new();
        let mut managers = Vec::new();
        collapsed_managers(forest, &mut managers);
        if !managers.is_empty() {
            footnotes.push_str(&format!(
                "Collapsed: {} — !who MANAGER to expand\n",
                managers.join(", ")
            ));
        }
        footnotes.push_str(&departure_error(self.snapshot));
        footnotes.push_str(&unchecked_bridges(self.snapshot));
        footnotes.push_str(footer);
        if !footnotes.is_empty() {
            out.push('\n');
            out.push_str(&footnotes);
        }
        out
    }
}

/// The detail view's control line, when the role-effective tree
/// has something to say that placement can't: a departing lane, or
/// a note other than an ordinary managed or unmanaged one. It
/// names the recorded manager an unclassified edge rolled up from
/// and whether the lane spends a span, because a free lane hung
/// under the coordinator looks exactly like a counting one.
fn control_line(agent: &BangAgent) -> Option<String> {
    if !agent.departing
        && !matches!(
            agent.control.as_str(),
            "unclassified" | "parked" | "parked-overdue" | "unowned" | "cycle" | "manager-not-here"
        )
    {
        return None;
    }
    let recorded = agent
        .recorded_parent
        .as_deref()
        .map_or_else(String::new, |parent| {
            format!(" (recorded manager: {parent})")
        });
    Some(format!(
        "- control: {}{recorded}; counting: {}{}\n",
        agent.control,
        if agent.counting { "yes" } else { "no" },
        if agent.departing { "; departing" } else { "" }
    ))
}

/// Why this chart claims no recorded parents, when malformed
/// departure markers made the reader refuse them. Bounded like
/// the unchecked-bridge rows, since the marker paths aren't ours
/// to size.
fn departure_error(snapshot: &BangSnapshot) -> String {
    snapshot
        .departure_error
        .as_ref()
        .map_or_else(String::new, |error| {
            let error: String = error.chars().take(240).collect();
            format!(
                "Departure markers couldn't be trusted ({error}), so this chart claims no \
             recorded parents; any placement under the coordinator is the display \
             fallback alone.\n"
            )
        })
}

/// Journal-bearing bridges the ordering could not judge (#3085),
/// as one bounded line. Their targets and bindings ranked nobody,
/// so a chart that showed only the ranking would skip them in
/// silence. The rows already ride escaped from discovery; at most
/// three stand here, with the rest counted, so the footnote cannot
/// crowd out the chart it qualifies.
fn unchecked_bridges(snapshot: &BangSnapshot) -> String {
    let rows = &snapshot.facts.unchecked_bridges;
    if rows.is_empty() {
        return String::new();
    }
    let shown: Vec<String> = rows
        .iter()
        .take(3)
        .map(|row| row.chars().take(240).collect())
        .collect();
    let rest = rows.len().saturating_sub(shown.len());
    format!(
        "Unchecked bridges ({}): {}{}\n",
        rows.len(),
        shown.join("; "),
        if rest > 0 {
            format!("; and {rest} more")
        } else {
            String::new()
        }
    )
}

/// What a scope resolved to in one snapshot.
enum ResolvedScope<'a> {
    /// One agent's subtree; the flag marks a bound thread's agent,
    /// which is the only root that carries `· this thread`.
    Agent(&'a BangAgent, bool),
    /// A binding nothing answers to, named as it was stored. This
    /// never widens: the thread was scoped, and answering it with
    /// the whole registry would be a different chart than the one
    /// it asked for.
    Vanished(&'a str),
    /// No agent to scope to, so the chart shows everyone. Admission
    /// names the bridge's target whenever no thread is bound, so
    /// this is left for a target that isn't registered here — a
    /// bridge whose own agent is gone still owes the owner a chart
    /// to find agents in — and for the unscoped test seam, which
    /// names no target. Where a target was named, the chart says
    /// it's missing before it shows everyone, or the fallback is
    /// indistinguishable from the unscoped chart this scope exists
    /// to prevent.
    Everyone(Option<&'a str>),
}

fn resolve_scope<'a>(snapshot: &'a BangSnapshot, scope: Option<&'a WhoScope>) -> ResolvedScope<'a> {
    match scope {
        None => ResolvedScope::Everyone(None),
        Some(WhoScope::Current { name }) => snapshot
            .agents
            .iter()
            .find(|agent| agent.name == *name)
            .map_or(ResolvedScope::Everyone(Some(name)), |agent| {
                ResolvedScope::Agent(agent, false)
            }),
        Some(WhoScope::Bound { name, token }) => {
            if token.is_empty() {
                return ResolvedScope::Vanished(name);
            }
            let answers =
                |agent: &&BangAgent| agent.token == *token || agent.former_tokens.contains(token);
            snapshot
                .agents
                .iter()
                .find(|agent| agent.name == *name && answers(agent))
                .or_else(|| snapshot.agents.iter().find(answers))
                .map_or(ResolvedScope::Vanished(name), |agent| {
                    ResolvedScope::Agent(agent, true)
                })
        }
    }
}

fn vanished(name: &str, snapshot: &BangSnapshot) -> String {
    let notes = format!(
        "{}{}",
        departure_error(snapshot),
        unchecked_bridges(snapshot)
    );
    format!(
        "This thread is bound to {name}, but that agent is no longer registered. No sub-team chart is available.\n{}\nDetails: !who NAME · Help: !help",
        if notes.is_empty() {
            String::new()
        } else {
            format!("\n{notes}")
        }
    )
}

/// Render plain `!who`: the current agent's subtree, or everyone
/// when no agent scopes it.
pub(crate) fn render_who(
    snapshot: &BangSnapshot,
    scope: Option<&WhoScope>,
    probe: Option<&dyn WhoStatusProbe>,
) -> String {
    render_who_budget(snapshot, scope, probe, MAX_BODY_LINES - 6)
}

fn render_who_budget(
    snapshot: &BangSnapshot,
    scope: Option<&WhoScope>,
    probe: Option<&dyn WhoStatusProbe>,
    max_chart_lines: usize,
) -> String {
    let chart = Chart::new(snapshot);
    let (mut forest, header, protected, scoped) = match resolve_scope(snapshot, scope) {
        ResolvedScope::Vanished(name) => return vanished(name, snapshot),
        ResolvedScope::Agent(root, this_thread) => {
            let (forest, count, protected) = chart.scoped(&root.name, this_thread);
            (
                forest,
                format!(
                    "Sub-team of {} (host {}) — {count} agent(s)\n",
                    root.name, snapshot.host
                ),
                protected,
                true,
            )
        }
        ResolvedScope::Everyone(missing_target) => {
            let root = snapshot
                .coordinator
                .clone()
                .or_else(|| snapshot.designation.as_ref().map(|(name, _)| name.clone()))
                .unwrap_or_else(|| "(no coordinator designated)".to_owned());
            let missing = missing_target.map_or_else(String::new, |name| {
                format!(
                    "This bridge's agent, {name}, isn't registered here, so this chart shows everyone.\n"
                )
            });
            (
                chart.unscoped(),
                format!(
                    "{missing}Sub-agents of {root} (host {}) — {} agent(s)\n",
                    snapshot.host,
                    snapshot.agents.len()
                ),
                snapshot
                    .coordinator
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<_>>(),
                false,
            )
        }
    };
    if snapshot.agents.is_empty() && !scoped {
        return format!(
            "{header}(no agents registered)\n{}{}",
            departure_error(snapshot),
            unchecked_bridges(snapshot)
        );
    }
    truncate(
        &chart,
        &mut forest,
        max_chart_lines,
        MAX_BODY_BYTES - 2_000,
        &protected,
    );
    let facts = chart.probe(&forest, None, probe);
    // No legend: `· pinned` on a lane already says what it means,
    // and the line only pushed the chart down in every answer.
    chart.finish(header, &forest, &facts, "Details: !who NAME · Help: !help")
}

/// Render `!who NAME`, with a scoped chart for unknown names.
pub(crate) fn render_who_one(
    snapshot: &BangSnapshot,
    name: &str,
    scope: Option<&WhoScope>,
    probe: Option<&dyn WhoStatusProbe>,
) -> String {
    // Only a bound thread gets the outside-the-team note: a channel
    // chart scopes to the bridge's target, but `!who NAME` there
    // still answers for anyone the owner names.
    let bound_root = match resolve_scope(snapshot, scope) {
        ResolvedScope::Agent(root, true) => Some(root.name.clone()),
        ResolvedScope::Agent(_, false) | ResolvedScope::Everyone(_) => None,
        ResolvedScope::Vanished(name) => return vanished(name, snapshot),
    };
    let Some(agent) = snapshot.agents.iter().find(|agent| agent.name == name) else {
        let names: Vec<&str> = snapshot
            .agents
            .iter()
            .map(|agent| agent.name.as_str())
            .collect();
        let near = near_matches(&names, name);
        let mut out = format!("No agent named {name:?} is registered here.\n");
        if !near.is_empty() {
            out.push_str(&format!("Near matches: {}\n", near.join(", ")));
        }
        out.push_str(&render_who_budget(
            snapshot,
            scope,
            probe,
            MAX_BODY_LINES - 8,
        ));
        return out;
    };
    let chart = Chart::new(snapshot);
    let mut forest = Node::new(NodeKind::Forest);
    forest.children.push(chart.tree(&agent.name));
    truncate(
        &chart,
        &mut forest,
        30,
        MAX_BODY_BYTES - 4_000,
        &BTreeSet::from([agent.name.clone()]),
    );
    let facts = chart.probe(&forest, Some(&agent.name), probe);
    let own = facts.get(&agent.name);
    let mut out = String::new();
    if let Some(root) = bound_root.as_deref() {
        // Team membership is the bound agent's subtree alone.
        if !agent_names(&chart.tree(root)).contains(&agent.name) {
            out.push_str("outside this thread's team\n");
        }
    }
    out.push_str(&format!("**{}**", agent.name));
    // The chart's count, cycle members uncounted there and here.
    let reports = if chart.cycle_members.contains(&agent.name) {
        0
    } else {
        chart
            .counts
            .get(&agent.name)
            .map_or(0, |count| count.transitive)
    };
    if reports > 0 {
        out.push_str(&format!(
            " ({reports} report{})",
            if reports == 1 { "" } else { "s" }
        ));
    }
    out.push_str(&format!(" — {}/{}", agent.harness, agent.model));
    if own.is_some_and(|facts| facts.turn_error.is_some()) {
        out.push_str(" (unavailable)");
    }
    out.push_str(&format!(
        " — {}\n",
        status_category(agent, own, VERIFIED_STATUS_TRUSTED)
    ));
    out.push_str(&format!(
        "- pinned: {} ({})\n",
        if agent.pinned { "yes" } else { "no" },
        agent.pinned_source
    ));
    out.push_str(&chart.managed_by_line(agent));
    if let Some(line) = control_line(agent) {
        out.push_str(&line);
    }
    if let Some(finished) = &agent.finished {
        out.push_str(&format!("- finished: {}\n", finished.kind));
    }
    if let Some(error) = own.and_then(|facts| facts.turn_error.as_ref()) {
        let detail: String = error.detail.chars().take(200).collect();
        out.push_str(&format!("- turn error: {detail}\n"));
    }
    if let Some(reported) = own.and_then(|facts| facts.reported_status.as_ref()) {
        out.push_str(&format!("- host reported: {reported}\n"));
    }
    if let Some(override_model) = &agent.model_override {
        out.push_str(&format!("- model override: {override_model}\n"));
    }
    if let Some(purpose) = &agent.purpose {
        out.push_str(&format!("- purpose: {purpose}\n"));
    }
    if let Some(creator) = &agent.created_by {
        out.push_str(&format!("- created by: {creator}\n"));
    }
    if let Some(profile) = &agent.profile {
        out.push_str(&format!("- profile: {profile}\n"));
    }
    if let Some(cwd) = &agent.cwd {
        out.push_str(&format!("- cwd: {cwd}\n"));
    }
    if let Some(pane) = &agent.pane_id {
        out.push_str(&format!("- pane: {pane}\n"));
    }
    if let Some(created) = agent.created_at {
        out.push_str(&format!("- created_at: {created}\n"));
    }
    out.push_str(&format!("- host: {}\n", snapshot.host));
    // A blank line ends the detail list, or `Sub-team:` continues
    // its last item the way `Details:` used to continue the chart.
    out.push_str("\nSub-team:\n");
    chart.finish(
        out,
        &forest,
        &facts,
        &format!(
            "Inspect: agentctl read {} · agentctl status {}",
            agent.name, agent.name
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn agent(name: &str, parent: Option<&str>) -> BangAgent {
        BangAgent {
            name: name.to_owned(),
            token: format!("t-{name}"),
            lifecycle: "running".to_owned(),
            harness: "muse".to_owned(),
            model: "preview".to_owned(),
            model_override: None,
            profile: None,
            record_role: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: parent.map(|parent| {
                (
                    parent.to_owned(),
                    format!("t-{parent}"),
                    "/registry".to_owned(),
                )
            }),
            managed_by_malformed: false,
            created_by: None,
            former_tokens: Vec::new(),
            pinned: false,
            pinned_source: "none".to_owned(),
            pinned_explicit: None,
            parent: parent.map(str::to_owned),
            purpose: None,
            control: if parent.is_some() {
                "managed"
            } else {
                "unmanaged"
            }
            .to_owned(),
            departing: false,
            counting: parent.is_some(),
            recorded_parent: parent.map(str::to_owned),
            finished: None,
        }
    }

    fn snapshot(agents: Vec<BangAgent>) -> BangSnapshot {
        let parents = agents
            .iter()
            .filter_map(|agent| {
                agent
                    .parent
                    .clone()
                    .map(|parent| (agent.name.clone(), parent))
            })
            .collect();
        BangSnapshot {
            coordinator: Some("coord".to_owned()),
            designation: Some(("coord".to_owned(), "t-coord".to_owned())),
            registry: std::path::PathBuf::from("/registry"),
            host: "example".to_owned(),
            agents,
            departure_error: None,
            facts: crate::tab_order::OrderFacts {
                designated: Some("coord".to_owned()),
                parents,
                ..Default::default()
            },
        }
    }

    fn team() -> BangSnapshot {
        let mut agents = vec![
            agent("coord", None),
            agent("lieutenant", Some("coord")),
            agent("lead", Some("lieutenant")),
            agent("child", Some("lead")),
            agent("grandchild", Some("child")),
            agent("sibling", Some("lieutenant")),
            agent("other", None),
        ];
        agents[0].pinned = true;
        agents[2].pinned = true;
        snapshot(agents)
    }

    #[derive(Debug, Default)]
    struct RecordingProbe {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        facts: BTreeMap<String, WhoProbeFacts>,
    }

    impl WhoStatusProbe for RecordingProbe {
        fn probe(&self, agents: &[WhoProbeAgent]) -> BTreeMap<String, WhoProbeFacts> {
            self.calls
                .lock()
                .unwrap()
                .push(agents.iter().map(|agent| agent.name.clone()).collect());
            agents
                .iter()
                .filter_map(|agent| {
                    self.facts
                        .get(&agent.name)
                        .cloned()
                        .map(|facts| (agent.name.clone(), facts))
                })
                .collect()
        }
    }

    fn verified(status: &str) -> WhoProbeFacts {
        WhoProbeFacts {
            verified_status: Some(status.to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn who_names_the_bridges_its_ordering_could_not_judge() {
        // #3085: the facts carried the rows and no renderer said
        // them, so a journal-bearing bridge vanished from the chart
        // its target would have ranked.
        let mut snap = team();
        snap.facts.unchecked_bridges = (0..5)
            .map(|n| {
                format!("\"/registry/bridges/old{n}\" (deregistration_incomplete stage planned)")
            })
            .collect();
        for text in [
            render_who(&snap, None, None),
            render_who_one(&snap, "lead", None, None),
        ] {
            assert!(text.contains("Unchecked bridges (5):"), "{text}");
            assert!(text.contains("old0"), "{text}");
            assert!(text.contains("and 2 more"), "{text}");
        }
        let mut empty = snapshot(Vec::new());
        empty.facts.unchecked_bridges =
            vec!["\"/registry/bridges/old\" (deregistered stage complete)".to_owned()];
        assert!(render_who(&empty, None, None).contains("Unchecked bridges (1):"));
    }

    #[test]
    fn who_says_what_placement_cannot() {
        // The role-effective reader carried departing, counting and
        // the recorded manager, and no renderer said them, so a
        // lane rolled up from a nominal manager and a departing
        // lead both charted as ordinary reports. A malformed marker
        // is worse: the reader refused every parent, and the
        // fallback placement passed for a derivation.
        let mut snap = team();
        let lead = snap.agents.iter_mut().find(|a| a.name == "lead").unwrap();
        lead.departing = true;
        let child = snap.agents.iter_mut().find(|a| a.name == "child").unwrap();
        child.control = "unclassified".to_owned();
        child.recorded_parent = Some("nominal".to_owned());
        child.counting = true;
        let chart = render_who(&snap, None, None);
        assert!(chart.contains("· departing"), "{chart}");
        let detail = render_who_one(&snap, "child", None, None);
        assert!(
            detail.contains("- control: unclassified (recorded manager: nominal); counting: yes"),
            "{detail}"
        );
        // An ordinary managed lane grows no line it didn't have.
        let ordinary = render_who_one(&snap, "sibling", None, None);
        assert!(!ordinary.contains("- control:"), "{ordinary}");
        snap.departure_error = Some("malformed departure marker(s) /registry/x".to_owned());
        for text in [
            render_who(&snap, None, None),
            render_who_one(&snap, "child", None, None),
        ] {
            assert!(text.contains("claims no recorded parents"), "{text}");
        }
    }

    #[test]
    fn scoped_who_shows_only_the_current_agents_subtree() {
        // #3197 chat-who-subtree: a bound thread used to carry the
        // whole ancestor chain above its agent, and a channel or an
        // unbound thread charted the registry, so a bridge whose
        // agent sits under a coordinator answered with everyone
        // above and beside it. Both scopes now print the same
        // subtree, and only the bound one marks its root.
        let calls = Arc::new(Mutex::new(Vec::new()));
        let probe = RecordingProbe {
            calls: calls.clone(),
            facts: BTreeMap::from([
                ("lead".to_owned(), verified("working")),
                ("child".to_owned(), verified("idle")),
                ("grandchild".to_owned(), verified("done")),
            ]),
        };
        let who = render_who(
            &team(),
            Some(&WhoScope::Bound {
                name: "lead".to_owned(),
                token: "t-lead".to_owned(),
            }),
            Some(&probe),
        );
        assert_eq!(
            who,
            "Sub-team of lead (host example) — 3 agent(s)\n\
             - lead (2 reports) — muse/preview — unverified · pinned · this thread\n  \
             - child (1 report) — muse/preview — idle\n    \
             - grandchild — muse/preview — idle\n\
             \n\
             Details: !who NAME · Help: !help"
        );
        // The probe pays only for lines that will be posted, which
        // no longer includes anyone above the root.
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            [vec![
                "lead".to_owned(),
                "child".to_owned(),
                "grandchild".to_owned()
            ]]
        );

        let current = render_who(
            &team(),
            Some(&WhoScope::Current {
                name: "lead".to_owned(),
            }),
            Some(&probe),
        );
        assert_eq!(current, who.replace(" · this thread", ""));
        for outside in ["coord", "lieutenant", "sibling", "other", "Legend:"] {
            assert!(!current.contains(outside), "{outside} in {current}");
        }

        // A bridge target that isn't registered here still owes the
        // owner a chart to find agents in, so that one case keeps
        // the whole registry — named first, or the fallback looks
        // exactly like the unscoped chart this scope prevents. A
        // vanished binding never gets it, and the unscoped seam
        // keeps today's plain chart.
        let gone = render_who(
            &team(),
            Some(&WhoScope::Current {
                name: "nobody".to_owned(),
            }),
            None,
        );
        assert!(
            gone.starts_with(
                "This bridge's agent, nobody, isn't registered here, so this chart shows everyone.\nSub-agents of coord"
            ),
            "{gone}"
        );
        assert!(gone.contains("- other"), "{gone}");
        assert!(gone.contains("\n\nDetails: !who NAME"), "{gone}");
        let plain = render_who(&team(), None, None);
        assert!(plain.starts_with("Sub-agents of coord"), "{plain}");
        assert!(!plain.contains("isn't registered here"), "{plain}");
        let empty = render_who(
            &snapshot(Vec::new()),
            Some(&WhoScope::Current {
                name: "nobody".to_owned(),
            }),
            None,
        );
        assert!(
            empty.starts_with(
                "This bridge's agent, nobody, isn't registered here, so this chart shows everyone.\n"
            ),
            "{empty}"
        );
        assert!(empty.contains("(no agents registered)"), "{empty}");
    }

    #[test]
    fn who_footnotes_and_detail_sections_end_their_lists() {
        // Prose written straight after a list continues its last
        // item, so every footnote block and the detail view's
        // sub-team start after a blank line (#3197).
        let mut agents = vec![agent("coord", None), agent("lead", Some("coord"))];
        for index in 0..60 {
            agents.push(agent(&format!("lane-{index:02}"), Some("lead")));
        }
        let mut snap = snapshot(agents);
        snap.facts.unchecked_bridges =
            vec!["\"/registry/bridges/old\" (deregistered stage complete)".to_owned()];
        let who = render_who(
            &snap,
            Some(&WhoScope::Current {
                name: "lead".to_owned(),
            }),
            None,
        );
        assert!(who.contains("\n\nCollapsed: lead"), "{who}");
        assert!(who.contains("to expand\nUnchecked bridges (1):"), "{who}");
        assert!(who.ends_with("\nDetails: !who NAME · Help: !help"), "{who}");
        assert!(!who.contains("coord"), "{who}");
        assert!(who.lines().count() <= 50, "{who}");

        // The missing-target line rides inside the same budget as
        // the collapsed and unchecked footnotes, unknown names
        // included.
        let missing = WhoScope::Current {
            name: "nobody".to_owned(),
        };
        for text in [
            render_who(&snap, Some(&missing), None),
            render_who_one(&snap, "lane-0", Some(&missing), None),
        ] {
            assert!(
                text.contains(
                    "This bridge's agent, nobody, isn't registered here, so this chart shows everyone.\n"
                ),
                "{text}"
            );
            assert!(text.lines().count() <= 50, "{}", text.lines().count());
        }

        let detail = render_who_one(&team(), "lead", None, None);
        assert!(
            detail.contains("- host: example\n\nSub-team:\n"),
            "{detail}"
        );
        assert!(
            detail.contains("\n\nInspect: agentctl read lead"),
            "{detail}"
        );
        assert!(!detail.contains("Legend:"), "{detail}");
    }

    #[test]
    fn scope_follows_token_and_vanished_binding_never_falls_back() {
        let mut snap = team();
        snap.agents[2].former_tokens.push("t-old-lead".to_owned());
        let mut reused = agent("old-lead", None);
        reused.token = "t-fresh".to_owned();
        snap.agents.push(reused);
        let who = render_who(
            &snap,
            Some(&WhoScope::Bound {
                name: "old-lead".to_owned(),
                token: "t-old-lead".to_owned(),
            }),
            None,
        );
        assert!(who.contains("Sub-team of lead"), "{who}");
        assert!(!who.contains("- old-lead"), "{who}");
        let gone = render_who(
            &snap,
            Some(&WhoScope::Bound {
                name: "lead".to_owned(),
                token: "t-gone".to_owned(),
            }),
            None,
        );
        assert!(
            gone.contains("bound to lead, but that agent is no longer registered"),
            "{gone}"
        );
        assert!(!gone.contains("Sub-agents of"), "{gone}");
        assert!(!gone.contains("grandchild"), "{gone}");
    }

    #[test]
    fn outside_detail_and_unknown_name_stay_scoped() {
        let scope = WhoScope::Bound {
            name: "lead".to_owned(),
            token: "t-lead".to_owned(),
        };
        let detail = render_who_one(&team(), "sibling", Some(&scope), None);
        assert!(
            detail.starts_with("outside this thread's team\n"),
            "{detail}"
        );
        assert!(detail.contains("Sub-team:\n"), "{detail}");
        let unknown = render_who_one(&team(), "siblin", Some(&scope), None);
        assert!(unknown.contains("Near matches: sibling"), "{unknown}");
        assert!(unknown.contains("Sub-team of lead"), "{unknown}");
        assert!(!unknown.contains("- other"), "{unknown}");

        // A channel chart scopes to the bridge's target, and an
        // unknown name keeps that scope, while detail still answers
        // for anyone the owner names, with no outside-the-team note
        // the channel never had.
        let current = WhoScope::Current {
            name: "lead".to_owned(),
        };
        let detail = render_who_one(&team(), "sibling", Some(&current), None);
        assert!(detail.starts_with("**sibling**"), "{detail}");
        let unknown = render_who_one(&team(), "siblin", Some(&current), None);
        assert!(unknown.contains("Near matches: sibling"), "{unknown}");
        assert!(unknown.contains("Sub-team of lead"), "{unknown}");
        assert!(!unknown.contains("coord"), "{unknown}");
        assert!(unknown.contains("\n\nDetails: !who NAME"), "{unknown}");
    }

    #[test]
    fn status_categories_and_ship_first_gate() {
        let mut lane = agent("lane", None);
        let error = WhoProbeFacts {
            verified_status: Some("idle".to_owned()),
            turn_error: Some(WhoTurnError {
                detail: "model unavailable".to_owned(),
            }),
            ..Default::default()
        };
        assert_eq!(status_category(&lane, Some(&error), false), "unverified");
        assert_eq!(status_category(&lane, Some(&error), true), "failed");
        assert_eq!(
            status_category(&lane, Some(&verified("working")), false),
            "unverified"
        );
        assert_eq!(
            status_category(&lane, Some(&verified("working")), true),
            "running"
        );
        assert_eq!(
            status_category(&lane, Some(&verified("done")), false),
            "idle"
        );
        // A staged draft holds input, so it never reads idle.
        assert_eq!(
            status_category(&lane, Some(&verified("staged")), false),
            "staged"
        );
        assert_eq!(
            status_category(&lane, Some(&verified("staged")), true),
            "staged"
        );
        assert_eq!(
            status_category(&lane, Some(&verified("blocked")), false),
            "stalled"
        );
        assert_eq!(
            status_category(&lane, Some(&verified("waiting: hooks trust")), false),
            "stalled"
        );
        let mut blank = verified("working");
        blank.blank_working = true;
        assert_eq!(status_category(&lane, Some(&blank), false), "stalled");
        let unreachable = WhoProbeFacts {
            verified_status: Some("unknown".to_owned()),
            failure: Some(WhoProbeFailure::Unreachable("gone".to_owned())),
            ..Default::default()
        };
        assert_eq!(status_category(&lane, Some(&unreachable), false), "stalled");
        let timeout = WhoProbeFacts {
            failure: Some(WhoProbeFailure::TimedOut),
            ..Default::default()
        };
        assert_eq!(status_category(&lane, Some(&timeout), true), "unverified");
        assert_eq!(status_category(&lane, None, true), "unverified");
        lane.lifecycle = "launch_failed".to_owned();
        assert_eq!(status_category(&lane, None, false), "failed");
        lane.lifecycle = "stopped".to_owned();
        assert_eq!(status_category(&lane, None, false), "stopped");
    }

    #[test]
    fn withdrawn_model_is_unavailable_and_never_running() {
        let probe = RecordingProbe {
            calls: Arc::default(),
            facts: BTreeMap::from([(
                "child".to_owned(),
                WhoProbeFacts {
                    verified_status: Some("working".to_owned()),
                    reported_status: Some("working".to_owned()),
                    turn_error: Some(WhoTurnError {
                        detail: "model does not exist".to_owned(),
                    }),
                    ..Default::default()
                },
            )]),
        };
        let mut snap = team();
        snap.agents[3].model_override = Some("preview".to_owned());
        let detail = render_who_one(&snap, "child", None, Some(&probe));
        assert!(
            detail.contains("muse/preview (unavailable) — unverified"),
            "{detail}"
        );
        assert!(
            detail.contains("- turn error: model does not exist"),
            "{detail}"
        );
        assert!(detail.contains("- model override: preview"), "{detail}");
        assert!(!detail.contains("— running"), "{detail}");
    }

    #[test]
    fn truncation_is_per_subtree_and_detail_expands_it() {
        let mut agents = vec![agent("coord", None)];
        for manager in 0..4 {
            agents.push(agent(&format!("mgr-{manager}"), Some("coord")));
            for leaf in 0..20 {
                agents.push(agent(
                    &format!("leaf-{manager}-{leaf:02}"),
                    Some(&format!("mgr-{manager}")),
                ));
            }
        }
        let snap = snapshot(agents);
        let who = render_who(&snap, None, None);
        assert!(who.lines().count() <= 50, "{who}");
        assert!(who.len() <= 30_000, "{}", who.len());
        for manager in 0..4 {
            assert!(
                who.contains(&format!("mgr-{manager} (20 reports)")),
                "{who}"
            );
        }
        assert!(who.contains("more under mgr-"), "{who}");
        assert!(who.contains("Collapsed:"), "{who}");
        let detail = render_who_one(&snap, "mgr-3", None, None);
        for leaf in 0..20 {
            assert!(detail.contains(&format!("leaf-3-{leaf:02}")), "{detail}");
        }
    }

    #[test]
    fn missing_designated_coordinator_keeps_its_agents_nested() {
        let mut snap = snapshot(vec![
            agent("child", Some("coord")),
            agent("other", None),
            agent("a", Some("b")),
            agent("b", Some("a")),
        ]);
        snap.coordinator = None;
        snap.facts.designated = None;
        snap.facts.parents.remove("child");
        let who = render_who(&snap, None, None);
        assert!(
            who.contains("- coord — designated coordinator (not registered)\n  - child"),
            "{who}"
        );
        assert!(who.contains("\n- other"), "{who}");
        assert!(who.contains("- (managed_by cycle)"), "{who}");
        assert!(who.contains("(cycle: already shown above)"), "{who}");
        assert!(!who.contains("managed by coord"), "{who}");
        // With no registered coordinator the display map hangs
        // nobody anywhere new (#3127), and detail says which of
        // the two placements each lane got.
        let child = render_who_one(&snap, "child", None, None);
        assert!(
            child.contains(
                "names coord, the designated coordinator, who is not registered \
                 here; the channel chart nests it under that missing coordinator"
            ),
            "{child}"
        );
        let other = render_who_one(&snap, "other", None, None);
        assert!(
            other.contains("- managed by: (none recorded; shown at the top level)"),
            "{other}"
        );
    }

    #[test]
    fn truncation_counts_every_hidden_agent_and_protects_the_bound_root() {
        let mut agents = vec![agent("coord", None)];
        for manager in 0..50 {
            agents.push(agent(&format!("mgr-{manager:02}"), Some("coord")));
            for leaf in 0..2 {
                agents.push(agent(
                    &format!("leaf-{manager:02}-{leaf}"),
                    Some(&format!("mgr-{manager:02}")),
                ));
            }
        }
        let who = render_who(&snapshot(agents), None, None);
        let shown = who
            .lines()
            .filter(|line| line.contains(" — muse/preview —"))
            .count();
        let hidden: usize = who
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- +"))
            .filter_map(|rest| rest.split_whitespace().next())
            .filter_map(|count| count.parse::<usize>().ok())
            .sum();
        assert_eq!(shown + hidden, 151, "{who}");
        assert!(who.lines().count() <= 50, "{who}");

        let mut agents = vec![agent("coord", None)];
        let mut parent = "coord".to_owned();
        for index in 0..60 {
            let name = format!("ancestor-{index:02}");
            agents.push(agent(&name, Some(&parent)));
            parent = name;
        }
        agents.push(agent("lead", Some(&parent)));
        agents.push(agent("child", Some("lead")));
        let mut snap = snapshot(agents);
        snap.agents[0].pinned = true;
        let who = render_who(
            &snap,
            Some(&WhoScope::Bound {
                name: "lead".to_owned(),
                token: "t-lead".to_owned(),
            }),
            None,
        );
        // However long the chain above it, the scoped chart is the
        // root and its subtree, so truncation has no ancestors to
        // collapse and can't delete the root (#3197).
        assert!(!who.contains("coord"), "{who}");
        assert!(!who.contains("ancestor-"), "{who}");
        assert!(who.contains("- lead (1 report)"), "{who}");
        assert!(who.contains("· this thread"), "{who}");
        assert!(who.contains("  - child"), "{who}");
        assert!(who.lines().count() <= 50, "{who}");
    }

    #[test]
    fn bound_cycles_keep_the_header_inside_the_subtree_only() {
        let snap = snapshot(vec![
            agent("coord", None),
            agent("a", Some("b")),
            agent("b", Some("a")),
            agent("leaf", Some("b")),
        ]);
        let below = render_who(
            &snap,
            Some(&WhoScope::Bound {
                name: "leaf".to_owned(),
                token: "t-leaf".to_owned(),
            }),
            None,
        );
        // The cycle sits above the leaf, so it isn't in the leaf's
        // subtree and doesn't print at all.
        assert!(!below.contains("cycle"), "{below}");
        assert!(!below.contains("- a —"), "{below}");
        assert!(!below.contains("- b —"), "{below}");
        assert!(below.contains("- leaf —"), "{below}");
        assert!(below.contains("· this thread"), "{below}");
        assert!(!below.contains("reports)"), "{below}");
        let inside = render_who(
            &snap,
            Some(&WhoScope::Bound {
                name: "a".to_owned(),
                token: "t-a".to_owned(),
            }),
            None,
        );
        assert!(inside.contains("(managed_by cycle)"), "{inside}");
        assert!(inside.contains("· this thread"), "{inside}");
        assert!(inside.contains("(cycle: already shown above)"), "{inside}");
        assert!(!inside.contains("reports)"), "{inside}");
    }

    #[test]
    fn stopped_and_failed_agents_are_not_probed() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let probe = RecordingProbe {
            calls: calls.clone(),
            facts: BTreeMap::new(),
        };
        let mut snap = team();
        snap.agents[3].lifecycle = "stopped".to_owned();
        snap.agents[4].lifecycle = "launch_failed".to_owned();
        let _ = render_who(&snap, None, Some(&probe));
        let called = &calls.lock().unwrap()[0];
        assert!(!called.contains(&"child".to_owned()), "{called:?}");
        assert!(!called.contains(&"grandchild".to_owned()), "{called:?}");
    }

    #[test]
    fn coordinator_ancestors_keep_their_chain_below_the_root() {
        // #3127: rooting the coordinator drops only its own edge.
        // The chain that used to sit above it hangs below it in the
        // same order, and the same drop is what breaks a cycle that
        // runs through the coordinator.
        let snap = snapshot(vec![
            agent("coord", Some("liaison")),
            agent("liaison", Some("grand")),
            agent("grand", None),
            agent("lane", Some("coord")),
        ]);
        let who = render_who(&snap, None, None);
        assert!(who.contains("- coord (3 reports)"), "{who}");
        assert!(who.contains("\n  - grand (1 report)"), "{who}");
        assert!(who.contains("\n    - liaison —"), "{who}");
        assert!(who.contains("\n  - lane —"), "{who}");
        assert_eq!(
            who.lines()
                .filter(|line| line.contains(" — muse/preview —"))
                .count(),
            4,
            "{who}"
        );

        let snap = snapshot(vec![
            agent("coord", Some("a")),
            agent("a", Some("b")),
            agent("b", Some("coord")),
        ]);
        let who = render_who(&snap, None, None);
        assert!(who.contains("- coord (2 reports)"), "{who}");
        assert!(who.contains("\n  - b (1 report)"), "{who}");
        assert!(who.contains("\n    - a —"), "{who}");
        assert!(!who.contains("cycle"), "{who}");
        let bound = render_who(
            &snap,
            Some(&WhoScope::Bound {
                name: "a".to_owned(),
                token: "t-a".to_owned(),
            }),
            None,
        );
        assert!(bound.contains("— 1 agent(s)"), "{bound}");
        assert!(bound.contains("- a —"), "{bound}");
        assert!(!bound.contains("coord"), "{bound}");
        assert!(!bound.contains("- b —"), "{bound}");
        assert!(!bound.contains("cycle"), "{bound}");

        // A coordinator whose own edge went stale roots the chart
        // just the same, and detail says both things.
        let mut snap = snapshot(vec![agent("coord", None), agent("lane", None)]);
        snap.agents[0].managed_by = Some((
            "gone".to_owned(),
            "t-gone".to_owned(),
            "/registry".to_owned(),
        ));
        let who = render_who(&snap, None, None);
        assert!(who.contains("- coord (1 report)"), "{who}");
        let coord = render_who_one(&snap, "coord", None, None);
        assert!(
            coord.contains(
                "no registered record answers to its token; the designated \
                 coordinator roots the chart in any case"
            ),
            "{coord}"
        );
    }

    #[test]
    fn fallback_lanes_collapse_under_the_coordinator() {
        // #3127: collapse counts read the display tree too, so a
        // coordinator whose reports all arrive by fallback collapses
        // per subtree instead of spilling flat roots past the budget.
        let mut agents = vec![agent("coord", None)];
        for index in 0..60 {
            agents.push(agent(&format!("lane-{index:02}"), None));
        }
        let snap = snapshot(agents);
        let who = render_who(&snap, None, None);
        assert!(who.lines().count() <= 50, "{who}");
        assert!(who.contains("— 61 agent(s)"), "{who}");
        assert!(who.contains("- coord (60 reports)"), "{who}");
        assert!(who.contains("more under coord"), "{who}");
        assert!(!who.contains("at top level"), "{who}");
        let shown = who
            .lines()
            .filter(|line| line.contains(" — muse/preview —"))
            .count();
        let hidden: usize = who
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- +"))
            .filter_map(|rest| rest.split_whitespace().next())
            .filter_map(|count| count.parse::<usize>().ok())
            .sum();
        assert_eq!(shown + hidden, 61, "{who}");
        let bound = render_who(
            &snap,
            Some(&WhoScope::Bound {
                name: "coord".to_owned(),
                token: "t-coord".to_owned(),
            }),
            None,
        );
        assert!(bound.contains("— 61 agent(s)"), "{bound}");
        assert!(bound.contains("more under coord"), "{bound}");
    }
}
