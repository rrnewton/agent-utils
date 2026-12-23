//! The owner ordering policy for agents and their Herdr tabs (#2950
//! agentctl-tab-ordering-policy, superseding the profile ranking of #849
//! coordinator-tab-first and #2745 agentctl-tabs-direct-reports-after-coordinator).
//!
//! One shared key orders every surface that lists agents or tabs for the
//! owner: the canonical Herdr tab order the watch hygiene pass keeps, the
//! bring-forward move when a coordinator or liaison starts, revives, is
//! adopted or is designated, the `tabs` listing, `list` display order,
//! the control tree, and the chat bridge's `!who` tree.
//! Classes, highest first: the lead (the designated coordinator and liaison
//! seats), coordinators (agents with direct reports in the live
//! `managed_by` tree, by transitive report count descending), workers
//! pinned to a live chat thread, other workers, and unmanaged tabs. See
//! [`OrderKey`] for the exact key. The ordering is computed per pass and
//! never stored. A coordinator profile or role mark with zero reports no
//! longer ranks as a coordinator.
//!
//! Herdr's command line has no verb for moving a tab, so this speaks
//! Herdr's socket API: `tab.list` for the workspace's order, then
//! `tab.move` with the new index. The move is best-effort: a failure is
//! reported and never fails the command that asked for it. Tab sync and
//! hygiene are implemented only by this edition; the other edition mirrors
//! the same key for its `list` order.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

/// How long one request to the Herdr socket may take, connect to reply.
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether a launch profile named `profile` is a liaison's.
#[must_use]
pub fn is_liaison_profile(profile: Option<&str>) -> bool {
    profile.is_some_and(|name| name == "liaison" || name.ends_with("-liaison"))
}

/// The Herdr socket: `$HERDR_SOCKET_PATH`, else `~/.config/herdr/herdr.sock`.
#[must_use]
pub fn socket_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("HERDR_SOCKET_PATH").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
    Some(Path::new(&home).join(".config/herdr/herdr.sock"))
}

/// The Herdr socket to move tabs through when agentctl drives the Herdr program `executable`:
/// [`socket_path`], when it exists and `executable` is the Herdr that serves it. The socket
/// belongs to the running Herdr server, not to the program agentctl was told to call, so a
/// stand-in Herdr (a test's script, run from a shell inside a real Herdr pane) must never move
/// the real server's tabs. Inside a Herdr pane `executable` must be the program `HERDR_BIN_PATH`
/// names; elsewhere it must be a compiled program, not a script. A bare name is looked up on
/// `PATH`.
#[must_use]
pub fn socket_for(executable: &Path) -> Option<PathBuf> {
    let socket = socket_path().filter(|path| path.exists())?;
    let program = resolve(executable)?.canonicalize().ok()?;
    let serving = match std::env::var_os("HERDR_BIN_PATH").filter(|path| !path.is_empty()) {
        Some(running) => Path::new(&running).canonicalize().ok().as_ref() == Some(&program),
        None => is_compiled(&program),
    };
    serving.then_some(socket)
}

/// `executable` as given when it names a path, else the first match on `PATH`.
fn resolve(executable: &Path) -> Option<PathBuf> {
    if executable.components().count() > 1 {
        return Some(executable.to_path_buf());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(executable))
        .find(|candidate| candidate.is_file())
}

/// Whether `program` is an ELF executable rather than a script.
fn is_compiled(program: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0_u8; 4];
    std::fs::File::open(program)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok_and(|()| magic == *b"\x7fELF")
}

/// The canonical index of `tab` in a workspace whose tabs are `order`,
/// front first, under the ordering keys in `keys` (tabs absent from
/// `keys` rank unmanaged): its position in [`canonical_tabs`] of the
/// workspace's entries. `None` when it has no key or is not in the
/// workspace at all.
#[must_use]
pub fn canonical_index(
    order: &[String],
    tab: &str,
    keys: &BTreeMap<String, OrderKey>,
) -> Option<usize> {
    keys.get(tab)?;
    let entries: Vec<(String, OrderKey)> = order
        .iter()
        .map(|candidate| {
            (
                candidate.clone(),
                keys.get(candidate)
                    .cloned()
                    .unwrap_or_else(|| unmanaged_key("")),
            )
        })
        .collect();
    canonical_tabs(&entries)
        .iter()
        .position(|candidate| candidate == tab)
}

/// Send one request to the Herdr socket at `socket` and return its `result`.
fn request(socket: &Path, method: &str, params: Value) -> Result<Value, String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|error| format!("cannot connect to {}: {error}", socket.display()))?;
    stream
        .set_read_timeout(Some(SOCKET_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(SOCKET_TIMEOUT)))
        .map_err(|error| error.to_string())?;
    let id = format!("agentctl:tab-order:{}", std::process::id());
    let mut line = serde_json::to_vec(&json!({"id": id, "method": method, "params": params}))
        .map_err(|error| error.to_string())?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|error| format!("{method}: {error}"))?;
    let mut reader = BufReader::new(stream);
    // Bounded (#1971): a stream of unrelated replies must not keep this
    // call alive forever; each read already times out on its own, so cap
    // the number of replies one request will skip.
    let mut skipped = 0_usize;
    loop {
        if skipped > 128 {
            return Err(format!(
                "{method}: Herdr sent over 128 replies without answering this request"
            ));
        }
        skipped += 1;
        let mut reply = String::new();
        let read = reader
            .read_line(&mut reply)
            .map_err(|error| format!("{method}: {error}"))?;
        if read == 0 {
            return Err(format!("{method}: Herdr closed the socket without a reply"));
        }
        let Ok(document) = serde_json::from_str::<Value>(&reply) else {
            return Err(format!("{method}: Herdr sent a reply that is not JSON"));
        };
        if document["id"] != json!(id) {
            continue;
        }
        if let Some(error) = document.get("error") {
            return Err(format!(
                "{method}: {}: {}",
                error["code"].as_str().unwrap_or("error"),
                error["message"].as_str().unwrap_or("")
            ));
        }
        return Ok(document["result"].clone());
    }
}

