//! The exported-outputs channel, as this design needs it (design section 8). The interface is a
//! proposal awaiting the outputs owner: one synchronous export-then-verify call with three
//! answers, a stable operation id per incarnation, and a `status` for reconciliation. There is
//! no `Lost` answer, because a vanished node cannot receive one.

use super::census::{ChannelHolds, Owner};
use super::types::Secs;
use std::collections::BTreeMap;

/// One declared object the reaper reads off the node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExportObject {
    /// Its name.
    pub(crate) name: String,
    /// Its size.
    pub(crate) bytes: u64,
    /// Its digest.
    pub(crate) sha256: String,
}

/// The rescue a clean-or-dirty checkout contributes: present, or proven empty.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RescueRecord {
    /// A bundle of unpushed commits, a `stash create` commit and an untracked archive.
    Bundle {
        /// Object name.
        name: String,
        /// Size.
        bytes: u64,
        /// Digest.
        sha256: String,
    },
    /// Nothing unpushed or uncommitted: HEAD, the upstream comparison and a clean status.
    Empty {
        /// HEAD.
        head: String,
        /// The upstream compared against.
        upstream: String,
    },
}

/// One export attempt. The operation id is stable across attempts; the deadline is per attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExportRequest {
    /// One per incarnation.
    pub(crate) operation_id: String,
    /// The identity that survives the machine.
    pub(crate) owner: Owner,
    /// The commit the lane produced.
    pub(crate) commit: String,
    /// The slot root the declared outputs are under.
    pub(crate) slot_root: String,
    /// How long the exported objects are kept, fixed at declaration for the incarnation.
    pub(crate) retention_expires: Secs,
    /// This attempt's deadline. Not part of the frame: a retry after a vanished node must not
    /// inherit a dead one.
    pub(crate) deadline: Secs,
    /// The node's clock at the attempt.
    pub(crate) node_now: Secs,
    /// When the narrow credential stops working.
    pub(crate) credential_expires: Secs,
    /// The declared objects.
    pub(crate) objects: Vec<ExportObject>,
    /// The rescue; `None` means the reaper could not make one.
    pub(crate) rescue: Option<RescueRecord>,
}

/// What a retry under one operation id must repeat exactly. The rescue's content and the
/// deadline are not part of it, so a retry can supply the bundle or the empty-rescue proof the
/// first attempt lacked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Frame {
    owner: String,
    commit: String,
    slot_root: String,
    retention_expires: Secs,
    declared: Vec<String>,
}

impl ExportRequest {
    /// The frame this request asserts.
    pub(crate) fn frame(&self) -> Frame {
        let mut declared: Vec<String> = self.objects.iter().map(|o| o.name.clone()).collect();
        declared.sort();
        Frame {
            owner: self.owner.agent.clone(),
            commit: self.commit.clone(),
            slot_root: self.slot_root.clone(),
            retention_expires: self.retention_expires,
            declared,
        }
    }
}

/// What the channel holds for one object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Receipt {
    /// Its name.
    pub(crate) name: String,
    /// Its digest.
    pub(crate) sha256: String,
    /// Where it went.
    pub(crate) destination: String,
}

/// The channel's three answers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ExportAnswer {
    /// Every declared object, and the rescue, is held.
    Exported {
        /// Receipts for all of them.
        objects: Vec<Receipt>,
    },
    /// Nothing was taken.
    Refused {
        /// A request-level reason (`operation-frame-mismatch`, `slot-root-missing`,
        /// `rescue-missing`), when the whole request was refused.
        reason: Option<String>,
        /// What was refused and why.
        objects: Vec<(String, String)>,
    },
    /// Some objects are held and some are not.
    Partial {
        /// Held.
        exported: Vec<Receipt>,
        /// Not held, with the reason.
        remaining: Vec<(String, String)>,
    },
}

/// The outputs channel.
pub(crate) trait OutputsChannel {
    /// Export, idempotently by operation id.
    fn export_and_verify(&mut self, request: &ExportRequest) -> ExportAnswer;
    /// What the channel holds for an operation, for the coordinator's reconciliation after the
    /// node is gone.
    fn status(&self, operation_id: &str) -> ChannelHolds;
}

