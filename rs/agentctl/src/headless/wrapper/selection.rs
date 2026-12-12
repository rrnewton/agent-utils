//! Pure headless delivery selection (#2834 agentctl-delivery-lag, Slice D).
//!
//! The caller hands in live items only, in queue order: dead items are
//! filed before scheduling, so no expired or tombstoned item is a head,
//! backlog, or barrier here, and none takes size capacity. This module
//! reads no file system and no clock. Effective priority and deliver
//! apply everywhere, so an exact child-done notice is normal and
//! turn-boundary in memory only.

use std::collections::HashMap;
use std::path::PathBuf;

use agent_queue::queue;
use serde_json::{Map, Value};

use super::{
    batch_groups, classify, effective_delivers_now, effective_priority_of, is_batchable,
    priority_rank, urgent_rank, ItemClass, Priority,
};

/// One live pending item: its queue path and stored document.
pub(super) type PendingItem = (PathBuf, Map<String, Value>);

/// The fairness counters one scan selects under (#2590), copied from the
/// wrapper so selection itself holds no state.
#[derive(Clone, Copy)]
pub(super) struct SelectionState {
    /// Completed turn boundaries so far.
    pub(super) boundary: u64,
    /// Consecutive boundaries that started no normal input while one waited.
    pub(super) urgent_only_boundaries: u32,
    /// Urgent inputs started mid-turn in the running turn.
    pub(super) turn_mid_urgent_starts: u32,
}

impl SelectionState {
    fn fairness_due(self) -> bool {
        self.urgent_only_boundaries >= 1 || self.turn_mid_urgent_starts >= 3
    }
}

/// What one scan writes: one item alone, or one combined input. A
/// one-item first size group is always [`Selection::Single`], so it keeps
/// single delivery: no `batch_id`, and its text with no added heading.
pub(super) enum Selection {
    /// One item, written alone.
    Single(PendingItem),
    /// One combined input, in reading order, which is also size order.
    /// `mandatory_head` means the first member is the urgent head the
    /// backlog rides: if it dies in the delivery race, nothing from the
    /// group is written and the caller rescans.
    Combined {
        /// The group, head first.
        items: Vec<PendingItem>,
        /// Whether the head must still be live at delivery.
        mandatory_head: bool,
    },
}

/// The ordering facts of one item, computed once per item per scan.
#[derive(Clone, Copy)]
pub(super) struct Facts {
    class: ItemClass,
    priority: Priority,
    now: bool,
    batchable: bool,
}

/// The [`Facts`] of `pending`, in the same queue order.
pub(super) fn facts(pending: &[PendingItem]) -> Vec<Facts> {
    pending
        .iter()
        .map(|(path, document)| {
            let class = classify(path, document);
            Facts {
                class,
                priority: effective_priority_of(class, document),
                now: effective_delivers_now(class, document),
                batchable: is_batchable(path, document),
            }
        })
        .collect()
}

/// Whether the non-owner, non-urgent candidate at `index` would pass an
/// older live item of its own effective priority, a child-done notice
/// included. `facts` is in queue order and live only. Urgent items have
/// no barrier here (#2834 Slice D): a batchable older urgent rides the
/// head's batch or stays in its size tail, and a special one is passed,
/// so no urgent case is left to hold. The owner is exempt.
pub(super) fn overtakes_older(facts: &[Facts], index: usize) -> bool {
    let candidate = facts[index];
    candidate.class != ItemClass::Owner
        && candidate.priority != Priority::Urgent
        && facts[..index]
            .iter()
            .any(|older| older.priority == candidate.priority)
}

/// Idle items in delivery order, from queue order (#2834): owner items
/// first by priority, then peer urgent, watcher urgent, normal (a
/// child-done notice in its queue place), and low, in queue order inside
/// each group.
pub(super) fn idle_order(facts: &[Facts]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..facts.len()).collect();
    order.sort_by_key(|index| {
        let fact = facts[*index];
        match (fact.class, fact.priority) {
            (ItemClass::Owner, _) => (0, priority_rank(fact.priority)),
            (_, Priority::Urgent) => (1 + urgent_rank(fact.class), 0),
            (_, Priority::Normal) => (4, 0),
            (_, Priority::Low) => (5, 0),
        }
    });
    order
}