/// Ordering classes, highest first (#2950 agentctl-tab-ordering-policy).
pub const CLASS_LEAD: u8 = 0;
/// Agents with at least one direct report in the live `managed_by` tree
/// (subcoords included), by transitive report count descending.
pub const CLASS_COORDINATOR: u8 = 1;
/// Workers (no direct reports) pinned to a live chat thread.
pub const CLASS_PINNED: u8 = 2;
/// Every other registered agent.
pub const CLASS_WORKER: u8 = 3;
/// A tab no registered agent claims.
pub const CLASS_UNMANAGED: u8 = 4;

/// Lead seats in precedence order, used only inside [`CLASS_LEAD`] after
/// the transitive count: a chat bridge's target (what the owner actually
/// talks to) before an explicitly marked liaison, before a designated
/// coordinator holding neither seat. At equal report counts this keeps
/// the owner-facing seat first (#1004 liaison-first-tab-order, #2733);
/// differing counts govern first.
pub const SEAT_BRIDGE_TARGET: u8 = 0;
/// An explicitly marked liaison seat (record or profile role `liaison`,
/// or a liaison profile).
pub const SEAT_LIAISON_MARKED: u8 = 1;
/// The designated coordinator with no liaison seat.
pub const SEAT_DESIGNATED: u8 = 2;

/// One agent's (or unmanaged tab's) ordering key (#2950
/// agentctl-tab-ordering-policy), the single key every display ordering
/// sorts by: class ascending, then transitive report count descending,
/// then lead seat ascending (lead class only; 0 elsewhere), then name
/// ascending. Pinned and worker agents have no reports, so their order
/// is name ascending. Unmanaged tabs carry class [`CLASS_UNMANAGED`],
/// count 0, and their label as the name, so they keep the existing
/// label/index rule (the index tie-break is the sort's stability).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderKey {
    /// One of the `CLASS_*` constants.
    pub class: u8,
    /// Descendants in the live `managed_by` tree.
    pub transitive: usize,
    /// One of the `SEAT_*` constants in the lead class; 0 elsewhere.
    pub seat: u8,
    /// Agent name, or an unmanaged tab's label.
    pub name: String,
}

impl Ord for OrderKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (
            self.class,
            std::cmp::Reverse(self.transitive),
            self.seat,
            self.name.as_str(),
        )
            .cmp(&(
                other.class,
                std::cmp::Reverse(other.transitive),
                other.seat,
                other.name.as_str(),
            ))
    }
}

impl PartialOrd for OrderKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The key of a tab no registered agent claims, sorting by its `label`.
#[must_use]
pub fn unmanaged_key(label: &str) -> OrderKey {
    OrderKey {
        class: CLASS_UNMANAGED,
        transitive: 0,
        seat: 0,
        name: label.to_owned(),
    }
}

/// Direct and transitive nesting counts of one agent in the
/// role-effective tree, fallback placement included.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReportCounts {
    /// Agents the tree hangs directly under this agent.
    pub direct: usize,
    /// All descendants in the tree (each counted once, even in a cycle).
    pub transitive: usize,
}

/// Nesting counts for every name in `parents` (child -> effective parent),
/// plus every parent named there. Cycle-safe: a depth-first walk with a
/// visited set counts each descendant once and never hangs, and a
/// self-edge is ignored.
#[must_use]
pub fn report_counts(parents: &BTreeMap<String, String>) -> BTreeMap<String, ReportCounts> {
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (child, parent) in parents {
        children.entry(child.clone()).or_default();
        if child != parent {
            children
                .entry(parent.clone())
                .or_default()
                .push(child.clone());
        }
    }
    children
        .iter()
        .map(|(name, direct)| {
            let mut seen: BTreeSet<String> = BTreeSet::new();
            let mut stack: Vec<String> = direct.clone();
            while let Some(next) = stack.pop() {
                if seen.insert(next.clone()) {
                    if let Some(grandchildren) = children.get(&next) {
                        stack.extend(grandchildren.iter().cloned());
                    }
                }
            }
            seen.remove(name);
            (
                name.clone(),
                ReportCounts {
                    direct: direct.len(),
                    transitive: seen.len(),
                },
            )
        })
        .collect()
}

/// The facts one ordering pass reads, gathered fresh from the registry
/// and its discovered bridges; nothing here is stored.
#[derive(Clone, Debug, Default)]
pub struct OrderFacts {
    /// The designated coordinator's current name, when one is designated.
    pub designated: Option<String>,
    /// Agents a discovered chat bridge targets (its `agent_name`).
    pub bridge_targets: BTreeSet<String>,
    /// Agents with an explicit liaison mark (record or profile role
    /// `liaison`, or a liaison profile).
    pub liaison_marked: BTreeSet<String>,
    /// Child -> effective parent, every lifecycle, fallback included.
    pub parents: BTreeMap<String, String>,
    /// Workers with a live chat thread binding (see
    /// [`thread_pinned_agents`]).
    pub thread_pinned: BTreeSet<String>,
    /// Journal-bearing bridges discovery could not judge (#3085), a
    /// complete archive a claim still names included. Their targets
    /// and bindings rank nobody, and a surface that reports order
    /// names them unchecked rather than skipping them in silence.
    pub unchecked_bridges: Vec<String>,
}

/// The journal evidence in `evidence`, as unchecked bridge rows.
#[must_use]
pub fn unchecked_journal_bridges(
    evidence: &[crate::chat_lookup::DiscoveryEvidence],
) -> Vec<String> {
    evidence
        .iter()
        .filter(|item| {
            matches!(
                item.code,
                "deregistered" | "deregistration_incomplete" | "deregistration_unreadable"
            )
        })
        .map(|item| {
            format!(
                "{:?} ({} stage {})",
                item.path,
                item.code,
                item.deregistration_stage.as_deref().unwrap_or("unreadable")
            )
        })
        .collect()
}

