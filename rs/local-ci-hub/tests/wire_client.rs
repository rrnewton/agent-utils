//! Wire v1 client conformance against a scripted plugin: hello
//! negotiation, append stored/duplicate/conflicting, head, a read
//! page, and bounded verified fetch (ok + missing).

use local_ci_hub::index::Cursor;
use local_ci_hub::store::{AckStatus, BatchLine, RefusalClass, Role, Store, WireStore};
use std::path::PathBuf;
use std::process::Command;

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
    let dir = std::env::temp_dir().join(format!(
        "local-ci-hub-wire-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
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

const PLUGIN_MISBEHAVE: &str = r#"
import sys, json, time, os, signal
mode = sys.argv[1]
if len(sys.argv) > 2 and mode != "sleeperpid":
    with open(sys.argv[2], "w") as fh:
        fh.write(str(os.getpid()))
limits = {"max_events_per_append": 1000, "max_append_bytes": 67108864,
  "max_events_per_read": 1000, "max_read_bytes": 16777216,
  "max_line_bytes": 67108864, "max_event_line_bytes": 67108864,
  "max_object_bytes": 50331648}
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n"); sys.stdout.flush()
if mode == "sleeperpid":
    # Fork a grandchild (from the client's view) that records
    # its own pid and pauses forever; only a process-GROUP kill
    # can reach it — killing the direct child or closing stdin
    # cannot, which is exactly what the Drop test proves.
    req = json.loads(sys.stdin.buffer.readline())
    if os.fork() == 0:
        # Write to a temp name and rename: the pid file must
        # never be visible empty (the parent below only waits
        # for existence before answering hello).
        tmp = f"{sys.argv[2]}.tmp{os.getpid()}"
        with open(tmp, "w") as fh:
            fh.write(str(os.getpid()))
        os.rename(tmp, sys.argv[2])
        signal.pause()
        os._exit(0)
    while not os.path.exists(sys.argv[2]):
        time.sleep(0.01)
    send({"id": req["id"], "ok": True, "protocol": "ci-hub-store-wire/v1",
          "role": req["role"], "connector": "fixture/1", "limits": limits})
    time.sleep(300)
    sys.exit(0)
if mode == "stopreading":
    # Answer hello, then never read again: the client's next big
    # write fills the pipe and must hit its write deadline.
    req = json.loads(sys.stdin.buffer.readline())
    send({"id": req["id"], "ok": True, "protocol": "ci-hub-store-wire/v1",
          "role": req["role"], "connector": "fixture/1", "limits": limits})
    time.sleep(300)
    sys.exit(0)
for raw in sys.stdin:
    req = json.loads(raw)
    rid, op = req["id"], req["op"]
    if op == "hello":
        use = dict(limits, max_line_bytes=2048) if mode == "bigline" else dict(limits, max_line_bytes=10**15) if mode == "hugeflood" else limits
        send({"id": rid, "ok": True, "protocol": "ci-hub-store-wire/v1",
              "role": req["role"], "connector": "fixture/1", "limits": use})
    elif mode == "hugeflood":
        # No newline, far past any sane cap, then park: a capped
        # reader refuses from its buffer bound, an uncapped one
        # would accumulate until its read deadline instead.
        sys.stdout.buffer.write(b"x" * (68 * 1024 * 1024)); sys.stdout.buffer.flush()
        time.sleep(300)
    elif mode == "ackmissing" and op == "append":
        send({"id": rid, "ok": True})
    elif mode == "ackcount" and op == "append":
        send({"id": rid, "ok": True, "acks": []})
    elif mode == "ackid" and op == "append":
        send({"id": rid, "ok": True, "acks": [
            {"event_id": "nope", "status": "stored"}]})
    elif mode == "pagefield" and op == "read_from":
        send({"id": rid, "ok": True, "events": [
            {"shard": "ledger/t/h/2026-11.jsonl", "offset": 0}],
            "next_cursor": {"authority": "wire-1", "head": "h1", "shards": {}}, "more": False})
    elif mode == "pagemore" and op == "read_from":
        send({"id": rid, "ok": True, "events": [],
            "next_cursor": {"authority": "wire-1", "head": "h1", "shards": {}}})
    elif mode == "nocursor":
        send({"id": rid, "ok": True})
    elif mode == "badcursor":
        send({"id": rid, "ok": True, "cursor": {"authority": "wire-1"}})
    elif mode == "badutf8":
        sys.stdout.buffer.write(b"\xff\xfe\n"); sys.stdout.buffer.flush()
    elif mode.startswith("fetch") and op == "fetch":
        sha = req["sha256"]
        if mode == "fetchdeclaredmissing":
            send({"id": rid, "ok": True, "phase": "begin", "sha256": sha})
        elif mode == "fetchbadbegin":
            send({"id": rid, "ok": True, "phase": "chunk", "declared_len": 4, "sha256": sha})
        elif mode == "fetchdeclaredbig":
            send({"id": rid, "ok": True, "phase": "begin", "declared_len": 999999, "sha256": sha})
        elif mode == "fetchphase":
            send({"id": rid, "ok": True, "phase": "begin", "declared_len": 4, "sha256": sha})
            send({"id": rid, "phase": "mystery"})
        elif mode == "fetchmissingdata":
            send({"id": rid, "ok": True, "phase": "begin", "declared_len": 4, "sha256": sha})
            send({"id": rid, "phase": "chunk"})
        elif mode == "fetchempty":
            send({"id": rid, "ok": True, "phase": "begin", "declared_len": 4, "sha256": sha})
            for _ in range(10):
                send({"id": rid, "phase": "chunk", "data_b64": ""})
            send({"id": rid, "phase": "end", "bytes": 0})
        elif mode == "fetchreset":
            send({"id": rid, "ok": True, "phase": "begin", "declared_len": 4, "sha256": sha})
            for _ in range(3):
                send({"id": rid, "phase": "chunk", "data_b64": ""})
            send({"id": rid, "phase": "chunk", "data_b64": "YWJjZA=="})
            for _ in range(3):
                send({"id": rid, "phase": "chunk", "data_b64": ""})
            send({"id": rid, "phase": "end", "bytes": 4})
    elif mode == "silent":
        time.sleep(120)
    elif mode == "bigline":
        send({"id": rid, "ok": True,
              "cursor": {"authority": "wire-1", "head": "h" * 5000, "shards": {}}})
    elif mode == "oversize":
        # header announces a page far over the client's event limit
        send({"id": rid, "ok": True, "events": [
            {"shard": "ledger/t/h/2026-11.jsonl", "offset": 0, "line": "{}"}] * 5,
            "next_cursor": {"authority": "wire-1", "head": "h1", "shards": {}}, "more": False})
    elif mode == "badid":
        send({"id": "nope", "ok": True,
              "cursor": {"authority": "wire-1", "head": "h1", "shards": {}}})
    elif mode == "nonjson":
        sys.stdout.write("this is not json\n"); sys.stdout.flush()
    else:
        send({"id": rid, "ok": True,
              "cursor": {"authority": "wire-1", "head": "h1", "shards": {}}})
"#;

fn misbehave_store(mode: &str) -> WireStore {
    misbehave_store_arg(mode, None)
}

fn misbehave_store_arg(mode: &str, extra: Option<&std::path::Path>) -> WireStore {
    let dir = std::env::temp_dir().join(format!(
        "local-ci-hub-wire-bad-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.py");
    std::fs::write(&path, PLUGIN_MISBEHAVE).unwrap();
    let mut argv = vec![
        "python3".to_owned(),
        path.to_string_lossy().into_owned(),
        mode.to_owned(),
    ];
    if let Some(extra) = extra {
        argv.push(extra.to_string_lossy().into_owned());
    }
    let store = WireStore::spawn("wire-1", Role::Record, &argv).expect("hello negotiates");
    // The interpreter has the script in memory by now; do not
    // leak one temp dir per spawned store.
    let _ = std::fs::remove_dir_all(&dir);
    store
}

/// Best-effort cleanup for the sleeperpid grandchild if the
/// Drop test fails: a paused grandchild must never outlive the
/// test just because the assertion it exists to prove went red.
struct GrandchildGuard(PathBuf);

impl Drop for GrandchildGuard {
    fn drop(&mut self) {
        if let Ok(text) = std::fs::read_to_string(&self.0) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                if pid > 1 {
                    let _ = Command::new("kill")
                        .args(["-KILL", &pid.to_string()])
                        .status();
                }
            }
        }
    }
}

fn assert_poisoned(store: &WireStore) {
    let again = store.wire_head().expect_err("poisoned session refuses");
    assert!(again.message.contains("poisoned"), "{again}");
}

#[test]
fn wire_silent_plugin_times_out_and_poisons() {
    let store = misbehave_store("silent");
    let started = std::time::Instant::now();
    let error = store.wire_head().expect_err("silent plugin must time out");
    assert!(
        error.message.contains("timed out"),
        "named timeout: {error}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(90),
        "deadline bound the wait"
    );
    // Poisoned: the next call refuses at once, by name.
    let again = store.wire_head().expect_err("poisoned session refuses");
    assert!(again.message.contains("poisoned"), "{again}");
}

#[test]
fn wire_oversize_page_and_bad_ids_refuse() {
    let store = misbehave_store("oversize");
    let error = store
        .read_page(
            &Cursor::new("wire-1", ""),
            local_ci_hub::store::ReadLimits {
                max_events: 2,
                max_bytes: 1_000_000,
            },
        )
        .expect_err("oversize page must refuse");
    assert!(error.message.contains("event limit"), "{error}");
    // Every protocol error poisons: the next call refuses at once.
    let again = store.wire_head().expect_err("poisoned after oversize page");
    assert!(again.message.contains("poisoned"), "{again}");

    let store = misbehave_store("badid");
    let error = store.wire_head().expect_err("id mismatch must refuse");
    assert!(error.message.contains("id mismatch"), "{error}");
    let again = store.wire_head().expect_err("poisoned after id mismatch");
    assert!(again.message.contains("poisoned"), "{again}");

    let store = misbehave_store("nonjson");
    let error = store.wire_head().expect_err("non-JSON must refuse");
    assert!(error.message.contains("not JSON"), "{error}");
    let again = store.wire_head().expect_err("poisoned after non-JSON");
    assert!(again.message.contains("poisoned"), "{again}");
}

#[test]
fn wire_stop_reading_plugin_hits_the_write_deadline() {
    let mut store = misbehave_store("stopreading");
    // One request line far beyond the pipe capacity: with nobody
    // reading, the write blocks and the deadline must refuse,
    // kill the connector, and poison the session.
    let big = vec![BatchLine {
        event_id: "big".to_owned(),
        line: format!(
            "{{\"event_id\":\"big\",\"pad\":\"{}\"}}",
            "x".repeat(262_144)
        ),
    }];
    let started = std::time::Instant::now();
    let error = store
        .append(&big)
        .expect_err("blocked write must hit the deadline");
    assert!(
        error.message.contains("wire write timed out"),
        "named write timeout: {error}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(90),
        "deadline bound the wait"
    );
    let again = store.wire_head().expect_err("poisoned after write timeout");
    assert!(again.message.contains("poisoned"), "{again}");
}

#[test]
fn wire_oversize_line_refuses_and_poisons() {
    // The plugin negotiates a 2048-byte line bound, then answers
    // with a ~5 KB line: the client refuses it by name.
    let store = misbehave_store("bigline");
    let error = store.wire_head().expect_err("oversize line must refuse");
    assert!(
        error.message.contains("max_line_bytes"),
        "named refusal: {error}"
    );
    let again = store.wire_head().expect_err("poisoned after oversize line");
    assert!(again.message.contains("poisoned"), "{again}");
}

#[test]
fn wire_drop_kills_the_child() {
    let dir = std::env::temp_dir().join(format!(
        "local-ci-hub-wire-pid-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let pid_path = dir.join("pid");
    let _grandchild_guard = GrandchildGuard(pid_path.clone());
    let store = misbehave_store_arg("sleeperpid", Some(&pid_path));
    let pid: u32 = std::fs::read_to_string(&pid_path)
        .expect("plugin wrote its pid")
        .trim()
        .parse()
        .expect("numeric pid");
    let proc_dir = std::path::PathBuf::from(format!("/proc/{pid}"));
    assert!(
        proc_dir.is_dir(),
        "grandchild pid {pid} must still be alive before Drop"
    );
    let drop_started = std::time::Instant::now();
    drop(store);
    // The proof is causal, not a timing race: the grandchild
    // pauses forever and ignores stdin, so only Drop's
    // process-group kill can make /proc/<pid> disappear, and
    // Drop itself must return long before the plugin's 300 s
    // sleep could end on its own. The 60 s bounds are generous
    // hot-host backstops, still five times under that sleep:
    // with the group kill removed this test goes red here.
    assert!(
        drop_started.elapsed() < std::time::Duration::from_secs(60),
        "Drop must return without waiting out the plugin sleep"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while proc_dir.is_dir() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        !proc_dir.is_dir(),
        "grandchild pid {pid} still exists after Drop: the process-group kill did not reach it"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

const PLUGIN_STRICT: &str = r#"
import sys, json
bound = int(sys.argv[1])
limits = {"max_events_per_append": 1000, "max_append_bytes": bound,
  "max_events_per_read": 1000, "max_read_bytes": 16777216,
  "max_line_bytes": 67108864, "max_event_line_bytes": 67108864,
  "max_object_bytes": 50331648}
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n"); sys.stdout.flush()
for raw in sys.stdin:
    req = json.loads(raw)
    rid, op = req["id"], req["op"]
    if op == "hello":
        send({"id": rid, "ok": True, "protocol": "ci-hub-store-wire/v1",
              "role": req["role"], "connector": "fixture/1", "limits": limits})
    elif op == "append":
        # The strict reading of the bound: the whole request line
        # as received (fixture lines are pure ASCII, so len in
        # characters is length in bytes).
        wire_len = len(raw.rstrip("\n"))
        if wire_len > bound:
            send({"id": rid, "ok": False, "class": "bad-request",
                  "message": "append request %d bytes exceeds max_append_bytes %d" % (wire_len, bound)})
        else:
            send({"id": rid, "ok": True, "acks": [
                {"event_id": ev["event_id"], "status": "stored"}
                for ev in req["events"]]})
    else:
        send({"id": rid, "ok": True,
              "cursor": {"authority": "wire-1", "head": "h1", "shards": {}}})
"#;

fn strict_store(bound: usize) -> WireStore {
    let dir = std::env::temp_dir().join(format!(
        "local-ci-hub-wire-strict-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.py");
    std::fs::write(&path, PLUGIN_STRICT).unwrap();
    let argv = vec![
        "python3".to_owned(),
        path.to_string_lossy().into_owned(),
        bound.to_string(),
    ];
    let store = WireStore::spawn("wire-1", Role::Record, &argv).expect("hello negotiates");
    let _ = std::fs::remove_dir_all(&dir);
    store
}

#[test]
fn wire_split_counts_the_event_id_and_wrapper() {
    // Three events sized so that counting only their escaped
    // lines fits the bound, but the actual request (event objects
    // with ids, inside the append wrapper) does not. A split that
    // undercounts would be refused by this strict plugin on
    // every retry; the two-chunk split stores cleanly.
    let batch: Vec<BatchLine> = ["e1", "e2", "e3"]
        .iter()
        .map(|id| {
            let skeleton = format!("{{\"event_id\":\"{id}\",\"pad\":\"\"}}");
            let pad = 200 - skeleton.len();
            BatchLine {
                event_id: (*id).to_owned(),
                line: format!("{{\"event_id\":\"{id}\",\"pad\":\"{}\"}}", "x".repeat(pad)),
            }
        })
        .collect();
    let escaped_sum: usize = batch
        .iter()
        .map(|b| serde_json::to_string(&b.line).unwrap().len())
        .sum();
    let objects: Vec<String> = batch
        .iter()
        .map(|b| {
            serde_json::to_string(&serde_json::json!({
                "event_id": b.event_id, "line": b.line,
            }))
            .unwrap()
        })
        .collect();
    let whole_request = serde_json::to_string(&serde_json::json!({
        "id": "2", "op": "append",
        "events": batch.iter().map(|b| serde_json::json!({
            "event_id": b.event_id, "line": b.line,
        })).collect::<Vec<_>>(),
    }))
    .unwrap();
    // Halfway between the undercount and the true request size.
    let bound = (escaped_sum + whole_request.len()) / 2;
    assert!(
        escaped_sum <= bound,
        "precondition: escaped-only accounting fits ({escaped_sum} <= {bound})"
    );
    assert!(
        whole_request.len() > bound,
        "precondition: the true request does not fit ({} > {bound})",
        whole_request.len()
    );
    assert!(
        objects[0].len() + objects[1].len() < bound,
        "precondition: a two-event chunk fits"
    );

    let mut store = strict_store(bound);
    assert_eq!(store.limits().max_append_bytes, bound as u64);
    let acks = store
        .append(&batch)
        .expect("the split counts ids and wrapper, so no chunk is refused");
    assert!(
        acks.iter().all(|a| a.status == AckStatus::Stored),
        "all stored: {acks:?}"
    );
}

#[test]
fn wire_one_oversized_event_refuses_locally_and_the_rest_send() {
    // A single event that cannot fit once wrapped (id + request
    // envelope) refuses by name before anything is sent; the
    // small event in the same batch is still stored, and no
    // earlier ack is silently dropped by a mid-batch abort.
    let mut store = strict_store(500);
    let batch = vec![
        BatchLine {
            event_id: "big".to_owned(),
            line: format!("{{\"event_id\":\"big\",\"pad\":\"{}\"}}", "x".repeat(600)),
        },
        BatchLine {
            event_id: "small".to_owned(),
            line: "{\"event_id\":\"small\"}".to_owned(),
        },
    ];
    let acks = store
        .append(&batch)
        .expect("batch acks, not a wholesale abort");
    match &acks[0].status {
        AckStatus::Refused { class, message } => {
            assert_eq!(*class, RefusalClass::BadRequest);
            assert!(
                message.contains("once wrapped") && message.contains("big"),
                "named refusal: {message}"
            );
        }
        other => panic!("big event must refuse locally, got {other:?}"),
    }
    assert_eq!(acks[1].status, AckStatus::Stored, "rest of the batch sends");
    // The session is healthy afterwards, not poisoned.
    assert_eq!(store.wire_head().expect("still usable").head, "h1");
}

#[test]
fn wire_protocol_errors_poison_the_session() {
    for mode in ["ackmissing", "ackcount", "ackid"] {
        let mut store = misbehave_store(mode);
        let error = store
            .append(&lines(&["e1"]))
            .expect_err("malformed acks must refuse");
        assert!(error.message.contains("ack"), "{mode}: {error}");
        assert_poisoned(&store);
    }
    let store = misbehave_store("pagefield");
    let error = store
        .read_page(
            &Cursor::new("wire-1", ""),
            local_ci_hub::store::ReadLimits::default(),
        )
        .expect_err("a page event without line must refuse");
    assert!(error.message.contains("event line missing"), "{error}");
    assert_poisoned(&store);

    let store = misbehave_store("pagemore");
    let error = store
        .read_page(
            &Cursor::new("wire-1", ""),
            local_ci_hub::store::ReadLimits::default(),
        )
        .expect_err("a page without more must refuse");
    assert!(error.message.contains("more missing"), "{error}");
    assert_poisoned(&store);

    let store = misbehave_store("nocursor");
    let error = store.wire_head().expect_err("missing cursor must refuse");
    assert!(error.message.contains("cursor missing"), "{error}");
    assert_poisoned(&store);

    let store = misbehave_store("badcursor");
    let error = store.wire_head().expect_err("malformed cursor must refuse");
    assert!(error.message.contains("cursor is malformed"), "{error}");
    assert_poisoned(&store);

    let store = misbehave_store("badutf8");
    let error = store.wire_head().expect_err("non-UTF-8 must refuse");
    assert!(error.message.contains("not UTF-8"), "{error}");
    assert_poisoned(&store);
}

#[test]
fn wire_huge_negotiated_line_cap_is_clamped_and_flood_refuses() {
    // Hello negotiates max_line_bytes = 1e15, then the plugin
    // floods 68 MiB with no newline and parks. The negotiated
    // value must clamp to the 64 MiB hard ceiling, and the
    // reader must refuse from that bound (named max_line_bytes),
    // not accumulate until the per-line deadline.
    let store = misbehave_store("hugeflood");
    assert_eq!(store.limits().max_line_bytes, 67_108_864);
    let error = store
        .wire_head()
        .expect_err("a no-newline flood past the hard cap must refuse");
    assert!(
        error.message.contains("max_line_bytes"),
        "named cap refusal, not a deadline: {error}"
    );
    assert_poisoned(&store);
}

#[test]
fn wire_fetch_empty_chunk_counter_resets_on_progress() {
    // Three empty chunks, real bytes, three more empties: total
    // empties exceed the cap, but no run does, so the fetch
    // completes and verifies.
    let store = misbehave_store("fetchreset");
    let data = store
        .fetch(
            "88d4266fd4e6338d13b845fcf289579d209c897823b9217da3e161936f031589",
            1024,
        )
        .expect("progress resets the empty-chunk counter");
    assert_eq!(data, b"abcd");
}

#[test]
fn wire_fetch_protocol_errors_poison_the_session() {
    for (mode, needle) in [
        ("fetchdeclaredmissing", "declared_len"),
        ("fetchdeclaredbig", "declared length"),
        ("fetchbadbegin", "begin phase"),
        ("fetchphase", "phase missing or unknown"),
        ("fetchmissingdata", "data_b64"),
        ("fetchempty", "no progress"),
    ] {
        let store = misbehave_store(mode);
        let error = store
            .fetch(&"0".repeat(64), 1024)
            .expect_err("malformed fetch must refuse");
        assert!(error.message.contains(needle), "{mode}: {error}");
        assert_poisoned(&store);
    }
}