fn take(pending: Vec<PendingItem>, indices: &[usize]) -> Vec<PendingItem> {
    let mut slots: Vec<Option<PendingItem>> = pending.into_iter().map(Some).collect();
    indices
        .iter()
        .map(|index| slots[*index].take().expect("each index once"))
        .collect()
}

fn single(pending: Vec<PendingItem>, index: usize) -> Selection {
    Selection::Single(
        pending
            .into_iter()
            .nth(index)
            .expect("selected index is pending"),
    )
}

/// The first size group of `items`, under the existing `batch_groups`
/// arithmetic exactly: stop at the first item that does not fit, no
/// skip-to-fit, an oversized first item alone, the tail left pending.
fn first_group(items: Vec<PendingItem>, mandatory_head: bool) -> Option<Selection> {
    let group = batch_groups(items).into_iter().next()?;
    if group.len() == 1 {
        let item = group.into_iter().next().expect("one item");
        return Some(Selection::Single(item));
    }
    Some(Selection::Combined {
        items: group,
        mandatory_head,
    })
}

/// Whether the item at `index` was first seen at least one boundary back.
fn seen_a_boundary_back(
    pending: &[PendingItem],
    index: usize,
    state: SelectionState,
    normal_seen_at: &HashMap<String, u64>,
) -> bool {
    queue::message_id_from_path(&pending[index].0).is_ok_and(|identifier| {
        normal_seen_at
            .get(&identifier)
            .is_some_and(|seen| state.boundary.saturating_sub(*seen) >= 1)
    })
}

/// The no-urgent-head busy loop, unchanged: only effective `now` items
/// are candidates, owner normal and low by priority then queue order,
/// then non-owner normal then low in queue order, a non-owner waiting
/// for an older live item of its own priority. A blocked normal does
/// not stop an eligible low item, a pending turn-boundary urgent blocks
/// nothing, and a normal `now` item carries no backlog. During the
/// special hold every non-owner item is skipped, low included: a low
/// `now` item has no older-normal barrier, so narrowing the hold to
/// urgents would let it jump the aged slash command.
fn now_item(facts: &[Facts], special_hold: bool) -> Option<usize> {
    let mut candidates: Vec<usize> = (0..facts.len())
        .filter(|index| facts[*index].priority != Priority::Urgent && facts[*index].now)
        .collect();
    candidates.sort_by_key(|index| {
        let fact = facts[*index];
        (
            u8::from(fact.class != ItemClass::Owner),
            priority_rank(fact.priority),
        )
    });
    candidates.into_iter().find(|index| {
        !(special_hold && facts[*index].class != ItemClass::Owner)
            && !overtakes_older(facts, *index)
    })
}