/// [`unchecked_journal_bridges`] for one registry's discovery.
#[must_use]
pub(crate) fn journal_unchecked_for_registry(registry: &Path) -> Vec<String> {
    unchecked_journal_bridges(&crate::chat_lookup::discovery_for_registry(registry).evidence)
}

impl OrderFacts {
    /// The ordering class of `name` under `counts`.
    #[must_use]
    pub fn class_for(&self, name: &str, counts: &BTreeMap<String, ReportCounts>) -> u8 {
        if self.designated.as_deref() == Some(name)
            || self.bridge_targets.contains(name)
            || self.liaison_marked.contains(name)
        {
            return CLASS_LEAD;
        }
        if counts.get(name).is_some_and(|count| count.direct > 0) {
            return CLASS_COORDINATOR;
        }
        if self.thread_pinned.contains(name) {
            return CLASS_PINNED;
        }
        CLASS_WORKER
    }

    /// The lead seat of `name` (meaningful only in the lead class).
    #[must_use]
    pub fn seat_for(&self, name: &str) -> u8 {
        if self.bridge_targets.contains(name) {
            SEAT_BRIDGE_TARGET
        } else if self.liaison_marked.contains(name) {
            SEAT_LIAISON_MARKED
        } else {
            SEAT_DESIGNATED
        }
    }

    /// The ordering key of `name` under `counts`. A name the facts do
    /// not know (a record that could not be read) ranks as a worker.
    #[must_use]
    pub fn key_for(&self, name: &str, counts: &BTreeMap<String, ReportCounts>) -> OrderKey {
        let class = self.class_for(name, counts);
        OrderKey {
            class,
            transitive: counts.get(name).map_or(0, |count| count.transitive),
            seat: if class == CLASS_LEAD {
                self.seat_for(name)
            } else {
                0
            },
            name: name.to_owned(),
        }
    }

    /// Report counts of the tree in these facts.
    #[must_use]
    pub fn counts(&self) -> BTreeMap<String, ReportCounts> {
        report_counts(&self.parents)
    }

    /// The ordering key of each of `names`, from one counts pass.
    #[must_use]
    pub fn key_map(&self, names: &[String]) -> BTreeMap<String, OrderKey> {
        let counts = self.counts();
        names
            .iter()
            .map(|name| (name.clone(), self.key_for(name, &counts)))
            .collect()
    }

    /// `names` in canonical order: by ordering key, stable within equal
    /// keys. Idempotent by construction.
    #[must_use]
    pub fn sort_names(&self, names: &[String]) -> Vec<String> {
        let counts = self.counts();
        let mut keyed: Vec<(usize, OrderKey, String)> = names
            .iter()
            .enumerate()
            .map(|(index, name)| (index, self.key_for(name, &counts), name.clone()))
            .collect();
        keyed.sort_by_key(|entry| (entry.1.clone(), entry.0));
        keyed.into_iter().map(|(_, _, name)| name).collect()
    }
}

/// Whether the record/profile marks make a liaison seat: the record's
/// `role`, its launch profile's `role`, or a liaison profile name.
#[must_use]
pub fn liaison_marked(
    profile: Option<&str>,
    profile_role: Option<&str>,
    record_role: Option<&str>,
) -> bool {
    record_role == Some("liaison") || profile_role == Some("liaison") || is_liaison_profile(profile)
}