/// An in-memory channel with programmable behaviour. It enforces credential expiry, since a fake
/// that did not could pass a retry after the horizon that the real contract would fail.
#[derive(Debug, Default)]
pub(crate) struct FakeChannel {
    held: BTreeMap<String, Vec<Receipt>>,
    declared: BTreeMap<String, usize>,
    frames: BTreeMap<String, Frame>,
    /// Bytes accepted so far, charged against `quota_bytes`.
    pub(crate) accepted_bytes: u64,
    /// A salvage quota, when set.
    pub(crate) quota_bytes: Option<u64>,
    /// Refuse everything with this reason.
    pub(crate) refuse_all: Option<String>,
    /// Stop taking objects after this many land in one attempt (a crash or a flaky link).
    pub(crate) stop_after: Option<usize>,
    /// How many objects have landed, counting each name once per operation.
    pub(crate) puts: u32,
    /// How many export calls were made.
    pub(crate) calls: u32,
    /// Every request the channel received, in order.
    pub(crate) requests: Vec<ExportRequest>,
    /// Clocks that move forward by `export_takes` on every call, so an export can be long.
    pub(crate) clocks: Vec<super::clock::ManualClock>,
    /// How long one export call takes on those clocks.
    pub(crate) export_takes: Secs,
}

impl OutputsChannel for FakeChannel {
    fn export_and_verify(&mut self, request: &ExportRequest) -> ExportAnswer {
        self.calls += 1;
        self.requests.push(request.clone());
        for clock in &self.clocks {
            clock.advance(self.export_takes);
        }
        // The first request under an id fixes its frame, even when it landed nothing.
        let frame = request.frame();
        let fixed = self
            .frames
            .entry(request.operation_id.clone())
            .or_insert_with(|| frame.clone());
        if *fixed != frame {
            let mut names = frame.declared.clone();
            names.push("rescue".to_owned());
            return ExportAnswer::Refused {
                reason: Some("operation-frame-mismatch".to_owned()),
                objects: Vec::new(),
            };
        }
        let mut all: Vec<(String, u64, String)> = request
            .objects
            .iter()
            .map(|object| (object.name.clone(), object.bytes, object.sha256.clone()))
            .collect();
        match &request.rescue {
            Some(RescueRecord::Bundle {
                name,
                bytes,
                sha256,
            }) => {
                all.push((name.clone(), *bytes, sha256.clone()));
            }
            Some(RescueRecord::Empty { head, upstream }) => {
                all.push((format!("rescue-empty:{head}:{upstream}"), 0, head.clone()));
            }
            None => {
                return ExportAnswer::Refused {
                    reason: Some("rescue-missing".to_owned()),
                    objects: Vec::new(),
                };
            }
        }
        self.declared
            .insert(request.operation_id.clone(), all.len());
        if let Some(reason) = &self.refuse_all {
            return ExportAnswer::Refused {
                reason: None,
                objects: all
                    .into_iter()
                    .map(|(name, _, _)| (name, reason.clone()))
                    .collect(),
            };
        }
        if request.node_now >= request.credential_expires {
            return ExportAnswer::Refused {
                reason: None,
                objects: all
                    .into_iter()
                    .map(|(name, _, _)| (name, "credential expired".to_owned()))
                    .collect(),
            };
        }
        let held = self.held.entry(request.operation_id.clone()).or_default();
        let mut landed = 0;
        let mut remaining = Vec::new();
        for (name, bytes, sha256) in all {
            if held.iter().any(|receipt| receipt.name == name) {
                continue; // idempotent: an object lands once per operation
            }
            if self.stop_after.is_some_and(|limit| landed >= limit) {
                remaining.push((name, "channel stopped".to_owned()));
                continue;
            }
            if self
                .quota_bytes
                .is_some_and(|quota| self.accepted_bytes + bytes > quota)
            {
                remaining.push((name, "quota".to_owned()));
                continue;
            }
            self.accepted_bytes += bytes;
            self.puts += 1;
            landed += 1;
            held.push(Receipt {
                destination: format!("cold/{}/{}", request.owner.agent, name),
                name,
                sha256,
            });
        }
        let exported = held.clone();
        match (exported.is_empty(), remaining.is_empty()) {
            (_, true) => ExportAnswer::Exported { objects: exported },
            (true, false) => ExportAnswer::Refused {
                reason: None,
                objects: remaining,
            },
            (false, false) => ExportAnswer::Partial {
                exported,
                remaining,
            },
        }
    }

    fn status(&self, operation_id: &str) -> ChannelHolds {
        let held = self.held.get(operation_id).map_or(0, Vec::len);
        let declared = self.declared.get(operation_id).copied().unwrap_or(0);
        match (held, declared) {
            (0, _) => ChannelHolds::Nothing,
            (held, declared) if held >= declared => ChannelHolds::All,
            _ => ChannelHolds::Some,
        }
    }
}
