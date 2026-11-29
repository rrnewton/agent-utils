//! Wire v1 client conformance against a scripted plugin: hello
//! negotiation, append stored/duplicate/conflicting, head, a read
//! page, and bounded verified fetch (ok + missing).

use local_ci_hub::index::Cursor;
use local_ci_hub::store::{AckStatus, BatchLine, RefusalClass, Role, Store, WireStore};
use std::path::PathBuf;

const PLUGIN: &str = r#"
import sys, json, hashlib, base64
limits = {"max_events_per_append": 2, "max_append_bytes": 67108864,
  "max_events_per_read": 1000, "max_read_bytes": 16777216,
  "max_line_bytes": 67108864, "max_event_line_bytes": 67108864,
  "max_object_bytes": 50331648}
stored = {}
order = []
OBJ = b"hello-object"
OBJ_SHA = hashlib.sha256(OBJ).hexdigest()
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n"); sys.stdout.flush()
for raw in sys.stdin:
    req = json.loads(raw)
    rid, op = req["id"], req["op"]
    if op == "hello":
        if req.get("protocol") != "ci-hub-store-wire/v1":
            send({"id": rid, "ok": False, "class": "version-unsupported", "message": "bad major"})
        else:
            send({"id": rid, "ok": True, "protocol": "ci-hub-store-wire/v1",
                  "role": req["role"], "connector": "fixture/1", "limits": limits})
    elif op == "append":
        acks = []
        for ev in req["events"]:
            eid, line = ev["event_id"], ev["line"]
            if eid in stored and stored[eid] == line:
                acks.append({"event_id": eid, "status": "duplicate"})
            elif eid in stored:
                acks.append({"event_id": eid, "status": "refused",
                             "class": "conflicting-event-id", "message": "different bytes"})
            else:
                stored[eid] = line; order.append(eid)
                acks.append({"event_id": eid, "status": "stored"})
        send({"id": rid, "ok": True, "acks": acks})
    elif op == "head":
        import hashlib as h
        body = "".join(stored[e] + "\n" for e in order)
        cur = {"authority": "wire-1", "head": "h1",
               "shards": {"ledger/t/h/2026-11.jsonl": {"offset": len(body.encode()),
               "prefix_sha256": h.sha256(body.encode()).hexdigest()}}}
        send({"id": rid, "ok": True, "cursor": cur})
    elif op == "read_from":
        events = []
        off = 0
        for e in order:
            events.append({"shard": "ledger/t/h/2026-11.jsonl", "offset": off, "line": stored[e]})
            off += len(stored[e].encode()) + 1
        body = "".join(stored[e] + "\n" for e in order)
        cur = {"authority": "wire-1", "head": "h1",
               "shards": {"ledger/t/h/2026-11.jsonl": {"offset": len(body.encode()),
               "prefix_sha256": __import__("hashlib").sha256(body.encode()).hexdigest()}}}
        send({"id": rid, "ok": True, "events": events, "next_cursor": cur, "more": False})
    elif op == "fetch":
        if req["sha256"] != OBJ_SHA:
            send({"id": rid, "ok": False, "class": "object-missing", "message": "nope"})
        elif len(OBJ) > req["max_bytes"]:
            send({"id": rid, "ok": False, "class": "object-too-large", "message": "too big"})
        else:
            send({"id": rid, "ok": True, "phase": "begin", "declared_len": len(OBJ), "sha256": OBJ_SHA})
            send({"id": rid, "phase": "chunk", "data_b64": base64.b64encode(OBJ).decode()})
            send({"id": rid, "phase": "end", "bytes": len(OBJ)})
"#;

fn plugin_path() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("local-ci-hub-wire-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.py");
    std::fs::write(&path, PLUGIN).unwrap();
    path
}

fn lines(ids: &[&str]) -> Vec<BatchLine> {
    ids.iter()
        .map(|id| BatchLine {
            event_id: (*id).to_owned(),
            line: format!("{{\"event_id\":\"{id}\"}}"),
        })
        .collect()
}

#[test]
fn wire_client_speaks_the_contract() {
    let path = plugin_path();
    let argv = vec!["python3".to_owned(), path.to_string_lossy().into_owned()];
    let mut store = WireStore::spawn("wire-1", Role::Record, &argv).expect("hello negotiates");
    assert_eq!(store.limits().max_events_per_append, 2);

    // Batch of 3 splits at the negotiated bound of 2.
    let acks = store.append(&lines(&["e1", "e2", "e3"])).unwrap();
    assert!(acks.iter().all(|a| a.status == AckStatus::Stored));
    let acks = store.append(&lines(&["e1"])).unwrap();
    assert_eq!(acks[0].status, AckStatus::Duplicate);
    let conflict = vec![BatchLine {
        event_id: "e1".to_owned(),
        line: "{\"event_id\":\"e1\",\"x\":1}".to_owned(),
    }];
    let acks = store.append(&conflict).unwrap();
    assert!(matches!(
        acks[0].status,
        AckStatus::Refused {
            class: RefusalClass::ConflictingEventId,
            ..
        }
    ));

    let head = store.wire_head().unwrap();
    assert_eq!(head.head, "h1");
    let page = store
        .read_page(
            &Cursor::new("wire-1", ""),
            local_ci_hub::store::ReadLimits::default(),
        )
        .unwrap();
    assert_eq!(page.events.len(), 3);
    assert_eq!(page.next_cursor.head, "h1");

    let object = store
        .fetch(
            "21910b9985bc5be25ae5c1092a90745b776b1d9fcc971e1c7e0966ccd125d023",
            1024,
        )
        .expect("fetch verifies");
    assert_eq!(object, b"hello-object");
    let missing = store.fetch(&"0".repeat(64), 1024).unwrap_err();
    assert_eq!(missing.class, RefusalClass::ObjectMissing);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