/// Each launch profile's `role` in `<registry>/profiles.json`, by profile
/// name; empty when the file is absent or unreadable, so ranking falls
/// back to profile names alone.
#[must_use]
pub fn profile_roles(registry: &Path) -> BTreeMap<String, String> {
    let Ok(text) = std::fs::read_to_string(registry.join("profiles.json")) else {
        return BTreeMap::new();
    };
    let Ok(document) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    document["profiles"]
        .as_object()
        .map(|profiles| {
            profiles
                .iter()
                .filter_map(|(name, profile)| {
                    Some((name.clone(), profile["role"].as_str()?.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The agents pinned to a live chat thread: for each bridge state in
/// `states` (the bridges serving this registry, as
/// `chat_lookup::candidates_for_registry` discovers them — callers
/// pass only those states, so a bridge serving another registry
/// pins nobody here), every active binding in its
/// `thread-bindings.json` names one agent. A binding resolves by token
/// through rename/revive edges as the bridge resolves it: the live agent
/// whose token or former tokens hold the binding's `agent_token`. The
/// name fallback applies only to a binding with an empty token: a
/// binding whose token no live agent answers to belongs to an archived
/// generation, and the bridge does not route it to a new agent that
/// reused the name, so it pins nobody. Ended bindings do not pin, and a
/// state with no readable bindings file pins nobody. `agents` is
/// `(name, token, former_tokens)` per live record; archived generations
/// are absent, so they pin nobody.
#[must_use]
pub fn thread_pinned_agents(
    states: &[PathBuf],
    agents: &[(String, String, Vec<String>)],
) -> BTreeSet<String> {
    let mut pinned = BTreeSet::new();
    for state in states {
        if crate::chat_runtime::deregister::journal_present(state) {
            continue;
        }
        let Ok(bytes) = std::fs::read(state.join("thread-bindings.json")) else {
            continue;
        };
        let Ok(document) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let Some(bindings) = document["bindings"].as_array() else {
            continue;
        };
        for binding in bindings {
            if binding["state"].as_str() != Some("active") {
                continue;
            }
            let (Some(agent_name), Some(agent_token)) = (
                binding["agent_name"].as_str(),
                binding["agent_token"].as_str(),
            ) else {
                continue;
            };
            let resolved = if agent_token.is_empty() {
                agents.iter().find(|(name, _, _)| name == agent_name)
            } else {
                agents.iter().find(|(_, token, former)| {
                    token == agent_token || former.iter().any(|former| former == agent_token)
                })
            };
            if let Some((name, _, _)) = resolved {
                pinned.insert(name.clone());
            }
        }
    }
    pinned
}

/// The canonical order of `tabs` (`(tab_id, key)`): by ordering key,
/// stable within equal keys (one agent's seat and viewer tabs keep
/// their shown order). Idempotent by construction.
#[must_use]
pub fn canonical_tabs(tabs: &[(String, OrderKey)]) -> Vec<String> {
    let mut indexed: Vec<(usize, &(String, OrderKey))> = tabs.iter().enumerate().collect();
    indexed.sort_by_key(|(index, entry)| (entry.1.clone(), *index));
    indexed
        .into_iter()
        .map(|(_, (tab, _))| tab.clone())
        .collect()
}

/// List `workspace`'s tab IDs in shown order through the Herdr socket.
///
/// # Errors
///
/// The socket cannot be reached or Herdr refused the request.
pub fn list_tabs(socket: &Path, workspace: &str) -> Result<Vec<String>, String> {
    let listed = request(socket, "tab.list", json!({"workspace_id": workspace}))?;
    Ok(listed["tabs"]
        .as_array()
        .ok_or("tab.list: the reply lists no tabs")?
        .iter()
        .filter(|entry| entry["workspace_id"] == json!(workspace))
        .filter_map(|entry| Some(entry["tab_id"].as_str()?.to_owned()))
        .collect())
}

/// Move `tab` to `index` through the Herdr socket.
///
/// # Errors
///
/// The socket cannot be reached or Herdr refused the request.
pub fn move_tab(socket: &Path, tab: &str, index: usize) -> Result<(), String> {
    request(
        socket,
        "tab.move",
        json!({"tab_id": tab, "insert_index": index}),
    )?;
    Ok(())
}

/// Canonicalise `workspace`'s tab order under the ordering keys in
/// `keys` (tabs absent from `keys` rank unmanaged) through the Herdr
/// socket at `socket`, so `tab` ends at its true canonical index
/// ([`canonical_index`]): one `tab.list`, then the hygiene move loop
/// over the canonical order — each misplaced tab moves once, tracked
/// locally, with no re-read. A single move of `tab` alone cannot reach
/// the canonical index when a tab it outranks sits before a tab that
/// outranks it, so bring-forward canonicalises the workspace, as the
/// hygiene pass does. Returns the index `tab` ends at when its place
/// changed, or `None` when it has no key, is not in the workspace, or
/// was already at its canonical index.
///
/// # Errors
///
/// The socket cannot be reached or Herdr refused a request.
pub fn bring_forward(
    socket: &Path,
    workspace: &str,
    tab: &str,
    keys: &BTreeMap<String, OrderKey>,
) -> Result<Option<usize>, String> {
    let listed = request(socket, "tab.list", json!({"workspace_id": workspace}))?;
    // The reply lists the tabs in the order the workspace shows them, the order `insert_index`
    // counts in; a tab's `number` is its creation number, not its place.
    let order: Vec<String> = listed["tabs"]
        .as_array()
        .ok_or("tab.list: the reply lists no tabs")?
        .iter()
        .filter(|entry| entry["workspace_id"] == json!(workspace))
        .filter_map(|entry| Some(entry["tab_id"].as_str()?.to_owned()))
        .collect();
    let Some(index) = canonical_index(&order, tab, keys) else {
        return Ok(None);
    };
    let entries: Vec<(String, OrderKey)> = order
        .iter()
        .map(|candidate| {
            (
                candidate.clone(),
                keys.get(candidate)
                    .cloned()
                    .unwrap_or_else(|| unmanaged_key("")),
            )
        })
        .collect();
    let desired = canonical_tabs(&entries);
    let shown_at = order
        .iter()
        .position(|candidate| candidate == tab)
        .expect("a tab with a canonical index is in the shown order");
    let mut current = order;
    let mut tab_moved = false;
    for (place, candidate) in desired.iter().enumerate() {
        if current.get(place) != Some(candidate) {
            request(
                socket,
                "tab.move",
                json!({"tab_id": candidate, "insert_index": place}),
            )?;
            tab_moved |= candidate == tab;
            let at = current
                .iter()
                .position(|shown| shown == candidate)
                .expect("a desired tab is in the shown order");
            let candidate = current.remove(at);
            current.insert(place, candidate);
        }
    }
    Ok((tab_moved || shown_at != index).then_some(index))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn only_a_compiled_program_counts_as_a_herdr_outside_a_pane() {
        let directory =
            std::env::temp_dir().join(format!("agentctl-tab-order-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let script = directory.join("herdr");
        std::fs::write(&script, "#!/bin/sh\necho fake\n").unwrap();
        assert!(!is_compiled(&script));
        assert!(is_compiled(&std::env::current_exe().unwrap()));
        assert_eq!(resolve(&script), Some(script.clone()));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    fn make_facts(
        designated: Option<&str>,
        bridge: &[&str],
        marked: &[&str],
        parents: &[(&str, &str)],
        pinned: &[&str],
    ) -> OrderFacts {
        OrderFacts {
            designated: designated.map(str::to_owned),
            bridge_targets: bridge.iter().map(|name| (*name).to_owned()).collect(),
            liaison_marked: marked.iter().map(|name| (*name).to_owned()).collect(),
            parents: parents
                .iter()
                .map(|(child, parent)| ((*child).to_owned(), (*parent).to_owned()))
                .collect(),
            thread_pinned: pinned.iter().map(|name| (*name).to_owned()).collect(),
            unchecked_bridges: Vec::new(),
        }
    }

    fn key(class: u8, transitive: usize, seat: u8, name: &str) -> OrderKey {
        OrderKey {
            class,
            transitive,
            seat,
            name: name.to_owned(),
        }
    }

    #[test]
    fn canonical_tabs_put_lead_coordinators_pinned_workers_then_unmanaged() {
        let entries = vec![
            ("t3".to_owned(), unmanaged_key("shell")),
            ("t2".to_owned(), key(CLASS_WORKER, 0, 0, "worker-b")),
            ("t1".to_owned(), key(CLASS_COORDINATOR, 2, 0, "coord")),
            ("t4".to_owned(), key(CLASS_WORKER, 0, 0, "worker-a")),
            ("t5".to_owned(), key(CLASS_PINNED, 0, 0, "pinned-a")),
            ("t6".to_owned(), key(CLASS_LEAD, 0, SEAT_DESIGNATED, "lead")),
        ];
        let want = tabs(&["t6", "t1", "t5", "t4", "t2", "t3"]);
        assert_eq!(canonical_tabs(&entries), want);
        // Applying the canonical order twice changes nothing.
        let ordered = canonical_tabs(&entries)
            .into_iter()
            .map(|tab| entries.iter().find(|entry| entry.0 == tab).unwrap().clone())
            .collect::<Vec<_>>();
        assert_eq!(
            canonical_tabs(&ordered),
            want,
            "canonical order is idempotent"
        );
    }

    #[test]
    fn liaison_profiles_are_named_liaison_or_end_in_it() {
        assert!(is_liaison_profile(Some("liaison")));
        assert!(is_liaison_profile(Some("team-liaison")));
        assert!(!is_liaison_profile(Some("coordinator")));
        assert!(!is_liaison_profile(None));
        // Each explicit mark on its own makes a liaison seat.
        for (profile, profile_role, record_role) in [
            (Some("worker"), Some("liaison"), None),
            (Some("worker"), None, Some("liaison")),
            (Some("liaison"), None, None),
            (Some("team-liaison"), None, None),
        ] {
            assert!(
                liaison_marked(profile, profile_role, record_role),
                "profile={profile:?} profile_role={profile_role:?} record_role={record_role:?}"
            );
        }
        assert!(!liaison_marked(
            Some("coordinator"),
            Some("coordinator"),
            None
        ));
        assert!(!liaison_marked(Some("worker"), None, Some("worker")));
    }

    #[test]
    fn the_lead_stands_above_a_subcoord_with_more_reports() {
        // The designated lead has one report; the subcoord has five. The
        // lead class stays top regardless of counts.
        let facts = make_facts(
            Some("lead"),
            &[],
            &[],
            &[
                ("only", "lead"),
                ("s1", "sub"),
                ("s2", "sub"),
                ("s3", "sub"),
                ("s4", "sub"),
                ("s5", "sub"),
            ],
            &[],
        );
        let counts = facts.counts();
        assert_eq!(facts.class_for("lead", &counts), CLASS_LEAD);
        assert_eq!(facts.class_for("sub", &counts), CLASS_COORDINATOR);
        let order = facts.sort_names(&tabs(&["sub", "s3", "lead", "only", "s1"]));
        assert_eq!(order, tabs(&["lead", "sub", "only", "s1", "s3"]));
    }

    #[test]
    fn subcoords_order_by_transitive_count_descending_deeper_beats_shallower() {
        // `deep` has one direct report but a chain of three below it;
        // `wide` has two direct reports and nothing below them. The
        // deeper tree wins on transitive count.
        let facts = make_facts(
            None,
            &[],
            &[],
            &[
                ("a1", "deep"),
                ("a2", "a1"),
                ("a3", "a2"),
                ("b1", "wide"),
                ("b2", "wide"),
            ],
            &[],
        );
        let counts = facts.counts();
        assert_eq!(
            counts["deep"],
            ReportCounts {
                direct: 1,
                transitive: 3
            }
        );
        assert_eq!(
            counts["wide"],
            ReportCounts {
                direct: 2,
                transitive: 2
            }
        );
        // `a1` is itself a coordinator with transitive count 2, tying
        // `wide` and winning the name tie-break.
        let order = facts.sort_names(&tabs(&["wide", "b2", "deep", "a2", "b1", "a1", "a3"]));
        assert_eq!(order, tabs(&["deep", "a1", "wide", "a2", "a3", "b1", "b2"]));
    }

    #[test]
    fn the_designated_lead_stays_top_when_another_coordinator_has_more_direct_but_fewer_transitive()
    {
        // `wide` has more direct reports (3) than the lead (1) but fewer
        // transitive reports (3 against the lead's 4 through `sub`).
        let facts = make_facts(
            Some("lead"),
            &[],
            &[],
            &[
                ("sub", "lead"),
                ("s1", "sub"),
                ("s2", "sub"),
                ("s3", "sub"),
                ("w1", "wide"),
                ("w2", "wide"),
                ("w3", "wide"),
            ],
            &[],
        );
        let counts = facts.counts();
        assert_eq!(counts["lead"].direct, 1);
        assert_eq!(counts["lead"].transitive, 4);
        assert_eq!(counts["wide"].direct, 3);
        assert_eq!(counts["wide"].transitive, 3);
        let order = facts.sort_names(&tabs(&[
            "w2", "wide", "s1", "lead", "w1", "sub", "s3", "w3", "s2",
        ]));
        assert_eq!(
            order,
            tabs(&["lead", "sub", "wide", "s1", "s2", "s3", "w1", "w2", "w3"])
        );
    }

    #[test]
    fn equal_counts_tie_break_by_name_ascending() {
        // Two coordinators with one report each: the named tie-break is
        // agent name ascending, so `alpha` precedes `zeta`.
        let facts = make_facts(
            None,
            &[],
            &[],
            &[("leaf-a", "alpha"), ("leaf-z", "zeta")],
            &[],
        );
        let order = facts.sort_names(&tabs(&["zeta", "leaf-z", "alpha", "leaf-a"]));
        assert_eq!(order, tabs(&["alpha", "zeta", "leaf-a", "leaf-z"]));
        // Pinned and worker classes tie-break by name ascending too.
        let facts = make_facts(None, &[], &[], &[], &["pinned-z", "pinned-a"]);
        let order = facts.sort_names(&tabs(&["worker-b", "pinned-z", "worker-a", "pinned-a"]));
        assert_eq!(
            order,
            tabs(&["pinned-a", "pinned-z", "worker-a", "worker-b"])
        );
    }

    #[test]
    fn a_thread_pinned_worker_comes_before_an_unpinned_worker() {
        let facts = make_facts(None, &[], &[], &[("leaf", "boss")], &["pinned-one", "boss"]);
        let counts = facts.counts();
        assert_eq!(facts.class_for("pinned-one", &counts), CLASS_PINNED);
        // A binding never demotes a coordinator: `boss` has a report, so
        // it ranks as a coordinator, not as pinned.
        assert_eq!(facts.class_for("boss", &counts), CLASS_COORDINATOR);
        let order = facts.sort_names(&tabs(&["aardvark", "pinned-one", "boss", "leaf"]));
        assert_eq!(order, tabs(&["boss", "pinned-one", "aardvark", "leaf"]));
    }

    #[test]
    fn an_agent_with_no_reports_ranks_as_a_worker_whatever_its_profile() {
        // #2950: a coordinator profile or role mark no longer ranks an
        // agent; with zero reports it is pinned or worker by binding.
        // (The profile itself never reaches the facts as a coordinator
        // mark; only liaison marks do.)
        let facts = make_facts(Some("lead"), &[], &[], &[], &[]);
        let counts = facts.counts();
        assert_eq!(facts.class_for("helper", &counts), CLASS_WORKER);
        let facts = make_facts(Some("lead"), &[], &[], &[], &["helper"]);
        assert_eq!(facts.class_for("helper", &counts), CLASS_PINNED);
    }

    #[test]
    fn a_cycle_in_managed_by_does_not_hang() {
        let facts = make_facts(None, &[], &[], &[("a", "b"), ("b", "a"), ("c", "a")], &[]);
        let counts = facts.counts();
        assert_eq!(counts["a"].transitive, 2);
        assert_eq!(counts["b"].transitive, 2);
        let order = facts.sort_names(&tabs(&["c", "b", "a"]));
        assert_eq!(order, tabs(&["a", "b", "c"]));
    }

    #[test]
    fn a_bridge_target_liaison_comes_first_at_equal_counts() {
        // #1004 preserved inside the lead class: the liaison is the
        // bridge target, so by name the designated coordinator would
        // sort first, but at equal report counts the owner-facing seat
        // wins. The designated coordinator's viewer tab ranks as the
        // coordinator, second.
        let facts = make_facts(Some("coordb"), &["liaison"], &[], &[], &[]);
        let keys = facts.key_map(&tabs(&["lane-b", "coordb", "lane-a", "liaison"]));
        let shuffled = vec![
            ("t-lane-b".to_owned(), keys["lane-b"].clone()),
            ("t-coord-view".to_owned(), keys["coordb"].clone()),
            ("t-lane-a".to_owned(), keys["lane-a"].clone()),
            ("t-liaison".to_owned(), keys["liaison"].clone()),
            ("t-shell".to_owned(), unmanaged_key("shell")),
        ];
        let want = tabs(&[
            "t-liaison",
            "t-coord-view",
            "t-lane-a",
            "t-lane-b",
            "t-shell",
        ]);
        assert_eq!(canonical_tabs(&shuffled), want);
        let ordered = canonical_tabs(&shuffled)
            .into_iter()
            .map(|tab| {
                shuffled
                    .iter()
                    .find(|entry| entry.0 == tab)
                    .unwrap()
                    .clone()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            canonical_tabs(&ordered),
            want,
            "canonical order is idempotent"
        );
        // List order on the same fixture matches tab order.
        assert_eq!(
            facts.sort_names(&tabs(&["lane-b", "coordb", "lane-a", "liaison"])),
            tabs(&["liaison", "coordb", "lane-a", "lane-b"])
        );
    }

    #[test]
    fn lead_members_order_by_transitive_count_then_seat() {
        // The designated coordinator manages three lanes; the bridge
        // liaison manages none. Counts govern inside the lead class, so
        // the coordinator leads; with the counts swapped the liaison
        // leads.
        let facts = make_facts(
            Some("coordb"),
            &["liaison"],
            &[],
            &[("l1", "coordb"), ("l2", "coordb"), ("l3", "coordb")],
            &[],
        );
        assert_eq!(
            facts.sort_names(&tabs(&["liaison", "l2", "coordb", "l1", "l3"])),
            tabs(&["coordb", "liaison", "l1", "l2", "l3"])
        );
        let facts = make_facts(
            Some("coordb"),
            &["liaison"],
            &[],
            &[("l1", "liaison"), ("l2", "liaison"), ("l3", "liaison")],
            &[],
        );
        assert_eq!(
            facts.sort_names(&tabs(&["coordb", "l2", "liaison", "l1", "l3"])),
            tabs(&["liaison", "coordb", "l1", "l2", "l3"])
        );
    }

    #[test]
    fn an_ended_binding_does_not_pin_and_a_live_one_resolves_by_token() {
        let directory =
            std::env::temp_dir().join(format!("agentctl-bindings-{}", std::process::id()));
        let state = directory.join("slack");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join("thread-bindings.json"),
            json!({"schema": "agentctl-chat-bindings/v1", "bindings": [
                {"channel_id": "c1", "thread_id": "t1", "agent_name": "old-name",
                 "agent_token": "t-before-rename", "root_message_id": "m1",
                 "opened_at_millis": 1, "state": "active",
                 "parent_notice_id": "chat-bind-1", "parent_notified": true},
                {"channel_id": "c1", "thread_id": "t2", "agent_name": "ended-one",
                 "agent_token": "t-ended", "root_message_id": "m2",
                 "opened_at_millis": 2, "state": "ended", "ended_reason": "agent-stopped",
                 "parent_notice_id": "chat-bind-2", "parent_notified": true},
                {"channel_id": "c1", "thread_id": "t3", "agent_name": "gone",
                 "agent_token": "t-gone", "root_message_id": "m3",
                 "opened_at_millis": 3, "state": "active",
                 "parent_notice_id": "chat-bind-3", "parent_notified": true},
                {"channel_id": "c1", "thread_id": "t4", "agent_name": "reused",
                 "agent_token": "t-archived-generation", "root_message_id": "m4",
                 "opened_at_millis": 4, "state": "active",
                 "parent_notice_id": "chat-bind-4", "parent_notified": true},
                {"channel_id": "c1", "thread_id": "t5", "agent_name": "plain",
                 "agent_token": "", "root_message_id": "m5",
                 "opened_at_millis": 5, "state": "active",
                 "parent_notice_id": "chat-bind-5", "parent_notified": true},
            ]})
            .to_string(),
        )
        .unwrap();
        let agents = vec![
            (
                "renamed".to_owned(),
                "t-after-rename".to_owned(),
                vec!["t-before-rename".to_owned()],
            ),
            ("ended-one".to_owned(), "t-ended".to_owned(), Vec::new()),
            ("plain".to_owned(), "t-plain".to_owned(), Vec::new()),
            // A new generation reusing an archived agent's name: the
            // archived generation's binding must not pin it.
            (
                "reused".to_owned(),
                "t-new-generation".to_owned(),
                Vec::new(),
            ),
        ];
        let pinned = thread_pinned_agents(std::slice::from_ref(&state), &agents);
        // The active binding follows the rename by token; the ended
        // binding pins nobody; the archived agent's binding pins nobody;
        // the reused name is not pinned by the archived generation's
        // binding (its token matches no live agent); only the
        // empty-token binding resolves by name.
        assert_eq!(
            pinned,
            BTreeSet::from(["plain".to_owned(), "renamed".to_owned()])
        );
        // A state with no bindings file pins nobody.
        assert!(thread_pinned_agents(&[directory.join("absent")], &agents).is_empty());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn an_explicit_liaison_without_a_bridge_still_leads_at_equal_counts() {
        // A marked liaison seat is lead class, ahead of the designated
        // coordinator at equal counts, and a bridge target's seat
        // outranks the mark.
        let facts = make_facts(Some("coordb"), &[], &["liaison"], &[], &[]);
        let counts = facts.counts();
        assert_eq!(facts.class_for("liaison", &counts), CLASS_LEAD);
        assert_eq!(facts.seat_for("liaison"), SEAT_LIAISON_MARKED);
        assert_eq!(facts.seat_for("coordb"), SEAT_DESIGNATED);
        assert_eq!(
            facts.sort_names(&tabs(&["coordb", "liaison"])),
            tabs(&["liaison", "coordb"])
        );
        let facts = make_facts(Some("coordb"), &["other"], &["liaison"], &[], &[]);
        assert_eq!(facts.seat_for("other"), SEAT_BRIDGE_TARGET);
        assert_eq!(
            facts.sort_names(&tabs(&["liaison", "coordb", "other"])),
            tabs(&["other", "liaison", "coordb"])
        );
    }

    #[test]
    fn without_a_bridge_or_liaison_the_designated_coordinator_leads() {
        let facts = make_facts(Some("coordb"), &[], &[], &[("lane-a", "helper")], &[]);
        let counts = facts.counts();
        assert_eq!(facts.class_for("coordb", &counts), CLASS_LEAD);
        // `helper` ranks as a coordinator only because `lane-a` reports
        // to it; a coordinator-hands mark alone would not rank it.
        assert_eq!(facts.class_for("helper", &counts), CLASS_COORDINATOR);
        assert_eq!(
            facts.sort_names(&tabs(&["lane-a", "helper", "coordb"])),
            tabs(&["coordb", "helper", "lane-a"])
        );
    }

    type SharedTabs = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// A stateful fake Herdr socket: `tab.list` answers the current order and
    /// `tab.move` applies the move, recording each moved tab.
    fn stateful_herdr(
        path: &Path,
        workspace: &str,
        initial: &[&str],
        connections: usize,
    ) -> (SharedTabs, SharedTabs, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::{Arc, Mutex};
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        let order = Arc::new(Mutex::new(tabs(initial)));
        let moves = Arc::new(Mutex::new(Vec::new()));
        let (seen_order, seen_moves) = (Arc::clone(&order), Arc::clone(&moves));
        let workspace = workspace.to_owned();
        let server = std::thread::spawn(move || {
            for _ in 0..connections {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["method"].as_str() {
                    Some("tab.list") => {
                        let listed: Vec<Value> = seen_order
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|tab| json!({"tab_id": tab, "workspace_id": workspace}))
                            .collect();
                        json!({"tabs": listed})
                    }
                    Some("tab.move") => {
                        let tab = request["params"]["tab_id"].as_str().unwrap().to_owned();
                        let index = request["params"]["insert_index"].as_u64().unwrap() as usize;
                        let mut order = seen_order.lock().unwrap();
                        order.retain(|candidate| candidate != &tab);
                        let at = index.min(order.len());
                        order.insert(at, tab.clone());
                        seen_moves.lock().unwrap().push(tab);
                        json!({})
                    }
                    _ => json!({}),
                };
                let mut reply =
                    serde_json::to_vec(&json!({"id": request["id"], "result": result})).unwrap();
                reply.push(b'\n');
                (&stream).write_all(&reply).unwrap();
            }
        });
        (order, moves, server)
    }

    #[test]
    fn a_fake_herdr_pass_puts_the_liaison_first_and_then_moves_nothing() {
        // #1004: liaison (coordinator profile, bridge target) + designated
        // coordinator + two lanes, shuffled; the hygiene move loop must reach
        // liaison, coordinator, lanes by name, and a second pass must move
        // nothing.
        let directory =
            std::env::temp_dir().join(format!("agentctl-liaison-herdr-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let socket = directory.join("herdr.sock");
        let facts = make_facts(Some("coordb"), &["liaison"], &[], &[], &[]);
        let keys = facts.key_map(&tabs(&["lane-b", "coordb", "lane-a", "liaison"]));
        let entries: Vec<(String, OrderKey)> = vec![
            ("t-lane-b".to_owned(), keys["lane-b"].clone()),
            ("t-coord".to_owned(), keys["coordb"].clone()),
            ("t-lane-a".to_owned(), keys["lane-a"].clone()),
            ("t-liaison".to_owned(), keys["liaison"].clone()),
        ];
        // Pass one: one list plus three moves. Pass two: one list, no moves.
        let (order, moves, server) = stateful_herdr(
            &socket,
            "w1",
            &["t-lane-b", "t-coord", "t-lane-a", "t-liaison"],
            5,
        );
        for _ in 0..2 {
            let current = list_tabs(&socket, "w1").unwrap();
            let by_tab: BTreeMap<String, (String, OrderKey)> = entries
                .iter()
                .map(|entry| (entry.0.clone(), entry.clone()))
                .collect();
            let listed: Vec<(String, OrderKey)> =
                current.iter().map(|tab| by_tab[tab].clone()).collect();
            let desired = canonical_tabs(&listed);
            let mut applied = current.clone();
            for (index, tab) in desired.iter().enumerate() {
                if applied.get(index) != Some(tab) {
                    move_tab(&socket, tab, index).unwrap();
                    applied.retain(|candidate| candidate != tab);
                    applied.insert(index, tab.clone());
                }
            }
            assert_eq!(applied, desired);
        }
        server.join().unwrap();
        assert_eq!(
            *order.lock().unwrap(),
            tabs(&["t-liaison", "t-coord", "t-lane-a", "t-lane-b"])
        );
        assert_eq!(
            moves.lock().unwrap().len(),
            3,
            "the second pass moved nothing"
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_tab_moves_to_its_canonical_index() {
        // c1, c2 and me are coordinators with equal counts (name order
        // c1, c2, me); w1 is a worker.
        let keys: BTreeMap<String, OrderKey> = [
            ("c1", key(CLASS_COORDINATOR, 1, 0, "c1")),
            ("c2", key(CLASS_COORDINATOR, 1, 0, "c2")),
            ("me", key(CLASS_COORDINATOR, 1, 0, "me")),
            ("w1", key(CLASS_WORKER, 0, 0, "w1")),
        ]
        .into_iter()
        .map(|(tab, key)| (tab.to_owned(), key))
        .collect();
        // The true canonical index: its place in the canonical order
        // c1, c2, me, w1 — even when a worker precedes an outranker
        // (c2), where no single move of `me` alone reaches it.
        assert_eq!(
            canonical_index(&tabs(&["c1", "w1", "me"]), "me", &keys),
            Some(1)
        );
        assert_eq!(canonical_index(&tabs(&["w1", "me"]), "me", &keys), Some(0));
        assert_eq!(canonical_index(&tabs(&["me", "c1"]), "me", &keys), Some(1));
        assert_eq!(
            canonical_index(&tabs(&["c1", "w1", "c2", "me"]), "me", &keys),
            Some(2)
        );
        assert_eq!(canonical_index(&tabs(&["me", "w1"]), "me", &keys), Some(0));
        assert_eq!(
            canonical_index(&tabs(&["c1", "c2", "me"]), "me", &keys),
            Some(2)
        );
        // Not in the workspace, or with no key: no index.
        assert_eq!(canonical_index(&tabs(&["c1", "w1"]), "me", &keys), None);
        assert_eq!(
            canonical_index(&tabs(&["c1", "other"]), "other", &keys),
            None
        );
    }

    #[test]
    fn bring_forward_moves_a_subcoord_tab_to_its_canonical_index() {
        let directory =
            std::env::temp_dir().join(format!("agentctl-bring-forward-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let socket = directory.join("herdr.sock");
        let facts = make_facts(Some("lead"), &[], &[], &[("leaf", "sub")], &[]);
        let names = tabs(&["lead", "sub", "leaf", "worker-a"]);
        let by_name = facts.key_map(&names);
        let keys: BTreeMap<String, OrderKey> = names
            .iter()
            .map(|name| (format!("t-{name}"), by_name[name].clone()))
            .collect();
        // One list plus three moves canonicalise the workspace (lead,
        // subcoord, workers by name); a second bring-forward lists and
        // moves nothing.
        let (order, moves, server) = stateful_herdr(
            &socket,
            "w1",
            &["t-worker-a", "t-sub", "t-lead", "t-leaf"],
            5,
        );
        let moved = bring_forward(&socket, "w1", "t-sub", &keys).unwrap();
        assert_eq!(moved, Some(1), "the subcoord's canonical index");
        assert_eq!(
            bring_forward(&socket, "w1", "t-sub", &keys).unwrap(),
            None,
            "already at its canonical index"
        );
        server.join().unwrap();
        assert_eq!(
            *order.lock().unwrap(),
            tabs(&["t-lead", "t-sub", "t-leaf", "t-worker-a"])
        );
        assert_eq!(
            moves.lock().unwrap().len(),
            3,
            "the second bring-forward moved nothing"
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
