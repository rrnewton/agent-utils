//! Local filesystem connector: routing, identity, reload durability,
//! and the shared cursor tail over real shard files.

use local_ci_hub::index::Cursor;
use local_ci_hub::store::{
    AckStatus, BatchLine, LocalStore, ReadLimits, RefusalClass, Role, Store,
};
use std::path::PathBuf;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "local-ci-hub-localstore-{}-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0)),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn event(id: &str, team: &str, host: &str, emitted: &str) -> BatchLine {
    BatchLine {
        event_id: id.to_owned(),
        line: format!(
            "{{\"event_id\":\"{id}\",\"event_type\":\"run.result\",\"schema\":\"validate-ledger/v1\",\
             \"emitted_at\":\"{emitted}\",\"team\":\"{team}\",\"host\":\"{host}\",\
             \"producer\":{{\"source\":\"observed\"}},\"commit\":\"{}\",\"outcome\":\"pass\"}}",
            "a".repeat(40)
        ),
    }
}

#[test]
fn append_routes_duplicates_conflicts_and_reload() {
    let dir = temp_root("append");
    let mut store = LocalStore::open("local-1", Role::Local, dir.clone()).unwrap();
    let batch = vec![
        event("e1", "team-a", "host-1", "2026-11-01T00:00:00Z"),
        event("e2", "team-a", "host-1", "2026-11-02T00:00:00Z"),
        event("e3", "team-b", "host-2", "2026-12-01T00:00:00Z"),
    ];
    let acks = store.append(&batch).unwrap();
    assert!(acks.iter().all(|a| a.status == AckStatus::Stored));
    let shard = dir.join("ledger/team-a/host-1/2026-11.jsonl");
    let text = std::fs::read_to_string(&shard).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert!(text.ends_with('\n'));

    // Duplicate and conflict, by exact bytes.
    let acks = store.append(&batch[..1]).unwrap();
    assert_eq!(acks[0].status, AckStatus::Duplicate);
    let mut conflicted = batch[0].clone();
    conflicted.line.push(' ');
    let acks = store.append(std::slice::from_ref(&conflicted)).unwrap();
    assert!(matches!(
        acks[0].status,
        AckStatus::Refused {
            class: RefusalClass::ConflictingEventId,
            ..
        }
    ));

    // Read tail in shard order, then reopen: identity survives reload.
    let page = store
        .read_from(&Cursor::new("local-1", ""), ReadLimits::default())
        .unwrap();
    assert_eq!(page.events.len(), 3);
    assert_eq!(page.events[0].shard, "ledger/team-a/host-1/2026-11.jsonl");
    let mut reopened = LocalStore::open("local-1", Role::Local, dir.clone()).unwrap();
    let acks = reopened.append(&batch[..1]).unwrap();
    assert_eq!(acks[0].status, AckStatus::Duplicate);
    let page = reopened
        .read_from(&page.next_cursor, ReadLimits::default())
        .unwrap();
    assert!(page.events.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unroutable_events_refuse_by_name() {
    let dir = temp_root("route");
    let mut store = LocalStore::open("local-1", Role::Local, dir.clone()).unwrap();
    let bad = BatchLine {
        event_id: "e9".to_owned(),
        line: "{\"event_id\":\"e9\",\"event_type\":\"run.result\"}".to_owned(),
    };
    let acks = store.append(&[bad]).unwrap();
    match &acks[0].status {
        AckStatus::Refused { message, .. } => assert!(message.contains("team"), "{message}"),
        other => panic!("expected refusal, got {other:?}"),
    }
    // Routing fields that would corrupt the shard layout refuse
    // per-event, never panic, and are never acked as stored: a
    // "__" team would make spool names ambiguous, "." is not a
    // usable segment, and the month must be a char-safe YYYY-MM
    // (a multibyte emitted_at must not slice mid-character).
    let cases = [
        event("e10", "a__b", "host-1", "2026-11-01T00:00:00Z"),
        event("e11", "team-a", ".", "2026-11-01T00:00:00Z"),
        event("e12", "team-a", "host-1", "ééééT00:00:00Z"),
        event("e13", "team-a", "host-1", "2026-1x-01T00:00:00Z"),
        // The batch-name ambiguity and traversal shapes, through
        // the LocalStore route_of path (not publish route_key).
        event("e14", "a_", "h", "2026-11-01T00:00:00Z"),
        event("e15", "a", "_h", "2026-11-01T00:00:00Z"),
        event("e16", "../escape", "host-1", "2026-11-01T00:00:00Z"),
    ];
    let acks = store.append(&cases).unwrap();
    for ack in &acks {
        match &ack.status {
            AckStatus::Refused { message, .. } => {
                assert!(message.contains("no usable"), "{}: {message}", ack.event_id)
            }
            other => panic!("{}: expected refusal, got {other:?}", ack.event_id),
        }
    }
    assert!(
        !dir.join("ledger").exists(),
        "no shard was created for unroutable events"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