/// Busy selection (#2834 Slice D, with the #2590 fairness backstop).
///
/// Fairness is counted in turn boundaries and mid-turn starts, never
/// seconds, and keeps its counters and precedence: a combined mid-turn
/// urgent input counts once, a normal member sets the turn's normal mark
/// without discharging the debt, and only a normal primary discharges
/// it. When fairness is due and no owner urgent `now` item is pending,
/// the oldest aged batchable normal goes alone first, even when an
/// urgent head could have carried it; only the oldest normal may, so a
/// newer one never jumps an older slash command. An owner turn-boundary
/// urgent and an owner normal or low `now` item suppress nothing. When
/// the oldest normal is special instead, non-owner work waits for the
/// boundary and an owner urgent goes strictly alone, carrying neither
/// the held urgents nor any other owner work.
///
/// Otherwise the head is an effective urgent `now` item, owner, peer,
/// then watcher, queue order inside a rank; a turn-boundary urgent is
/// never the head, and a special head (a console slash line, an urgent
/// turnover handoff) goes alone. A batchable head carries bounded
/// backlog in reading order: every other live batchable urgent, `now`
/// or turn-boundary, by rank then queue order, passing a fresh special;
/// then live batchable non-urgent items before the first live special
/// item in queue order, owner by priority, then normal, then low.
/// Nothing non-urgent at or after that special rides, and special
/// urgents never ride. The head is first for size too, so it is always
/// in the first group; a size tail can wait past the running turn,
/// bounded for a normal item by the backstop, while low items and
/// urgent specials have no fairness bound and continuous owner urgent
/// inputs can still delay normal work.
pub(super) fn select_busy(
    pending: Vec<PendingItem>,
    state: SelectionState,
    normal_seen_at: &HashMap<String, u64>,
) -> Option<Selection> {
    let facts = facts(&pending);
    let fairness_due = state.fairness_due();
    let oldest_normal = facts
        .iter()
        .position(|fact| fact.priority == Priority::Normal);
    let owner_urgent_now = facts.iter().position(|fact| {
        fact.class == ItemClass::Owner && fact.priority == Priority::Urgent && fact.now
    });
    if fairness_due && owner_urgent_now.is_none() {
        // Aged is the #2590 test exactly: first seen at least one
        // boundary back, or three mid-turn urgent starts in this turn.
        let aged = oldest_normal.filter(|index| {
            facts[*index].batchable
                && queue::message_id_from_path(&pending[*index].0).is_ok_and(|identifier| {
                    normal_seen_at
                        .get(&identifier)
                        .is_some_and(|seen| state.boundary.saturating_sub(*seen) >= 1)
                        || state.turn_mid_urgent_starts >= 3
                })
        });
        if let Some(index) = aged {
            return Some(single(pending, index));
        }
    }
    // "Aged special" means fairness-due, not seen-age: the three
    // mid-turn urgents hold depends on it, because the slash command
    // was first seen in the running turn.
    let head_special = fairness_due && oldest_normal.is_some_and(|index| !facts[index].batchable);
    if head_special {
        if let Some(index) = owner_urgent_now {
            return Some(single(pending, index));
        }
        return now_item(&facts, true).map(|index| single(pending, index));
    }
    let head = (0..facts.len())
        .filter(|index| facts[*index].priority == Priority::Urgent && facts[*index].now)
        .min_by_key(|index| (urgent_rank(facts[*index].class), *index));
    let Some(head) = head else {
        return now_item(&facts, false).map(|index| single(pending, index));
    };
    if !facts[head].batchable {
        return Some(single(pending, head));
    }
    let mut urgents: Vec<usize> = (0..facts.len())
        .filter(|index| {
            *index != head && facts[*index].priority == Priority::Urgent && facts[*index].batchable
        })
        .collect();
    urgents.sort_by_key(|index| urgent_rank(facts[*index].class));
    let first_special = facts
        .iter()
        .position(|fact| !fact.batchable)
        .unwrap_or(facts.len());
    let non_urgent = |want: &dyn Fn(Facts) -> bool| -> Vec<usize> {
        (0..first_special)
            .filter(|index| facts[*index].priority != Priority::Urgent && want(facts[*index]))
            .collect()
    };
    let mut owner = non_urgent(&|fact| fact.class == ItemClass::Owner);
    owner.sort_by_key(|index| priority_rank(facts[*index].priority));
    let mut order = vec![head];
    order.extend(urgents);
    order.extend(owner);
    order.extend(non_urgent(&|fact| {
        fact.class != ItemClass::Owner && fact.priority == Priority::Normal
    }));
    order.extend(non_urgent(&|fact| {
        fact.class != ItemClass::Owner && fact.priority == Priority::Low
    }));
    first_group(take(pending, &order), true)
}

/// Idle selection, preserved (#2834 decision 9): owner items first, an
/// aged normal special alone before non-owner work (an owner item still
/// beats it, and the batchable delivery-order prefix may carry urgents
/// with it), a special first item alone, otherwise the batchable prefix
/// in delivery order and its first size group. A fresh special can be
/// overtaken by this one batch, by design. Dead filing before selection
/// is the only new idle behaviour.
pub(super) fn select_idle(
    pending: Vec<PendingItem>,
    state: SelectionState,
    normal_seen_at: &HashMap<String, u64>,
) -> Option<Selection> {
    let facts = facts(&pending);
    let order = idle_order(&facts);
    let first = *order.first()?;
    let oldest_normal = facts
        .iter()
        .position(|fact| fact.priority == Priority::Normal);
    if let Some(special) = oldest_normal.filter(|index| {
        !facts[*index].batchable
            && (seen_a_boundary_back(&pending, *index, state, normal_seen_at)
                || state.urgent_only_boundaries >= 1)
            && facts[first].class != ItemClass::Owner
    }) {
        return Some(single(pending, special));
    }
    if !facts[first].batchable {
        return Some(single(pending, first));
    }
    let prefix: Vec<usize> = order
        .into_iter()
        .take_while(|index| facts[*index].batchable)
        .collect();
    first_group(take(pending, &prefix), false)
}
