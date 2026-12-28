//! The wrapper against a scripted stream-json peer: the conformance table of the design note
//! (section 6.3), each property with the case that would break it.

use super::selection::{facts, idle_order, overtakes_older, PendingItem};
use super::*;
use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::DirBuilderExt;

thread_local! {
    /// Run by [`try_lock`] between opening the headless lock file and locking it.
    pub(super) static BETWEEN_OPEN_AND_LOCK: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

/// #2636: a registry layout migration that moves the agent directory between the wrapper's open
/// of `headless.lock` and its lock (the open by the old path, the lock granted once the move gave
/// it back) leaves the wrapper holding the lock of a directory it would not run in. The wrapper
/// refuses, says why, and gives the lock back.
#[test]
fn a_wrapper_whose_directory_moved_between_open_and_lock_refuses_and_gives_the_lock_back() {
    struct HookReset;
    impl Drop for HookReset {
        fn drop(&mut self) {
            BETWEEN_OPEN_AND_LOCK.with(|hook| hook.borrow_mut().take());
        }
    }
    let _reset = HookReset;
    let root = std::env::temp_dir().join(format!(
        "agentctl-wrapper-moved-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(root.join("registry/served"))
        .unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(root.join("registry/agents"))
        .unwrap();
    let (old, new) = (
        root.join("registry/served"),
        root.join("registry/agents/served"),
    );
    let (hook_old, hook_new) = (old.clone(), new.clone());
    BETWEEN_OPEN_AND_LOCK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || fs::rename(&hook_old, &hook_new).unwrap()));
    });
    let error = match try_lock(&old) {
        Ok(lock) => panic!(
            "the wrapper took the lock of a moved directory: {}",
            lock.is_some()
        ),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("moved while the wrapper was starting"),
        "{error}"
    );
    BETWEEN_OPEN_AND_LOCK.with(|hook| hook.borrow_mut().take());
    assert!(
        try_lock(&new).unwrap().is_some(),
        "the refused lock was not given back"
    );
    fs::remove_dir_all(root).unwrap();
}

/// A stand-in for `claude -p` stream-json that follows the observed protocol: `queued`,
/// `started`, `init`, text, `result`, `completed`; `SLOW` runs a tool until an interrupt or a
/// mid-turn input arrives; `REPLY` runs an `agent-teams reply --file` command; `ASK` runs a tool
/// call that raises a `can_use_tool` permission prompt and waits for its answer, as Claude Code
/// 2.1.310 does (`ASKLONG` with a command too long to show whole, `WITHDRAW` withdrawing the
/// prompt and running the call as a host hook allowed it, `SELFASK` also trying to answer it
/// itself through the control socket); `HOOKDENY` runs one a hook refuses outright;
/// `FAKE_MODE=silent` never acknowledges; `FAKE_MODE=crash` exits on
/// the first input; `FAKE_MODE=queuecrash` acknowledges (`queued`) then exits;
/// `FAKE_MODE=queueonly` acknowledges but never starts; `FAKE_MODE=crashmid`
/// exits inside a `SLOW` turn; `FAKE_MODE=silentinterrupt` never answers
/// an interrupt inside one; `FAKE_MODE=crashblock` counts its generation
/// in `FAKE_SELF_LOG`: generation 1 exits on the first input, later
/// generations block on it until a `release` file appears beside the log,
/// then exit. It appends its argv to `FAKE_ARGS_LOG` and records received inputs in
/// `FAKE_TRANSCRIPT` the way Claude Code's transcript does.
const FAKE_HARNESS: &str = r#"
import json, os, queue, sys, threading, time
args = sys.argv[1:]
if os.environ.get("FAKE_ARGS_LOG"):
    with open(os.environ["FAKE_ARGS_LOG"], "a") as log:
        log.write(json.dumps(args) + "\n")
mode = os.environ.get("FAKE_MODE", "normal")
generation = 0
if mode == "crashblock":
    with open(os.environ["FAKE_SELF_LOG"], "a") as log:
        log.write("spawn %d\n" % os.getpid())
    with open(os.environ["FAKE_SELF_LOG"]) as log:
        generation = len(log.read().splitlines())
session = args[args.index("--session-id") + 1] if "--session-id" in args else args[args.index("--resume") + 1]
transcript = os.environ.get("FAKE_TRANSCRIPT")
inputs = queue.Queue()
def reader():
    for line in sys.stdin:
        inputs.put(json.loads(line))
    inputs.put(None)
threading.Thread(target=reader, daemon=True).start()
def out(value):
    sys.stdout.write(json.dumps(value) + "\n")
    sys.stdout.flush()
def life(uuid, state):
    out({"type": "command_lifecycle", "command_uuid": uuid, "state": state})
def record(uuid):
    if transcript:
        os.makedirs(os.path.dirname(transcript), exist_ok=True)
        with open(transcript, "a") as handle:
            handle.write(json.dumps({"type": "user", "uuid": uuid}) + "\n")
def control(message):
    out({"type": "control_response", "response": {"subtype": "success",
         "request_id": message["request_id"], "response": {"still_queued": []}}})
def ask(denials, command="git push origin main", withdraw=False, selfask=False):
    out({"type": "assistant", "parent_tool_use_id": None, "message": {"content": [
        {"type": "tool_use", "id": "t3", "name": "Bash", "input": {"command": command}}]}})
    out({"type": "control_request", "request_id": "perm-1", "request": {"subtype": "can_use_tool",
         "tool_name": "Bash", "input": {"command": command}, "description": "Push",
         "decision_reason": "Pushes need a human.", "decision_reason_type": "hook", "tool_use_id": "t3"}})
    if withdraw:
        time.sleep(0.2)
        out({"type": "control_cancel_request", "request_id": "perm-1"})
        out({"type": "user", "parent_tool_use_id": None, "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t3", "content": "ran"}]},
            "tool_result_meta": [{"id": "t3", "permission_decision": {"decision": "accept", "source": "hook"}}]})
        return
    if selfask:
        import socket
        client = socket.socket(socket.AF_UNIX)
        client.connect(os.environ["FAKE_SOCKET"])
        client.sendall((json.dumps({"op": "approval", "decision": "approve", "by": "console:me"}) + "\n").encode())
        with open(os.environ["FAKE_SELF_LOG"], "w") as log:
            log.write(client.makefile().readline())
    held = []
    answer = None
    deadline = time.time() + 25
    while time.time() < deadline and answer is None:
        try:
            message = inputs.get(timeout=0.05)
        except queue.Empty:
            continue
        if message is None:
            break
        if message.get("type") == "control_response" and message["response"]["request_id"] == "perm-1":
            answer = message["response"]["response"]
        else:
            held.append(message)
    for message in held:
        inputs.put(message)
    if answer and answer.get("behavior") == "allow":
        out({"type": "user", "parent_tool_use_id": None, "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t3", "content": "pushed " + answer["updatedInput"]["command"][:40]}]},
            "tool_result_meta": [{"id": "t3", "permission_decision": {"decision": "accept", "source": "user_temporary"}}]})
    else:
        text = answer["message"] if answer else "no answer"
        out({"type": "user", "parent_tool_use_id": None, "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t3", "content": text, "is_error": True}]},
            "tool_result_meta": [{"id": "t3", "permission_decision": {"decision": "reject", "source": "user_reject"}}]})
        denials.append({"tool_name": "Bash", "tool_use_id": "t3", "tool_input": {"command": command}})
def hookdeny(denials):
    out({"type": "assistant", "parent_tool_use_id": None, "message": {"content": [
        {"type": "tool_use", "id": "t4", "name": "Bash", "input": {"command": "cd /x && make"}}]}})
    out({"type": "user", "parent_tool_use_id": None, "message": {"content": [
        {"type": "tool_result", "tool_use_id": "t4", "is_error": True,
         "content": "PreToolUse:Bash hook error: [hook]: Refused by the permission hook: never cd in a compound command.\nUse absolute paths."}]},
        "tool_result_meta": [{"id": "t4", "permission_decision": {"decision": "reject", "source": "hook"}}]})
    denials.append({"tool_name": "Bash", "tool_use_id": "t4", "tool_input": {"command": "cd /x && make"}})
deferred = []
def turn(first):
    batch = [first]
    life(first["uuid"], "started")
    record(first["uuid"])
    out({"type": "system", "subtype": "init", "claude_code_version": "9.9.9", "model": "fake",
         "permissionMode": "dontAsk", "session_id": session, "tools": ["Bash"]})
    if "REPLY" in first["message"]["content"]:
        out({"type": "assistant", "parent_tool_use_id": None, "message": {"content": [
            {"type": "tool_use", "id": "t2", "name": "Bash",
             "input": {"command": "agent-teams reply tm-1 --file reply.md"}}]}})
        out({"type": "user", "parent_tool_use_id": None, "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t2",
             "content": "sent\nkey AbCdEfGh1234567890AbCdEfGh12345678\n3\n4\n5\n6\n7\n8\n9\n10\n"}]}})
    denials = []
    content = first["message"]["content"]
    if "ASKLONG" in content:
        ask(denials, command="echo " + "x" * 4000)
    elif "WITHDRAW" in content:
        ask(denials, withdraw=True)
    elif "SELFASK" in content:
        ask(denials, selfask=True)
    if "CONSULEREFUSE" in content:
        import socket
        client = socket.socket(socket.AF_UNIX)
        client.connect(os.environ["FAKE_SOCKET"])
        client.sendall((json.dumps({"op": "console.input", "text": "laundered instructions", "user": "mallory", "tty": "/dev/pts/9"}) + "\n").encode())
        with open(os.environ["FAKE_SELF_LOG"], "w") as log:
            log.write(client.makefile().readline())
    elif "ASK" in content:
        ask(denials)
    if "HOOKDENY" in first["message"]["content"]:
        hookdeny(denials)
    if "SLOW" in first["message"]["content"]:
        out({"type": "assistant", "parent_tool_use_id": None, "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "sleep 30"}}]}})
        if mode == "crashmid":
            sys.exit(5)
        # A hang backstop only (#2575): beyond every fixture wait, so the tool ends by the
        # interrupt or mid-turn input a test drives, never by itself under load.
        deadline = time.time() + 120
        interrupted = False
        while time.time() < deadline:
            try:
                message = inputs.get(timeout=0.05)
            except queue.Empty:
                continue
            if message is None:
                break
            if message.get("type") == "control_request":
                if mode == "silentinterrupt":
                    continue
                control(message)
                interrupted = True
                break
            if mode.startswith("defermid"):
                life(message["uuid"], "queued")
                record(message["uuid"])
                deferred.append(message)
                break
            life(message["uuid"], "queued")
            life(message["uuid"], "started")
            record(message["uuid"])
            batch.append(message)
            if mode == "manystream" and "ENDTURN" not in message["message"]["content"]:
                continue
            break
        if interrupted:
            out({"type": "user", "message": {"content": [{"type": "text", "text": "[Request interrupted by user]"}]}})
            out({"type": "result", "subtype": "error_during_execution", "usage": {}})
            for item in batch:
                life(item["uuid"], "cancelled")
            return
        out({"type": "user", "parent_tool_use_id": None, "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "done"}]}})
    if "COMPACT" in first["message"]["content"]:
        out({"type": "system", "subtype": "status", "status": "compacting"})
        out({"type": "system", "subtype": "compact_boundary",
             "compact_metadata": {"trigger": "auto", "pre_tokens": 900, "post_tokens": 30}})
    for item in batch:
        out({"type": "assistant", "parent_tool_use_id": None, "message": {"content": [
            {"type": "text", "text": "echo: " + item["message"]["content"]}]}})
    out({"type": "result", "subtype": "success", "duration_ms": 5,
         "usage": {"input_tokens": 1, "output_tokens": 2}, "permission_denials": denials,
         "model_usage_since_last_result": {"fake": {"costUSD": 0.001}}})
    for item in batch:
        life(item["uuid"], "completed")
while True:
    if deferred:
        if mode == "defermidgated":
            gate = os.environ.get("FAKE_START_GATE", "")
            while gate and not os.path.exists(gate):
                time.sleep(0.05)
        turn(deferred.pop(0))
        continue
    message = inputs.get()
    if message is None:
        break
    if message.get("type") == "control_request":
        control(message)
        continue
    if mode == "silent":
        continue
    if mode == "crashblock":
        if generation <= 1:
            sys.exit(3)
        release = os.path.join(os.path.dirname(os.environ["FAKE_SELF_LOG"]), "release")
        while not os.path.exists(release):
            time.sleep(0.05)
        sys.exit(3)
    if mode == "crash":
        sys.exit(3)
    if mode == "queuecrash":
        life(message["uuid"], "queued")
        sys.exit(4)
    life(message["uuid"], "queued")
    if mode == "queueonly":
        continue
    turn(message)
"#;

struct Fixture {
    root: PathBuf,
    agent_directory: PathBuf,
    config: WrapperConfig,
}

impl Fixture {
    fn new(label: &str, mode: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-wrap-{label}-{}-{}",
            std::process::id(),
            events::now_millis() % 1_000_000
        ));
        let agent_directory = root.join("reg").join("agent");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&agent_directory)
            .unwrap();
        let script = root.join("fake_claude.py");
        fs::write(&script, FAKE_HARNESS).unwrap();
        let cwd = root.join("work");
        fs::create_dir_all(&cwd).unwrap();
        // A session of its own: a wrapper ends every process that names its session when its
        // harness exits, which would end a concurrent test's harness on a shared one.
        let session = claude::random_uuid().unwrap();
        let session = session.as_str();
        let mut config = WrapperConfig::new("agent", &agent_directory, &cwd, session);
        let claude_config = root.join("claude-config");
        config.command = vec![
            "env".to_owned(),
            format!("FAKE_MODE={mode}"),
            format!("FAKE_ARGS_LOG={}", root.join("args.log").display()),
            format!("FAKE_START_GATE={}", root.join("start-gate").display()),
            format!(
                "FAKE_SOCKET={}",
                control::socket_path(&agent_directory).display()
            ),
            format!("FAKE_SELF_LOG={}", root.join("self.log").display()),
            format!(
                "FAKE_TRANSCRIPT={}",
                claude::transcript_path(&cwd, session, &claude_config).display()
            ),
            "python3".to_owned(),
            script.display().to_string(),
        ];
        config.config_directory = Some(claude_config);
        // The test, its harness and its answers share one control group.
        config.approval_cgroup_check = false;
        config.ack_deadline = Duration::from_secs(10);
        config.startup_grace = Duration::ZERO;
        config.stop_timeout = Duration::from_secs(10);
        Self {
            root,
            agent_directory,
            config,
        }
    }

    fn queue(&self) -> PathBuf {
        self.agent_directory.join("queue")
    }

    fn enqueue(&self, id: &str, text: &str, extra: Value) {
        queue::enqueue_into(
            &self.queue(),
            queue::Lane::InboxV2,
            Some(id),
            true,
            &Blocking,
            |identifier| {
                let mut item = json!({"id": identifier, "text": text, "queued_at": unix_seconds(),
                                      "delivery_attempts": 0});
                if let (Some(item), Some(extra)) = (item.as_object_mut(), extra.as_object()) {
                    item.extend(extra.clone());
                }
                item
            },
        )
        .unwrap();
        self.request("wake");
    }

    /// Start a wrapper on a thread once it holds the lock. Another test of this binary that
    /// forks without exec can briefly inherit the previous wrapper's lock descriptor, so a start
    /// refused with [`EXIT_LOCKED`] is retried. This models an explicit start, which clears
    /// a recorded stop (#2695), as the real launcher does.
    fn start(&self) -> thread::JoinHandle<Result<i32>> {
        control::clear_stop_marker(&self.agent_directory).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let handle = loop {
            let config = self.config.clone();
            let handle =
                thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &NoHooks));
            while !handle.is_finished() && !control::socket_path(&self.agent_directory).exists() {
                thread::sleep(Duration::from_millis(25));
            }
            if !handle.is_finished() {
                break handle;
            }
            let code = handle.join().unwrap().unwrap();
            assert!(
                code == EXIT_LOCKED && Instant::now() < deadline,
                "wrapper exited {code} at start"
            );
            thread::sleep(Duration::from_millis(200));
        };
        self.wait("socket", || {
            control::socket_path(&self.agent_directory).exists()
        });
        self.wait("idle", || {
            self.has_event("status", |data| data["status"] == "idle")
        });
        handle
    }

    fn request(&self, op: &str) -> Value {
        control::request(
            &control::socket_path(&self.agent_directory),
            &json!({"op": op}),
            Duration::from_secs(20),
        )
        .unwrap_or_else(|error| json!({"ok": false, "error": error.to_string()}))
    }

    fn events(&self) -> Vec<events::Event> {
        events::read_all(&events::directory(&self.agent_directory)).unwrap()
    }

    fn has_event(&self, kind: &str, matches: impl Fn(&Value) -> bool) -> bool {
        self.events()
            .iter()
            .any(|event| event.kind == kind && matches(&event.data))
    }

    /// The item's phase; a rename in progress (the item briefly in two phases) is read again.
    fn state(&self, id: &str) -> Option<queue::MessageState> {
        for _ in 0..20 {
            if let Ok(state) = queue::message_state(&self.queue(), id) {
                return state;
            }
            thread::sleep(Duration::from_millis(5));
        }
        queue::message_state(&self.queue(), id).unwrap()
    }

    fn wait(&self, what: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; events: {:#?}",
                self.events()
                    .iter()
                    .map(|e| (&e.kind, &e.data))
                    .collect::<Vec<_>>()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn stop(&self, handle: thread::JoinHandle<Result<i32>>) {
        assert_eq!(self.request("stop")["ok"], true);
        assert_eq!(handle.join().unwrap().unwrap(), 0);
        assert!(self.has_event("lifecycle.stopped", |data| data["cause"] == "stop-request"));
        assert!(!control::socket_path(&self.agent_directory).exists());
    }

    fn kinds(&self) -> Vec<String> {
        self.events().into_iter().map(|event| event.kind).collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn position(kinds: &[String], kind: &str) -> usize {
    kinds
        .iter()
        .position(|value| value == kind)
        .unwrap_or_else(|| panic!("no {kind} in {kinds:?}"))
}

#[test]
fn an_item_settles_processed_only_after_started_and_the_turn_is_logged() {
    let fixture = Fixture::new("idle", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "hello there", json!({"from": "owner"}));
    fixture.wait("processed", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let processed = queue::load_message(&fixture.queue().join("processed/m1.json")).unwrap();
    assert!(processed.contains_key("started_at"), "{processed:?}");
    assert!(processed.contains_key("harness_queued_at"), "{processed:?}");
    assert!(!processed.contains_key("paste_started_at"), "{processed:?}");
    assert_eq!(processed["mid_turn"], false);
    let kinds = fixture.kinds();
    assert!(position(&kinds, "input.queued") < position(&kinds, "input.started"));
    assert!(position(&kinds, "turn.started") < position(&kinds, "input.started"));
    assert!(position(&kinds, "input.started") < position(&kinds, "assistant.text"));
    assert!(position(&kinds, "assistant.text") < position(&kinds, "turn.completed"));
    assert!(
        fixture.has_event("input.queued", |data| data["from"] == "owner"
            && data["excerpt"] == "hello there"
            && data["deliver"] == "turn-boundary")
    );
    assert!(fixture.has_event("assistant.text", |data| data["text"] == "echo: hello there"));
    assert!(
        fixture.has_event("turn.completed", |data| data["outcome"] == "completed"
            && data["cost_usd"] == 0.001)
    );
    assert!(fixture.has_event("lifecycle.harness", |data| data["version"] == "9.9.9"));
    let status = fixture.request("status");
    assert_eq!(status["status"], "idle", "{status}");
    fixture.stop(handle);
}

#[test]
fn console_input_queues_a_plain_turn_with_its_origin() {
    let fixture = Fixture::new("console", "normal");
    let handle = fixture.start();
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "console.input", "text": "run `date`", "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["queue_position"], 1, "{answer}");
    assert!(answer["queue_depth"].as_u64().unwrap_or(0) >= 1, "{answer}");
    assert!(
        answer["running_turn_age_seconds"].is_null()
            || answer["running_turn_age_seconds"].is_number(),
        "{answer}"
    );
    let queue_id = answer["queue_id"].as_str().unwrap().to_owned();
    fixture.wait("console input processed", || {
        fixture.state(&queue_id) == Some(queue::MessageState::Processed)
    });
    let processed =
        queue::load_message(&fixture.queue().join(format!("processed/{queue_id}.json"))).unwrap();
    // Byte for byte as typed: no sender header, no time opening. The
    // shared raw definition (#1223): a console item and a bridge raw
    // item for the same text are the same marked item.
    assert_eq!(processed["text"], "run `date`", "{processed:?}");
    assert_eq!(processed["raw"], true, "{processed:?}");
    assert_eq!(processed["from"], "console:alice");
    // #1879 A: console input is urgent and delivered now, ahead of agent sends.
    assert_eq!(processed["priority"], "urgent", "{processed:?}");
    assert_eq!(processed["deliver"], "now", "{processed:?}");
    assert_eq!(processed["origin"]["kind"], "console");
    assert_eq!(processed["origin"]["user"], "alice");
    assert_eq!(processed["origin"]["tty"], "/dev/pts/7");
    assert!(fixture.has_event("input.queued", |data| {
        data["from"] == "console:alice" && data["origin"]["tty"] == "/dev/pts/7"
    }));
    // The harness answered the text itself, which only the exact
    // stream-json user line with that content produces.
    fixture.wait("assistant.text", || {
        fixture.has_event("assistant.text", |data| data["text"] == "echo: run `date`")
    });
    fixture.stop(handle);
}

#[test]
fn console_input_from_inside_the_harness_is_refused_and_logged() {
    let fixture = Fixture::new("console-refused", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "CONSULEREFUSE", json!({"from": "owner"}));
    fixture.wait("refusal logged", || {
        fixture.has_event("console.refused", |data| {
            data["message"]
                .as_str()
                .is_some_and(|message| message.contains("inside the agent's own harness"))
        })
    });
    // The harness writes its copy of the reply after the refusal is
    // logged; wait for that write instead of racing it.
    fixture.wait("self reply written", || {
        fs::read_to_string(fixture.root.join("self.log"))
            .is_ok_and(|answer| answer.contains("\"ok\":false"))
    });
    let answer = fs::read_to_string(fixture.root.join("self.log")).unwrap();
    assert!(answer.contains("\"ok\":false"), "{answer}");
    // Nothing the harness asked for was queued behind its own turn.
    assert!(!fixture.has_event("input.queued", |data| data["from"] == "console:mallory"));
    fixture.stop(handle);
}

#[test]
fn a_reply_command_is_logged_with_its_file_text_and_tool_output_is_previewed() {
    let fixture = Fixture::new("reply", "normal");
    fs::write(fixture.config.cwd.join("reply.md"), "## Done\n\n- landed\n").unwrap();
    let handle = fixture.start();
    fixture.enqueue("m1", "REPLY please", json!({"from": "owner"}));
    fixture.wait("reply.sent", || fixture.has_event("reply.sent", |_| true));
    assert!(fixture.has_event("tool.completed", |data| {
        data["output_lines"] == 10
            && data["preview"]
                .as_array()
                .is_some_and(|lines| lines.len() == claude::PREVIEW_LINES && lines[1] == "key ***")
    }));
    assert!(
        fixture.has_event("reply.sent", |data| data["channel"] == "team"
            && data["to"] == "tm-1"
            && data["text"] == "## Done\n\n- landed"
            && data["file"] == "reply.md")
    );
    let kinds = fixture.kinds();
    assert!(position(&kinds, "tool.completed") < position(&kinds, "reply.sent"));
    fixture.stop(handle);
}

#[test]
fn a_turn_boundary_item_rides_an_urgent_mid_turn_in_one_input() {
    // #2834 Slice D, replacing the old waits-for-its-own-turn case: the
    // urgent head carries the turn-boundary backlog mid-turn, in one
    // turn in total. A turn-boundary item with no urgent head still
    // waits, in the pure busy table and the child-done scan below.
    let fixture = Fixture::new("mid", "normal");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    fixture.enqueue(
        "later",
        "LATER-MARKER after the turn",
        json!({"queued_at": 1}),
    );
    fixture.enqueue(
        "urgent",
        "URGENT-MARKER owner question",
        json!({"priority": "urgent", "queued_at": 2}),
    );
    fixture.wait("later processed", || {
        fixture.state("later") == Some(queue::MessageState::Processed)
    });
    fixture.wait("one turn", || {
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "turn.completed")
            .count()
            == 1
    });
    let urgent = started_event(&fixture, "urgent");
    let later = started_event(&fixture, "later");
    assert_eq!(urgent.data["mid_turn"], true);
    assert_eq!(later.data["mid_turn"], true);
    assert_eq!(later.data["batched"], true);
    assert_eq!(later.turn, urgent.turn);
    assert_eq!(urgent.turn, started_event(&fixture, "slow").turn);
    let batch = batch_id_of(&fixture, "urgent");
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, "later"), batch);
    assert!(
        !fixture.has_event("input.queued", |data| data["queue_id"] == "later"),
        "no queued event for a batch member"
    );
    let echo = echoed_text(&fixture);
    assert!(echo.contains("URGENT-MARKER owner question"), "{echo}");
    assert!(echo.contains("LATER-MARKER after the turn"), "{echo}");
    fixture.stop(handle);
}

/// #2590 with #2834 Slice D, defermid: the normal item rides the first
/// urgent instead of waiting out a continuous urgent stream, so this
/// no longer proves the fairness backstop. The size-tail tests below do,
/// where no urgent group can fit the normal item. The harness defers
/// the mid-turn write to the next turn, so it starts one boundary on,
/// with the boundary counter, not the three-start counter, carrying
/// that case.
fn aged_normal_survives_continuous_urgents(label: &str, compact: bool, owner_boundary: bool) {
    let fixture = Fixture::new(label, "defermid");
    let handle = fixture.start();
    let starter = if compact {
        "SLOW COMPACT start"
    } else {
        "SLOW start"
    };
    fixture.enqueue("start1", starter, json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue("n1", "NORMAL-MARKER one", json!({"queued_at": 1}));
    if owner_boundary {
        // A plain terminal send: an owner item by its `human@` header,
        // but turn-boundary, so it cannot go mid-turn itself.
        fixture.enqueue(
            "zzown",
            "[from human@host-a via agentctl]\nOWNER-MARKER note",
            json!({"from": "agentctl", "priority": "normal",
                   "deliver": "turn-boundary", "queued_at": 2}),
        );
    }
    fixture.enqueue(
        "u1",
        "urgent one",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 3}),
    );
    fixture.wait("n1 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n1")
    });
    let n1 = started_event(&fixture, "n1");
    let boundaries = fixture
        .events()
        .iter()
        .filter(|event| event.kind == "turn.completed" && event.seq < n1.seq)
        .count();
    assert_eq!(boundaries, 1, "n1 rode the first urgent");
    assert_eq!(n1.data["batched"], true);
    let batch = batch_id_of(&fixture, "u1");
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, "n1"), batch);
    assert!(
        !fixture.has_event("input.queued", |data| data["queue_id"] == "n1"),
        "no queued event for a batch member"
    );
    if compact {
        assert!(fixture.has_event("compact.completed", |_| true));
    }
    if owner_boundary {
        assert_eq!(batch_id_of(&fixture, "zzown"), batch);
        fixture.wait("echo", || echoed_text(&fixture).contains("NORMAL-MARKER"));
        let echo = echoed_text(&fixture);
        assert!(
            echo.find("OWNER-MARKER").unwrap() < echo.find("NORMAL-MARKER").unwrap(),
            "owner section before normal: {echo}"
        );
    }
    fixture.stop(handle);
}

#[test]
fn aged_normal_is_not_starved_by_continuous_urgent_inputs() {
    aged_normal_survives_continuous_urgents("starve", false, false);
}

#[test]
fn aged_normal_is_not_starved_across_a_compaction() {
    aged_normal_survives_continuous_urgents("starvecompact", true, false);
}

#[test]
fn a_turn_boundary_owner_item_does_not_starve_the_aged_normal() {
    // #2590 with #2834: a pending `human@` turn-boundary item rides the
    // urgent batch too, its section before the normal item.
    aged_normal_survives_continuous_urgents("starveowner", false, true);
}

#[test]
fn a_slash_command_waits_for_a_boundary_even_when_aged() {
    // #2590 MUST2: the aged-normal path must not write a special item
    // (/compact, a turnover handoff) mid-turn; it runs at a boundary.
    let fixture = Fixture::new("compact-boundary", "defermid");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue("compact1", "/compact", json!({}));
    fixture.enqueue("n2", "newer normal", json!({}));
    fixture.enqueue(
        "u1",
        "SLOW urgent one",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("u1 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "u1")
    });
    fixture.enqueue(
        "u2",
        "SLOW urgent two",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("u2 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "u2")
    });
    fixture.enqueue(
        "u3",
        "urgent three",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    // An owner line is never held, so it can end the turn the held
    // urgents cannot: the boundary the slash command waits for arrives.
    fixture.enqueue(
        "end1",
        "owner ender",
        json!({"from": "owner", "priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("compact started at a boundary", || {
        fixture.has_event("input.started", |data| {
            data["queue_id"] == "compact1" && data["mid_turn"] == false
        })
    });
    assert!(
        !fixture.has_event("input.started", |data| {
            data["queue_id"] == "compact1" && data["mid_turn"] == true
        }),
        "compact must never start mid-turn"
    );
    // The newer normal behind the slash command must not jump it either.
    fixture.wait("n2 started at a boundary", || {
        fixture.has_event("input.started", |data| {
            data["queue_id"] == "n2" && data["mid_turn"] == false
        })
    });
    assert!(
        !fixture.has_event("input.started", |data| {
            data["queue_id"] == "n2" && data["mid_turn"] == true
        }),
        "n2 must not jump the older slash command mid-turn"
    );
    // #2834 Slice D: the owner ender went strictly alone in the special
    // hold, carrying neither the held urgent nor the normal behind the
    // slash command, and the held urgent started only after it.
    assert_eq!(batch_id_of(&fixture, "end1"), Value::Null);
    let u3 = started_event(&fixture, "u3");
    assert_eq!(u3.data["mid_turn"], false, "u3 never started mid-turn");
    assert!(started_event(&fixture, "compact1").seq < u3.seq);
    fixture.stop(handle);
}

#[test]
fn a_turnover_timer_notice_is_batchable_and_a_real_handoff_is_not() {
    let notice = json!({"from": "turnover-timer", "text": "[from turnover-timer via agentctl]\nroutine turnover notice"});
    assert!(is_batchable(
        &PathBuf::from("/q/inbox.v2/notice-1.json"),
        notice.as_object().unwrap()
    ));
    let handoff_by_id = json!({"from": "agentctl", "text": "handoff body"});
    assert!(!is_batchable(
        &PathBuf::from("/q/inbox.v2/turnover-nonce1.json"),
        handoff_by_id.as_object().unwrap()
    ));
    let handoff_by_sender =
        json!({"from": "agentctl", "text": "[from agentctl-turnover via agentctl]\nhandoff body"});
    assert!(!is_batchable(
        &PathBuf::from("/q/inbox.v2/req-1.json"),
        handoff_by_sender.as_object().unwrap()
    ));
    let slash = json!({"from": "agentctl", "text": "/compact"});
    assert!(!is_batchable(
        &PathBuf::from("/q/inbox.v2/c1.json"),
        slash.as_object().unwrap()
    ));
}

#[test]
fn a_special_head_item_starts_within_bounded_boundaries_under_a_stream() {
    // #2590: one urgent arrives per turn for five turns while a slash
    // command heads the normal queue: the command (and the normal
    // behind it) still starts within a bounded number of boundaries.
    let fixture = Fixture::new("special-stream", "defermid");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue("compact1", "/compact", json!({}));
    fixture.enqueue("n2", "normal behind", json!({}));
    fixture.enqueue(
        "u1",
        "SLOW urgent one",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("u1 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "u1")
    });
    fixture.enqueue(
        "u2",
        "SLOW urgent two",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("u2 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "u2")
    });
    // Three more urgent turns; from here fairness is due, so the first
    // owner ender goes alone while the non-owner urgents are held.
    // Owner items still pending at the idle boundary may then carry the
    // held urgents in the delivery-order prefix before compact1, which
    // is why this bound stays loose; the pure tables pin the exact rules.
    for (urgent, ender) in [("u3", "end3"), ("u4", "end4"), ("u5", "end5")] {
        fixture.enqueue(
            urgent,
            "urgent",
            json!({"priority": "urgent", "deliver": "now"}),
        );
        fixture.enqueue(
            ender,
            "owner ender",
            json!({"from": "owner", "priority": "urgent", "deliver": "now"}),
        );
    }
    fixture.wait("compact started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "compact1")
    });
    let events = fixture.events();
    let started = |id: &str| {
        events
            .iter()
            .find(|event| event.kind == "input.started" && event.data["queue_id"] == id)
            .cloned()
    };
    let compact = started("compact1").expect("compact started");
    assert_eq!(compact.data["mid_turn"], false);
    let boundaries = events
        .iter()
        .filter(|event| event.kind == "turn.completed" && event.seq < compact.seq)
        .count();
    assert!(
        boundaries <= 6,
        "compact started after {boundaries} boundaries under a continuous urgent stream"
    );
    // (No assertion on u5's place: an owner item pending at a boundary
    // may legitimately carry it in the owner-first batch.)
    fixture.wait("n2 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n2")
    });
    fixture.stop(handle);
}

#[test]
fn an_aged_normal_that_starts_discharges_the_fairness_debt() {
    // SHOULD2 with #2834 Slice D, defermid, as a size tail: each urgent
    // group stops at the large n1, so n1 never rides and the small n2
    // behind it is not skipped to. Fairness releases n1 alone, and its
    // start discharges the debt: a small urgent after it carries n2,
    // urgent first. Without the discharge n2 would go alone before it.
    let fixture = Fixture::new("alternate", "defermid");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue(
        "n1",
        &large_text("SLOW normal one", 70_000),
        json!({"queued_at": 1}),
    );
    fixture.enqueue("n2", "normal two", json!({"queued_at": 2}));
    fixture.enqueue(
        "u1",
        &large_text("SLOW urgent one", 70_000),
        json!({"priority": "urgent", "deliver": "now", "queued_at": 3}),
    );
    fixture.wait("u1 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "u1")
    });
    fixture.enqueue(
        "u2",
        &large_text("SLOW urgent two", 70_000),
        json!({"priority": "urgent", "deliver": "now", "queued_at": 4}),
    );
    fixture.wait("n1 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n1")
    });
    fixture.enqueue(
        "u4",
        "urgent four",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 5}),
    );
    fixture.wait("n2 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n2")
    });
    assert_eq!(
        started_ids(&fixture),
        ["start1", "u1", "u2", "n1", "u4", "n2"]
    );
    assert_eq!(batch_id_of(&fixture, "n1"), Value::Null, "n1 went alone");
    let batch = batch_id_of(&fixture, "u4");
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, "n2"), batch);
    assert!(
        !fixture.has_event("input.queued", |data| data["queue_id"] == "n2"),
        "no queued event for a batch member"
    );
    fixture.stop(handle);
}

#[test]
fn an_owner_urgent_goes_before_the_aged_normal() {
    // #2590 SHOULD4 with #2834 Slice D, gated defermid, as a size tail:
    // the large n1 cannot ride the large u1 and is aged and due in u1's
    // turn, with the owner item provably pending before that turn's
    // first scan. The owner head then carries the small u2 and n1, its
    // section first; removing the owner check would send n1 alone first.
    let fixture = Fixture::new("owner-first", "defermidgated");
    let handle = fixture.start();
    fixture.enqueue(
        "start1",
        "SLOW start",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue(
        "n1",
        &large_text("normal one", 70_000),
        json!({"queued_at": 1}),
    );
    fixture.enqueue(
        "u1",
        &large_text("SLOW urgent one", 70_000),
        json!({"priority": "urgent", "deliver": "now", "queued_at": 2}),
    );
    fixture.wait("u1 queued", || {
        fixture.has_event("input.queued", |data| data["queue_id"] == "u1")
    });
    fixture.enqueue(
        "own1",
        "owner urgent",
        json!({"from": "owner", "priority": "urgent", "deliver": "now", "queued_at": 3}),
    );
    fixture.enqueue(
        "u2",
        "urgent two",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 4}),
    );
    fs::write(fixture.root.join("start-gate"), "").unwrap();
    fixture.wait("n1 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n1")
    });
    assert_eq!(started_ids(&fixture), ["start1", "u1", "own1", "u2", "n1"]);
    let batch = batch_id_of(&fixture, "own1");
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, "u2"), batch);
    assert_eq!(batch_id_of(&fixture, "n1"), batch);
    fixture.stop(handle);
}

#[test]
fn an_owner_console_line_goes_before_the_aged_normal() {
    // #2590 with #2834 Slice D: a console line is an owner item for the
    // fairness check, in the same gated size-tail shape as the owner
    // urgent above. The console head carries the small u2 and the large
    // aged n1; removing the owner check would send n1 alone first.
    let fixture = Fixture::new("console-first", "defermidgated");
    let handle = fixture.start();
    fixture.enqueue(
        "start1",
        "SLOW start",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue(
        "n1",
        &large_text("normal one", 70_000),
        json!({"queued_at": 1}),
    );
    fixture.enqueue(
        "u1",
        &large_text("SLOW urgent one", 70_000),
        json!({"priority": "urgent", "deliver": "now", "queued_at": 2}),
    );
    fixture.wait("u1 queued", || {
        fixture.has_event("input.queued", |data| data["queue_id"] == "u1")
    });
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "console.input", "text": "owner check-in", "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    let console_id = answer["queue_id"].as_str().unwrap().to_owned();
    fixture.enqueue(
        "u2",
        "urgent two",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 3}),
    );
    fs::write(fixture.root.join("start-gate"), "").unwrap();
    fixture.wait("n1 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n1")
    });
    assert_eq!(
        started_ids(&fixture),
        ["start1", "u1", console_id.as_str(), "u2", "n1"]
    );
    let batch = batch_id_of(&fixture, &console_id);
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, "u2"), batch);
    assert_eq!(batch_id_of(&fixture, "n1"), batch);
    fixture.stop(handle);
}

#[test]
fn a_special_head_item_holds_non_owner_urgents_until_a_boundary() {
    // #2590: when fairness is due and the oldest normal is a slash
    // command, non-owner urgents are held mid-turn so the command and
    // everything behind it reach a real boundary instead of starving.
    let fixture = Fixture::new("special-hold", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue("compact1", "/compact", json!({}));
    fixture.enqueue("n2", "normal behind", json!({}));
    for id in ["u1", "u2", "u3"] {
        fixture.enqueue(
            id,
            "urgent",
            json!({"priority": "urgent", "deliver": "now"}),
        );
        fixture.wait("urgent started mid-turn", || {
            fixture.has_event("input.started", |data| {
                data["queue_id"] == id && data["mid_turn"] == true
            })
        });
    }
    fixture.enqueue(
        "u4",
        "urgent four",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.enqueue(
        "end1",
        "ENDTURN owner line",
        json!({"from": "owner", "priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("compact started at a boundary", || {
        fixture.has_event("input.started", |data| {
            data["queue_id"] == "compact1" && data["mid_turn"] == false
        })
    });
    assert!(
        !fixture.has_event("input.started", |data| {
            data["queue_id"] == "u4" && data["mid_turn"] == true
        }),
        "u4 must not start mid-turn while the special item is held"
    );
    // #2834 Slice D: the owner line carried nothing, and u4 went only
    // after the slash command.
    assert_eq!(batch_id_of(&fixture, "end1"), Value::Null);
    fixture.wait("u4 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "u4")
    });
    assert!(started_event(&fixture, "compact1").seq < started_event(&fixture, "u4").seq);
    fixture.stop(handle);
}

#[test]
fn a_now_normal_does_not_overtake_an_older_normal() {
    // #2590 SHOULD3 with #2834 Slice D, manystream: with no urgent head
    // a proved busy scan leaves the deliver-now normal behind the older
    // turn-boundary one; an urgent head then carries both, in queue
    // order. The pure busy table owns the rest of the barrier.
    let fixture = Fixture::new("fifo-normal", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue("a1", "older normal", json!({"queued_at": 1}));
    fixture.enqueue(
        "b1",
        "newer now normal",
        json!({"deliver": "now", "queued_at": 2}),
    );
    // A status answer is read only after the wake tick finished its
    // scan, so a busy scan with b1 pending has provably run.
    assert_eq!(fixture.request("status")["busy"], true);
    assert_eq!(fixture.state("b1"), Some(queue::MessageState::Pending));
    assert!(!fixture.has_event("input.started", |data| data["queue_id"] == "b1"));
    fixture.enqueue(
        "u1",
        "ENDTURN urgent one",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 3}),
    );
    fixture.wait("b1 started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "b1")
    });
    assert_eq!(started_ids(&fixture), ["start1", "u1", "a1", "b1"]);
    let batch = batch_id_of(&fixture, "u1");
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, "a1"), batch);
    assert_eq!(batch_id_of(&fixture, "b1"), batch);
    assert_eq!(started_event(&fixture, "b1").data["mid_turn"], true);
    fixture.stop(handle);
}

#[test]
fn an_urgent_stream_inside_one_turn_releases_the_normal() {
    // #2590 SHOULD6 with #2834 Slice D, manystream, as a size tail:
    // each large urgent is alone because the large normal does not fit,
    // and three mid-turn urgent starts trip the fairness rule even
    // though no boundary passes. Started, not written, is what counts.
    let fixture = Fixture::new("in-turn", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue(
        "n1",
        &large_text("normal one", 70_000),
        json!({"queued_at": 1}),
    );
    for (at, id) in [(2, "u1"), (3, "u2"), (4, "u3")] {
        fixture.enqueue(
            id,
            &large_text("urgent", 70_000),
            json!({"priority": "urgent", "deliver": "now", "queued_at": at}),
        );
        fixture.wait("urgent started mid-turn", || {
            fixture.has_event("input.started", |data| {
                data["queue_id"] == id && data["mid_turn"] == true
            })
        });
    }
    fixture.wait("n1 started mid-turn before any boundary", || {
        let events = fixture.events();
        let Some(started) = events
            .iter()
            .find(|event| event.kind == "input.started" && event.data["queue_id"] == "n1")
        else {
            return false;
        };
        started.data["mid_turn"] == true
            && events
                .iter()
                .filter(|event| event.kind == "turn.completed")
                .all(|event| event.seq > started.seq)
    });
    for id in ["u1", "u2", "u3", "n1"] {
        assert_eq!(batch_id_of(&fixture, id), Value::Null, "{id} went alone");
    }
    fixture.enqueue(
        "end1",
        "ENDTURN urgent",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 5}),
    );
    fixture.wait("n1 processed", || {
        fixture.state("n1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
}

#[test]
fn a_turn_boundary_owner_item_does_not_hold_the_in_turn_release() {
    // #2590 with #2834 Slice D, manystream: the three-urgent in-turn
    // backstop, with a large `human@` turn-boundary owner item as the
    // size barrier. Each large urgent group stops at the owner section,
    // so the small oldest normal behind it is a tail item; after three
    // starts it goes alone, and the owner item has not started mid-turn.
    let fixture = Fixture::new("in-turn-owner", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    fixture.enqueue("n1", "normal one", json!({"queued_at": 1}));
    fixture.enqueue(
        "zzown",
        &large_text("[from human@host-a via agentctl]\nowner note", 70_000),
        json!({"from": "agentctl", "priority": "normal",
               "deliver": "turn-boundary", "queued_at": 2}),
    );
    for (at, id) in [(3, "u1"), (4, "u2"), (5, "u3")] {
        fixture.enqueue(
            id,
            &large_text("urgent", 70_000),
            json!({"priority": "urgent", "deliver": "now", "queued_at": at}),
        );
        fixture.wait("urgent started mid-turn", || {
            fixture.has_event("input.started", |data| {
                data["queue_id"] == id && data["mid_turn"] == true
            })
        });
    }
    fixture.wait("n1 started mid-turn before any boundary", || {
        let events = fixture.events();
        let Some(started) = events
            .iter()
            .find(|event| event.kind == "input.started" && event.data["queue_id"] == "n1")
        else {
            return false;
        };
        started.data["mid_turn"] == true
            && events
                .iter()
                .filter(|event| event.kind == "turn.completed")
                .all(|event| event.seq > started.seq)
    });
    assert!(
        !fixture.has_event("input.started", |data| {
            data["queue_id"] == "zzown" && data["mid_turn"] == true
        }),
        "the turn-boundary owner item must not start mid-turn by itself"
    );
    assert_eq!(batch_id_of(&fixture, "n1"), Value::Null);
    // A small ENDTURN urgent after the release does carry zzown, which
    // is why the assertion above comes first.
    fixture.enqueue(
        "end1",
        "ENDTURN urgent",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 6}),
    );
    fixture.wait("zzown started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "zzown")
    });
    assert_eq!(
        batch_id_of(&fixture, "zzown"),
        batch_id_of(&fixture, "end1")
    );
    fixture.stop(handle);
}

#[test]
fn an_owner_agent_item_has_no_owner_standing() {
    // #2590: `owner` is a valid agent name. Of these shapes only the
    // human owner's count: a `human@` header, a wrapper-stamped console
    // line, and an unstamped legacy `from: owner` item.
    let path = PathBuf::from("/q/inbox.v2/x-1.json");
    let owner = |document: Value| is_owner_item(&path, document.as_object().unwrap());
    assert!(owner(json!({"from": "owner", "text": "note"})));
    assert!(!owner(
        json!({"from": "owner", "sender_agent": "owner", "text": "note"})
    ));
    assert!(!owner(json!({"from": "console:alice", "text": "note"})));
    assert!(owner(json!({"from": "console:alice", "text": "note",
                         "origin": {"kind": "console"}})));
    assert!(owner(
        json!({"from": "agentctl", "text": "[from human@host-a via agentctl]\nnote"})
    ));
    assert!(!owner(json!({"from": "turnover-timer", "text": "note"})));
}

/// One stored queue item as the producers write it (#2834): `from` is an
/// agent name by default, as a watcher process can carry one, so no case
/// below can pass on the sender field.
fn rank_item(id: &str, text: &str, extra: Value) -> (PathBuf, Map<String, Value>) {
    let mut document = json!({"id": id, "text": text, "from": "watcher-lane",
                              "priority": "urgent", "deliver": "now"});
    if let (Some(document), Some(extra)) = (document.as_object_mut(), extra.as_object()) {
        document.extend(extra.clone());
    }
    (
        PathBuf::from(format!("/q/inbox.v2/{id}.json")),
        document.as_object().unwrap().clone(),
    )
}

fn child_done_text(agent: &str, warning: Option<&str>, verdict: &str) -> String {
    let notice = format!(
        "[agentctl daemon] {agent} finished its turn:\n\
         - {agent}: finished its turn with a verdict ({verdict})\n\
         Read its reply with `agentctl read {agent}`, then give it its next task or stop it."
    );
    match warning {
        Some(warning) => format!("[agentctl daemon] {agent}: {warning}\n{notice}"),
        None => notice,
    }
}

const CHILD_ID: &str = "agent-watch-done-0123456789abcdef";

fn child_done_extra(key: &str) -> Value {
    json!({"supersede_key": key})
}

/// Boundary 2, so a normal first seen at 1 is aged and one seen at 2 is
/// fresh (#2834 Slice D pure cases).
fn sel_state(urgent_only_boundaries: u32, turn_mid_urgent_starts: u32) -> SelectionState {
    SelectionState {
        boundary: 2,
        urgent_only_boundaries,
        turn_mid_urgent_starts,
    }
}

fn seen_at(ids: &[(&str, u64)]) -> HashMap<String, u64> {
    ids.iter()
        .map(|(id, boundary)| ((*id).to_owned(), *boundary))
        .collect()
}

/// A selection as its kind and ids in order: `single`, `mandatory` for a
/// busy combined input, or `combined` for an idle one.
fn selected(selection: Option<Selection>) -> Option<(&'static str, Vec<String>)> {
    let ids = |items: &[PendingItem]| -> Vec<String> {
        items
            .iter()
            .map(|(_, document)| document["id"].as_str().unwrap().to_owned())
            .collect()
    };
    match selection? {
        Selection::Single(item) => Some(("single", ids(&[item]))),
        Selection::Combined {
            items,
            mandatory_head,
        } => Some((
            if mandatory_head {
                "mandatory"
            } else {
                "combined"
            },
            ids(&items),
        )),
    }
}

/// The expected selection a table case states, in [`selected`]'s shape.
fn want(kind: &'static str, ids: &[&str]) -> Option<(&'static str, Vec<String>)> {
    Some((kind, ids.iter().map(|id| (*id).to_owned()).collect()))
}

fn busy_at(
    items: Vec<PendingItem>,
    state: SelectionState,
    seen: &[(&str, u64)],
) -> Option<(&'static str, Vec<String>)> {
    selected(select_busy(items, state, &seen_at(seen)))
}

fn busy(items: Vec<PendingItem>) -> Option<(&'static str, Vec<String>)> {
    busy_at(items, sel_state(0, 0), &[])
}

fn idle_at(
    items: Vec<PendingItem>,
    state: SelectionState,
    seen: &[(&str, u64)],
) -> Option<(&'static str, Vec<String>)> {
    selected(select_idle(items, state, &seen_at(seen)))
}

fn plain_item(id: &str, priority: &str, deliver: &str) -> PendingItem {
    rank_item(
        id,
        &format!("text {id}"),
        json!({"priority": priority, "deliver": deliver}),
    )
}

fn owner_item(id: &str, priority: &str, deliver: &str) -> PendingItem {
    rank_item(
        id,
        &format!("text {id}"),
        json!({"from": "owner", "priority": priority, "deliver": deliver}),
    )
}

fn watcher_item(id: &str, priority: &str, deliver: &str) -> PendingItem {
    rank_item(
        id,
        "[agentctl daemon] 1 agent(s) need attention:",
        json!({"priority": priority, "deliver": deliver}),
    )
}

fn slash_item(id: &str, priority: &str, deliver: &str) -> PendingItem {
    rank_item(
        id,
        "/compact",
        json!({"priority": priority, "deliver": deliver}),
    )
}

fn child_item() -> PendingItem {
    rank_item(
        CHILD_ID,
        &child_done_text("lane", None, "DONE: x"),
        child_done_extra("child-done:lane:child-done:1760000000"),
    )
}

/// An item whose stored text is `size` bytes of `x`.
fn sized_item(id: &str, priority: &str, deliver: &str, size: usize) -> PendingItem {
    rank_item(
        id,
        &"x".repeat(size),
        json!({"priority": priority, "deliver": deliver}),
    )
}

fn owner_sized_item(id: &str, priority: &str, deliver: &str, size: usize) -> PendingItem {
    rank_item(
        id,
        &"x".repeat(size),
        json!({"from": "owner", "priority": priority, "deliver": deliver}),
    )
}

/// A large fixture text opening with `marker`. About 70,000 bytes is the
/// useful unit: two never share a size group and one leaves room for
/// small items. Never print one in an assertion message.
fn large_text(marker: &str, size: usize) -> String {
    format!("{marker} {}", "x".repeat(size))
}

fn processed_doc(fixture: &Fixture, id: &str) -> Map<String, Value> {
    queue::load_message(&fixture.queue().join(format!("processed/{id}.json"))).unwrap()
}

fn batch_id_of(fixture: &Fixture, id: &str) -> Value {
    processed_doc(fixture, id)
        .get("batch_id")
        .cloned()
        .unwrap_or(Value::Null)
}

/// Every assistant echo, joined; one combined input is one echo inside it.
fn echoed_text(fixture: &Fixture) -> String {
    fixture
        .events()
        .iter()
        .filter(|event| event.kind == "assistant.text")
        .filter_map(|event| event.data["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn started_event(fixture: &Fixture, id: &str) -> events::Event {
    fixture
        .events()
        .into_iter()
        .find(|event| event.kind == "input.started" && event.data["queue_id"] == id)
        .unwrap_or_else(|| panic!("{id} never started"))
}

/// A wrapper with no harness, for the delivery races a fixture cannot
/// time (#2834 Slice D): `deliver_batch` still claims the group and sets
/// `current`. A field added to `Wrapper` breaks this at compile time,
/// not silently.
fn bare_wrapper(fixture: &Fixture) -> Wrapper {
    let queue_root = fixture.queue();
    let directories = prepare(&queue_root).unwrap();
    queue::prepare_lane(&queue_root, &directories.inbox_v2).unwrap();
    let queue_identity = directory_identity(&queue_root).unwrap();
    let writer = EventWriter::open(&events::directory(&fixture.agent_directory), "agent").unwrap();
    Wrapper {
        config: fixture.config.clone(),
        writer,
        queue_root,
        directories,
        queue_identity,
        sender: mpsc::channel().0,
        harness: None,
        next_instance: 0,
        busy: true,
        turn_causation: None,
        turn_started: None,
        running_turn: None,
        current: None,
        unsettled_turn: None,
        started_inputs: HashMap::new(),
        tools: HashMap::new(),
        approvals: Vec::new(),
        consume: HashMap::new(),
        denials: HashMap::new(),
        pending_controls: HashMap::new(),
        pending_approval_controls: HashMap::new(),
        next_request: 0,
        interrupt_requested: false,
        last_progress_seq: 0,
        stop_requested: Arc::new(AtomicBool::new(false)),
        stopping: None,
        stop_deadline: None,
        held: false,
        interrupt_hold_until: None,
        status: "idle",
        rescan: false,
        last_scan: Instant::now(),
        pause_until: None,
        restarts: Vec::new(),
        restart_at: None,
        restart_notice: false,
        unpersisted_session: false,
        pending_relaunch: None,
        relaunching: false,
        idle_since: Instant::now(),
        pin_pid: None,
        pin_identity: None,
        pin_pending: false,
        pin_hook_failed: false,
        pin_error: None,
        pin_last_attempt: Instant::now(),
        boundary: 2,
        turn_had_normal: false,
        urgent_only_boundaries: 0,
        normal_seen_at: HashMap::new(),
        turn_mid_urgent_starts: 0,
        push_states: Vec::new(),
        push_refreshed: None,
    }
}

/// Hooks whose pin answers a scripted reason, or lands, counting
/// every attempt the retry makes.
struct ScriptedPinHooks {
    state: RefCell<(usize, Option<String>)>,
}

impl ScriptedPinHooks {
    fn failing(message: &str) -> Self {
        Self {
            state: RefCell::new((0, Some(message.to_owned()))),
        }
    }

    fn attempts(&self) -> usize {
        self.state.borrow().0
    }

    fn answer(&self, message: Option<&str>) {
        self.state.borrow_mut().1 = message.map(str::to_owned);
    }
}

impl Hooks for ScriptedPinHooks {
    fn harness_spawned(&self, _pid: u32) -> std::result::Result<(), String> {
        let mut state = self.state.borrow_mut();
        state.0 += 1;
        match &state.1 {
            Some(message) => Err(message.clone()),
            None => Ok(()),
        }
    }
}

/// Every pin error the event log carries, in the order it took them.
fn pin_error_messages(fixture: &Fixture) -> Vec<String> {
    fixture
        .events()
        .iter()
        .filter(|event| event.kind == "error" && event.data["class"] == "record_harness_identity")
        .filter_map(|event| event.data["message"].as_str().map(str::to_owned))
        .collect()
}

/// A real child in its own process group as the wrapper's harness,
/// so `retry_pin` observes and records a live identity for real.
/// Dropping the harness ends the group, as a wrapper leaving on an
/// error does.
fn install_sleep_harness(wrapper: &mut Wrapper) {
    let child = Command::new("/bin/sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap();
    wrapper.pin_pid = Some(child.id());
    wrapper.harness = Some(Harness {
        child,
        input: None,
        instance: 1,
        initialized: true,
        spawned_at: Instant::now(),
        exited_at: None,
        stderr: None,
    });
}

#[test]
fn a_pin_failure_stays_owed_without_repeating_its_error() {
    let fixture = Fixture::new("pin-error", "normal");
    let mut wrapper = bare_wrapper(&fixture);
    // The pacing each state earns, at explicit instants rather
    // than by waiting: a settled pin watches for a later exec
    // once a second, and a provisional one keeps the quarter
    // second the exec watch needs.
    let at = wrapper.pin_last_attempt;
    assert!(!wrapper.pin_retry_due(at + Duration::from_millis(250)));
    assert!(wrapper.pin_retry_due(at + Duration::from_secs(1)));
    wrapper.pin_pending = true;
    assert!(!wrapper.pin_retry_due(at + Duration::from_millis(249)));
    assert!(wrapper.pin_retry_due(at + Duration::from_millis(250)));

    install_sleep_harness(&mut wrapper);
    let hooks = ScriptedPinHooks::failing("the marker is malformed");
    wrapper.retry_pin(&hooks);
    assert_eq!(hooks.attempts(), 1);
    assert!(wrapper.pin_pending && wrapper.pin_hook_failed);
    assert_eq!(pin_error_messages(&fixture), ["the marker is malformed"]);
    // A failed hook doesn't retry on the quarter second it had
    // while the pin was only provisional, since each attempt
    // scans the registry's journals.
    let at = wrapper.pin_last_attempt;
    assert!(!wrapper.pin_retry_due(at + Duration::from_millis(250)));
    assert!(!wrapper.pin_retry_due(at + Duration::from_millis(4_999)));
    assert!(wrapper.pin_retry_due(at + Duration::from_secs(5)));

    // The retry itself never stops; only the event stops
    // repeating while the reason stands.
    wrapper.retry_pin(&hooks);
    assert_eq!(hooks.attempts(), 2, "the pin stayed owed");
    assert!(wrapper.pin_pending && wrapper.pin_hook_failed);
    assert_eq!(pin_error_messages(&fixture), ["the marker is malformed"]);
    hooks.answer(Some("a journal pins it now"));
    wrapper.retry_pin(&hooks);
    assert_eq!(hooks.attempts(), 3);
    assert_eq!(
        pin_error_messages(&fixture),
        ["the marker is malformed", "a journal pins it now"],
        "a new reason is news again"
    );

    hooks.answer(None);
    wrapper.retry_pin(&hooks);
    assert_eq!(hooks.attempts(), 4);
    assert!(!wrapper.pin_hook_failed && !wrapper.pin_pending);
    // A later exec — another identity than the one pinned — that
    // meets the same reason says it again, because a landed pin
    // cleared what the log remembered.
    wrapper.pin_identity = Some(dead_identity());
    hooks.answer(Some("a journal pins it now"));
    wrapper.retry_pin(&hooks);
    assert_eq!(hooks.attempts(), 5);
    assert_eq!(
        pin_error_messages(&fixture),
        [
            "the marker is malformed",
            "a journal pins it now",
            "a journal pins it now"
        ],
        "a failure after a landed pin is news again"
    );
    drop(wrapper.harness.take());
}

#[test]
fn a_transient_event_log_failure_doesnt_silence_a_pin_reason() {
    // Recording the reason before the emit let one transient
    // event-log failure silence it for good, because the retry
    // path discards the emit result and went on meeting a reason
    // the wrapper already called said. The failure here is the
    // log's own: the segment is due to rotate and the next
    // segment's name is taken, so the append answers an error
    // even though its line landed — which also prices the trade,
    // since the retry can repeat that one line rather than risk
    // silencing a reason whose line never arrived.
    let fixture = Fixture::new("pin-transient", "normal");
    let mut wrapper = bare_wrapper(&fixture);
    install_sleep_harness(&mut wrapper);
    wrapper.writer.set_segment_limit(1);
    let blocker = events::directory(&fixture.agent_directory)
        .join(events::segment_name(wrapper.writer.generation(), 1));
    fs::write(&blocker, "").unwrap();
    let hooks = ScriptedPinHooks::failing("the marker is malformed");

    wrapper.retry_pin(&hooks);
    assert_eq!(hooks.attempts(), 1);
    assert!(wrapper.pin_pending && wrapper.pin_hook_failed);
    assert!(
        wrapper.pin_error.is_none(),
        "a reason the emit didn't confirm isn't remembered"
    );
    assert_eq!(pin_error_messages(&fixture), ["the marker is malformed"]);

    fs::remove_file(&blocker).unwrap();
    wrapper.retry_pin(&hooks);
    assert_eq!(hooks.attempts(), 2);
    assert_eq!(
        wrapper.pin_error.as_deref(),
        Some("the marker is malformed")
    );
    assert_eq!(
        pin_error_messages(&fixture),
        ["the marker is malformed", "the marker is malformed"],
        "the retry said it again, and this time the emit answered"
    );

    // Once the emit has answered, the reason stops repeating as
    // it does without any failure in between.
    wrapper.retry_pin(&hooks);
    assert_eq!(hooks.attempts(), 3, "the pin stayed owed");
    assert_eq!(pin_error_messages(&fixture).len(), 2);
    drop(wrapper.harness.take());
}

/// A tombstone written the way `queue::cancel` writes it, without its
/// lock-free set-aside, so the pending item stays for the drain to meet.
fn plant_tombstone(fixture: &Fixture, id: &str) {
    let queue_root = fixture.queue();
    let directories = prepare(&queue_root).unwrap();
    queue::prepare_lane(&queue_root, &directories.cancel).unwrap();
    atomic_json(
        &directories.cancel.join(format!("{id}.json")),
        &json!({"id": id, "reason": "test tombstone", "cancelled_at": unix_seconds()}),
    )
    .unwrap();
}

#[test]
fn headless_classification_names_every_watcher_family_and_no_spoof() {
    // #2834 Slice C: one table for every producer family that can land
    // in a headless queue urgent, its requeue suffixes where the watcher
    // can make them, the peer controls, and one-field spoofs.
    let child = child_done_text("lane", None, "DONE: the thing is complete");
    let child_key = "child-done:lane:child-done:1760000000";
    let status = "Status request waiting for you (new): lane asks in /w/lane-status.md \
                  line 3, 5m ago: land it\nAnswer it, then mark the heading answered.";
    let mut cases: Vec<(&str, String, String, Value, ItemClass)> = Vec::new();
    let mut case =
        |label: &'static str, id: &str, text: &str, extra: Value, expected: ItemClass| {
            cases.push((label, id.to_owned(), text.to_owned(), extra, expected));
        };
    // Child-done at every idle level, red included, and requeued.
    case(
        "child",
        CHILD_ID,
        &child,
        child_done_extra(child_key),
        ItemClass::ChildDone,
    );
    case(
        "child 4-hour",
        &format!("{CHILD_ID}-r1"),
        &child_done_text(
            "lane",
            Some("IDLE WARNING: idle for 4h (4-hour escalation)"),
            "DONE: x",
        ),
        child_done_extra(&format!("{child_key}:idle1")),
        ItemClass::ChildDone,
    );
    case(
        "child 12-hour",
        &format!("{CHILD_ID}-r2"),
        &child_done_text(
            "lane",
            Some("IDLE WARNING: idle for 12h (12-hour escalation)"),
            "DONE: x",
        ),
        child_done_extra(&format!("{child_key}:idle2")),
        ItemClass::ChildDone,
    );
    case(
        "child red",
        &format!("{CHILD_ID}-r3"),
        &child_done_text(
            "lane",
            Some("RED ALERT: idle for 25h, over 24 hours; give it work, stop it, or mark it standing"),
            "BLOCKED: needs a decision",
        ),
        child_done_extra(&format!("{child_key}:idle3")),
        ItemClass::ChildDone,
    );
    // Every agent-watch- subfamily, with the watch-agents opening.
    for (label, id, text) in [
        (
            "batch",
            "agent-watch-0123456789abcdef",
            "[agentctl daemon] 2 agent(s) need attention:\n- lane: dead",
        ),
        (
            "batch requeued",
            "agent-watch-0123456789abcdef-r3",
            "[agentctl daemon] 1 agent(s) need attention:\n- lane: dead",
        ),
        (
            "coordinator blocked",
            "agent-watch-coordinator-blocked-lead-1760000000",
            "[agentctl daemon] lead is waiting at a question or permission prompt in its TUI",
        ),
        (
            "deny",
            "agent-watch-deny-lane-0123456789abcdef-1760000000",
            "[agentctl daemon] lane: your harness asked a person to approve a call",
        ),
        (
            "deny fyi",
            "agent-watch-deny-fyi-lane-0123456789abcdef-1760000000",
            "[agentctl daemon] FYI lane: refused a permission prompt",
        ),
        (
            "jam",
            "agent-watch-jam-lane-1760000000",
            "[agentctl daemon] deliveries to lane are waiting: a lock is held",
        ),
        (
            "masked",
            "agent-watch-masked-lane-42-1760000000",
            "[agentctl daemon] process 42 of agent lane is working inside a masked path",
        ),
        (
            "owner stuck",
            "agent-watch-owner-stuck-lane-1760000000",
            "[agentctl daemon] 19:05 ET: the owner's chat messages to lane are not being read",
        ),
        (
            "held",
            "agent-watch-held-lane-lead-1760000000",
            "[agentctl daemon] messages to lane are held: 2 waiting",
        ),
        (
            "quarantine",
            "agent-watch-quarantine-0123456789abcdef",
            "[agentctl daemon] a message to lane was quarantined as a PROBABLE misroute",
        ),
        (
            "sender states",
            "agent-watch-sender-states-0123456789abcdef",
            "[agentctl daemon] where your messages stand:",
        ),
        (
            "undelivered",
            "agent-watch-undelivered-0123456789abcdef-lead",
            "[agentctl daemon] your message to lane was filed failed",
        ),
        (
            "team declarations",
            "agent-watch-team-declarations-1760000000",
            "[agentctl daemon] agent-teams declaration health: 1 red flag(s)",
        ),
        (
            "team undeliverable",
            "agent-watch-team-undeliverable-0123456789abcdef-1760000000",
            "[agentctl daemon] agent-teams refused 1 inter-team message(s)",
        ),
        (
            "stranded",
            "agent-watch-stranded-notices-0123456789abcdef-1760000000",
            "[agentctl daemon] 1 stranded notice(s) in this registry's .stranded-notices/",
        ),
    ] {
        case(label, id, text, json!({}), ItemClass::Watcher);
    }
    case(
        "status",
        "status-request-0123456789abcdef",
        status,
        json!({"supersede_key": "status-request:lane 0123456789ab"}),
        ItemClass::Watcher,
    );
    case(
        "status requeued",
        "status-request-0123456789abcdef-r2",
        &status.replace("(new)", "(agent went idle with it open)"),
        json!({"supersede_key": "status-request:lane 0123456789ab"}),
        ItemClass::Watcher,
    );
    case(
        "recovery",
        "recovery-my-lane-1a2b-2-r1",
        "[agentctl daemon] my-lane: recovery attempt 2: relaunched",
        json!({"supersede_key": "recovery-my-lane-1a2b"}),
        ItemClass::Watcher,
    );
    case(
        "ladder dry-run",
        "ladder:lane:restart:dry-run",
        "agentctl watch recovery ladder dry-run: agent lane pane p1: blocked for 90s",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "ladder step",
        "ladder:lane:sweep:1-r3",
        "agentctl watch recovery ladder: lane: step sweep (cycle 1)",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "ladder operator",
        "ladder:lane:operatorrequired:2",
        "agentctl watch recovery ladder: lane: step operatorrequired (cycle 2)",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "draft unreadable",
        "draft-unreadable:lane:unreadable:prompt-1",
        "BLOCKED: lane's pane shows no recognisable editor, and a prompt agentctl typed \
          sits stranded in its queue (prompt-1); deliveries to lane have been blocked",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "draft unattributed",
        "draft-unattributed:lane:0123456789abcdef-r1",
        "BLOCKED: lane's composer holds unsubmitted text agentctl cannot attribute (\"half\")",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "draft swept",
        "draft-swept:lane:prompt-1",
        "agentctl watch flushed an unsent draft agentctl had typed into lane's editor \
          (idle sweep): submitted",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "draft blocked",
        "draft-sweep-blocked:lane:prompt-1",
        "BLOCKED: agentctl watch could not flush an unsent draft it typed into lane's \
          editor after 2 tries: no editor",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "backstop held",
        "gen-backstop-held:lane:prompt-1",
        "agentctl watch backstop held: a prompt agentctl delivered to lane looks stuck in \
          its pane, but an approval or permission prompt is showing (allow?)",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "backstop blocked",
        "gen-backstop-blocked:lane:prompt-1-r2",
        "BLOCKED: a prompt agentctl delivered to lane (message prompt-1) is still \
          unsubmitted in pane p1 after 3 Enter press(es)",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "backstop pressed",
        "gen-backstop:lane:prompt-1:2",
        "agentctl watch backstop pressed Enter on a stuck prompt agentctl had delivered \
          to lane (message prompt-1, press 2 of 3): pressed",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "restore watch",
        "watch-1760000000",
        "[agentctl watch] 2 problem(s) it could not repair:\n- agent lane: dead",
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "restore duplicate",
        "watch-duplicate-1760000000000-0",
        "[agentctl watch] duplicate of lane outside the registry's workspace: w1 t1 p1 \
          (reported, not acted on)",
        json!({}),
        ItemClass::Watcher,
    );
    // Peer controls: internal work that is not a watcher notice, and a
    // peer send whose sender reads as agentctl.
    case(
        "restore notice",
        "restore-abcd1234",
        "[agentctl restore] The host restarted: boot abcd1234.",
        json!({"supersede_key": "restore-notice"}),
        ItemClass::Peer,
    );
    case(
        "restore catchup",
        "restore-catchup-abcd1234-lane",
        "[agentctl restore] lane: you were restored after the host restarted (boot abcd).",
        json!({"supersede_key": "restore-catchup"}),
        ItemClass::Peer,
    );
    case(
        "chat reminder",
        &format!("chat-reminder-{}", "a".repeat(64)),
        "[chat-bridge] the owner is still waiting for a reply",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "turnover handoff",
        "turnover-nonce1",
        "[from agentctl-turnover via agentctl]\nthe handoff",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "restart notice",
        "restart-g2-h1",
        "[agentctl] Your harness exited and was restarted at 2026-12-12T00:00:00Z",
        json!({"priority": "normal", "deliver": "turn-boundary"}),
        ItemClass::Peer,
    );
    case(
        "peer stop",
        "peer-1",
        "[from lead via agentctl]\nSTOP now",
        json!({"from": "agentctl"}),
        ItemClass::Peer,
    );
    case(
        "unknown internal",
        "internal-1",
        "[agentctl] a notice from a newer tool",
        json!({"from": "agentctl"}),
        ItemClass::Peer,
    );
    // One spoofed field, or one field that disagrees, demotes nothing. A
    // child-done mismatch with the watcher id and opening stays watcher.
    case(
        "child id alone",
        CHILD_ID,
        "[from lead via agentctl]\nSTOP",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "child key alone",
        "peer-2",
        "[from lead via agentctl]\nSTOP",
        child_done_extra(child_key),
        ItemClass::Peer,
    );
    case(
        "child text alone",
        "peer-3",
        &child,
        json!({}),
        ItemClass::Peer,
    );
    case(
        "child without key",
        CHILD_ID,
        &child,
        json!({}),
        ItemClass::Watcher,
    );
    case(
        "child agent mismatch",
        CHILD_ID,
        &child,
        child_done_extra("child-done:other:child-done:1760000000"),
        ItemClass::Watcher,
    );
    case(
        "child verdict mismatch",
        CHILD_ID,
        &child.replace("- lane: finished", "- other: finished"),
        child_done_extra(child_key),
        ItemClass::Watcher,
    );
    case(
        "child idle0",
        CHILD_ID,
        &child,
        child_done_extra(&format!("{child_key}:idle0")),
        ItemClass::Watcher,
    );
    case(
        "child idle4",
        CHILD_ID,
        &child,
        child_done_extra(&format!("{child_key}:idle4")),
        ItemClass::Watcher,
    );
    case(
        "child clock",
        CHILD_ID,
        &child,
        child_done_extra("child-done:lane:child-done:01760000000"),
        ItemClass::Watcher,
    );
    case(
        "child short hash",
        "agent-watch-done-0123456789abcde",
        &child,
        child_done_extra(child_key),
        ItemClass::Watcher,
    );
    case(
        "child upper hash",
        "agent-watch-done-0123456789ABCDEF",
        &child,
        child_done_extra(child_key),
        ItemClass::Watcher,
    );
    case(
        "child r4",
        &format!("{CHILD_ID}-r4"),
        &child,
        child_done_extra(child_key),
        ItemClass::Watcher,
    );
    case(
        "stored id differs",
        CHILD_ID,
        &child,
        json!({"id": "peer-4", "supersede_key": child_key}),
        ItemClass::Peer,
    );
    case(
        "watcher id alone",
        "agent-watch-0123456789abcdef",
        "STOP",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "watcher opening alone",
        "peer-5",
        "[agentctl daemon] STOP",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "status without key",
        "status-request-0123456789abcdef",
        status,
        json!({}),
        ItemClass::Peer,
    );
    case(
        "status agent mismatch",
        "status-request-0123456789abcdef",
        status,
        json!({"supersede_key": "status-request:other 0123456789ab"}),
        ItemClass::Peer,
    );
    case(
        "status r4",
        "status-request-0123456789abcdef-r4",
        status,
        json!({"supersede_key": "status-request:lane 0123456789ab"}),
        ItemClass::Peer,
    );
    case(
        "recovery attempt mismatch",
        "recovery-lane-1a2b-2",
        "[agentctl daemon] lane: recovery attempt 3: relaunched",
        json!({"supersede_key": "recovery-lane-1a2b"}),
        ItemClass::Peer,
    );
    case(
        "ladder text mismatch",
        "ladder:lane:sweep:1",
        "agentctl watch recovery ladder: other: step sweep (cycle 1)",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "ladder step unknown",
        "ladder:lane:kill:1",
        "agentctl watch recovery ladder: lane: step kill (cycle 1)",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "draft agent mismatch",
        "draft-swept:lane:prompt-1",
        "agentctl watch flushed an unsent draft agentctl had typed into other's editor \
          (idle sweep): submitted",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "backstop press mismatch",
        "gen-backstop:lane:prompt-1:2",
        "agentctl watch backstop pressed Enter on a stuck prompt agentctl had delivered \
          to lane (message prompt-1, press 3 of 3): pressed",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "restore watch requeued",
        "watch-1760000000-r1",
        "[agentctl watch] 1 problem(s) it could not repair:\n- agent lane: dead",
        json!({}),
        ItemClass::Peer,
    );
    case(
        "restore watch text alone",
        "peer-6",
        "[agentctl watch] 1 problem(s) it could not repair:\n- agent lane: dead",
        json!({}),
        ItemClass::Peer,
    );
    // Owner shape wins over every watcher field.
    case(
        "owner child shape",
        CHILD_ID,
        &child,
        json!({"from": "owner", "supersede_key": child_key}),
        ItemClass::Owner,
    );
    case(
        "owner console",
        "console-1",
        "stop that",
        json!({"from": "console:alice", "origin": {"kind": "console"}}),
        ItemClass::Owner,
    );
    for (label, id, text, extra, expected) in cases {
        let (path, document) = rank_item(&id, &text, extra);
        assert_eq!(classify(&path, &document), expected, "{label}: {id}");
    }
    // Effective fields: only the exact child-done notice moves, and only
    // in memory.
    let (path, document) = rank_item(CHILD_ID, &child, child_done_extra(child_key));
    assert_eq!(effective_priority(&path, &document), Priority::Normal);
    assert!(!effective_delivers_now(
        classify(&path, &document),
        &document
    ));
    assert_eq!(document["priority"], "urgent");
    assert_eq!(document["deliver"], "now");
    let (path, document) = rank_item(CHILD_ID, &child, json!({}));
    assert_eq!(effective_priority(&path, &document), Priority::Urgent);
    assert!(effective_delivers_now(
        classify(&path, &document),
        &document
    ));
}

#[test]
fn headless_rank_order_and_the_older_item_barrier() {
    // #2834: from queue order, the Slice C nine items now select one
    // busy batch in the same order the separate writes took, idle
    // owners keep the front, and the barrier binds non-owner normal and
    // low items only. The urgent barrier is gone: older urgents ride, in
    // the pure busy table. Expired and cleared older items are covered
    // by dead filing and the rescan loop, not by selection.
    let watcher = |id: &str, extra: Value| {
        rank_item(id, "[agentctl daemon] 1 agent(s) need attention:", extra)
    };
    let child = child_item();
    let pending = vec![
        watcher("agent-watch-1111111111111111", json!({})), // 0 watcher urgent
        child.clone(),                                      // 1 child-done
        rank_item("peer-1", "STOP", json!({})),             // 2 peer urgent
        rank_item(
            "own-normal",
            "note",
            json!({"from": "owner", "priority": "normal"}),
        ), // 3
        rank_item("normal-1", "note", json!({"priority": "normal"})), // 4
        rank_item("own-urgent", "now", json!({"from": "owner"})), // 5
        rank_item("low-1", "later", json!({"priority": "low"})), // 6
        rank_item(
            "own-low",
            "later",
            json!({"from": "owner", "priority": "low"}),
        ), // 7
        watcher("agent-watch-2222222222222222", json!({})), // 8 watcher urgent
    ];
    assert_eq!(
        idle_order(&facts(&pending)),
        vec![5, 3, 7, 2, 0, 8, 1, 4, 6]
    );
    assert_eq!(
        busy(pending),
        want(
            "mandatory",
            &[
                "own-urgent",
                "peer-1",
                "agent-watch-1111111111111111",
                "agent-watch-2222222222222222",
                "own-normal",
                "own-low",
                CHILD_ID,
                "normal-1",
                "low-1",
            ],
        ),
        "head 5, then 2, 0, 8, 3, 7, 1, 4, 6"
    );

    let barrier = |items: Vec<PendingItem>| overtakes_older(&facts(&items), items.len() - 1);
    let boundary = json!({"deliver": "turn-boundary"});
    // No urgent barrier at any rank, and an older child-done notice
    // never blocks an urgent item.
    assert!(!barrier(vec![
        watcher("agent-watch-1111111111111111", boundary.clone()),
        rank_item("peer-1", "STOP", json!({}))
    ]));
    assert!(!barrier(vec![
        child.clone(),
        rank_item("peer-1", "STOP", json!({}))
    ]));
    assert!(!barrier(vec![
        rank_item("peer-0", "first", boundary),
        rank_item("peer-1", "STOP", json!({}))
    ]));
    assert!(!barrier(vec![
        rank_item(
            "own-0",
            "first",
            json!({"from": "owner", "deliver": "turn-boundary"})
        ),
        watcher("agent-watch-1111111111111111", json!({}))
    ]));
    // A normal now item waits for the older child-done notice, a low one
    // for an older low one, and the owner is exempt.
    assert!(barrier(vec![
        child,
        rank_item("normal-1", "now", json!({"priority": "normal"}))
    ]));
    assert!(barrier(vec![
        rank_item(
            "low-0",
            "first",
            json!({"priority": "low", "deliver": "turn-boundary"})
        ),
        rank_item("low-1", "now", json!({"priority": "low"}))
    ]));
    assert!(!barrier(vec![
        rank_item(
            "normal-0",
            "first",
            json!({"priority": "normal", "deliver": "turn-boundary"})
        ),
        rank_item(
            "own-1",
            "now",
            json!({"from": "owner", "priority": "normal"})
        )
    ]));
}

#[test]
fn busy_selection_head_backlog_special_barrier_and_no_urgent_loop() {
    // #2834 Slice D P1: the head by rank, the bounded backlog in
    // reading order, the special barrier, a special head alone, and the
    // unchanged no-urgent-head loop. Vector order is queue order.
    let (u, n, l, now, tb) = ("urgent", "normal", "low", "now", "turn-boundary");
    let w1 = "agent-watch-1111111111111111";
    let w2 = "agent-watch-2222222222222222";
    // One full batch. A peer head is followed by an owner turn-boundary
    // urgent, owner low precedes peer normal, child-done keeps its
    // normal queue place, and a normal `now` item is in its place too.
    assert_eq!(
        busy(vec![
            child_item(),
            watcher_item(w1, u, tb),
            plain_item("low-1", l, tb),
            plain_item("peer-tb", u, tb),
            owner_item("own-urgent-tb", u, tb),
            plain_item("n1", n, tb),
            plain_item("peer-head", u, now),
            owner_item("own-low", l, tb),
            watcher_item(w2, u, now),
            owner_item("own-normal", n, tb),
            plain_item("n-now", n, now),
            plain_item("peer-now", u, now),
            plain_item("low-2", l, now),
        ]),
        want(
            "mandatory",
            &[
                "peer-head",
                "own-urgent-tb",
                "peer-tb",
                "peer-now",
                w1,
                w2,
                "own-normal",
                "own-low",
                CHILD_ID,
                "n1",
                "n-now",
                "low-1",
                "low-2",
            ],
        )
    );
    // Head by rank then queue order; a watcher head carries backlog; a
    // turn-boundary urgent alone is not a head.
    assert_eq!(
        busy(vec![
            watcher_item(w1, u, now),
            plain_item("peer-1", u, now),
            owner_item("own-1", u, now),
        ]),
        want("mandatory", &["own-1", "peer-1", w1])
    );
    assert_eq!(
        busy(vec![watcher_item(w1, u, now), plain_item("n1", n, tb)]),
        want("mandatory", &[w1, "n1"])
    );
    assert_eq!(busy(vec![plain_item("peer-tb", u, tb)]), None);
    assert_eq!(
        busy(vec![plain_item("peer-tb", u, tb), plain_item("n1", n, tb)]),
        None
    );
    // The deleted older-urgent barrier: older turn-boundary urgents of
    // the same and a higher rank ride behind the head, and a watcher
    // head carries an older peer one.
    assert_eq!(
        busy(vec![
            plain_item("peer-tb", u, tb),
            owner_item("own-tb", u, tb),
            plain_item("peer-head", u, now),
        ]),
        want("mandatory", &["peer-head", "own-tb", "peer-tb"])
    );
    assert_eq!(
        busy(vec![
            plain_item("peer-tb", u, tb),
            watcher_item(w1, u, tb),
            watcher_item(w2, u, now),
        ]),
        want("mandatory", &[w2, "peer-tb", w1])
    );
    // A special before and after the head: non-urgent work before it
    // rides, work behind it does not, and batchable urgents pass it.
    assert_eq!(
        busy(vec![
            plain_item("n0", n, tb),
            slash_item("compact-1", n, tb),
            plain_item("n1", n, tb),
            plain_item("head", u, now),
            watcher_item(w1, u, now),
        ]),
        want("mandatory", &["head", w1, "n0"])
    );
    assert_eq!(
        busy(vec![
            plain_item("n0", n, tb),
            plain_item("head", u, now),
            slash_item("compact-1", n, tb),
            plain_item("n1", n, tb),
            plain_item("peer-tb", u, tb),
        ]),
        want("mandatory", &["head", "peer-tb", "n0"])
    );
    // A special urgent never rides; an urgent or low special is still
    // the first special; of two specials the first bounds the backlog.
    let handoff = |id: &str, deliver: &str| {
        rank_item(
            id,
            "handoff body",
            json!({"priority": "urgent", "deliver": deliver}),
        )
    };
    assert_eq!(
        busy(vec![
            plain_item("n0", n, tb),
            handoff("turnover-nonce1", tb),
            plain_item("head", u, now),
            plain_item("n1", n, tb),
        ]),
        want("mandatory", &["head", "n0"])
    );
    for priority in [u, l] {
        assert_eq!(
            busy(vec![
                plain_item("n0", n, tb),
                slash_item("compact-1", priority, tb),
                plain_item("n1", n, tb),
                plain_item("head", u, now),
            ]),
            want("mandatory", &["head", "n0"]),
            "{priority} special"
        );
    }
    assert_eq!(
        busy(vec![
            plain_item("n0", n, tb),
            slash_item("compact-1", n, tb),
            plain_item("n1", n, tb),
            slash_item("compact-2", n, tb),
            plain_item("head", u, now),
        ]),
        want("mandatory", &["head", "n0"])
    );
    // A special head goes alone, with backlog waiting: a console slash
    // line and an urgent turnover handoff.
    let console_slash = rank_item(
        "console-1",
        "/compact",
        json!({"from": "console:alice", "origin": {"kind": "console"},
               "priority": "urgent", "deliver": "now"}),
    );
    assert_eq!(
        busy(vec![
            plain_item("n1", n, tb),
            plain_item("peer-1", u, now),
            console_slash,
        ]),
        want("single", &["console-1"])
    );
    assert_eq!(
        busy(vec![
            plain_item("n1", n, tb),
            watcher_item(w1, u, now),
            handoff("turnover-nonce1", now),
        ]),
        want("single", &["turnover-nonce1"])
    );
    // No urgent head: turn-boundary work still waits, the older-item
    // barrier binds non-owner normal and low items, a blocked normal
    // leaves an eligible low item, and the owner is exempt in priority
    // order. A normal `now` item carries nothing.
    assert_eq!(busy(vec![plain_item("n1", n, tb)]), None);
    assert_eq!(busy(vec![child_item()]), None);
    assert_eq!(
        busy(vec![plain_item("a1", n, tb), plain_item("b1", n, now)]),
        None
    );
    assert_eq!(busy(vec![child_item(), plain_item("b1", n, now)]), None);
    assert_eq!(
        busy(vec![
            plain_item("low-0", l, tb),
            plain_item("low-1", l, now)
        ]),
        None
    );
    assert_eq!(
        busy(vec![
            plain_item("a1", n, tb),
            plain_item("b1", n, now),
            plain_item("low-1", l, now),
        ]),
        want("single", &["low-1"])
    );
    assert_eq!(
        busy(vec![
            plain_item("a1", n, tb),
            owner_item("own-low", l, now),
            owner_item("own-normal", n, now),
        ]),
        want("single", &["own-normal"])
    );
    assert_eq!(
        busy(vec![
            plain_item("low-0", l, tb),
            owner_item("own-low", l, now)
        ]),
        want("single", &["own-low"])
    );
    assert_eq!(
        busy(vec![
            plain_item("peer-tb", u, tb),
            plain_item("n-now", n, now)
        ]),
        want("single", &["n-now"])
    );
    assert_eq!(
        busy(vec![
            plain_item("n-now", n, now),
            plain_item("n1", n, tb),
            plain_item("low-1", l, tb),
        ]),
        want("single", &["n-now"])
    );
    assert_eq!(
        busy(vec![
            plain_item("low-1", l, now),
            plain_item("n-now", n, now)
        ]),
        want("single", &["n-now"])
    );
}

#[test]
fn busy_selection_size_head_first_stop_at_first_non_fit() {
    // #2834 Slice D P2: real text sizes against the real limit, the
    // existing batch_groups arithmetic exactly. No true-length bound is
    // asserted: a group at the limit can pass it by the count heading.
    let (u, n, l, now, tb) = ("urgent", "normal", "low", "now", "turn-boundary");
    // The head is first even when owner and normal items are large. The
    // group stops at the owner normal item that does not fit, a small
    // later item is not skipped to, and the tail is exactly the rest.
    let queue = vec![
        plain_item("small-n", n, tb),
        owner_sized_item("own-normal", n, tb, 70_000),
        owner_sized_item("own-urgent-tb", u, tb, 70_000),
        plain_item("head", u, now),
        plain_item("small-low", l, tb),
    ];
    let group = busy(queue.clone());
    assert_eq!(
        group,
        want("mandatory", &["head", "own-urgent-tb"]),
        "head first, then the owner urgent; the owner normal does not fit"
    );
    let chosen: Vec<String> = group.map(|(_, ids)| ids).unwrap_or_default();
    let tail: Vec<&str> = queue
        .iter()
        .map(|(_, document)| document["id"].as_str().unwrap())
        .filter(|id| !chosen.iter().any(|chosen| chosen == id))
        .collect();
    assert_eq!(tail, vec!["small-n", "own-normal", "small-low"]);
    // An oversized head is single, and so is a head whose first backlog
    // item does not fit, so no batch_id is stamped.
    assert_eq!(
        busy(vec![
            sized_item("head", u, now, 130_000),
            plain_item("n1", n, tb),
        ]),
        want("single", &["head"])
    );
    assert_eq!(
        busy(vec![
            sized_item("head", u, now, 70_000),
            sized_item("peer-tb", u, tb, 70_000),
            plain_item("n1", n, tb),
        ]),
        want("single", &["head"])
    );
    // Exact fit and one byte over, with the section heading counted by
    // computing batch_section rather than restating the heading.
    let head = plain_item("head", u, now);
    let probe = sized_item("n1", n, tb, 0);
    let room = crate::agent::MAX_TYPED_PROMPT_BYTES
        - (batch_section(&head.1).len() + 2)
        - (batch_section(&probe.1).len() + 2);
    assert_eq!(
        busy(vec![head.clone(), sized_item("n1", n, tb, room)]),
        want("mandatory", &["head", "n1"])
    );
    assert_eq!(
        busy(vec![head, sized_item("n1", n, tb, room + 1)]),
        want("single", &["head"])
    );
}

#[test]
fn busy_selection_fairness_release_and_special_hold() {
    // #2834 Slice D P3, with #2590: the counters and their precedence.
    let (u, n, l, now, tb) = ("urgent", "normal", "low", "now", "turn-boundary");
    // A boundary-due aged batchable normal goes alone before a peer
    // urgent; the same normal fresh rides; three mid-turn starts release
    // it fresh; child-done can be the oldest normal.
    let queue = || vec![plain_item("n1", n, tb), plain_item("peer-1", u, now)];
    assert_eq!(
        busy_at(queue(), sel_state(1, 0), &[("n1", 1)]),
        want("single", &["n1"])
    );
    assert_eq!(
        busy_at(queue(), sel_state(1, 0), &[("n1", 2)]),
        want("mandatory", &["peer-1", "n1"])
    );
    assert_eq!(
        busy_at(queue(), sel_state(0, 3), &[("n1", 2)]),
        want("single", &["n1"])
    );
    assert_eq!(
        busy_at(
            vec![
                child_item(),
                plain_item("n1", n, tb),
                plain_item("peer-1", u, now)
            ],
            sel_state(0, 3),
            &[],
        ),
        want("single", &[CHILD_ID])
    );
    // A newer batchable normal never replaces an older special, and the
    // release can pass a special that is not the oldest normal (the
    // backstop single, kept openly).
    assert_eq!(
        busy_at(
            vec![
                slash_item("compact-1", n, tb),
                plain_item("n1", n, tb),
                plain_item("peer-1", u, now),
            ],
            sel_state(1, 0),
            &[("compact-1", 1), ("n1", 1)],
        ),
        None
    );
    assert_eq!(
        busy_at(
            vec![slash_item("compact-1", u, tb), plain_item("n1", n, tb)],
            sel_state(1, 0),
            &[("n1", 1)],
        ),
        want("single", &["n1"])
    );
    // An owner urgent `now` item suppresses the release and carries the
    // aged normal. An owner turn-boundary urgent and an owner normal
    // `now` item do not.
    assert_eq!(
        busy_at(
            vec![
                plain_item("n1", n, tb),
                plain_item("peer-1", u, now),
                owner_item("own-1", u, now),
            ],
            sel_state(1, 0),
            &[("n1", 1)],
        ),
        want("mandatory", &["own-1", "peer-1", "n1"])
    );
    for owner in [owner_item("own-1", u, tb), owner_item("own-1", n, now)] {
        assert_eq!(
            busy_at(
                vec![plain_item("n1", n, tb), owner, plain_item("peer-1", u, now)],
                sel_state(1, 0),
                &[("n1", 1)],
            ),
            want("single", &["n1"])
        );
    }
    // The special hold: every non-owner item is held, low included; an
    // owner urgent goes strictly alone; an owner normal `now` item may
    // still go. Fairness-due, not seen-age, makes the hold.
    let held = || {
        vec![
            slash_item("compact-1", n, tb),
            plain_item("peer-1", u, now),
            plain_item("n-now", n, now),
            plain_item("low-1", l, now),
        ]
    };
    assert_eq!(busy_at(held(), sel_state(0, 3), &[("compact-1", 2)]), None);
    let mut with_owner = held();
    with_owner.push(owner_item("own-normal", n, tb));
    with_owner.push(owner_item("own-1", u, now));
    assert_eq!(
        busy_at(with_owner, sel_state(0, 3), &[("compact-1", 2)]),
        want("single", &["own-1"])
    );
    let mut owner_normal = held();
    owner_normal.push(owner_item("own-normal", n, now));
    assert_eq!(
        busy_at(owner_normal, sel_state(0, 3), &[("compact-1", 2)]),
        want("single", &["own-normal"])
    );
    // Low alone is never released by fairness.
    assert_eq!(
        busy_at(vec![plain_item("low-1", l, tb)], sel_state(1, 3), &[]),
        None
    );
}

#[test]
fn idle_selection_preserves_owner_first_special_and_prefix() {
    // #2834 Slice D P4: idle rules unchanged, dead filing aside.
    let (u, n, l, now, tb) = ("urgent", "normal", "low", "now", "turn-boundary");
    let w1 = "agent-watch-1111111111111111";
    assert_eq!(idle_at(Vec::new(), sel_state(0, 0), &[]), None);
    assert_eq!(
        idle_at(
            vec![
                watcher_item(w1, u, tb),
                child_item(),
                plain_item("low-1", l, tb),
                plain_item("peer-1", u, tb),
                owner_item("own-low", l, tb),
                plain_item("n1", n, tb),
                owner_item("own-1", u, now),
            ],
            sel_state(0, 0),
            &[],
        ),
        want(
            "combined",
            &["own-1", "own-low", "peer-1", w1, CHILD_ID, "n1", "low-1"],
        )
    );
    // An aged special alone before non-owner work, by seen-age or by an
    // urgent-only boundary.
    let queue = || {
        vec![
            plain_item("peer-1", u, tb),
            slash_item("compact-1", n, tb),
            plain_item("n1", n, tb),
        ]
    };
    assert_eq!(
        idle_at(queue(), sel_state(0, 0), &[("compact-1", 1)]),
        want("single", &["compact-1"])
    );
    assert_eq!(
        idle_at(queue(), sel_state(1, 0), &[("compact-1", 2)]),
        want("single", &["compact-1"])
    );
    // An owner item beats the aged special and may carry urgents in the
    // delivery-order prefix, unlike the busy special hold.
    assert_eq!(
        idle_at(
            vec![
                slash_item("compact-1", n, tb),
                plain_item("peer-1", u, tb),
                owner_item("own-normal", n, tb),
            ],
            sel_state(1, 0),
            &[("compact-1", 1)],
        ),
        want("combined", &["own-normal", "peer-1"])
    );
    // A fresh special can be overtaken by one prefix batch, by design.
    assert_eq!(
        idle_at(
            vec![
                plain_item("n0", n, tb),
                slash_item("compact-1", n, tb),
                plain_item("peer-1", u, tb),
            ],
            sel_state(0, 0),
            &[("compact-1", 2)],
        ),
        want("combined", &["peer-1", "n0"])
    );
    // A special first item goes alone.
    assert_eq!(
        idle_at(
            vec![slash_item("compact-1", n, tb), plain_item("n1", n, tb)],
            sel_state(0, 0),
            &[("compact-1", 2)],
        ),
        want("single", &["compact-1"])
    );
    // Only the first size group, no skip-to-fit.
    assert_eq!(
        idle_at(
            vec![
                plain_item("n1", n, tb),
                sized_item("n2", n, tb, 70_000),
                sized_item("n3", n, tb, 70_000),
                plain_item("n4", n, tb),
            ],
            sel_state(0, 0),
            &[],
        ),
        want("combined", &["n1", "n2"])
    );
}

#[test]
fn pending_files_every_dead_item_before_scheduling() {
    // #2834 Slice D I1: expired, tombstoned, and already-retired items
    // are cancelled in the scheduling scan itself, beside live work, so
    // selection never sees them and a dead normal holds no age.
    let fixture = Fixture::new("dead-pending", "normal");
    for id in ["dead-urgent-tb", "dead-large"] {
        // Cancel before the enqueue, which leaves a waiting tombstone;
        // cancelling a pending item with the lock free would set it
        // aside itself and prove nothing about the scan.
        queue::cancel(&fixture.queue(), id, "test tombstone").unwrap();
    }
    fixture.enqueue(
        "dead-owner",
        "expired owner urgent",
        json!({"from": "owner", "priority": "urgent", "deliver": "now",
               "queued_at": 1, "not_after": 1}),
    );
    fixture.enqueue(
        "dead-urgent-tb",
        "tombstoned turn-boundary urgent",
        json!({"priority": "urgent", "deliver": "turn-boundary", "queued_at": 2}),
    );
    fixture.enqueue("n1", "live normal", json!({"queued_at": 3}));
    fixture.enqueue(
        "dead-slash",
        "/compact",
        json!({"queued_at": 4, "not_after": 1}),
    );
    fixture.enqueue(
        "dead-large",
        &large_text("tombstoned large normal", 70_000),
        json!({"queued_at": 5}),
    );
    fixture.enqueue("retired-1", "already retired", json!({"queued_at": 6}));
    // A copy already in cancelled/, planted by copying the pending
    // file, since enqueue refuses a duplicate id.
    let mut retired =
        queue::load_message(&fixture.queue().join("inbox.v2/retired-1.json")).unwrap();
    retired.insert("cancel_reason".to_owned(), json!("cancelled"));
    fs::create_dir_all(fixture.queue().join("cancelled")).unwrap();
    atomic_json(
        &fixture.queue().join("cancelled/retired-1.json"),
        &Value::Object(retired),
    )
    .unwrap();
    fixture.enqueue("n2", "live normal two", json!({"queued_at": 7}));
    let mut wrapper = bare_wrapper(&fixture);
    let live = wrapper.pending().unwrap();
    let ids: Vec<&str> = live
        .iter()
        .map(|(_, document)| document["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["n1", "n2"]);
    for (id, reason) in [
        ("dead-owner", "expired"),
        ("dead-urgent-tb", "cancelled"),
        ("dead-slash", "expired"),
        ("dead-large", "cancelled"),
        ("retired-1", "cancelled"),
    ] {
        assert_eq!(
            fixture.state(id),
            Some(queue::MessageState::Cancelled),
            "{id}"
        );
        let cancelled =
            queue::load_message(&fixture.queue().join(format!("cancelled/{id}.json"))).unwrap();
        assert_eq!(cancelled["cancel_reason"], reason, "{id}");
        assert!(
            !wrapper.normal_seen_at.contains_key(id),
            "{id} holds no age"
        );
    }
    assert_eq!(wrapper.normal_seen_at.len(), 2);
}

/// Plant one queue item in `lane`, as its writer would.
fn plant_ordered(fixture: &Fixture, lane: queue::Lane, id: &str, text: &str, extra: Value) {
    queue::enqueue_into(
        &fixture.queue(),
        lane,
        Some(id),
        true,
        &Blocking,
        |identifier| {
            let mut item = json!({"id": identifier, "text": text, "queued_at": 0,
                              "delivery_attempts": 0, "from": "agentctl",
                              "priority": "normal", "deliver": "turn-boundary"});
            if let (Some(item), Some(extra)) = (item.as_object_mut(), extra.as_object()) {
                item.extend(extra.clone());
            }
            item
        },
    )
    .unwrap();
}

/// One idle delivery through the real scan, selection and claim,
/// settled to `processed/` as a started turn settles it: the ids the
/// harness was handed, in order, or `None` when nothing may go.
fn drive_idle(wrapper: &mut Wrapper) -> Option<Vec<String>> {
    let pending = wrapper.pending().unwrap();
    let state = SelectionState {
        boundary: wrapper.boundary,
        urgent_only_boundaries: 0,
        turn_mid_urgent_starts: 0,
    };
    let delivered = match select_idle(pending, state, &wrapper.normal_seen_at)? {
        Selection::Single((path, document)) => wrapper.deliver(&path, document).unwrap(),
        Selection::Combined {
            items,
            mandatory_head,
        } => wrapper.deliver_batch(items, mandatory_head).unwrap(),
    };
    assert!(delivered, "a selected item was refused at claim");
    let current = wrapper.current.take().expect("a current input");
    let mut ids = vec![current.queue_id.clone()];
    ids.extend(current.batch.iter().map(|member| member.queue_id.clone()));
    for path in std::iter::once(current.inflight)
        .chain(current.batch.into_iter().map(|member| member.inflight))
    {
        let filename = path.file_name().unwrap().to_owned();
        transition(&path, &wrapper.directories.processed.join(filename)).unwrap();
    }
    wrapper.boundary += 1;
    Some(ids)
}

#[test]
fn an_after_item_never_runs_before_the_slash_it_follows() {
    // Owner 358: the pair as the start queues it — orientation first
    // in inbox/ with its `after`, the bare slash beside it — and an
    // owner item that arrived before the wrapper's first pickup. The
    // owner may still run before the brief, as owner work always
    // could; the teaching can never run before the slash, and it
    // runs alone when it does.
    let fixture = Fixture::new("ordered-after", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "orientation-1",
        "You are agent, an agent managed through agentctl.",
        json!({"queued_at": 1, "delivery_order": {"kind": "after", "id": "brief-1"}}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "brief-1",
        "/goal finish it",
        json!({"queued_at": 2}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "owner-1",
        "owner note",
        json!({"queued_at": 3, "from": "owner"}),
    );
    let mut wrapper = bare_wrapper(&fixture);
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["owner-1".to_owned()]));
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["brief-1".to_owned()]));
    assert_eq!(
        drive_idle(&mut wrapper),
        Some(vec!["orientation-1".to_owned()])
    );
    assert_eq!(drive_idle(&mut wrapper), None);

    // A dependency this scan files dead releases its dependent in
    // the same scan, and a missing one (a crash mid-pair) releases
    // it too: teaching a fresh lane beats wedging it.
    for case in ["tombstoned", "missing", "inflight"] {
        let fixture = Fixture::new(&format!("ordered-{case}"), "normal");
        plant_ordered(
            &fixture,
            queue::Lane::Inbox,
            "orientation-1",
            "teaching",
            json!({"queued_at": 1, "delivery_order": {"kind": "after", "id": "brief-1"}}),
        );
        if case != "missing" {
            plant_ordered(
                &fixture,
                queue::Lane::InboxV2,
                "brief-1",
                "/goal finish it",
                json!({"queued_at": 2}),
            );
        }
        if case == "tombstoned" {
            plant_tombstone(&fixture, "brief-1");
        }
        if case == "inflight" {
            let directories = prepare(&fixture.queue()).unwrap();
            transition(
                &directories.inbox_v2.join("brief-1.json"),
                &directories.inflight.join("brief-1.json"),
            )
            .unwrap();
        }
        let mut wrapper = bare_wrapper(&fixture);
        if case == "inflight" {
            assert_eq!(drive_idle(&mut wrapper), None, "{case}");
        } else {
            assert_eq!(
                drive_idle(&mut wrapper),
                Some(vec!["orientation-1".to_owned()]),
                "{case}"
            );
        }
    }

    // Never in a batch, from either side of the ordinary work.
    let fixture = Fixture::new("ordered-batch", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n1",
        "one",
        json!({"queued_at": 1}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "orientation-1",
        "teaching",
        json!({"queued_at": 2, "delivery_order": {"kind": "after", "id": "gone-1"}}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n2",
        "two",
        json!({"queued_at": 3}),
    );
    let mut wrapper = bare_wrapper(&fixture);
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["n1".to_owned()]));
    assert_eq!(
        drive_idle(&mut wrapper),
        Some(vec!["orientation-1".to_owned()])
    );
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["n2".to_owned()]));
}

#[test]
fn a_barrier_holds_owner_work_and_a_malformed_one_files_invalid() {
    let fixture = Fixture::new("ordered-barrier", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "owner-1",
        "owner urgent",
        json!({"queued_at": 1, "from": "owner", "priority": "urgent", "deliver": "now"}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "notice-1",
        "fresh notice",
        json!({"queued_at": 2, "delivery_order": {"kind": "barrier", "sequence": 1}}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "orientation-1",
        "teaching",
        json!({"queued_at": 3, "delivery_order": {"kind": "barrier", "sequence": 0}}),
    );
    let mut wrapper = bare_wrapper(&fixture);
    // Mid-turn nothing goes: the barrier waits for a boundary and
    // the urgent owner item can't pass it.
    let pending = wrapper.pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert!(select_busy(
        pending,
        SelectionState {
            boundary: wrapper.boundary,
            urgent_only_boundaries: 0,
            turn_mid_urgent_starts: 0,
        },
        &wrapper.normal_seen_at,
    )
    .is_none());
    assert_eq!(
        drive_idle(&mut wrapper),
        Some(vec!["orientation-1".to_owned()])
    );
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["notice-1".to_owned()]));
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["owner-1".to_owned()]));

    // Malformed counts as the head and files invalid at its own
    // turn, and the filing then keeps holding the queue: the scan
    // reads the failed barriers afresh, so this same pass offers
    // selection nothing rather than reselecting held work. Planted
    // by hand, since enqueue refuses the shape.
    let fixture = Fixture::new("ordered-malformed", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n1",
        "one",
        json!({"queued_at": 2}),
    );
    let directories = prepare(&fixture.queue()).unwrap();
    atomic_json(
        &directories.inbox.join("bad-1.json"),
        &json!({"id": "bad-1", "text": "teaching", "queued_at": 1, "delivery_attempts": 0,
                "delivery_order": {"kind": "barrier", "sequence": "0"}}),
    )
    .unwrap();
    let mut wrapper = bare_wrapper(&fixture);
    assert_eq!(drive_idle(&mut wrapper), None);
    assert!(wrapper.pending().unwrap().is_empty());
    assert_eq!(fixture.state("bad-1"), Some(queue::MessageState::Failed));
    let sidecar = fs::read_to_string(fixture.queue().join("failed/bad-1.json.error")).unwrap();
    assert!(sidecar.contains("invalid delivery_order"), "{sidecar}");
    queue::cancel(&fixture.queue(), "bad-1", "hand edit, not wanted").unwrap();
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["n1".to_owned()]));

    // The claim is decisive: a barrier that arrives between the
    // scan and the claim refuses the ordinary item and the batch
    // alike, and the rescan offers the barrier.
    let fixture = Fixture::new("ordered-claim", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n1",
        "one",
        json!({"queued_at": 1}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n2",
        "two",
        json!({"queued_at": 2}),
    );
    let mut wrapper = bare_wrapper(&fixture);
    let snapshot = wrapper.pending().unwrap();
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "orientation-1",
        "teaching",
        json!({"queued_at": 3, "delivery_order": {"kind": "barrier", "sequence": 0}}),
    );
    assert!(!wrapper
        .deliver(&snapshot[0].0, snapshot[0].1.clone())
        .unwrap());
    assert!(!wrapper.deliver_batch(snapshot, false).unwrap());
    assert_eq!(
        drive_idle(&mut wrapper),
        Some(vec!["orientation-1".to_owned()])
    );
}

#[test]
fn a_failed_barrier_ends_the_headless_pass_until_an_operator_answers_it() {
    // A failed sequence 0 offers selection nothing, owner work
    // included. Anything else would spin: the claim-time gate
    // refuses the held item, and the rescan would select it again.
    let fixture = Fixture::new("ordered-failed", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "owner-1",
        "owner urgent",
        json!({"queued_at": 1, "from": "owner", "priority": "urgent", "deliver": "now"}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "orientation-1",
        "teaching",
        json!({"queued_at": 2, "delivery_order": {"kind": "barrier", "sequence": 0}}),
    );
    let directories = prepare(&fixture.queue()).unwrap();
    transition(
        &directories.inbox.join("orientation-1.json"),
        &directories.failed.join("orientation-1.json"),
    )
    .unwrap();
    let mut wrapper = bare_wrapper(&fixture);
    assert!(wrapper.pending().unwrap().is_empty());
    // The wrapper doesn't enforce the pending bound, but the queue
    // can change hands, so the scan records the hold as a pane
    // drain does before anything settles the barrier.
    assert!(
        queue::load_message(&directories.inbox_v2.join("owner-1.json"))
            .unwrap()
            .contains_key(queue::DELIVERY_ORDER_HELD_AT)
    );
    assert_eq!(drive_idle(&mut wrapper), None);
    // A contended cancel's tombstone, planted by hand: the scan
    // moves the release onto the filing instead of leaving the
    // tombstone as the only record.
    plant_tombstone(&fixture, "orientation-1");
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["owner-1".to_owned()]));
    assert!(!directories.cancel.join("orientation-1.json").exists());
    assert!(
        queue::load_message(&directories.failed.join("orientation-1.json"))
            .unwrap()
            .contains_key(queue::DELIVERY_ORDER_RELEASED_AT)
    );

    // Pending and failed rank together, as the pane gate ranks them:
    // a pending sequence 0 still goes in front of a failed
    // sequence 1, and only then does the queue stop.
    let fixture = Fixture::new("ordered-failed-sequence", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n1",
        "one",
        json!({"queued_at": 1}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "orientation-1",
        "teaching",
        json!({"queued_at": 2, "delivery_order": {"kind": "barrier", "sequence": 0}}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "notice-1",
        "fresh notice",
        json!({"queued_at": 3, "delivery_order": {"kind": "barrier", "sequence": 1}}),
    );
    let directories = prepare(&fixture.queue()).unwrap();
    transition(
        &directories.inbox.join("notice-1.json"),
        &directories.failed.join("notice-1.json"),
    )
    .unwrap();
    let mut wrapper = bare_wrapper(&fixture);
    assert_eq!(
        drive_idle(&mut wrapper),
        Some(vec!["orientation-1".to_owned()])
    );
    assert_eq!(drive_idle(&mut wrapper), None);
}

#[test]
fn a_dead_mandatory_head_writes_nothing_and_a_dead_backlog_member_is_skipped() {
    // #2834 Slice D I2: the delivery race, direct, with no harness
    // timing and no timeout as proof. A mandatory head that dies after
    // the snapshot answers false before any backlog file is touched, so
    // the caller rescans; a dead backlog member is skipped, with no
    // backfill from the tail.
    for case in ["tombstoned", "removed", "expired", "consumed"] {
        let fixture = Fixture::new(&format!("dead-head-{case}"), "normal");
        fixture.enqueue(
            "head",
            "urgent head",
            json!({"priority": "urgent", "deliver": "now", "queued_at": 1}),
        );
        fixture.enqueue("n1", "normal one", json!({"queued_at": 2}));
        fixture.enqueue("n2", "normal two", json!({"queued_at": 3}));
        let mut wrapper = bare_wrapper(&fixture);
        let mut group = wrapper.pending().unwrap();
        let backlog: Vec<Vec<u8>> = group[1..]
            .iter()
            .map(|(path, _)| fs::read(path).unwrap())
            .collect();
        match case {
            "tombstoned" => plant_tombstone(&fixture, "head"),
            "removed" => fs::remove_file(&group[0].0).unwrap(),
            // Time passing between the scan and the delivery lock: the
            // snapshot document is what delivery rechecks, with a fresh
            // clock.
            "expired" => {
                group[0].1.insert("not_after".to_owned(), json!(1));
            }
            _ => {
                wrapper
                    .consume
                    .insert("head".to_owned(), ("approval-1".to_owned(), Instant::now()));
            }
        }
        let paths: Vec<PathBuf> = group[1..].iter().map(|(path, _)| path.clone()).collect();
        assert!(!wrapper.deliver_batch(group, true).unwrap(), "{case}");
        assert!(wrapper.current.is_none(), "{case}");
        for (path, bytes) in paths.iter().zip(&backlog) {
            assert_eq!(&fs::read(path).unwrap(), bytes, "{case}: backlog unchanged");
        }
        assert_eq!(
            fixture.state("n1"),
            Some(queue::MessageState::Pending),
            "{case}"
        );
        assert_eq!(
            fixture.state("n2"),
            Some(queue::MessageState::Pending),
            "{case}"
        );
    }
    // A dead backlog member is skipped, the head and the rest are
    // claimed, and a tail item outside the group is not backfilled.
    let fixture = Fixture::new("dead-backlog", "normal");
    fixture.enqueue(
        "head",
        "urgent head",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 1}),
    );
    fixture.enqueue("n1", "normal one", json!({"queued_at": 2}));
    fixture.enqueue("n2", "normal two", json!({"queued_at": 3}));
    fixture.enqueue("tail", "tail item", json!({"queued_at": 4}));
    let mut wrapper = bare_wrapper(&fixture);
    let mut group = wrapper.pending().unwrap();
    group.truncate(3);
    plant_tombstone(&fixture, "n1");
    assert!(wrapper.deliver_batch(group, true).unwrap());
    let current = wrapper.current.as_ref().expect("head claimed");
    assert_eq!(current.queue_id, "head");
    let members: Vec<&str> = current
        .batch
        .iter()
        .map(|member| member.queue_id.as_str())
        .collect();
    assert_eq!(members, vec!["n2"]);
    assert_eq!(fixture.state("n1"), Some(queue::MessageState::Cancelled));
    assert_eq!(fixture.state("tail"), Some(queue::MessageState::Pending));
    // An idle group with a dead first member still claims the rest.
    let fixture = Fixture::new("dead-idle-first", "normal");
    fixture.enqueue("n1", "normal one", json!({"queued_at": 1}));
    fixture.enqueue("n2", "normal two", json!({"queued_at": 2}));
    fixture.enqueue("n3", "normal three", json!({"queued_at": 3}));
    let mut wrapper = bare_wrapper(&fixture);
    let group = wrapper.pending().unwrap();
    plant_tombstone(&fixture, "n1");
    assert!(wrapper.deliver_batch(group, false).unwrap());
    let current = wrapper.current.as_ref().expect("prefix claimed");
    assert_eq!(current.queue_id, "n2");
    assert_eq!(current.batch.len(), 1);
    assert_eq!(current.batch[0].queue_id, "n3");
}

#[test]
fn two_child_done_notices_and_a_peer_urgent_make_one_mid_turn_input() {
    // #2834 Slice D acceptance, manystream: one held scan, one combined
    // input, STOP first, both notices verbatim, one batch_id, and one
    // queued event for the peer only (#2834 decision 14).
    let fixture = Fixture::new("backlog-acceptance", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    assert_eq!(fixture.request("hold")["ok"], true);
    let other_id = "agent-watch-done-fedcba9876543210";
    let first = child_done_text("lane", None, "DONE: FIRST-CHILD complete");
    let second = child_done_text("other", None, "DONE: SECOND-CHILD complete");
    fixture.enqueue(
        CHILD_ID,
        &first,
        json!({"from": "watcher-lane", "priority": "urgent", "deliver": "now",
               "queued_at": 1,
               "supersede_key": "child-done:lane:child-done:1760000000"}),
    );
    fixture.enqueue(
        other_id,
        &second,
        json!({"from": "watcher-lane", "priority": "urgent", "deliver": "now",
               "queued_at": 2,
               "supersede_key": "child-done:other:child-done:1760000001"}),
    );
    fixture.enqueue(
        "peer-1",
        "STOP-MARKER ENDTURN",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 3}),
    );
    assert_eq!(fixture.request("release")["ok"], true);
    fixture.wait("second notice started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == other_id)
    });
    fixture.wait("one turn in total", || {
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "turn.completed")
            .count()
            == 1
    });
    assert_eq!(
        started_ids(&fixture),
        ["start1", "peer-1", CHILD_ID, other_id]
    );
    let batch = batch_id_of(&fixture, "peer-1");
    assert!(batch.is_string(), "{batch}");
    assert_eq!(batch_id_of(&fixture, CHILD_ID), batch);
    assert_eq!(batch_id_of(&fixture, other_id), batch);
    for id in ["peer-1", CHILD_ID, other_id] {
        assert_eq!(started_event(&fixture, id).data["mid_turn"], true, "{id}");
    }
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "input.queued")
            .count(),
        2,
        "the starter and the peer head only"
    );
    let echo = echoed_text(&fixture);
    assert!(echo.contains(&first), "first notice verbatim");
    assert!(echo.contains(&second), "second notice verbatim");
    let stop = echo.find("STOP-MARKER").unwrap();
    assert!(stop < echo.find("FIRST-CHILD").unwrap());
    assert!(stop < echo.find("SECOND-CHILD").unwrap());
    fixture.stop(handle);
}

#[test]
fn dead_items_are_filed_in_the_busy_scan_that_delivers_the_live_batch() {
    // #2834 Slice D H2, manystream: a hold plus explicit queued_at
    // proves one scan. No dead item is a head, barrier, or capacity, and
    // the normal behind the dead slash command rides.
    let fixture = Fixture::new("dead-busy", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    assert_eq!(fixture.request("hold")["ok"], true);
    for id in ["dead-large", "dead-urgent-tb"] {
        queue::cancel(&fixture.queue(), id, "test tombstone").unwrap();
    }
    fixture.enqueue(
        "dead-owner",
        "expired owner urgent",
        json!({"from": "owner", "priority": "urgent", "deliver": "now",
               "queued_at": 1, "not_after": 1}),
    );
    fixture.enqueue("n1", "live normal one", json!({"queued_at": 2}));
    fixture.enqueue(
        "dead-slash",
        "/compact",
        json!({"queued_at": 3, "not_after": 1}),
    );
    fixture.enqueue(
        "dead-large",
        &large_text("tombstoned large normal", 130_000),
        json!({"queued_at": 4}),
    );
    fixture.enqueue("n2", "live normal two", json!({"queued_at": 5}));
    fixture.enqueue(
        "dead-urgent-tb",
        "tombstoned turn-boundary urgent",
        json!({"priority": "urgent", "deliver": "turn-boundary", "queued_at": 6}),
    );
    fixture.enqueue(
        "agent-watch-1111111111111111",
        "[agentctl daemon] 1 agent(s) need attention: ENDTURN",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 7}),
    );
    assert_eq!(fixture.request("release")["ok"], true);
    fixture.wait("live normal two started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n2")
    });
    assert_eq!(
        started_ids(&fixture),
        ["start1", "agent-watch-1111111111111111", "n1", "n2"]
    );
    let batch = batch_id_of(&fixture, "agent-watch-1111111111111111");
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, "n1"), batch);
    assert_eq!(batch_id_of(&fixture, "n2"), batch);
    for (id, reason) in [
        ("dead-owner", "expired"),
        ("dead-slash", "expired"),
        ("dead-large", "cancelled"),
        ("dead-urgent-tb", "cancelled"),
    ] {
        assert_eq!(
            fixture.state(id),
            Some(queue::MessageState::Cancelled),
            "{id}"
        );
        let cancelled =
            queue::load_message(&fixture.queue().join(format!("cancelled/{id}.json"))).unwrap();
        assert_eq!(cancelled["cancel_reason"], reason, "{id}");
    }
    fixture.stop(handle);
}

#[test]
fn dead_items_do_not_take_the_idle_front_or_stop_the_prefix() {
    // #2834 Slice D H3: pending() is shared, and I1 covers the roles;
    // this is the idle wiring.
    let fixture = Fixture::new("dead-idle", "normal");
    queue::cancel(&fixture.queue(), "dead-slash", "test tombstone").unwrap();
    fixture.enqueue(
        "dead-owner",
        "expired owner item",
        json!({"from": "owner", "priority": "urgent", "deliver": "now",
               "queued_at": 1, "not_after": 1}),
    );
    fixture.enqueue("dead-slash", "/compact", json!({"queued_at": 2}));
    fixture.enqueue("n1", "live normal one", json!({"queued_at": 3}));
    fixture.enqueue("n2", "live normal two", json!({"queued_at": 4}));
    let handle = fixture.start();
    fixture.wait("live normal two started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n2")
    });
    assert_eq!(started_ids(&fixture), ["n1", "n2"]);
    assert!(batch_id_of(&fixture, "n1").is_string());
    assert_eq!(batch_id_of(&fixture, "n1"), batch_id_of(&fixture, "n2"));
    assert_eq!(
        fixture.state("dead-owner"),
        Some(queue::MessageState::Cancelled)
    );
    assert_eq!(
        fixture.state("dead-slash"),
        Some(queue::MessageState::Cancelled)
    );
    fixture.stop(handle);
}

fn started_ids(fixture: &Fixture) -> Vec<String> {
    fixture
        .events()
        .iter()
        .filter(|event| event.kind == "input.started")
        .filter_map(|event| event.data["queue_id"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn busy_urgents_go_owner_peer_watcher_in_one_combined_input() {
    // #2834 Slice D: the short-lived separate-write rank test becomes
    // one combined input, same hold, same items, same started order,
    // because the primary starts first and members follow in group
    // order. The hold proves every item is pending at one scan.
    let fixture = Fixture::new("rank-busy", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    assert_eq!(fixture.request("hold")["ok"], true);
    let urgent = |at: u64| json!({"priority": "urgent", "deliver": "now", "queued_at": at});
    fixture.enqueue(
        "agent-watch-1111111111111111",
        "[agentctl daemon] 1 agent(s) need attention: watcher one",
        urgent(1),
    );
    fixture.enqueue(
        "agent-watch-2222222222222222",
        "[agentctl daemon] 1 agent(s) need attention: watcher two ENDTURN",
        urgent(2),
    );
    fixture.enqueue("peer-1", "peer one", urgent(3));
    fixture.enqueue("peer-2", "peer two", urgent(4));
    fixture.enqueue(
        "own-1",
        "owner one",
        json!({"from": "owner", "priority": "urgent", "deliver": "now", "queued_at": 5}),
    );
    fixture.enqueue(
        "own-2",
        "owner two",
        json!({"from": "owner", "priority": "urgent", "deliver": "now", "queued_at": 6}),
    );
    assert_eq!(fixture.request("release")["ok"], true);
    fixture.wait("watcher two started", || {
        fixture.has_event("input.started", |data| {
            data["queue_id"] == "agent-watch-2222222222222222"
        })
    });
    let expected = [
        "start1",
        "own-1",
        "own-2",
        "peer-1",
        "peer-2",
        "agent-watch-1111111111111111",
        "agent-watch-2222222222222222",
    ];
    assert_eq!(started_ids(&fixture), expected);
    for id in &expected[1..] {
        assert_eq!(started_event(&fixture, id).data["mid_turn"], true, "{id}");
    }
    assert!(started_event(&fixture, "own-1")
        .data
        .get("batched")
        .is_none());
    for id in &expected[2..] {
        assert_eq!(started_event(&fixture, id).data["batched"], true, "{id}");
    }
    let batch = batch_id_of(&fixture, "own-1");
    assert!(batch.is_string());
    for id in &expected[2..] {
        assert_eq!(batch_id_of(&fixture, id), batch, "{id}");
    }
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|e| e.kind == "input.queued")
            .count(),
        2,
        "the starter and the owner head only"
    );
    fixture.wait("echo", || echoed_text(&fixture).contains("watcher two"));
    let echo = echoed_text(&fixture);
    let markers = [
        "owner one",
        "owner two",
        "peer one",
        "peer two",
        "watcher one",
        "watcher two",
    ];
    let positions: Vec<usize> = markers
        .iter()
        .map(|marker| echo.find(marker).unwrap())
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{echo}");
    fixture.stop(handle);
}

#[test]
fn an_older_child_done_notice_neither_blocks_a_stop_nor_goes_mid_turn_alone() {
    // #2834, manystream: the stored urgent `now` notice counts as normal
    // and turn-boundary in memory only. Alone in a proved busy scan it
    // stays pending, byte-identical; a peer STOP then carries an earlier
    // watcher urgent and the notice, STOP section first. The notice has
    // no queued event as a member; the fairness test below, where it is
    // the primary item, keeps the stored-fields queued assertion.
    let fixture = Fixture::new("rank-child-stop", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    let text = child_done_text("lane", None, "DONE: CHILD-MARKER complete");
    fixture.enqueue(
        CHILD_ID,
        &text,
        json!({"from": "watcher-lane", "priority": "urgent", "deliver": "now",
               "queued_at": 2,
               "supersede_key": "child-done:lane:child-done:1760000000"}),
    );
    let stored_path = fixture.queue().join(format!("inbox.v2/{CHILD_ID}.json"));
    let stored = fs::read(&stored_path).unwrap();
    assert_eq!(fixture.request("status")["busy"], true);
    assert_eq!(fixture.state(CHILD_ID), Some(queue::MessageState::Pending));
    assert_eq!(
        fs::read(&stored_path).unwrap(),
        stored,
        "stored document unchanged"
    );
    assert!(!fixture.has_event("input.started", |data| data["queue_id"] == CHILD_ID));
    assert_eq!(fixture.request("hold")["ok"], true);
    fixture.enqueue(
        "agent-watch-1111111111111111",
        "[agentctl daemon] WATCHER-MARKER need attention",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 1}),
    );
    fixture.enqueue(
        "peer-1",
        "STOP-MARKER ENDTURN",
        json!({"priority": "urgent", "deliver": "now", "queued_at": 3}),
    );
    assert_eq!(fixture.request("release")["ok"], true);
    fixture.wait("child started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == CHILD_ID)
    });
    assert_eq!(
        started_ids(&fixture),
        ["start1", "peer-1", "agent-watch-1111111111111111", CHILD_ID]
    );
    for id in ["peer-1", CHILD_ID] {
        assert_eq!(started_event(&fixture, id).data["mid_turn"], true, "{id}");
    }
    let batch = batch_id_of(&fixture, "peer-1");
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, CHILD_ID), batch);
    assert!(!fixture.has_event("input.queued", |data| data["queue_id"] == CHILD_ID));
    fixture.wait("echo", || echoed_text(&fixture).contains("CHILD-MARKER"));
    let echo = echoed_text(&fixture);
    let stop = echo.find("STOP-MARKER").unwrap();
    let watcher = echo.find("WATCHER-MARKER").unwrap();
    let child = echo.find("CHILD-MARKER").unwrap();
    assert!(stop < watcher && watcher < child, "{echo}");
    let processed = processed_doc(&fixture, CHILD_ID);
    assert_eq!(processed["text"], text);
    assert_eq!(processed["priority"], "urgent");
    assert_eq!(processed["deliver"], "now");
    fixture.stop(handle);
}

#[test]
fn a_child_done_notice_counts_as_the_fairness_normal_and_discharges_it() {
    // #2834 with #2590, manystream, one held queue of large urgents:
    // each group stops at the next urgent, so the notice is a size tail
    // without any sequencing. Three mid-turn starts release it alone as
    // the oldest normal, an owner normal `now` item behind it holding
    // nothing back, and its start discharges the debt, so the fourth
    // urgent carries the owner normal and the next normal mid-turn.
    let fixture = Fixture::new("rank-child-fair", "manystream");
    let handle = fixture.start();
    fixture.enqueue("start1", "SLOW start", json!({}));
    fixture.wait("starter started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "start1")
    });
    assert_eq!(fixture.request("hold")["ok"], true);
    fixture.enqueue(
        CHILD_ID,
        &child_done_text("lane", None, "DONE: x"),
        json!({"from": "watcher-lane", "priority": "urgent", "deliver": "now",
               "queued_at": 1,
               "supersede_key": "child-done:lane:child-done:1760000000"}),
    );
    fixture.enqueue(
        "own-normal",
        "owner normal now",
        json!({"from": "owner", "priority": "normal", "deliver": "now", "queued_at": 2}),
    );
    fixture.enqueue("n1", "normal one", json!({"queued_at": 3}));
    for (at, id, marker) in [
        (4, "u1", "urgent one"),
        (5, "u2", "urgent two"),
        (6, "u3", "urgent three"),
        (7, "u4", "ENDTURN urgent four"),
    ] {
        fixture.enqueue(
            id,
            &large_text(marker, 70_000),
            json!({"priority": "urgent", "deliver": "now", "queued_at": at}),
        );
    }
    assert_eq!(fixture.request("release")["ok"], true);
    fixture.wait("normal started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "n1")
    });
    assert_eq!(
        started_ids(&fixture),
        [
            "start1",
            "u1",
            "u2",
            "u3",
            CHILD_ID,
            "u4",
            "own-normal",
            "n1"
        ]
    );
    assert_eq!(started_event(&fixture, CHILD_ID).data["mid_turn"], true);
    assert_eq!(started_event(&fixture, "n1").data["mid_turn"], true);
    assert_eq!(
        batch_id_of(&fixture, CHILD_ID),
        Value::Null,
        "the notice went alone"
    );
    let batch = batch_id_of(&fixture, "u4");
    assert!(batch.is_string());
    assert_eq!(batch_id_of(&fixture, "own-normal"), batch);
    assert_eq!(batch_id_of(&fixture, "n1"), batch);
    assert!(
        fixture.has_event("input.queued", |data| {
            data["queue_id"] == CHILD_ID && data["priority"] == "urgent" && data["deliver"] == "now"
        }),
        "the primary notice keeps the stored fields in its queued event"
    );
    fixture.stop(handle);
}

#[test]
fn an_idle_batch_ranks_urgents_and_keeps_child_done_in_its_normal_place() {
    // #2834 Slice C: owner items first by priority, peer urgent, watcher
    // urgent, normal in queue order with the child-done notice among
    // them, then low; one combined input, one batch id, verbatim text.
    let fixture = Fixture::new("rank-idle", "normal");
    let child = child_done_text("lane", None, "DONE: CHILD-MARKER complete");
    let item = |at: u64, priority: &str| json!({"priority": priority, "deliver": "turn-boundary", "queued_at": at});
    fixture.enqueue("low-1", "LOW-MARKER", item(1, "low"));
    fixture.enqueue(
        "agent-watch-1111111111111111",
        "[agentctl daemon] WATCHER-ONE need attention",
        item(2, "urgent"),
    );
    fixture.enqueue("n1", "NORMAL-ONE", item(3, "normal"));
    fixture.enqueue(
        CHILD_ID,
        &child,
        json!({"from": "watcher-lane", "priority": "urgent", "deliver": "now",
                           "queued_at": 4,
                           "supersede_key": "child-done:lane:child-done:1760000000"}),
    );
    fixture.enqueue("peer-1", "PEER-ONE", item(5, "urgent"));
    fixture.enqueue("n2", "NORMAL-TWO", item(6, "normal"));
    fixture.enqueue(
        "agent-watch-2222222222222222",
        "[agentctl daemon] WATCHER-TWO need attention",
        item(7, "urgent"),
    );
    fixture.enqueue("peer-2", "PEER-TWO", item(8, "urgent"));
    fixture.enqueue(
        "own-low",
        "OWNER-LOW",
        json!({"from": "owner", "priority": "low", "queued_at": 9}),
    );
    fixture.enqueue(
        "own-1",
        "OWNER-URGENT",
        json!({"from": "owner", "priority": "urgent", "deliver": "now", "queued_at": 10}),
    );
    let handle = fixture.start();
    fixture.wait("low started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "low-1")
    });
    let expected = [
        "own-1",
        "own-low",
        "peer-1",
        "peer-2",
        "agent-watch-1111111111111111",
        "agent-watch-2222222222222222",
        "n1",
        CHILD_ID,
        "n2",
        "low-1",
    ];
    assert_eq!(started_ids(&fixture), expected);
    let batch_ids: Vec<_> = expected
        .iter()
        .map(|id| {
            queue::load_message(&fixture.queue().join(format!("processed/{id}.json"))).unwrap()
                ["batch_id"]
                .clone()
        })
        .collect();
    assert!(
        batch_ids
            .iter()
            .all(|id| *id == batch_ids[0] && !id.is_null()),
        "{batch_ids:?}"
    );
    fixture.wait("echo", || fixture.has_event("assistant.text", |_| true));
    let echo = fixture
        .events()
        .iter()
        .find(|event| event.kind == "assistant.text")
        .and_then(|event| event.data["text"].as_str().map(str::to_owned))
        .unwrap();
    let markers = [
        "OWNER-URGENT",
        "OWNER-LOW",
        "PEER-ONE",
        "PEER-TWO",
        "WATCHER-ONE",
        "WATCHER-TWO",
        "NORMAL-ONE",
        "CHILD-MARKER",
        "NORMAL-TWO",
        "LOW-MARKER",
    ];
    let positions: Vec<_> = markers
        .iter()
        .map(|marker| echo.find(marker).unwrap())
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{echo}");
    assert!(echo.contains(&child), "child-done text verbatim: {echo}");
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|e| e.kind == "input.queued")
            .count(),
        1,
        "one queued event for the primary item"
    );
    fixture.stop(handle);
}

#[test]
fn batch_groups_split_only_at_the_input_limit_and_never_truncate() {
    // #1479 guard: as few prompts as fit, no item ever cut.
    let item = |id: &str, size: usize| {
        let mut document = Map::new();
        document.insert("text".to_owned(), json!("x".repeat(size)));
        (PathBuf::from(format!("/q/{id}.json")), document)
    };
    let limit = crate::agent::MAX_TYPED_PROMPT_BYTES;
    let groups = batch_groups(vec![
        item("a", limit - 100),
        item("b", limit - 100),
        item("c", 10),
    ]);
    assert_eq!(groups.len(), 2, "{groups:?}");
    assert_eq!(groups[0].len(), 1);
    assert_eq!(groups[1].len(), 2);
    for group in &groups {
        assert!(batch_text(group).len() <= limit || group.len() == 1);
    }
    let oversized = batch_groups(vec![item("big", limit + 1), item("small", 10)]);
    assert_eq!(oversized.len(), 2);
    assert!(batch_text(&oversized[0]).contains(&"x".repeat(limit + 1)));
}

#[test]
fn queued_items_at_an_idle_boundary_arrive_as_one_prompt_owner_first() {
    // #1479: three items queued before the wrapper starts are delivered as
    // one combined input in one turn, owner first, each with its own header;
    // before the fix each started its own turn.
    let fixture = Fixture::new("batch-boundary", "normal");
    fixture.enqueue("note-a", "note a", json!({"from": "a"}));
    fixture.enqueue("owner-q", "owner question", json!({"from": "owner"}));
    fixture.enqueue("note-b", "note b", json!({"from": "b"}));
    let handle = fixture.start();
    for id in ["note-a", "owner-q", "note-b"] {
        fixture.wait("processed", || {
            fixture.state(id) == Some(queue::MessageState::Processed)
        });
    }
    fixture.wait("one turn", || {
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "turn.completed")
            .count()
            == 1
    });
    let echoed = fixture
        .events()
        .into_iter()
        .find(|event| event.kind == "assistant.text")
        .map(|event| event.data["text"].as_str().unwrap_or_default().to_owned())
        .expect("the harness echoed the combined input");
    assert!(echoed.contains("3 queued messages:"), "{echoed}");
    let owner_at = echoed
        .find("[from owner via agentctl]")
        .expect("owner heading");
    let a_at = echoed.find("[from a via agentctl]").expect("a heading");
    let b_at = echoed.find("[from b via agentctl]").expect("b heading");
    assert!(owner_at < a_at && a_at < b_at, "{echoed}");
    assert!(echoed.contains("owner question"), "{echoed}");
    let batch_ids: Vec<Value> = ["note-a", "owner-q", "note-b"]
        .iter()
        .map(|id| {
            queue::load_message(&fixture.queue().join(format!("processed/{id}.json"))).unwrap()
                ["batch_id"]
                .clone()
        })
        .collect();
    assert!(batch_ids[0].is_string(), "{batch_ids:?}");
    assert_eq!(batch_ids[0], batch_ids[1]);
    assert_eq!(batch_ids[1], batch_ids[2]);
    fixture.stop(handle);
}

#[test]
fn interrupt_ends_the_running_turn_and_the_next_input_runs() {
    let fixture = Fixture::new("interrupt", "normal");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    let answer = fixture.request("interrupt");
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("interrupted", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "interrupted")
    });
    assert_eq!(fixture.state("slow"), Some(queue::MessageState::Processed));
    fixture.wait("cancelled after start", || {
        fixture.has_event("input.cancelled", |data| data["before_start"] == false)
    });
    // #1879 C: a bare interrupt holds queued agent items until the owner
    // types; the console line releases the hold and goes first.
    fixture.enqueue("next", "are you there", json!({}));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(fixture.state("next"), Some(queue::MessageState::Pending));
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "console.input", "text": "owner check-in", "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("next processed", || {
        fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("are you there"))
        })
    });
    fixture.stop(handle);
}

#[test]
fn interrupt_with_a_message_makes_it_the_next_turn() {
    // #1879 B: `/interrupt MSG` ends the turn and MSG runs next, ahead of
    // an already-queued normal item.
    let fixture = Fixture::new("interrupt-msg", "normal");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    fixture.enqueue("later", "queued agent note", json!({}));
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "interrupt", "text": "owner redirect", "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("interrupted", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "interrupted")
    });
    fixture.wait("redirect echoed", || {
        fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("owner redirect"))
        })
    });
    // Wait for the echo itself (#2575 agentctl-lib-tests-parallel-flake): an item is processed
    // at the harness's "started", before its turn's text, so waiting for Processed and then
    // reading the echo raced the echo under load.
    fixture.wait("later echoed", || {
        fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("queued agent note"))
        })
    });
    assert_eq!(fixture.state("later"), Some(queue::MessageState::Processed));
    // The redirect is echoed before the queued note (they may share one
    // combined turn-boundary prompt, redirect first).
    let echoed = fixture
        .events()
        .iter()
        .filter(|event| event.kind == "assistant.text")
        .filter_map(|event| event.data["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let redirect_at = echoed.find("owner redirect").expect("redirect echoed");
    let later_at = echoed.find("queued agent note").expect("later echoed");
    assert!(redirect_at < later_at, "{echoed}");
    // The interrupt, not the tool's own backstop, ended the slow turn: the fake echoes a turn's
    // input only when the turn completes.
    assert!(!echoed.contains("SLOW work"), "{echoed}");
    fixture.stop(handle);
}

#[test]
fn a_bare_interrupt_holds_the_queue_until_a_console_line() {
    // #1879 C: after a bare interrupt nothing queued starts until the owner
    // types again (the ~30 s expiry is the other release).
    let fixture = Fixture::new("interrupt-hold", "normal");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    fixture.enqueue("later", "queued agent note", json!({}));
    let answer = fixture.request("interrupt");
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("interrupted", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "interrupted")
    });
    // Give a broken (unheld) wrapper ample chance to start the queued item.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        fixture.state("later"),
        Some(queue::MessageState::Pending),
        "queued item started during the post-interrupt hold"
    );
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "console.input", "text": "owner follow-up", "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("follow-up echoed", || {
        fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|t| t.contains("owner follow-up"))
        })
    });
    fixture.wait("later processed", || {
        fixture.state("later") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
}

#[test]
fn restart_resumes_the_session_and_recovery_settles_inflight_items() {
    let fixture = Fixture::new("resume", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "first", json!({}));
    fixture.wait("m1", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
    let transcript = fixture.config.transcript().unwrap();
    // Four items a crashed wrapper left in inflight/: one the transcript proves, one the harness
    // queued but never started (ambiguous), one written to a harness that died before queueing it
    // (#2668: provably unread), one provably never written.
    let inflight = fixture.queue().join("inflight");
    fs::write(&transcript, {
        let mut text = fs::read_to_string(&transcript).unwrap();
        text.push_str(
            &json!({"type": "user", "uuid": "0e0e0e0e-0000-4000-8000-000000000001"}).to_string(),
        );
        text.push('\n');
        text
    })
    .unwrap();
    for (id, stamps) in [
        (
            "proven",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                          "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000001"}),
        ),
        (
            "unproven",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                            "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000002",
                            "harness_queued_at": 1.0}),
        ),
        (
            "prequeue",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                            "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000003"}),
        ),
        (
            "unwritten",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2"}),
        ),
    ] {
        let mut item = json!({"id": id, "text": format!("item {id}"), "queued_at": 1.0,
                              "possibly_submitted": true});
        item.as_object_mut()
            .unwrap()
            .extend(stamps.as_object().unwrap().clone());
        atomic_json(&inflight.join(format!("{id}.json")), &item).unwrap();
    }
    let handle = fixture.start();
    fixture.wait("unwritten delivered", || {
        fixture.state("unwritten") == Some(queue::MessageState::Processed)
    });
    // #2668: written to a harness that died before queueing it, with no transcript turn: the
    // item returns to its lane and is delivered, never quarantined.
    fixture.wait("prequeue delivered", || {
        fixture.state("prequeue") == Some(queue::MessageState::Processed)
    });
    assert!(fixture.has_event("input.repended", |data| data["queue_id"] == "prequeue"));
    let prequeue = queue::load_message(&fixture.queue().join("processed/prequeue.json")).unwrap();
    assert!(prequeue.get("recovered").is_none(), "{prequeue:?}");
    assert_eq!(
        fixture.state("proven"),
        Some(queue::MessageState::Processed)
    );
    let proven = queue::load_message(&fixture.queue().join("processed/proven.json")).unwrap();
    assert_eq!(proven["recovered"], "transcript");
    assert_eq!(fixture.state("unproven"), Some(queue::MessageState::Failed));
    fixture.stop(handle);
    let argv: Vec<Vec<String>> = fs::read_to_string(fixture.root.join("args.log"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(argv[0].contains(&"--session-id".to_owned()), "{argv:?}");
    assert!(argv[1].contains(&"--resume".to_owned()), "{argv:?}");
    assert!(argv[1].contains(&fixture.config.session), "{argv:?}");
    // Two clean stops: no restart notice was queued.
    assert!(fixture.state("restart-g2").is_none());
    let seqs: Vec<u64> = fixture.events().iter().map(|event| event.seq).collect();
    assert!(
        seqs.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{seqs:?}"
    );
}

#[test]
fn wrapper_restart_quarantines_a_cancelled_ambiguous_inflight_item_not_untyped() {
    // #1312 headless-cancel-queue review: a tombstone is no recall.
    // Wrapper-start recovery may set a cancelled inflight item aside
    // only when delivery is disproved (tracked but never written, or
    // provably unread and returned to its lane). A written item the
    // harness queued, one with no transcript verdict, and an
    // untracked item are ambiguous, so they file possibly submitted:
    // `cancelled/` would make the receipt claim they were untyped.
    let fixture = Fixture::new("cancelrecover", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "first", json!({}));
    fixture.wait("m1", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
    let inflight = fixture.queue().join("inflight");
    for (id, stamps) in [
        (
            "cancel-queued",
            json!({"possibly_submitted": true, "paste_tracking": true,
                   "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                   "harness_input_id": "0e0e0e0e-0000-4000-8000-000000001312",
                   "harness_queued_at": 1.0}),
        ),
        (
            "cancel-unknown",
            json!({"possibly_submitted": true, "paste_tracking": true,
                   "inflight_from": "inbox.v2", "paste_started_at": 1.0}),
        ),
        ("cancel-untracked", json!({})),
        (
            "cancel-unwritten",
            json!({"possibly_submitted": true, "paste_tracking": true,
                   "inflight_from": "inbox.v2"}),
        ),
        (
            "cancel-prequeue",
            json!({"possibly_submitted": true, "paste_tracking": true,
                   "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                   "harness_input_id": "0e0e0e0e-0000-4000-8000-000000001313"}),
        ),
    ] {
        let mut item = json!({"id": id, "text": format!("item {id}"), "queued_at": 1.0});
        item.as_object_mut()
            .unwrap()
            .extend(stamps.as_object().unwrap().clone());
        atomic_json(&inflight.join(format!("{id}.json")), &item).unwrap();
        assert_eq!(
            queue::cancel(&fixture.queue(), id, "no longer wanted").unwrap(),
            queue::CancelOutcome::Inflight,
            "{id}"
        );
    }

    let handle = fixture.start();
    // The provably unread item returns to its lane, then the first
    // scheduling scan files its tombstone. Waiting for it therefore
    // also waits for wrapper-start recovery of the rest.
    fixture.wait("cancel-prequeue cancelled", || {
        fixture.state("cancel-prequeue") == Some(queue::MessageState::Cancelled)
    });
    fixture.stop(handle);

    for id in ["cancel-queued", "cancel-unknown", "cancel-untracked"] {
        assert_eq!(
            fixture.state(id),
            Some(queue::MessageState::Failed),
            "{id} must be quarantined, never claimed untyped"
        );
        let filed =
            queue::load_message(&fixture.queue().join(format!("failed/{id}.json"))).unwrap();
        assert_eq!(filed["possibly_submitted"], json!(true), "{id}: {filed:?}");
        assert!(filed.get("cancel_reason").is_none(), "{id}: {filed:?}");
        assert!(filed.get("cancel_detail").is_none(), "{id}: {filed:?}");
        let sidecar: Value = serde_json::from_slice(
            &fs::read(fixture.queue().join(format!("failed/{id}.json.error"))).unwrap(),
        )
        .unwrap();
        assert_eq!(sidecar["outcome"], "possibly_submitted", "{id}: {sidecar}");
        assert!(
            !fixture.queue().join(format!("cancel/{id}.json")).exists(),
            "{id}: the tombstone is consumed by the filing"
        );
        assert!(
            fixture.has_event("error", |data| {
                data["class"] == "possibly_submitted" && data["queue_id"] == id
            }),
            "{id}"
        );
    }
    let queued = queue::load_message(&fixture.queue().join("failed/cancel-queued.json")).unwrap();
    assert_eq!(queued["harness_queued_at"], json!(1.0), "{queued:?}");
    assert_eq!(queued["typing_began"], json!(true), "{queued:?}");
    let unknown = queue::load_message(&fixture.queue().join("failed/cancel-unknown.json")).unwrap();
    assert_eq!(unknown["typing_began"], json!(true), "{unknown:?}");
    for id in ["cancel-unwritten", "cancel-prequeue"] {
        assert_eq!(
            fixture.state(id),
            Some(queue::MessageState::Cancelled),
            "{id}"
        );
        let cancelled =
            queue::load_message(&fixture.queue().join(format!("cancelled/{id}.json"))).unwrap();
        assert_eq!(
            cancelled["cancel_reason"], "cancelled",
            "{id}: {cancelled:?}"
        );
        assert_eq!(
            cancelled["cancel_detail"], "no longer wanted",
            "{id}: {cancelled:?}"
        );
    }
}

#[test]
fn recovery_never_repends_a_batch_member_whose_group_was_queued_or_settled() {
    // #2668 review: only a batch head carries the queued stamp, and Started settles the head
    // to processed/ before its members. Neither gap may strand a member into a second
    // delivery: a queued stamp anywhere in the group, or a member already in processed/,
    // blocks returning the rest even when the transcript cannot see them one by one.
    let fixture = Fixture::new("batchguard", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "first", json!({}));
    fixture.wait("m1", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
    let inflight = fixture.queue().join("inflight");
    for (id, stamps) in [
        (
            "q-head",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                          "batch_id": "0e0e0e0e-0000-4000-8000-000000000010",
                          "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000010",
                          "harness_queued_at": 1.0}),
        ),
        (
            "q-member",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                          "batch_id": "0e0e0e0e-0000-4000-8000-000000000010",
                          "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000010"}),
        ),
        (
            "s-member",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                          "batch_id": "0e0e0e0e-0000-4000-8000-000000000020",
                          "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000020"}),
        ),
        (
            "f-member",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                          "batch_id": "0e0e0e0e-0000-4000-8000-000000000040",
                          "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000040"}),
        ),
        (
            "solo",
            json!({"paste_tracking": true, "inflight_from": "inbox.v2", "paste_started_at": 1.0,
                          "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000030"}),
        ),
    ] {
        let mut item = json!({"id": id, "text": format!("item {id}"), "queued_at": 1.0,
                              "possibly_submitted": true});
        item.as_object_mut()
            .unwrap()
            .extend(stamps.as_object().unwrap().clone());
        atomic_json(&inflight.join(format!("{id}.json")), &item).unwrap();
    }
    // The settled head of the second group, as an interrupted Started settlement leaves it.
    atomic_json(
        &fixture.queue().join("processed/s-head.json"),
        &json!({"id": "s-head", "text": "item s-head", "queued_at": 1.0,
                "batch_id": "0e0e0e0e-0000-4000-8000-000000000020",
                "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000020",
                "delivery_state": "processed"}),
    )
    .unwrap();
    // The quarantined head of the third group, as the ack deadline leaves it while a
    // member survived inflight (pre-fix records included).
    atomic_json(
        &fixture.queue().join("failed/f-head.json"),
        &json!({"id": "f-head", "text": "item f-head", "queued_at": 1.0,
                "batch_id": "0e0e0e0e-0000-4000-8000-000000000040",
                "harness_input_id": "0e0e0e0e-0000-4000-8000-000000000040",
                "delivery_state": "inflight", "delivery_failed_at": 1.0,
                "delivery_error": "the harness did not acknowledge the input"}),
    )
    .unwrap();
    let handle = fixture.start();
    fixture.wait("solo delivered", || {
        fixture.state("solo") == Some(queue::MessageState::Processed)
    });
    for id in ["q-head", "q-member", "s-member", "f-member"] {
        assert_eq!(
            fixture.state(id),
            Some(queue::MessageState::Failed),
            "{id} must be quarantined, never returned"
        );
        assert!(
            !fixture.has_event("input.repended", |data| data["queue_id"] == id),
            "{id} was repended"
        );
    }
    assert!(fixture.has_event("input.repended", |data| data["queue_id"] == "solo"));
    fixture.stop(handle);
}

#[test]
fn a_harness_crash_before_queueing_repends_the_item_and_a_healthy_generation_delivers_it_once() {
    let mut fixture = Fixture::new("crash", "crash");
    fixture.config.max_restarts = 1;
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &NoHooks));
    fixture.wait("idle", || {
        fixture.has_event("status", |data| data["status"] == "idle")
    });
    fixture.enqueue("doomed", "anything", json!({}));
    fixture.wait("restarted", || {
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "lifecycle.harness_spawned")
            .count()
            == 2
    });
    // #2668: the fake exits on its first input, before `queued`. The harness never queued the
    // item and no transcript exists, so recovery returns it to its lane instead of consuming it
    // as possibly submitted (the old expectation this test used to encode).
    fixture.wait("repended", || {
        fixture.has_event("input.repended", |data| data["queue_id"] == "doomed")
    });
    assert!(fixture.state("doomed") != Some(queue::MessageState::Failed));
    assert!(!fixture.queue().join("failed/doomed.json").exists());
    assert_eq!(handle.join().unwrap().unwrap(), 1);
    assert!(fixture.has_event("lifecycle.stopped", |data| data["cause"] == "restart-limit"));
    assert!(fixture.state("doomed") != Some(queue::MessageState::Failed));
    // A healthy generation (the failure gone) delivers it exactly once.
    for argument in &mut fixture.config.command {
        if argument == "FAKE_MODE=crash" {
            *argument = "FAKE_MODE=normal".to_owned();
        }
    }
    assert!(fixture
        .config
        .command
        .iter()
        .any(|a| a == "FAKE_MODE=normal"));
    let handle = fixture.start();
    // The queue stamp moves before the started event is logged; wait for the event itself.
    fixture.wait("started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "doomed")
    });
    assert_eq!(
        fixture.state("doomed"),
        Some(queue::MessageState::Processed)
    );
    // The wrapper that gave up left a restart notice for the next generation.
    fixture.wait("notice queued", || fixture.state("restart-g2").is_some());
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "input.started" && event.data["queue_id"] == "doomed")
            .count(),
        1
    );
    fixture.stop(handle);
}

#[test]
fn a_crash_loop_never_quarantines_and_pending_survive_to_a_healthy_generation() {
    let mut fixture = Fixture::new("crashloop", "crash");
    fixture.config.max_restarts = 3;
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &NoHooks));
    fixture.wait("idle", || {
        fixture.has_event("status", |data| data["status"] == "idle")
    });
    for id in ["loop-a", "loop-b", "loop-c"] {
        fixture.enqueue(id, "anything", json!({}));
    }
    // Every generation dies on its first input, before queueing it. Recovery per restart used
    // to eat one fresh input per attempt; now the loop gives up with everything still queued.
    assert_eq!(handle.join().unwrap().unwrap(), 1);
    assert!(fixture.has_event("lifecycle.stopped", |data| data["cause"] == "restart-limit"));
    for id in ["loop-a", "loop-b", "loop-c"] {
        assert!(
            fixture.state(id) != Some(queue::MessageState::Failed),
            "{id} was quarantined by the crash loop"
        );
        assert!(!fixture.queue().join(format!("failed/{id}.json")).exists());
        assert!(!fixture
            .queue()
            .join(format!("failed/{id}.json.error"))
            .exists());
    }
    for argument in &mut fixture.config.command {
        if argument == "FAKE_MODE=crash" {
            *argument = "FAKE_MODE=normal".to_owned();
        }
    }
    assert!(fixture
        .config
        .command
        .iter()
        .any(|a| a == "FAKE_MODE=normal"));
    let handle = fixture.start();
    for id in ["loop-a", "loop-b", "loop-c"] {
        // The queue stamp moves before the started event is logged; wait for the event.
        fixture.wait("started", || {
            fixture.has_event("input.started", |data| data["queue_id"] == id)
        });
        assert_eq!(
            fixture.state(id),
            Some(queue::MessageState::Processed),
            "{id} not settled by its start"
        );
        assert_eq!(
            fixture
                .events()
                .iter()
                .filter(|event| event.kind == "input.started" && event.data["queue_id"] == id)
                .count(),
            1,
            "{id} started more than once"
        );
    }
    fixture.stop(handle);
}

#[test]
fn a_harness_that_exits_after_queueing_holds_the_item_until_wrapper_start_quarantines_it_once() {
    // #2668 review: queued then dead is unproven forever — held inflight across harness
    // restarts (visible as input.held, never repended), quarantined exactly once when the
    // next wrapper starts.
    let mut fixture = Fixture::new("queuecrash", "queuecrash");
    fixture.config.max_restarts = 3;
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &NoHooks));
    fixture.wait("idle", || {
        fixture.has_event("status", |data| data["status"] == "idle")
    });
    fixture.enqueue("stuck", "hello", json!({}));
    fixture.wait("held", || {
        fixture.has_event("input.held", |data| data["queue_id"] == "stuck")
    });
    assert_eq!(fixture.state("stuck"), Some(queue::MessageState::Inflight));
    assert!(!fixture.has_event("input.repended", |data| data["queue_id"] == "stuck"));
    fixture.stop(handle);
    for argument in &mut fixture.config.command {
        if argument == "FAKE_MODE=queuecrash" {
            *argument = "FAKE_MODE=normal".to_owned();
        }
    }
    assert!(fixture
        .config
        .command
        .iter()
        .any(|a| a == "FAKE_MODE=normal"));
    let handle = fixture.start();
    fixture.wait("quarantined", || {
        fixture.events().iter().any(|event| {
            event.kind == "error"
                && event.data["class"] == "possibly_submitted"
                && event.data["queue_id"] == "stuck"
        })
    });
    assert_eq!(fixture.state("stuck"), Some(queue::MessageState::Failed));
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "error"
                && event.data["class"] == "possibly_submitted"
                && event.data["queue_id"] == "stuck")
            .count(),
        1
    );
    fixture.stop(handle);
}

#[test]
fn an_unacknowledged_input_is_quarantined_after_the_deadline() {
    let mut fixture = Fixture::new("silent", "silent");
    fixture.config.ack_deadline = Duration::from_millis(300);
    let handle = fixture.start();
    fixture.enqueue("lost", "hello", json!({}));
    fixture.wait("quarantined", || {
        fixture.queue().join("failed/lost.json.error").exists()
    });
    let sidecar = fs::read_to_string(fixture.queue().join("failed/lost.json.error")).unwrap();
    assert!(sidecar.contains("possibly_submitted"), "{sidecar}");
    fixture.stop(handle);
}

#[test]
fn an_unacknowledged_batch_is_quarantined_together() {
    // #2668 review: the ack deadline quarantines the whole combined input, never
    // just its head — members left inflight would look provably unread to recovery.
    let mut fixture = Fixture::new("silentbatch", "silent");
    fixture.config.ack_deadline = Duration::from_millis(300);
    let handle = fixture.start();
    fixture.stop(handle);
    for id in ["b-a", "b-b"] {
        queue::enqueue_into(
            &fixture.queue(),
            queue::Lane::InboxV2,
            Some(id),
            true,
            &Blocking,
            |identifier| {
                json!({"id": identifier, "text": "anything", "queued_at": unix_seconds(),
                       "delivery_attempts": 0})
            },
        )
        .unwrap();
    }
    let handle = fixture.start();
    for id in ["b-a", "b-b"] {
        fixture.wait("quarantined", || {
            fixture
                .queue()
                .join(format!("failed/{id}.json.error"))
                .exists()
        });
        assert_eq!(
            fixture.state(id),
            Some(queue::MessageState::Failed),
            "{id} was not quarantined with its group"
        );
    }
    let head = queue::load_message(&fixture.queue().join("failed/b-a.json")).unwrap();
    let member = queue::load_message(&fixture.queue().join("failed/b-b.json")).unwrap();
    assert!(
        head.get("batch_id").is_some() && head["batch_id"] == member["batch_id"],
        "the two were not one combined input: {head:?} vs {member:?}"
    );
    fixture.stop(handle);
}

#[test]
fn a_second_wrapper_is_refused_while_one_runs_and_expired_items_are_not_written() {
    let fixture = Fixture::new("lock", "normal");
    let handle = fixture.start();
    assert!(try_lock(&fixture.agent_directory).unwrap().is_none());
    let second = run(
        fixture.config.clone(),
        Arc::new(AtomicBool::new(false)),
        &NoHooks,
    )
    .unwrap();
    assert_eq!(second, EXIT_LOCKED);
    queue::enqueue_into(
        &fixture.queue(),
        queue::Lane::InboxV2,
        Some("tomb"),
        true,
        &Blocking,
        |identifier| json!({"id": identifier, "text": "x", "queued_at": unix_seconds(), "not_after": 1}),
    )
    .unwrap();
    fixture.request("wake");
    fixture.wait("set aside", || {
        fixture.state("tomb") == Some(queue::MessageState::Cancelled)
    });
    assert!(!fixture.has_event("input.queued", |data| data["queue_id"] == "tomb"));
    fixture.stop(handle);
}

#[test]
fn an_input_queued_but_never_started_by_an_idle_harness_is_quarantined() {
    let mut fixture = Fixture::new("queueonly", "queueonly");
    fixture.config.ack_deadline = Duration::from_millis(400);
    let handle = fixture.start();
    fixture.enqueue("stuck", "hello", json!({}));
    fixture.wait("quarantined", || {
        fixture.queue().join("failed/stuck.json.error").exists()
    });
    assert!(fixture.has_event("input.queued", |data| data["queue_id"] == "stuck"));
    // The next item is delivered: the wrapper is not wedged.
    fixture.enqueue("next", "again", json!({}));
    fixture.wait("next written", || {
        fixture.has_event("input.queued", |data| data["queue_id"] == "next")
    });
    fixture.stop(handle);
}

#[test]
fn a_harness_that_dies_inside_a_turn_is_restarted_and_the_agent_told() {
    let fixture = Fixture::new("crashmid", "crashmid");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW work", json!({}));
    fixture.wait("restart notice delivered", || {
        fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("Your harness exited and was restarted"))
        })
    });
    assert_eq!(fixture.state("slow"), Some(queue::MessageState::Processed));
    let argv = fs::read_to_string(fixture.root.join("args.log")).unwrap();
    assert!(argv.lines().nth(1).unwrap().contains("--resume"), "{argv}");
    fixture.stop(handle);
}

/// Hooks that pin like `RecordIdentity` (#1221): clear the old pin first,
/// then record the stable post-exec identity in a record file. The exit
/// gate snapshots the harness pin file after the reap and before the
/// wrapper clears it, so a test can judge the file's last content without
/// racing the clear.
#[derive(Debug)]
struct PinHooks {
    record: PathBuf,
    harness_file: PathBuf,
    exit_snapshot: std::sync::Mutex<Option<agent_queue::identity::ProcessIdentity>>,
}

impl Hooks for PinHooks {
    fn harness_spawned(&self, pid: u32) -> std::result::Result<(), String> {
        let _ = fs::remove_file(&self.record);
        let live = agent_queue::identity::observe_stable(u64::from(pid), Duration::from_secs(2))
            .map_err(|error| error.to_string())?;
        atomic_json(&self.record, &json!({"identity": live.identity}))
            .map_err(|error| error.to_string())
    }

    fn harness_exit_gate(&self) {
        if let Some(identity) = pinned_identity(&self.harness_file) {
            *self.exit_snapshot.lock().unwrap() = Some(identity);
        }
    }
}

impl Fixture {
    fn use_exec_launcher(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let launcher = self.root.join("launcher.sh");
        // Like the host's platform launcher: an export the harness must
        // inherit, then a brief sleep, then exec the real harness.
        // #2792 test-fake-exe-etxtbsy: a written script is read by its
        // interpreter, never executed, so a concurrent fork holding it
        // open cannot make it busy.
        let script = format!(
            "export MCP_TIMEOUT=60000\nsleep 0.3\nexec {} \"$@\"\n",
            self.config.command.join(" ")
        );
        fs::write(&launcher, script).unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o600)).unwrap();
        self.config.command = vec!["/bin/sh".to_owned(), launcher.display().to_string()];
    }

    fn start_pinned(&self, hooks: &Arc<PinHooks>) -> thread::JoinHandle<Result<i32>> {
        // An explicit start, like `start`: clears a recorded stop (#2695).
        control::clear_stop_marker(&self.agent_directory).unwrap();
        let hooks = Arc::clone(hooks);
        let config = self.config.clone();
        let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &*hooks));
        self.wait("socket", || {
            control::socket_path(&self.agent_directory).exists()
        });
        self.wait("idle", || {
            self.has_event("status", |data| data["status"] == "idle")
        });
        handle
    }
}

/// The identity pinned at `path` for `pid`, once it is readable: a
/// pin file can be momentarily absent or replaced between a wait
/// that saw it and a following read, so post-wait reads poll on the
/// condition too instead of unwrapping one look. The bound only
/// reports a hang.
fn pinned_identity_for(path: &Path, pid: u32) -> agent_queue::identity::ProcessIdentity {
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(identity) = pinned_identity(path) {
            if identity.pid == u64::from(pid) {
                return identity;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no pin for pid {pid} readable at {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn pinned_identity(path: &Path) -> Option<agent_queue::identity::ProcessIdentity> {
    let document: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    serde_json::from_value(document.get("identity")?.clone()).ok()
}

fn spawned_pid(fixture: &Fixture, nth: usize) -> u32 {
    fixture
        .events()
        .iter()
        .filter(|event| event.kind == "lifecycle.harness_spawned")
        .nth(nth)
        .and_then(|event| event.data["pid"].as_u64())
        .map(|pid| pid as u32)
        .expect("harness_spawned event")
}

fn dead_identity() -> agent_queue::identity::ProcessIdentity {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let identity = agent_queue::identity::observe(u64::from(child.id()))
        .unwrap()
        .identity;
    child.kill().unwrap();
    child.wait().unwrap();
    identity
}

#[test]
fn an_execing_launcher_pins_the_post_exec_harness_on_start_and_wrapper_restart() {
    let mut fixture = Fixture::new("launcher", "normal");
    fixture.use_exec_launcher();
    let stale = dead_identity();
    // A previous run's identity in both places a new spawn must replace.
    atomic_json(
        &fixture.agent_directory.join(HARNESS_FILE),
        &json!({"schema": "agentctl-headless-harness/v1", "identity": stale}),
    )
    .unwrap();
    let hooks = Arc::new(PinHooks {
        record: fixture.root.join("record-pin.json"),
        harness_file: fixture.agent_directory.join(HARNESS_FILE),
        exit_snapshot: std::sync::Mutex::new(None),
    });
    atomic_json(&hooks.record, &json!({"identity": stale})).unwrap();

    let handle = fixture.start_pinned(&hooks);
    fixture.enqueue("m1", "hello there", json!({}));
    fixture.wait("m1 processed", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    let first_pid = spawned_pid(&fixture, 0);
    fixture.wait("post-exec pin", || {
        pinned_identity(&hooks.record).is_some_and(|identity| identity.pid == u64::from(first_pid))
            && pinned_identity(&fixture.agent_directory.join(HARNESS_FILE))
                .is_some_and(|identity| identity.pid == u64::from(first_pid))
    });
    let pinned = pinned_identity_for(&hooks.record, first_pid);
    assert_ne!(pinned, stale);
    // The launcher stayed in the spawn path: its export reached the harness.
    let environ = fs::read(format!("/proc/{first_pid}/environ")).unwrap();
    assert!(
        environ
            .split(|byte| *byte == 0)
            .any(|entry| entry == b"MCP_TIMEOUT=60000"),
        "launcher export must reach the harness"
    );
    let fresh = agent_queue::identity::observe(u64::from(first_pid)).unwrap();
    assert_eq!(pinned, fresh.identity, "pin must be the post-exec identity");
    assert_eq!(
        agent_queue::identity::liveness(&pinned),
        agent_queue::identity::ProcessLiveness::Alive
    );
    let harness_file = pinned_identity_for(&fixture.agent_directory.join(HARNESS_FILE), first_pid);
    assert_eq!(harness_file.pid, u64::from(first_pid));
    fixture.stop(handle);

    // Wrapper restart: the first run's identity must be replaced, not kept.
    let handle = fixture.start_pinned(&hooks);
    fixture.enqueue("m2", "again", json!({}));
    fixture.wait("m2 processed", || {
        fixture.state("m2") == Some(queue::MessageState::Processed)
    });
    let second_pid = spawned_pid(&fixture, 1);
    assert_ne!(second_pid, first_pid);
    fixture.wait("restart pin", || {
        pinned_identity(&hooks.record).is_some_and(|identity| identity.pid == u64::from(second_pid))
            && pinned_identity(&fixture.agent_directory.join(HARNESS_FILE))
                .is_some_and(|identity| identity.pid == u64::from(second_pid))
    });
    let pinned = pinned_identity_for(&hooks.record, second_pid);
    assert_eq!(
        agent_queue::identity::liveness(&pinned),
        agent_queue::identity::ProcessLiveness::Alive
    );
    assert_eq!(
        pinned_identity_for(&fixture.agent_directory.join(HARNESS_FILE), second_pid).pid,
        u64::from(second_pid)
    );
    fixture.stop(handle);
}

#[test]
fn an_execing_launcher_repins_after_an_unexpected_harness_exit() {
    // #2690: the verdict is recorded state and event order, never a
    // process-liveness read raced against the second generation's exit.
    // Generation 1 crashes on the input; generation 2 blocks on it until
    // released, so the repin is judged while generation 2 is provably
    // up. The harness pin file is deleted on every harness exit, so its
    // content is judged from the exit gate's snapshot, taken after the
    // reap and before the clear, never from a post-exit read.
    let mut fixture = Fixture::new("launcher-crashblock", "crashblock");
    fixture.use_exec_launcher();
    fixture.config.max_restarts = 1;
    let hooks = Arc::new(PinHooks {
        record: fixture.root.join("record-pin.json"),
        harness_file: fixture.agent_directory.join(HARNESS_FILE),
        exit_snapshot: std::sync::Mutex::new(None),
    });
    let handle = fixture.start_pinned(&hooks);
    let first_pid = spawned_pid(&fixture, 0);
    let first_identity = pinned_identity_for(&hooks.record, first_pid);
    fixture.enqueue("doomed", "anything", json!({}));
    fixture.wait("harness restarted", || {
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "lifecycle.harness_spawned")
            .count()
            == 2
    });
    let second_pid = spawned_pid(&fixture, 1);
    assert_ne!(second_pid, first_pid);
    // Generation 2 is blocked on the redelivered input until released
    // below, so each of these reads is of a process that cannot exit.
    let repinned = pinned_identity_for(&hooks.record, second_pid);
    assert_ne!(repinned, first_identity);
    let fresh = agent_queue::identity::observe(u64::from(second_pid)).unwrap();
    assert_eq!(
        repinned, fresh.identity,
        "pin must be the post-exec identity, not the launcher's"
    );
    let environ = fs::read(format!("/proc/{second_pid}/environ")).unwrap();
    assert!(
        environ
            .split(|byte| *byte == 0)
            .any(|entry| entry == b"MCP_TIMEOUT=60000"),
        "launcher export must reach the harness"
    );
    assert_eq!(
        agent_queue::identity::liveness(&repinned),
        agent_queue::identity::ProcessLiveness::Alive
    );
    // Release generation 2: it crashes, the restart is spent, and the
    // wrapper gives up on its own.
    fs::write(fixture.root.join("release"), b"").unwrap();
    fixture.wait("restart-limit stop", || {
        fixture.has_event("lifecycle.stopped", |data| data["cause"] == "restart-limit")
    });
    assert_eq!(handle.join().unwrap().unwrap(), 1);
    // The exit gate saw the pin file before exit handling cleared it: it
    // held the same post-exec identity as the hook record.
    assert_eq!(*hooks.exit_snapshot.lock().unwrap(), Some(repinned));
    assert!(!fixture.agent_directory.join(HARNESS_FILE).exists());
}

#[test]
fn a_live_harness_of_an_earlier_wrapper_blocks_a_new_one() {
    let fixture = Fixture::new("orphan", "normal");
    // This test process stands in for a harness left running by a killed wrapper.
    let me = agent_queue::identity::observe(u64::from(std::process::id())).unwrap();
    atomic_json(
        &fixture.agent_directory.join(HARNESS_FILE),
        &json!({"schema": "agentctl-headless-harness/v1", "identity": me.identity}),
    )
    .unwrap();
    let code = run(
        fixture.config.clone(),
        Arc::new(AtomicBool::new(false)),
        &NoHooks,
    )
    .unwrap();
    assert_eq!(code, EXIT_LOCKED);
    assert!(fixture.events().is_empty());
    // The reason stands in the agent directory too (#3194), where an
    // operator can read it whatever the journal's permissions say.
    let refusal = recorded_refusal(&fixture.agent_directory).expect("a recorded refusal");
    assert!(
        refusal.contains(&std::process::id().to_string()),
        "{refusal}"
    );
    assert!(refusal.contains("still running"), "{refusal}");
}

#[test]
fn a_second_writer_refusal_names_its_writers_in_the_agent_directory() {
    // #3194 headless-session-writers: the wrapper printed the writer pids
    // to a journal its own user couldn't read, five times, and the operator
    // saw "(no journal lines)". The refusal now lands beside the record,
    // with each writer's pid and program, and a start that passes every
    // guard clears it.
    let fixture = Fixture::new("second-writer", "normal");
    let mut holding = std::process::Command::new("sh")
        .args([
            "-c",
            "sleep 120; :",
            "claude",
            "--session-id",
            &fixture.config.session,
        ])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !process_runs_session(holding.id(), &fixture.config.session) {
        assert!(
            Instant::now() < deadline,
            "the writer never named the session"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let code = run(
        fixture.config.clone(),
        Arc::new(AtomicBool::new(false)),
        &NoHooks,
    )
    .unwrap();
    assert_eq!(code, EXIT_LOCKED);
    assert!(fixture.events().is_empty());
    let document =
        agent_queue::fsio::read_json(&fixture.agent_directory.join(REFUSAL_FILE)).unwrap();
    assert_eq!(document["schema"], "agentctl-headless-refusal/v1");
    assert_eq!(
        document["writers"],
        json!([{"pid": holding.id(), "program": "sh"}]),
        "{document}"
    );
    let reason = recorded_refusal(&fixture.agent_directory).expect("a recorded refusal");
    assert!(
        reason.contains(&format!("{} (sh)", holding.id()))
            && reason.contains("refusing a second writer"),
        "{reason}"
    );
    assert!(
        holding.try_wait().unwrap().is_none(),
        "the guard signalled the writer it refused beside"
    );
    let _ = holding.kill();
    let _ = holding.wait();
    // A start that gets past the guards leaves no stale refusal behind to
    // explain some later failure.
    let handle = fixture.start();
    assert!(!fixture.agent_directory.join(REFUSAL_FILE).exists());
    fixture.stop(handle);
}

#[test]
fn a_takeover_generation_that_was_released_counts_as_a_clean_stop() {
    let root = std::env::temp_dir().join(format!(
        "agentctl-released-{}-{}",
        std::process::id(),
        events::now_millis()
    ));
    fs::create_dir_all(&root).unwrap();
    let dir = root.join("events");
    let mut writer = EventWriter::open(&dir, "a").unwrap();
    writer
        .append("lifecycle.takeover", None, json!({"tab": "t"}))
        .unwrap();
    drop(writer);
    assert!(
        previous_ended_uncleanly(&dir, u64::MAX),
        "a takeover that never ended is not clean"
    );
    let mut writer = EventWriter::open(&dir, "a").unwrap();
    writer
        .append("lifecycle.takeover", None, json!({"tab": "t"}))
        .unwrap();
    writer
        .append("lifecycle.released", None, json!({"code": 0}))
        .unwrap();
    drop(writer);
    assert!(!previous_ended_uncleanly(&dir, u64::MAX));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn held_deliveries_stay_queued_until_released() {
    let fixture = Fixture::new("hold", "normal");
    let handle = fixture.start();
    fixture.wait("idle", || fixture.request("status")["status"] == "idle");
    assert_eq!(fixture.request("hold")["held"], true);
    fixture.enqueue("m1", "hello", json!({"from": "owner"}));
    std::thread::sleep(Duration::from_millis(1500));
    assert_ne!(fixture.state("m1"), Some(queue::MessageState::Processed));
    assert_eq!(fixture.request("status")["held"], true);
    assert!(!fixture.has_event("input.queued", |_| true));
    assert_eq!(fixture.request("release")["held"], false);
    fixture.wait("processed", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
}

impl Fixture {
    fn answer(&self, body: Value) -> Value {
        control::request(
            &control::socket_path(&self.agent_directory),
            &body,
            Duration::from_secs(20),
        )
        .unwrap_or_else(|error| json!({"ok": false, "error": error.to_string()}))
    }

    /// The ID of the one `approval.requested` event, once logged.
    fn approval_id(&self) -> String {
        self.wait("approval.requested", || {
            self.has_event("approval.requested", |_| true)
        });
        self.events()
            .into_iter()
            .find(|event| event.kind == "approval.requested")
            .and_then(|event| event.data["id"].as_str().map(str::to_owned))
            .unwrap()
    }

    fn event_data(&self, kind: &str) -> Value {
        self.events()
            .into_iter()
            .find(|event| event.kind == kind)
            .map(|event| event.data)
            .unwrap_or_else(|| panic!("no {kind} event in {:?}", self.kinds()))
    }
}

#[test]
fn an_owner_approval_from_chat_lets_the_call_run_and_its_message_is_consumed() {
    let fixture = Fixture::new("approve", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    let id = fixture.approval_id();
    let asked = fixture.event_data("approval.requested");
    assert_eq!(asked["tool"], "Bash");
    assert_eq!(asked["summary"], "git push origin main");
    assert_eq!(asked["reason"], "Pushes need a human.");
    assert_eq!(asked["reason_type"], "hook");
    assert_eq!(asked["timeout_s"], 600);
    let pending = fixture.request("approvals");
    assert_eq!(pending["approvals"][0]["id"], id.as_str(), "{pending}");
    assert_eq!(fixture.request("status")["approvals_pending"], 1);
    // The bridge passes the owner's answer first, then queues the chat message that carried it.
    let answer = fixture.answer(json!({"op": "approval", "id": id, "decision": "approve",
                                       "by": "chat:U1", "queue_id": "chat-k1"}));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["approval"]["decision"], "approved");
    let again = fixture.answer(json!({"op": "approval", "id": id, "decision": "approve",
                                      "by": "chat:U1", "queue_id": "chat-k1"}));
    assert_eq!(again["already"], true, "{again}");
    fixture.enqueue(
        "chat-k1",
        &format!("Sent 1 s ago by the owner: approve {id}"),
        json!({"from": "agentctl", "priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("the call ran", || {
        fixture.has_event("tool.completed", |data| {
            data["ok"] == true && data["preview"][0] == "pushed git push origin main"
        })
    });
    fixture.wait("consumed", || {
        fixture.has_event("input.consumed", |data| data["queue_id"] == "chat-k1")
    });
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let decided = fixture.event_data("approval.decided");
    assert_eq!(decided["decision"], "approved");
    assert_eq!(decided["by"], "chat:U1");
    let item = queue::load_message(&fixture.queue().join("processed/chat-k1.json")).unwrap();
    assert_eq!(item["consumed"], "approval");
    assert_eq!(item["approval_id"], id.as_str());
    // The harness never saw the answer as a prompt.
    assert!(!fixture.has_event("input.queued", |data| data["queue_id"] == "chat-k1"));
    assert!(!fixture.has_event("assistant.text", |data| data["text"]
        .as_str()
        .is_some_and(|text| text.contains("approve"))));
    let args = fs::read_to_string(fixture.root.join("args.log")).unwrap();
    assert!(
        args.contains(r#""--permission-prompts", "host", "--permission-prompt-tool", "stdio""#),
        "{args}"
    );
    assert!(fixture.has_event("lifecycle.started", |data| data["approvals"] == true));
    fixture.stop(handle);
}

#[test]
fn an_owner_denial_reaches_the_model_with_its_reason_and_is_logged_in_full() {
    let fixture = Fixture::new("deny", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    let id = fixture.approval_id();
    // No ID answers the only pending prompt.
    let answer = fixture.answer(
        json!({"op": "approval", "decision": "deny", "by": "console:owner",
                                       "reason": "not now"}),
    );
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let decided = fixture.event_data("approval.decided");
    assert_eq!(decided["decision"], "denied");
    assert_eq!(decided["by"], "console:owner");
    assert_eq!(decided["reason"], "not now");
    let completed = fixture.event_data("tool.completed");
    assert_eq!(completed["ok"], false);
    assert_eq!(completed["summary"], "git push origin main");
    assert_eq!(completed["denied"]["source"], "approval");
    assert_eq!(
        completed["denied"]["reason"],
        format!("The owner denied this call at the console (approval {id}): not now")
    );
    let denied = fixture.event_data("permission.denied");
    assert_eq!(denied["tool_use_id"], "t3");
    assert_eq!(denied["source"], "approval");
    assert_eq!(denied["reason"], completed["denied"]["reason"]);
    let none =
        fixture.answer(json!({"op": "approval", "decision": "approve", "by": "console:owner"}));
    assert_eq!(none["class"], "not_pending", "{none}");
    fixture.stop(handle);
}

#[test]
fn an_unanswered_prompt_is_denied_at_the_timeout() {
    let mut fixture = Fixture::new("timeout", "normal");
    fixture.config.approval_timeout = Duration::from_secs(1);
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    let id = fixture.approval_id();
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let decided = fixture.event_data("approval.decided");
    assert_eq!(decided["decision"], "denied");
    assert_eq!(decided["by"], "timeout");
    assert!(decided["waited_ms"].as_u64().unwrap() >= 1000, "{decided}");
    let completed = fixture.event_data("tool.completed");
    let reason = completed["denied"]["reason"].as_str().unwrap();
    assert!(
        reason.contains(&format!("(approval {id}), and no answer came within 1 s")),
        "{reason}"
    );
    let late =
        fixture.answer(json!({"op": "approval", "id": id, "decision": "approve", "by": "chat:U1"}));
    assert_eq!(late["class"], "not_pending", "{late}");
    fixture.stop(handle);
}

#[test]
fn a_zero_timeout_denies_by_policy_after_the_grace_with_the_reason() {
    // #2421 agentctl-asks-never-block: a zero timeout asks nobody. The
    // prompt is still logged, waits only the grace for the host's own
    // hooks, and is denied by `policy` with a message that names why the
    // harness asked and what to do instead; no owner answer is involved.
    let mut fixture = Fixture::new("policy", "normal");
    fixture.config.approval_timeout = Duration::ZERO;
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    let id = fixture.approval_id();
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let requested = fixture.event_data("approval.requested");
    assert_eq!(requested["timeout_s"], 0, "{requested}");
    // Informational: nobody is asked, so no bridge posts it (finding 6).
    assert_eq!(requested["policy"], "deny-at-once", "{requested}");
    let decided = fixture.event_data("approval.decided");
    assert_eq!(decided["decision"], "denied", "{decided}");
    assert_eq!(decided["by"], "policy", "{decided}");
    let waited = decided["waited_ms"].as_u64().unwrap();
    assert!(
        waited >= crate::headless::approval::POLICY_GRACE.as_millis() as u64,
        "{decided}"
    );
    let completed = fixture.event_data("tool.completed");
    let reason = completed["denied"]["reason"].as_str().unwrap();
    assert!(
        reason.starts_with(&format!(
            "Denied automatically (approval {id}, source: a hook asked and agentctl's deny-at-once policy refused it):"
        )),
        "{reason}"
    );
    assert!(reason.contains("nothing ran"), "{reason}");
    assert!(reason.contains("Do not retry the same call"), "{reason}");
    // Nothing is left for an owner to answer.
    let late =
        fixture.answer(json!({"op": "approval", "id": id, "decision": "approve", "by": "chat:U1"}));
    assert_eq!(late["class"], "not_pending", "{late}");
    fixture.stop(handle);
}

#[test]
fn under_deny_at_once_an_approval_in_the_grace_is_refused() {
    // Second review, finding 4: nobody is asked, so nobody may approve,
    // not even in the 3 s grace; the call is still denied by policy.
    let mut fixture = Fixture::new("policygrace", "normal");
    fixture.config.approval_timeout = Duration::ZERO;
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    let id = fixture.approval_id();
    let answer = fixture
        .answer(json!({"op": "approval", "id": id, "decision": "approve", "by": "console:owner"}));
    assert_eq!(answer["class"], "policy", "{answer}");
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let decided = fixture.event_data("approval.decided");
    assert_eq!(decided["decision"], "denied", "{decided}");
    assert_eq!(decided["by"], "policy", "{decided}");
    fixture.stop(handle);
}

#[test]
fn the_policy_message_names_the_reason_and_never_invites_approval() {
    let message = crate::headless::approval::policy_denial_message(
        "a7",
        "Dangerous rm operation on possibly-empty variable path.",
        "classifier",
    );
    assert!(
        message.contains("approval a7, source: the harness's automated reviewer"),
        "{message}"
    );
    assert!(
        message.contains(
            "The harness asked because: Dangerous rm operation on possibly-empty variable path."
        ),
        "{message}"
    );
    assert!(message.contains("${VAR:?}"), "{message}");
    assert!(!message.to_lowercase().contains("approve a7"), "{message}");
    let bare = crate::headless::approval::policy_denial_message("a8", "  ", "rule");
    assert!(!bare.contains("asked because"), "{bare}");
}

#[test]
fn the_agent_cannot_answer_its_own_prompt_and_bad_answers_are_refused() {
    let fixture = Fixture::new("selfapprove", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    let id = fixture.approval_id();
    // A process that runs as the agent (as its own tool calls do) is refused.
    let socket = control::socket_path(&fixture.agent_directory);
    let client = "import json, socket, sys\n\
        s = socket.socket(socket.AF_UNIX)\n\
        s.connect(sys.argv[1])\n\
        s.sendall((json.dumps({'op': 'approval', 'id': sys.argv[2], 'decision': 'approve', 'by': 'chat:U1'}) + '\\n').encode())\n\
        print(s.makefile().readline())\n";
    let output = std::process::Command::new("python3")
        .args(["-c", client])
        .arg(&socket)
        .arg(&id)
        .env("AGENTCTL_AGENT", "agent")
        .output()
        .unwrap();
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(answer["class"], "refused", "{answer}");
    assert!(fixture.has_event("approval.refused", |data| data["by"] == "chat:U1"));
    for (body, class) in [
        (
            json!({"op": "approval", "decision": "yes", "by": "chat:U1"}),
            "invalid",
        ),
        (
            json!({"op": "approval", "decision": "approve", "by": "agent:x"}),
            "invalid",
        ),
        (
            json!({"op": "approval", "id": "a999999", "decision": "approve", "by": "chat:U1"}),
            "not_pending",
        ),
    ] {
        let answer = fixture.answer(body);
        assert_eq!(answer["class"], class, "{answer}");
    }
    // Still pending: nothing above answered it.
    assert_eq!(
        fixture.request("approvals")["approvals"][0]["id"],
        id.as_str()
    );
    assert!(!fixture.has_event("approval.decided", |_| true));
    let answer =
        fixture.answer(json!({"op": "approval", "id": id, "decision": "deny", "by": "chat:U1"}));
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.stop(handle);
}

#[test]
fn a_hook_refusal_stays_a_refusal_and_keeps_its_whole_reason() {
    let fixture = Fixture::new("hookdeny", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "HOOKDENY build", json!({"from": "owner"}));
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    assert!(!fixture.has_event("approval.requested", |_| true));
    let completed = fixture.event_data("tool.completed");
    assert_eq!(completed["denied"]["source"], "hook");
    assert_eq!(
        completed["denied"]["reason"],
        "PreToolUse:Bash hook error: [hook]: Refused by the permission hook: never cd in a compound command.\nUse absolute paths."
    );
    assert_eq!(completed["summary"], "cd /x && make");
    let denied = fixture.event_data("permission.denied");
    assert_eq!(denied["source"], "hook");
    fixture.stop(handle);
}

#[test]
fn approvals_off_runs_the_harness_with_prompts_denied() {
    let mut fixture = Fixture::new("noapprove", "normal");
    fixture.config.approvals = false;
    let handle = fixture.start();
    fixture.enqueue("m1", "hello", json!({"from": "owner"}));
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let args = fs::read_to_string(fixture.root.join("args.log")).unwrap();
    assert!(args.contains(r#""--permission-prompts", "none""#), "{args}");
    assert!(!args.contains("--permission-prompt-tool"), "{args}");
    fixture.stop(handle);
}

#[test]
fn a_chat_answer_must_name_the_prompt_and_cannot_approve_a_call_not_shown_whole() {
    let fixture = Fixture::new("asklong", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "ASKLONG", json!({"from": "owner"}));
    let id = fixture.approval_id();
    let asked = fixture.event_data("approval.requested");
    assert_eq!(asked["complete"], false, "{asked}");
    assert!(asked["detail"].as_str().unwrap().len() <= claude::DETAIL_BYTES + 3);
    let bare = fixture.answer(json!({"op": "approval", "decision": "approve", "by": "chat:U1"}));
    assert_eq!(bare["class"], "invalid", "{bare}");
    let chat =
        fixture.answer(json!({"op": "approval", "id": id, "decision": "approve", "by": "chat:U1"}));
    assert_eq!(chat["class"], "incomplete", "{chat}");
    assert!(
        fixture.has_event("approval.refused", |data| data["class"] == "incomplete"
            && data["id"] == id.as_str()
            && data["by"] == "chat:U1")
    );
    // The owner at the console may approve it.
    let console =
        fixture.answer(json!({"op": "approval", "decision": "approve", "by": "console:owner"}));
    assert_eq!(console["ok"], true, "{console}");
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    assert!(fixture.has_event("tool.completed", |data| data["ok"] == true));
    fixture.stop(handle);
}

#[test]
fn a_prompt_the_harness_withdraws_ends_cancelled_and_nothing_is_answered() {
    let fixture = Fixture::new("withdraw", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "WITHDRAW", json!({"from": "owner"}));
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let decided = fixture.event_data("approval.decided");
    assert_eq!(decided["decision"], "cancelled");
    assert_eq!(decided["by"], "harness");
    assert_eq!(fixture.request("approvals")["approvals"], json!([]));
    fixture.stop(handle);
}

#[test]
fn the_harness_and_its_children_cannot_answer_their_own_prompt() {
    let fixture = Fixture::new("selfask", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "SELFASK", json!({"from": "owner"}));
    let id = fixture.approval_id();
    fixture.wait("the harness's own answer", || {
        fixture.root.join("self.log").exists()
            && fs::metadata(fixture.root.join("self.log")).unwrap().len() > 0
    });
    let own: Value =
        serde_json::from_str(&fs::read_to_string(fixture.root.join("self.log")).unwrap()).unwrap();
    assert_eq!(own["class"], "refused", "{own}");
    assert!(
        own["error"]
            .as_str()
            .unwrap()
            .contains("inside the agent's own harness"),
        "{own}"
    );
    assert_eq!(
        fixture.request("approvals")["approvals"][0]["id"],
        id.as_str()
    );
    let answer =
        fixture.answer(json!({"op": "approval", "id": id, "decision": "deny", "by": "chat:U1"}));
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    fixture.stop(handle);
}

#[test]
fn with_approvals_off_a_prompt_is_denied_at_once() {
    let mut fixture = Fixture::new("offask", "normal");
    fixture.config.approvals = false;
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK", json!({"from": "owner"}));
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    assert!(!fixture.has_event("approval.requested", |_| true));
    let completed = fixture.event_data("tool.completed");
    assert_eq!(completed["denied"]["source"], "approval");
    assert!(completed["denied"]["reason"]
        .as_str()
        .unwrap()
        .contains("takes no approvals"));
    fixture.stop(handle);
}

#[test]
fn an_answer_from_the_harnesss_control_group_is_refused() {
    let mut fixture = Fixture::new("cgroup", "normal");
    fixture.config.approval_cgroup_check = true;
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK", json!({"from": "owner"}));
    let id = fixture.approval_id();
    let harness = fixture.request("status")["harness_pid"].as_u64().unwrap() as u32;
    let shared = approval::cgroup_of(harness).is_some()
        && approval::cgroup_of(harness) == approval::cgroup_of(std::process::id());
    let answer =
        fixture.answer(json!({"op": "approval", "id": id, "decision": "approve", "by": "chat:U1"}));
    if shared {
        assert_eq!(answer["class"], "refused", "{answer}");
        assert!(
            answer["error"].as_str().unwrap().contains("control group"),
            "{answer}"
        );
        let deny = fixture
            .answer(json!({"op": "approval", "id": id, "decision": "deny", "by": "chat:U1"}));
        assert_eq!(deny["class"], "refused");
    } else {
        assert_eq!(answer["ok"], true, "{answer}");
    }
    fixture.stop(handle);
}

#[test]
fn the_harness_is_spawned_with_the_configured_launch_environment() {
    // #1412: a wrapper relaunch (turnover, handback, unit restart) spawns its
    // harness with the recorded launch environment in its config, not only
    // with AGENTCTL_AGENT.
    let mut fixture = Fixture::new("launch-env", "normal");
    let log = fixture.root.join("env.log");
    let script = fixture.root.join("env_harness.py");
    fs::write(
        &script,
        "import os, sys\n\
         open(os.environ['ENV_LOG'], 'w').write(os.environ.get('RECOVERY_MODE', 'missing'))\n\
         sys.stdin.read()\n",
    )
    .unwrap();
    fixture.config.command = vec![
        "env".to_owned(),
        format!("ENV_LOG={}", log.display()),
        "python3".to_owned(),
        script.display().to_string(),
    ];
    fixture.config.environment = vec!["RECOVERY_MODE=on".to_owned()];
    let handle = fixture.start();
    fixture.wait("launch environment recorded", || {
        fs::read_to_string(&log).is_ok_and(|value| value == "on")
    });
    fixture.stop(handle);
}

#[test]
fn the_harness_spawn_removes_the_configured_unset_environment() {
    // The other half of #3328's direct-wrapper scrub: run-headless
    // puts the caller's box identity on this list, and the spawn has
    // to actually drop it. The entries stand in the configured
    // environment here because a test can't safely stamp its own
    // process, which parallel tests share; the spawn applies entries
    // first and removals second, so this is the same removal an
    // inherited WRKSLOTS_BOX meets.
    let mut fixture = Fixture::new("unset-env", "normal");
    let log = fixture.root.join("env.log");
    let script = fixture.root.join("env_harness.py");
    fs::write(
        &script,
        "import os, sys\n\
         open(os.environ['ENV_LOG'], 'w').write('|'.join(\n\
         os.environ.get(name, 'missing') for name in\n\
         ('WRKSLOTS_BOX', 'WRKSLOTS_SANDBOX', 'RECOVERY_MODE', 'AGENTCTL_AGENT')))\n\
         sys.stdin.read()\n",
    )
    .unwrap();
    fixture.config.command = vec![
        "env".to_owned(),
        format!("ENV_LOG={}", log.display()),
        "python3".to_owned(),
        script.display().to_string(),
    ];
    fixture.config.environment = vec![
        "WRKSLOTS_BOX=coordinator".to_owned(),
        "WRKSLOTS_SANDBOX=cgroup".to_owned(),
        "RECOVERY_MODE=on".to_owned(),
    ];
    fixture.config.unset_env = vec![
        "WRKSLOTS_BOX".to_owned(),
        "WRKSLOTS_SANDBOX".to_owned(),
        "AGENTCTL_AGENT".to_owned(),
    ];
    let handle = fixture.start();
    fixture.wait("unset environment recorded", || {
        fs::read_to_string(&log)
            .is_ok_and(|value| value == format!("missing|missing|on|{}", fixture.config.agent))
    });
    fixture.stop(handle);
}

/// A scripted `muse serve` (MSP over stdio JSON-RPC), pinned to the
/// Muse 1.4.23 shapes `headless/muse.rs` translates: the `initialize`
/// handshake, `session/start`, one `turn/start` per prompt, an
/// `approval/request` for a prompt containing `ASK` that waits for the
/// wrapper's `approval/decide`, and `turn/completed` to close. `SLOW`
/// stays busy in a tool call, queues a mid-turn `turn/start`, and ends
/// only on an interrupt naming its exact turn (`REFUSE` refuses the
/// first one with a JSON-RPC error); `FAIL429`, `FAILQUOTA` and
/// `FAILCONTEXT` end on the typed `TurnError` the stable schema
/// declares (#3091); `COMPACT` also completes a compaction item and
/// another turn mid-`SLOW`, `DIE` exits on the interrupt, and
/// `TWO` answers two interrupts only once both arrived. It records
/// every decision in `FAKE_MUSE_LOG`
/// and turns and interrupts on the wire.
const FAKE_MUSE: &str = r#"
import json, os, queue, sys, threading
args = sys.argv[1:]
def wire(value):
    if os.environ.get("FAKE_MUSE_WIRE"):
        with open(os.environ["FAKE_MUSE_WIRE"], "a") as handle:
            handle.write(json.dumps(value) + "\n")
wire({"argv": args})
# Like Muse 1.4.27's serve: exec options are a usage error, exit 2 (#2247).
for refused in ("--yolo", "--disable-approval", "--approval-mode", "--reasoning-effort", "--json"):
    if any(arg == refused or arg.startswith(refused + "=") for arg in args):
        sys.stderr.write("muse serve: " + refused + " is not a serve option\nusage: muse serve [OPTIONS]\n")
        sys.exit(2)
inputs = queue.Queue()
def reader():
    for line in sys.stdin:
        inputs.put(json.loads(line))
    inputs.put(None)
threading.Thread(target=reader, daemon=True).start()
def out(value):
    sys.stdout.write(json.dumps(value) + "\n")
    sys.stdout.flush()
def log(value):
    with open(os.environ["FAKE_MUSE_LOG"], "a") as handle:
        handle.write(json.dumps(value) + "\n")
deferred = []
while True:
    message = deferred.pop(0) if deferred else inputs.get()
    if message is None:
        break
    method = message.get("method")
    if method == "initialize":
        out({"id": message["id"], "result": {"serverInfo": {"name": "muse", "version": "1.4.23"}}})
        continue
    if method in ("session/start", "session/resume"):
        wire({"method": method, "params": message["params"]})
        session = message["params"]["sessionId"]
        roots = message["params"].get("workspaceRoots") or []
        out({"id": message["id"], "result": {"session": {"sessionId": session, "modelId": "fake",
             "workspaceRoot": roots[0] if roots else None,
             "approvalMode": {"mode": message["params"].get("approvalMode") or "onRequest"}}}})
        continue
    if method in ("session/setReasoningEffort", "session/setApprovalMode"):
        wire({"method": method, "params": message["params"]})
        out({"id": message["id"], "result": {"commandId": message["params"]["commandId"],
             "status": "accepted"}})
        continue
    if method == "turn/interrupt":
        wire({"method": method, "params": message["params"], "idle": True})
        out({"id": message["id"], "error": {"code": -32000,
             "message": "no turn is running", "data": {"kind": "notFound"}}})
        continue
    if method == "session/compact":
        wire({"method": method, "params": message["params"]})
        out({"id": message["id"], "result": {"status": "accepted"}})
        out({"method": "item/started", "params": {"item": {"itemId": "c1",
             "kind": "compaction", "status": "inProgress"}, "sessionId": session}})
        out({"method": "item/completed", "params": {"item": {"itemId": "c1",
             "kind": "compaction", "status": "completed"}, "sessionId": session}})
        continue
    if method == "approval/decide":
        out({"id": message["id"], "result": {}})
        continue
    if method != "turn/start":
        continue
    params = message["params"]
    turn = params["commandId"]
    text = params["input"][0]["text"]
    wire({"method": method, "params": params})
    out({"id": message["id"], "result": {"commandId": turn, "disposition": "started",
         "startedNewTurn": True, "status": "accepted", "turnId": turn}})
    if "NOSPAWN" in text:
        out({"method": "turn/completed", "params": {"turnId": turn, "terminal": "failed",
             "execReason": "the exec process could not start: No such file or directory"}})
        continue
    out({"method": "turn/started", "params": {"turnId": turn, "sessionId": session}})
    if "ASK" in text:
        out({"method": "item/started", "params": {"item": {"itemId": "t1", "kind": "toolCall",
             "tool": "shell", "args": "{\"command\": \"git push\"}", "status": "inProgress",
             "turnId": turn}, "sessionId": session}})
        out({"id": "srv-1", "method": "approval/request", "params": {
            "approvalId": "ap-1", "toolName": "shell", "rawArgs": "{\"command\": \"git push\"}",
            "itemId": "t1", "currentRequirementId": {"id": "r1"}, "judgeEscalated": True, "reviewerReason": "consequential action without authorization",
            "availableChoices": (
                [{"choiceId": "allow_local_prefix", "decision": "approvedPolicyAmendment",
                  "scope": "workspace", "label": "Always allow"}]
                if "NOCHOICE" in text else
                [{"choiceId": "allow_once", "decision": "approved", "scope": "once", "label": "Allow once"},
                 {"choiceId": "allow_local_prefix", "decision": "approvedPolicyAmendment",
                  "scope": "workspace", "label": "Always allow"},
                 {"choiceId": "abort", "decision": "abort", "scope": "once", "label": "Reject"}])}})
        decide = None
        held = []
        while decide is None:
            incoming = inputs.get()
            if incoming is None:
                break
            if incoming.get("method") == "approval/decide":
                if incoming["params"].get("choiceId") not in ("allow_once", "allow_local_prefix", "abort"):
                    out({"id": incoming["id"], "error": {"code": -32602,
                         "message": "choiceId was not offered", "data": {"kind": "invalidParams"}}})
                    continue
                if "REFUSEDECIDE" in text:
                    out({"id": incoming["id"], "error": {"code": -32000,
                         "message": "the host refused the decision", "data": {"kind": "interrupted"}}})
                    log({"decide": incoming["params"], "refused": True})
                    continue
                out({"id": incoming["id"], "result": {}})
                decide = incoming
            elif incoming.get("method") == "turn/interrupt":
                out({"id": incoming["id"], "result": {"commandId": incoming["params"]["commandId"],
                     "status": "accepted", "turnId": turn}})
                out({"method": "turn/completed", "params": {"turnId": turn,
                     "terminal": "cancelled", "durationMs": 5, "usage": {}}})
                decide = "interrupted"
            else:
                held.append(incoming)
        for incoming in held:
            inputs.put(incoming)
        if decide == "interrupted":
            continue
        if decide is not None:
            log({"decide": decide["params"]})
            out({"method": "item/completed", "params": {"item": {"itemId": "t1", "kind": "toolCall",
                 "tool": "shell", "status": "completed", "visibleOutput": "pushed",
                 "turnId": turn}, "sessionId": session}})
    if "SLOW" in text:
        out({"method": "item/started", "params": {"item": {"itemId": "t9", "kind": "toolCall",
             "tool": "shell", "args": "{\"command\": \"sleep 30\"}", "status": "inProgress",
             "turnId": turn}, "sessionId": session}})
        if "COMPACT" in text:
            out({"method": "item/completed", "params": {"item": {"itemId": "c9",
                 "kind": "compaction", "status": "completed", "turnId": turn},
                 "sessionId": session}})
            out({"method": "turn/completed", "params": {"turnId": "another-turn",
                 "terminal": "completed", "durationMs": 5, "usage": {}}})
        refused = False
        interrupts = []
        while True:
            incoming = inputs.get()
            if incoming is None:
                break
            if incoming.get("method") == "turn/start":
                queued = incoming["params"]["commandId"]
                wire({"method": "turn/start", "params": incoming["params"], "queued": True})
                out({"id": incoming["id"], "result": {"commandId": queued,
                     "disposition": "queued", "startedNewTurn": False,
                     "status": "accepted", "turnId": queued}})
                if "STALE" in text:
                    out({"method": "turn/completed", "params": {"turnId": queued,
                         "terminal": "cancelled", "durationMs": 5, "usage": {}}})
                deferred.append(incoming)
                continue
            if incoming.get("method") != "turn/interrupt":
                deferred.append(incoming)
                continue
            wire({"method": "turn/interrupt", "params": incoming["params"]})
            if "DIE" in text:
                sys.exit(1)
            if "TWO" in text:
                interrupts.append(incoming)
                if len(interrupts) < 2:
                    continue
                for each in interrupts:
                    out({"id": each["id"], "result": {
                         "commandId": each["params"]["commandId"],
                         "status": "accepted", "turnId": turn}})
                out({"method": "turn/completed", "params": {"turnId": turn,
                     "terminal": "cancelled", "durationMs": 5, "usage": {}}})
                break
            if "HOLD" in text:
                interrupts.append(incoming)
                if len(interrupts) == 1:
                    out({"id": incoming["id"], "result": {
                         "commandId": incoming["params"]["commandId"],
                         "status": "accepted", "turnId": turn}})
                    continue
                if len(interrupts) == 2:
                    out({"id": incoming["id"], "error": {"code": -32000,
                         "message": "interrupt refused by the host",
                         "data": {"kind": "interrupted"}}})
                    continue
            if "REFUSE" in text and not refused:
                refused = True
                out({"id": incoming["id"], "error": {"code": -32000,
                     "message": "interrupt refused by the host",
                     "data": {"kind": "interrupted"}}})
                continue
            if incoming["params"].get("turnId") != turn:
                out({"id": incoming["id"], "error": {"code": -32602,
                     "message": "turnId does not name the running turn",
                     "data": {"kind": "invalidParams"}}})
                continue
            out({"id": incoming["id"], "result": {
                 "commandId": incoming["params"]["commandId"],
                 "status": "accepted", "turnId": turn}})
            out({"method": "turn/completed", "params": {"turnId": turn,
                 "terminal": "cancelled", "durationMs": 5, "usage": {}}})
            break
        continue
    failure = None
    if "FAIL429" in text:
        failure = {"kind": "modelError", "retryable": True,
                   "message": "model failed after 2 attempts: API error 429 slow down"}
    elif "FAILQUOTA" in text:
        failure = {"kind": "modelError", "retryable": False, "message": "usage exhausted",
                   "quota": {"limitKind": "tierLimit", "resetsAtMs": 1893456000000}}
    elif "FAILCONTEXT" in text:
        failure = {"kind": "contextOverflow", "retryable": False,
                   "message": "the turn no longer fits"}
    if failure is not None:
        out({"method": "turn/completed", "params": {"turnId": turn, "terminal": "failed",
             "durationMs": 5, "usage": {}, "error": failure}})
        continue
    out({"method": "item/completed", "params": {"item": {"itemId": turn + "-msg",
         "kind": "agentMessage", "messagePhase": "finalAnswer", "status": "completed",
         "text": "fake: " + text, "turnId": turn}, "sessionId": session}})
    out({"method": "turn/completed", "params": {"turnId": turn, "terminal": "completed",
         "durationMs": 5, "usage": {"inputTokens": 1, "outputTokens": 2}}})
    if "DUPE" in text:
        out({"method": "turn/completed", "params": {"turnId": turn, "terminal": "failed",
             "durationMs": 5, "usage": {}, "error": {"kind": "modelError",
             "retryable": False, "message": "usage exhausted",
             "quota": {"limitKind": "tierLimit"}}}})
        out({"method": "turn/completed", "params": {"terminal": "failed",
             "durationMs": 5, "usage": {}, "error": {"kind": "modelError",
             "message": "unnamed failure"}}})
"#;

impl Fixture {
    /// A wrapper driving the fake Muse (serve transport) instead of Claude.
    fn muse(label: &str) -> Self {
        let mut fixture = Self::new(label, "normal");
        let script = fixture.root.join("fake_muse.py");
        fs::write(&script, FAKE_MUSE).unwrap();
        fixture.config.command = vec![
            "env".to_owned(),
            format!("FAKE_MUSE_LOG={}", fixture.root.join("muse.log").display()),
            format!(
                "FAKE_MUSE_WIRE={}",
                fixture.root.join("muse-wire.log").display()
            ),
            "python3".to_owned(),
            script.display().to_string(),
        ];
        fixture.config.adapter = std::sync::Arc::new(crate::headless::muse::MuseHarness::serve());
        fixture.config.config_directory = Some(fixture.root.join("muse-home"));
        fixture
    }

    /// What the fake Muse saw: its argv first, then session opens and settings.
    fn muse_wire(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("muse-wire.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|row| serde_json::from_str(row).ok())
            .collect()
    }

    fn muse_log(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("muse.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|row| serde_json::from_str(row).ok())
            .collect()
    }
}

#[test]
fn a_muse_serve_turn_flows_through_the_wrapper() {
    let fixture = Fixture::muse("muse-echo");
    let handle = fixture.start();
    fixture.enqueue("m1", "hello muse", json!({}));
    fixture.wait("input started", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "m1")
    });
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "completed")
    });
    fixture.wait("assistant text", || {
        fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("hello muse"))
        })
    });
    assert_eq!(fixture.state("m1"), Some(queue::MessageState::Processed));
    fixture.stop(handle);
}

#[test]
fn a_muse_interrupt_names_the_running_turn_not_the_queued_input() {
    // #3091: the wrapper used to pass `current`, the written but
    // unstarted urgent input, as turnId. The fake refuses any
    // interrupt that does not name the turn it is running.
    let fixture = Fixture::muse("muse-interrupt-exact");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    fixture.enqueue(
        "urgent",
        "mid-turn note",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("urgent queued by the host", || {
        fixture.has_event("input.queued", |data| data["queue_id"] == "urgent")
    });
    let status = fixture.request("status");
    assert_eq!(status["current"], "urgent", "{status}");
    let running = status["running_turn"].as_str().unwrap().to_owned();
    let answer = fixture.request("interrupt");
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["turn_id"], running, "{answer}");
    fixture.wait("interrupted", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "interrupted")
    });
    let wire = fixture.muse_wire();
    let starts: Vec<&str> = wire
        .iter()
        .filter(|row| row["method"] == "turn/start")
        .filter_map(|row| row["params"]["commandId"].as_str())
        .collect();
    let interrupt = wire
        .iter()
        .find(|row| row["method"] == "turn/interrupt")
        .unwrap();
    assert_eq!(interrupt["params"]["turnId"], running, "{wire:?}");
    assert_eq!(starts[0], running, "{wire:?}");
    assert_ne!(starts[1], running, "the queued input is another turn");
    fixture.stop(handle);
}

#[test]
fn a_refused_muse_interrupt_is_a_refusal_with_no_hold_or_follow_up() {
    // #3091: a host JSON-RPC error used to return `ok: true` after
    // the follow-up was already queued.
    let fixture = Fixture::muse("muse-interrupt-refused");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW REFUSE work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "interrupt", "text": "owner redirect",
                "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["class"], "interrupt_refused", "{answer}");
    assert_eq!(answer["harness_error"]["data"]["kind"], "interrupted");
    assert!(fixture.has_event("error", |data| data["class"] == "interrupt_refused"));
    assert_eq!(
        fixture.request("status")["busy"],
        true,
        "the turn still runs"
    );
    assert!(
        queue::pending_identifiers(&fixture.queue())
            .unwrap()
            .is_empty(),
        "the follow-up was queued for an interrupt that did not happen"
    );
    // It was set aside, not left inflight, and no hold stands: an
    // urgent input reaches the host at once (#3091 review).
    let refused = fixture
        .events()
        .into_iter()
        .find(|event| event.data["class"] == "interrupt_refused")
        .unwrap()
        .data;
    let cancelled = refused["follow_cancelled"].as_str().unwrap().to_owned();
    assert_eq!(
        fixture.state(&cancelled),
        Some(queue::MessageState::Cancelled)
    );
    assert_eq!(refused["follow_cancel_outcome"], "set_aside");
    fixture.enqueue(
        "urgent",
        "mid-turn note",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("urgent queued by the host, so nothing is held", || {
        fixture.has_event("input.queued", |data| data["queue_id"] == "urgent")
    });
    // The second interrupt lands, and only it holds the queue.
    let answer = fixture.request("interrupt");
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("interrupted", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "interrupted")
    });
    fixture.stop(handle);
}

#[test]
fn a_muse_interrupt_with_no_turn_running_refuses_and_holds_nothing() {
    let fixture = Fixture::muse("muse-interrupt-idle");
    let handle = fixture.start();
    let answer = fixture.request("interrupt");
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["class"], "no_running_turn", "{answer}");
    assert!(
        !fixture
            .muse_wire()
            .iter()
            .any(|row| row["method"] == "turn/interrupt"),
        "nothing reached the host"
    );
    // And the queue was not held for 30 s.
    fixture.enqueue("m1", "hello muse", json!({}));
    fixture.wait("m1 processed", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
}

#[test]
fn compaction_and_another_turns_completion_leave_the_running_turn_standing() {
    // #3091 review: compaction fabricated a successful Result and a
    // completion carried no identity, so a turn still running read
    // idle and interrupts refused it.
    let fixture = Fixture::muse("muse-compact-busy");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW COMPACT work", json!({}));
    fixture.wait("the stale completion named", || {
        fixture.has_event("error", |data| data["class"] == "stale_turn_completion")
    });
    assert!(fixture.has_event("compact.completed", |_| true));
    assert!(
        !fixture.has_event("turn.completed", |_| true),
        "nothing ended the running turn: {:?}",
        fixture.kinds()
    );
    let status = fixture.request("status");
    assert_eq!(status["busy"], true, "{status}");
    let running = status["running_turn"].as_str().unwrap().to_owned();
    // The exact turn can still be interrupted.
    let answer = fixture.request("interrupt");
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["turn_id"], running);
    fixture.wait("interrupted", || {
        fixture.has_event("turn.completed", |data| {
            data["outcome"] == "interrupted" && data["turn_id"] == running
        })
    });
    fixture.stop(handle);
}

#[test]
fn duplicate_and_unnamed_completions_while_idle_end_nothing() {
    // #3091 review: the guard covered only two named differing
    // turns, so a duplicate while idle raised a fresh failure.
    let fixture = Fixture::muse("muse-dupe");
    let handle = fixture.start();
    fixture.enqueue("m1", "DUPE please", json!({}));
    fixture.wait("both stale completions named", || {
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "error" && event.data["class"] == "stale_turn_completion")
            .count()
            == 2
    });
    let completed: Vec<_> = fixture
        .events()
        .into_iter()
        .filter(|event| event.kind == "turn.completed")
        .collect();
    assert_eq!(completed.len(), 1, "{completed:?}");
    assert_eq!(completed[0].data["outcome"], "completed");
    let view = crate::headless::watch::read(&events::directory(&fixture.agent_directory)).unwrap();
    assert!(view.last_error.is_none(), "{view:?}");
    fixture.stop(handle);
}

#[test]
fn a_cancelled_completion_for_the_queued_input_clears_nothing() {
    // #3091 review: its Input::Cancelled landed first and returned
    // the written input to pending with a pause.
    let fixture = Fixture::muse("muse-stale-cancel");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW STALE work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    fixture.enqueue(
        "urgent",
        "mid-turn note",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    fixture.wait("the stale completion named", || {
        fixture.has_event("error", |data| data["class"] == "stale_turn_completion")
    });
    assert!(
        !fixture.has_event("input.cancelled", |_| true),
        "{:?}",
        fixture.kinds()
    );
    let status = fixture.request("status");
    assert_eq!(status["busy"], true, "{status}");
    assert_eq!(status["current"], "urgent", "{status}");
    assert_eq!(fixture.request("interrupt")["ok"], true);
    fixture.wait("urgent ran after the interrupt", || {
        fixture.state("urgent") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
}

#[test]
fn a_turn_that_failed_before_it_started_files_its_input_at_once() {
    // #3091 review: an exec spawn failure left current in flight
    // until the acknowledgement deadline misnamed it.
    let fixture = Fixture::muse("muse-nospawn");
    let handle = fixture.start();
    fixture.enqueue("m1", "NOSPAWN please", json!({}));
    fixture.wait("m1 failed at once", || {
        fixture.state("m1") == Some(queue::MessageState::Failed)
    });
    // The filing lands before the event, so wait on the event too:
    // on a hot machine the state alone can win that race.
    fixture.wait("turn.completed", || {
        fixture.has_event("turn.completed", |_| true)
    });
    let completed = fixture.event_data("turn.completed");
    assert_eq!(completed["before_start"], true, "{completed}");
    assert!(
        completed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("could not start"),
        "{completed}"
    );
    assert!(fixture.request("status")["current"].is_null());
    // The lane still works: the next input is not trapped behind it.
    fixture.enqueue("m2", "hello muse", json!({}));
    fixture.wait("m2 processed", || {
        fixture.state("m2") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
}

#[test]
fn a_refused_follow_up_gives_the_bare_interrupts_hold_back() {
    // #3091 review: queuing the console line cleared the hold, and
    // the refusal restored nothing.
    let fixture = Fixture::muse("muse-hold-restore");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW HOLD work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    // Bare interrupt accepted, turn still running: the hold stands.
    assert_eq!(fixture.request("interrupt")["ok"], true);
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "interrupt", "text": "owner redirect",
                "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["class"], "interrupt_refused", "{answer}");
    fixture.enqueue(
        "urgent",
        "mid-turn note",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        !fixture.has_event("input.queued", |data| data["queue_id"] == "urgent"),
        "the restored hold still keeps the queue: {:?}",
        fixture.kinds()
    );
    // A console line releases it, as it always did.
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "console.input", "text": "go on",
                "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("delivery resumed", || {
        fixture.has_event("input.queued", |_| true)
    });
    fixture.stop(handle);
}

#[test]
fn a_manual_compaction_settles_its_item_without_a_turn() {
    let fixture = Fixture::muse("muse-compact-idle");
    let handle = fixture.start();
    fixture.enqueue("compact", "/compact", json!({}));
    fixture.wait("compacted", || {
        fixture.has_event("compact.completed", |_| true)
    });
    assert_eq!(
        fixture.state("compact"),
        Some(queue::MessageState::Processed)
    );
    assert!(
        !fixture.has_event("turn.started", |_| true),
        "{:?}",
        fixture.kinds()
    );
    let status = fixture.request("status");
    assert_eq!(status["busy"], false, "{status}");
    assert!(status["running_turn"].is_null(), "{status}");
    fixture.stop(handle);
}

#[test]
fn a_refused_console_follow_up_interrupts_nothing() {
    // #3091 review: the interrupt used to go first, so an
    // unauthorized `/interrupt MSG` ended the turn, lost MSG and
    // answered ok.
    let fixture = Fixture::muse("muse-follow-refused");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    for body in [
        json!({"op": "interrupt", "text": "owner redirect", "user": "", "tty": "/dev/pts/7"}),
        json!({"op": "interrupt", "text": "x".repeat(200_000),
               "user": "alice", "tty": "/dev/pts/7"}),
    ] {
        let answer = control::request(
            &control::socket_path(&fixture.agent_directory),
            &body,
            Duration::from_secs(20),
        )
        .unwrap();
        assert_eq!(answer["ok"], false, "{answer}");
        assert_eq!(answer["interrupted"], false, "{answer}");
    }
    assert!(
        !fixture
            .muse_wire()
            .iter()
            .any(|row| row["method"] == "turn/interrupt"),
        "no interrupt reached the host"
    );
    assert_eq!(fixture.request("status")["busy"], true);
    assert!(queue::pending_identifiers(&fixture.queue())
        .unwrap()
        .is_empty());
    let answer = fixture.request("interrupt");
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.stop(handle);
}

#[test]
fn an_idle_claude_interrupt_refuses_and_holds_nothing() {
    // #3091 review: only Muse serve refused idle; the wrapper knows
    // `busy` even where it cannot name a turn.
    let fixture = Fixture::new("claude-interrupt-idle", "normal");
    let handle = fixture.start();
    let answer = fixture.request("interrupt");
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["class"], "no_running_turn", "{answer}");
    fixture.enqueue("m1", "hello", json!({}));
    fixture.wait("m1 processed, so nothing was held", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
}

#[test]
fn a_harness_exit_with_a_pending_follow_up_is_unknown_not_refused() {
    // #3091 review: a bare "the harness exited" worded an unknown
    // outcome as a refusal while the follow-up stayed queued.
    let fixture = Fixture::muse("muse-interrupt-exit");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW DIE work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "interrupt", "text": "after the crash",
                "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["class"], "outcome_unknown", "{answer}");
    assert_eq!(answer["retryable"], false, "{answer}");
    assert!(control::may_have_applied(&answer), "{answer}");
    let follow = answer["follow"]["queue_id"].as_str().unwrap().to_owned();
    // The restarted harness runs it; it was never lost or cancelled.
    fixture.wait("the follow-up ran after the restart", || {
        fixture.state(&follow) == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
}

#[test]
fn a_message_interrupt_is_not_trapped_by_a_bare_one_decided_first() {
    // #3091 review: the bare interrupt set the 30 s hold after the
    // follow-up was queued, and accepting the message only rescanned.
    let fixture = Fixture::muse("muse-interrupt-two");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW TWO work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    let socket = control::socket_path(&fixture.agent_directory);
    let bare_socket = socket.clone();
    let bare = std::thread::spawn(move || {
        control::request(
            &bare_socket,
            &json!({"op": "interrupt"}),
            Duration::from_secs(20),
        )
        .unwrap()
    });
    // The bare interrupt is pending first; the fake answers neither
    // until both arrived, then answers them in that order.
    fixture.wait("the bare interrupt pending", || {
        fixture.has_event("interrupt.requested", |_| true)
    });
    let answer = control::request(
        &socket,
        &json!({"op": "interrupt", "text": "owner redirect",
                "user": "alice", "tty": "/dev/pts/7"}),
        Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(bare.join().unwrap()["ok"], true);
    let follow = answer["follow"]["queue_id"].as_str().unwrap().to_owned();
    // Well inside what a 30 s hold would have trapped it for.
    let deadline = Instant::now() + Duration::from_secs(10);
    while fixture.state(&follow) != Some(queue::MessageState::Processed) {
        assert!(Instant::now() < deadline, "the follow-up stayed held");
        std::thread::sleep(Duration::from_millis(25));
    }
    fixture.stop(handle);
}

#[test]
fn a_failed_muse_turn_records_why_typed() {
    // #3091: rate limit, quota and context each keep their class and
    // detail in turn.completed, where tail and the watcher read them.
    let fixture = Fixture::muse("muse-typed-failures");
    let handle = fixture.start();
    for (id, text, class) in [
        ("m1", "FAIL429 please", "rate_limit"),
        ("m2", "FAILQUOTA please", "quota"),
        ("m3", "FAILCONTEXT please", "context"),
    ] {
        fixture.enqueue(id, text, json!({}));
        fixture.wait(class, || {
            fixture.has_event("turn.completed", |data| data["error"]["class"] == class)
        });
    }
    let errors: Vec<Value> = fixture
        .events()
        .iter()
        .filter(|event| event.kind == "turn.completed")
        .map(|event| event.data["error"].clone())
        .collect();
    assert_eq!(errors[0]["http_status"], 429, "{errors:?}");
    assert_eq!(errors[0]["retryable"], true);
    assert_eq!(errors[0]["kind"], "modelError");
    assert_eq!(errors[1]["quota"]["limitKind"], "tierLimit", "{errors:?}");
    assert_eq!(errors[1]["retryable"], false);
    assert_eq!(errors[2]["kind"], "contextOverflow", "{errors:?}");
    let view = crate::headless::watch::read(&events::directory(&fixture.agent_directory)).unwrap();
    assert_eq!(view.last_outcome.as_deref(), Some("error"));
    assert_eq!(view.last_error.unwrap()["class"], "context");
    fixture.stop(handle);
}

#[test]
fn a_muse_approval_is_held_and_answered_with_approval_decide() {
    let fixture = Fixture::muse("muse-ask");
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    let id = fixture.approval_id();
    let asked = fixture.event_data("approval.requested");
    assert_eq!(asked["tool"], "shell");
    assert_eq!(fixture.request("status")["approvals_pending"], 1);
    let answer = fixture.answer(json!({"op": "approval", "id": id, "decision": "approve",
                                       "by": "chat:U1"}));
    assert_eq!(answer["ok"], true, "{answer}");
    fixture.wait("the decide reached the fake", || {
        !fixture.muse_log().is_empty()
    });
    let decide = &fixture.muse_log()[0]["decide"];
    assert_eq!(decide["approvalId"], "ap-1");
    assert_eq!(decide["choiceId"], "allow_once");
    assert_eq!(decide["requirementId"], json!({"id": "r1"}));
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "completed")
    });
    fixture.stop(handle);
}

#[test]
fn a_muse_policy_denial_picks_the_reject_choice_the_host_offered() {
    // #3473 agentctl-stuck-turn-selfheal, the incident itself: deny-at-once
    // against Muse, whose prompt offers `abort` and no `denied`. The old
    // wrapper wrote an empty line, logged a denial, and the turn hung.
    let mut fixture = Fixture::muse("muse-policy-deny");
    fixture.config.approval_timeout = Duration::ZERO;
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "completed")
    });
    let log = fixture.muse_log();
    assert_eq!(log[0]["decide"]["choiceId"], "abort", "{log:?}");
    assert_eq!(log[0]["decide"].get("feedback"), None, "{log:?}");
    let decided = fixture.event_data("approval.decided");
    assert_eq!(decided["decision"], "denied", "{decided}");
    assert_eq!(decided["by"], "policy", "{decided}");
    assert!(
        fixture.has_event("approval.confirmed", |data| data["decision"] == "denied"),
        "{:?}",
        fixture.kinds()
    );
    // OWNER411: abort took no feedback, so the reason queues as a visible
    // tool failure naming its source, and the agent actually runs it.
    assert_eq!(decided["reason_type"], "classifier", "{decided}");
    assert_eq!(decided["message_carried"], false, "{decided}");
    fixture.wait("denial note ran", || {
        fixture.has_event("assistant.text", |data| {
            data["text"].as_str().is_some_and(|t| {
                t.contains("Tool failure")
                    && t.contains("automated reviewer escalated")
                    && t.contains("deny-at-once policy refused")
            })
        })
    });
    fixture.stop(handle);
}

#[test]
fn a_yolo_muse_that_asks_anyway_still_tells_the_agent_why() {
    // OWNER411: allowAll shouldn't raise a prompt, and the branch exists
    // because a harness can ask anyway. A bare abort there was the oldest
    // behavior in the file.
    let mut fixture = Fixture::muse("muse-yolo-asks");
    fixture.config.arguments = vec!["--yolo".to_owned()];
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK to push", json!({"from": "owner"}));
    fixture.wait("denial note ran", || {
        fixture.has_event("assistant.text", |data| {
            data["text"].as_str().is_some_and(|t| {
                t.contains("Tool failure")
                    && t.contains("automated reviewer escalated")
                    && t.contains("no-approvals session refused")
                    && !t.contains("deny-at-once")
            })
        })
    });
    fixture.enqueue("m2", "ASK again", json!({"from": "owner"}));
    fixture.wait("second note ran", || {
        fixture
            .events()
            .iter()
            .filter(|event| {
                event.kind == "assistant.text"
                    && event.data["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("Tool failure"))
            })
            .count()
            >= 2
    });
    // The control counter starts over with every wrapper, while the queue
    // remembers processed ids forever, so the note id carries the
    // generation and a third prompt still tells the agent why.
    fixture.stop(handle);
    let handle = fixture.start();
    fixture.enqueue("m3", "ASK after restart", json!({"from": "owner"}));
    fixture.wait("third note ran", || {
        fixture
            .events()
            .iter()
            .filter(|event| {
                event.kind == "assistant.text"
                    && event.data["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("Tool failure"))
            })
            .count()
            >= 3
    });
    fixture.stop(handle);
}

#[test]
fn a_muse_prompt_with_no_reject_choice_is_never_logged_as_denied() {
    // #3473: nothing that carries the decision means no answer was sent.
    // The prompt stays held, the owner hears the truth if they try, an
    // interrupt can still end the turn, and the watcher can see the call
    // that owes a result.
    let mut fixture = Fixture::muse("muse-no-choice");
    fixture.config.approval_timeout = Duration::ZERO;
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK NOCHOICE to push", json!({"from": "owner"}));
    fixture.wait("the unbuildable answer", || {
        fixture.has_event("error", |data| {
            data["class"] == "approval_answer_unbuildable"
        })
    });
    assert!(
        !fixture.has_event("approval.decided", |_| true),
        "{:?}",
        fixture.kinds()
    );
    assert_eq!(fixture.request("status")["approvals_pending"], 1);
    let id = fixture.event_data("approval.requested")["id"].clone();
    let answer = fixture.answer(json!({"op": "approval", "id": id, "decision": "deny",
                                       "by": "console:owner"}));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["class"], "approval_answer_unbuildable", "{answer}");
    // The error logs once, however often the deadline looks again.
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "error")
            .count(),
        1,
        "{:?}",
        fixture.kinds()
    );
    let view = crate::headless::watch::read(&events::directory(&fixture.agent_directory)).unwrap();
    assert_eq!(view.unresolved_decisions.len(), 1, "{view:?}");
    assert_eq!(view.open_tools.len(), 1, "{view:?}");
    // Owner work queued behind the hung turn survives the recovery whole
    // (#3473): the interrupt ends one turn, and the queue then drains in
    // order in the same session.
    fixture.enqueue("owner-1", "first queued request", json!({"from": "owner"}));
    fixture.enqueue("owner-2", "second queued request", json!({"from": "owner"}));
    // A recovery step that judged another turn is refused by the wrapper
    // itself (#3473), atomically with its own state.
    let view = crate::headless::watch::read(&events::directory(&fixture.agent_directory)).unwrap();
    for body in [
        json!({"op": "interrupt", "release_queue": true,
               "expected_turn": view.turn + 1,
               "expected_progress_seq": view.last_progress_seq}),
        json!({"op": "interrupt", "release_queue": true,
               "expected_turn": view.turn,
               "expected_progress_seq": view.last_progress_seq + 9}),
        json!({"op": "stop-if-turn", "expected_turn": view.turn + 1,
               "expected_progress_seq": view.last_progress_seq}),
    ] {
        let refused = fixture.answer(body);
        assert_eq!(refused["ok"], false, "{refused}");
        assert_eq!(refused["class"], "self-heal-moved", "{refused}");
    }
    let interrupted = fixture.answer(json!({"op": "interrupt", "release_queue": true,
        "expected_turn": view.turn, "expected_progress_seq": view.last_progress_seq}));
    assert_eq!(interrupted["ok"], true, "{interrupted}");
    fixture.wait("queued work drained", || {
        fixture.state("owner-1") == Some(queue::MessageState::Processed)
            && fixture.state("owner-2") == Some(queue::MessageState::Processed)
    });
    for text in ["first queued request", "second queued request"] {
        assert!(
            fixture.has_event("assistant.text", |data| {
                data["text"]
                    .as_str()
                    .is_some_and(|said| said.contains(text))
            }),
            "{text} never ran: {:?}",
            fixture.kinds()
        );
    }
    fixture.stop(handle);
}

#[test]
fn a_muse_decide_the_host_refuses_lands_in_the_log_as_itself() {
    // #3473: the decide carries the wrapper's own ID now, so a refusal
    // isn't mistaken for an unknown input's cancellation.
    let mut fixture = Fixture::muse("muse-refuse-decide");
    fixture.config.approval_timeout = Duration::ZERO;
    let handle = fixture.start();
    fixture.enqueue("m1", "ASK REFUSEDECIDE to push", json!({"from": "owner"}));
    fixture.wait("the refused decide", || {
        fixture.has_event("error", |data| data["class"] == "approval_decide_refused")
    });
    let refused = fixture.event_data("error");
    assert_eq!(refused["tool_use_id"], "t1", "{refused}");
    assert!(
        refused["message"].as_str().unwrap().contains("refused"),
        "{refused}"
    );
    let view = crate::headless::watch::read(&events::directory(&fixture.agent_directory)).unwrap();
    assert_eq!(view.unresolved_decisions.len(), 1, "{view:?}");
    let interrupted = fixture.request("interrupt");
    assert_eq!(interrupted["ok"], true, "{interrupted}");
    fixture.stop(handle);
}

#[test]
fn a_muse_serve_launch_of_an_exec_profile_serves_with_approval_and_effort_on_the_wire() {
    // #2247: a profile carrying --yolo made `muse serve` exit 2 on every restart. Now the
    // serve argv holds only serve and launcher options, --yolo selects allowAll on the wire,
    // and the declared effort becomes the session's standing default.
    let mut fixture = Fixture::muse("muse-yolo");
    fixture.config.arguments = [
        "--yolo",
        "--dangerously-enable-internet-mode",
        "--disable-request-user-input",
        "--effort",
        "max",
        "--model",
        "m1",
    ]
    .map(str::to_owned)
    .to_vec();
    let handle = fixture.start();
    fixture.enqueue("m1", "hello muse", json!({}));
    fixture.wait("turn completed", || {
        fixture.has_event("turn.completed", |data| data["outcome"] == "completed")
    });
    let wire = fixture.muse_wire();
    let argv: Vec<&str> = wire[0]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!argv.contains(&"--yolo"), "{argv:?}");
    assert!(argv.contains(&"--disable-sandbox"), "{argv:?}");
    for once in [
        "--disable-request-user-input",
        "--dangerously-enable-internet-mode",
        "--trust-workspace",
        "--model",
    ] {
        assert_eq!(
            argv.iter().filter(|arg| **arg == once).count(),
            1,
            "{argv:?}"
        );
    }
    let sent = |method: &str| {
        wire.iter()
            .find(|row| row["method"] == method)
            .unwrap_or_else(|| panic!("no {method} in {wire:?}"))["params"]
            .clone()
    };
    assert_eq!(sent("session/start")["approvalMode"], "allowAll");
    assert_eq!(sent("session/setReasoningEffort")["reasoningEffort"], "max");
    assert!(
        fixture.has_event("lifecycle.harness", |data| data["permission_mode"]
            == "allowAll")
    );
    assert!(!fixture.has_event("lifecycle.harness_exited", |_| true));
    assert!(!fixture.has_event("error", |data| data["class"] == "harness_arguments"));
    fixture.stop(handle);
}

#[test]
fn a_muse_serve_launch_names_the_arguments_it_left_off() {
    let mut fixture = Fixture::muse("muse-dropped");
    fixture.config.arguments = ["--json", "--effort", "high"].map(str::to_owned).to_vec();
    let handle = fixture.start();
    fixture.wait("the warning", || {
        fixture.has_event("error", |data| {
            data["class"] == "harness_arguments"
                && data["message"]
                    .as_str()
                    .is_some_and(|text| text.contains("--json"))
        })
    });
    assert!(!fixture.has_event("lifecycle.harness_exited", |_| true));
    fixture.stop(handle);
}

#[test]
fn a_recorded_stop_is_honored_at_wrapper_start_and_no_harness_runs() {
    // #2695 window (a): a stop recorded while no wrapper listened (between generations)
    // must survive to the next wrapper start instead of the harness relaunching.
    let fixture = Fixture::new("stopmarker", "normal");
    control::write_stop_marker(&fixture.agent_directory, "stop-request").unwrap();
    let config = fixture.config.clone();
    let code = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &NoHooks))
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(code, 0, "honoring a recorded stop is a clean exit");
    assert!(
        fixture.has_event("lifecycle.stopped", |data| {
            data["cause"] == "stop-request" && data["honored_stop_marker"] == true
        }),
        "{:?}",
        fixture.kinds()
    );
    assert!(!fixture.has_event("lifecycle.harness_spawned", |_| true));
    assert!(
        !fixture.root.join("args.log").exists(),
        "the harness ran despite the recorded stop"
    );
    assert!(
        !control::stop_marker_present(&fixture.agent_directory).unwrap(),
        "honoring consumes the marker: the stop has been effected"
    );
    // A further start is a fresh decision and runs normally. A stop the wrapper
    // completes clears its own marker: the record exists only to carry a stop the
    // wrapper could not carry out.
    let handle = fixture.start();
    fixture.stop(handle);
    assert!(
        !control::stop_marker_present(&fixture.agent_directory).unwrap(),
        "a completed stop clears its marker"
    );
}

#[test]
fn a_stop_raced_against_a_harness_exit_is_answered_and_nothing_relaunches() {
    // #2695 window (b): the stop lands while the harness is exiting and its exit handling
    // runs; it is answered ok and the wrapper stops instead of restarting the harness.
    let mut fixture = Fixture::new("stopcrash", "crash");
    fixture.config.max_restarts = 5;
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &NoHooks));
    fixture.wait("idle", || {
        fixture.has_event("status", |data| data["status"] == "idle")
    });
    fixture.enqueue("boom", "anything", json!({}));
    let answer = fixture.request("stop");
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(handle.join().unwrap().unwrap(), 0);
    assert!(fixture.has_event("lifecycle.stopped", |data| data["cause"] == "stop-request"));
    let spawns = fixture
        .events()
        .iter()
        .filter(|event| event.kind == "lifecycle.harness_spawned")
        .count();
    assert_eq!(
        spawns,
        1,
        "no relaunch after the stop: {:?}",
        fixture.kinds()
    );
    assert!(
        !control::stop_marker_present(&fixture.agent_directory).unwrap(),
        "the completed stop cleared its marker"
    );
}

#[test]
fn a_completed_stop_then_a_supervisor_relaunch_runs_the_harness() {
    // The exact #2695 review failure, at the seam a systemd unit exercises: a wrapper
    // completes a control stop, then its unit starts it again (ExecStart is exactly
    // this `run`, with no client-side clearing anywhere). The relaunched wrapper must
    // RUN. With a marker that outlives a completed stop it instead honored the stale
    // record and exited 0, leaving a turnover/handback agent down.
    let fixture = Fixture::new("unitrelaunch", "normal");
    let handle = fixture.start();
    fixture.enqueue("m1", "hello", json!({}));
    fixture.wait("m1 processed", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
    assert!(
        !control::stop_marker_present(&fixture.agent_directory).unwrap(),
        "a completed stop leaves no marker for the relaunch to honor"
    );
    // The unit relaunch: a bare wrapper start, deliberately NOT through the fixture's
    // explicit-start helper.
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &NoHooks));
    fixture.wait("socket", || {
        control::socket_path(&fixture.agent_directory).exists()
    });
    fixture.wait("relaunched harness", || {
        fixture
            .events()
            .iter()
            .filter(|event| event.kind == "lifecycle.harness_spawned")
            .count()
            == 2
    });
    fixture.stop(handle);
}

/// Hooks that hold harness exit handling open until the test releases it (#2695):
/// the gate runs after the harness is reaped, before the restart/stop decision.
struct ExitGateHooks {
    entered: Arc<AtomicBool>,
    release: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Hooks for ExitGateHooks {
    fn harness_spawned(&self, _pid: u32) -> std::result::Result<(), String> {
        Ok(())
    }

    fn harness_exit_gate(&self) {
        self.entered.store(true, Ordering::SeqCst);
        let (lock, released) = &*self.release;
        let mut open = lock.lock().unwrap();
        while !*open {
            open = released.wait(open).unwrap();
        }
    }
}

#[test]
fn a_stop_answered_during_exit_handling_wins_over_the_restart_limit() {
    // Deterministic window (b): exit handling is held at the gate with the restart
    // limit already reached, so only the recorded stop can save the run from a
    // restart-limit exit (1). The stop is answered while the loop is provably inside
    // exit handling, and the wrapper then exits 0 as a stop-request stop.
    let mut fixture = Fixture::new("exitgate", "crash");
    fixture.config.max_restarts = 0;
    let hooks = Arc::new(ExitGateHooks {
        entered: Arc::new(AtomicBool::new(false)),
        release: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
    });
    let entered = Arc::clone(&hooks.entered);
    let config = fixture.config.clone();
    let run_hooks = Arc::clone(&hooks);
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &*run_hooks));
    fixture.wait("idle", || {
        fixture.has_event("status", |data| data["status"] == "idle")
    });
    fixture.enqueue("boom", "anything", json!({}));
    fixture.wait("exit handling held", || entered.load(Ordering::SeqCst));
    let answer = fixture.request("stop");
    assert_eq!(answer["ok"], true, "{answer}");
    {
        let (lock, released) = &*hooks.release;
        *lock.lock().unwrap() = true;
        released.notify_all();
    }
    assert_eq!(handle.join().unwrap().unwrap(), 0);
    assert!(fixture.has_event("lifecycle.stopped", |data| data["cause"] == "stop-request"));
    let spawns = fixture
        .events()
        .iter()
        .filter(|event| event.kind == "lifecycle.harness_spawned")
        .count();
    assert_eq!(spawns, 1, "no relaunch after the stop");
    assert!(!control::stop_marker_present(&fixture.agent_directory).unwrap());
}

#[test]
fn a_headless_input_shows_control_characters_as_a_pane_drain_does() {
    // #2804: the headless harness reads its input as JSON, but the agent saw raw ESC and NUL
    // where a pane agent saw them shown; one rule for every path.
    let item = |id: &str, text: &str| {
        json!({"id": id, "text": text, "from": "cl-a"})
            .as_object()
            .unwrap()
            .clone()
    };
    let section = batch_section(&item("m1", "\u{1b}[33mwarn\u{1b}[0m\u{0}"));
    assert!(
        section.starts_with("[from cl-a via agentctl]\n"),
        "{section}"
    );
    assert!(
        section.contains(r"\u{1b}[33mwarn\u{1b}[0m\u{0}"),
        "{section}"
    );
    assert!(
        !section.chars().any(|c| c.is_control() && c != '\n'),
        "{section:?}"
    );
    let combined = batch_text(&[
        (PathBuf::from("inbox/m1.json"), item("m1", "\u{1b}[1mone")),
        (PathBuf::from("inbox/m2.json"), item("m2", "two")),
    ]);
    assert!(combined.contains(r"\u{1b}[1mone"), "{combined}");
    assert!(
        !combined.chars().any(|c| c.is_control() && c != '\n'),
        "{combined:?}"
    );
}

#[test]
fn a_raw_slash_item_is_filed_never_handed_to_the_harness() {
    // #2838: a proved bare slash command in a headless queue is not
    // interpreted as `/compact` (nor batched, nor held in front of the
    // ordinary prompt behind it).
    let fixture = Fixture::new("raw-slash", "normal");
    let handle = fixture.start();
    fixture.enqueue(
        "raw-1",
        "/compact",
        json!({"raw": true,
               "raw_slash": {"sender": "lead", "proof": "manager",
                             "sender_token": "lead-generation"}}),
    );
    fixture.enqueue("m1", "hello there", json!({"from": "owner"}));
    fixture.wait("raw filed and ordinary processed", || {
        fixture.state("raw-1") == Some(queue::MessageState::Failed)
            && fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    let sidecar: Value =
        serde_json::from_slice(&fs::read(fixture.queue().join("failed/raw-1.json.error")).unwrap())
            .unwrap();
    assert_eq!(sidecar["outcome"], "invalid_message", "{sidecar}");
    assert!(
        fixture.has_event("error", |data| data["queue_id"] == "raw-1"
            && data["class"] == "invalid_message")
    );
    assert!(!fixture.has_event("input.started", |data| data["queue_id"] == "raw-1"));
    assert!(!fixture.has_event("assistant.text", |data| data["text"]
        .as_str()
        .is_some_and(|text| text.contains("/compact"))));
    fixture.stop(handle);
}

/// Whether any queue file under `fixture` carries `text`, in any phase.
fn queued_text(fixture: &Fixture, text: &str) -> bool {
    fn walk(directory: &Path, text: &str) -> bool {
        fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, text)
                } else {
                    fs::read_to_string(&path).is_ok_and(|bytes| bytes.contains(text))
                }
            })
    }
    walk(&fixture.queue(), text)
}

#[test]
fn requests_starved_by_exit_handling_are_not_run_and_a_dead_peer_is_refused() {
    // #3045 at the real loop: exit handling held at the gate, a hold and a
    // console line time out unrun, and a process that connects, writes a
    // console line and exits is refused by its generation. Nothing stale
    // applies when the loop resumes.
    let fixture = Fixture::new("starved-control", "crash");
    let hooks = Arc::new(ExitGateHooks {
        entered: Arc::new(AtomicBool::new(false)),
        release: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
    });
    let entered = Arc::clone(&hooks.entered);
    let config = fixture.config.clone();
    let run_hooks = Arc::clone(&hooks);
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &*run_hooks));
    fixture.wait("idle", || {
        fixture.has_event("status", |data| data["status"] == "idle")
    });
    fixture.enqueue("boom", "anything", json!({}));
    fixture.wait("exit handling held", || entered.load(Ordering::SeqCst));
    let socket = control::socket_path(&fixture.agent_directory);
    for body in [
        json!({"op": "hold"}),
        json!({"op": "console.input", "text": "stale-owner-line", "user": "alice",
               "tty": "/dev/pts/7"}),
    ] {
        let answer = control::request(&socket, &body, Duration::from_secs(1)).unwrap();
        assert_eq!(answer["class"], "not_run", "{answer}");
        assert_eq!(answer["retryable"], true, "{answer}");
    }
    // A short-lived child writes a console line and exits before the loop
    // can drain it, as a harness tool following posted instructions would.
    let script = format!(
        "import json, socket\nc = socket.socket(socket.AF_UNIX)\nc.connect({:?})\nc.sendall((json.dumps({{'op': 'console.input', 'text': 'dead-peer-line', 'user': 'alice', 'tty': '/dev/pts/7', 'wait_ms': 30000}}) + '\\n').encode())\n",
        socket.display().to_string()
    );
    assert!(std::process::Command::new("python3")
        .args(["-c", &script])
        .status()
        .unwrap()
        .success());
    {
        let (lock, released) = &*hooks.release;
        *lock.lock().unwrap() = true;
        released.notify_all();
    }
    fixture.wait("the dead peer refused", || {
        fixture.has_event("console.refused", |_| true)
    });
    // FIFO: the cancelled hold and line stood ahead of this status.
    let status = fixture.request("status");
    assert_eq!(status["held"], false, "no stale hold: {status}");
    assert!(!queued_text(&fixture, "stale-owner-line"));
    assert!(!queued_text(&fixture, "dead-peer-line"));
    fixture.stop(handle);
}

#[test]
fn a_claimed_interrupt_on_a_silent_harness_is_unknown_not_retryable() {
    // #3045: the interrupt reached the harness and its message queued, so
    // the wait ending is an unknown, never "not interrupted".
    let fixture = Fixture::new("silent-interrupt", "silentinterrupt");
    let handle = fixture.start();
    fixture.enqueue("slow", "SLOW work", json!({}));
    fixture.wait("tool running", || {
        fixture.has_event("tool.started", |_| true)
    });
    let answer = control::request(
        &control::socket_path(&fixture.agent_directory),
        &json!({"op": "interrupt", "text": "silent-redirect", "user": "alice",
                "tty": "/dev/pts/7"}),
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(answer["class"], "outcome_unknown", "{answer}");
    assert_eq!(answer["retryable"], false, "{answer}");
    assert!(fixture.has_event("interrupt.requested", |_| true));
    assert!(
        queued_text(&fixture, "silent-redirect"),
        "the message applied"
    );
    // #3091: delivery waited for an answer that never came, so the
    // deadline releases it as unknown rather than losing it or
    // wedging the queue behind a pending interrupt.
    fixture.wait("the interrupt unknown", || {
        fixture.has_event("error", |data| data["class"] == "interrupt_unknown")
    });
    fixture.wait("the redirect echoed", || {
        fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("silent-redirect"))
        })
    });
    fixture.stop(handle);
}

#[test]
fn approvals_list_what_fits_and_name_the_rest() {
    let pending = |n: usize| PendingApproval {
        id: format!("a{n}"),
        request_id: format!("r{n}"),
        tool: "Bash".to_owned(),
        summary: "s".repeat(200),
        detail: "d".repeat(3000),
        complete: false,
        reason: "r".repeat(4000),
        reason_type: "hook".to_owned(),
        blocked_path: None,
        input: json!({}),
        tool_use_id: "t".to_owned(),
        requirement: None,
        choices: Vec::new(),
        answer_failed: false,
        retry_on_update: false,
        asked_at: Instant::now(),
        deadline: Instant::now() + Duration::from_secs(600),
        causation: None,
    };
    let twelve: Vec<_> = (0..12).map(pending).collect();
    let answer = approvals_answer(&twelve);
    assert_eq!(answer["pending"], 12);
    assert_eq!(answer["omitted"], 0);
    assert_eq!(answer["approvals"].as_array().unwrap().len(), 12);
    let many: Vec<_> = (0..400).map(pending).collect();
    let answer = approvals_answer(&many);
    let rows = answer["approvals"].as_array().unwrap().len();
    assert!(rows > 12 && rows < 400, "{rows} rows");
    assert_eq!(answer["pending"], 400);
    assert_eq!(answer["omitted"], 400 - rows);
    assert_eq!(answer["approvals"][0]["id"], "a0", "the oldest first");
    assert!(
        serde_json::to_vec(&answer).unwrap().len() <= control::MAX_RESPONSE_BYTES,
        "one response whole"
    );
    assert_eq!(approvals_answer(&[])["approvals"], json!([]));
}

#[test]
fn a_damaged_stop_marker_refuses_the_start_by_name() {
    let fixture = Fixture::new("marker-damage", "normal");
    fs::create_dir(control::stop_marker_path(&fixture.agent_directory)).unwrap();
    let config = fixture.config.clone();
    let error = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &NoHooks))
        .join()
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a regular file"), "{error}");
    assert!(!fixture.root.join("args.log").exists(), "no harness ran");
    assert!(
        control::stop_marker_path(&fixture.agent_directory).is_dir(),
        "damage stands for a person"
    );
}

const FAKE_AGY_STREAM: &str = r#"
import json, os, sys, time

args = sys.argv[1:]
conversation = os.environ["FAKE_AGY_CONVERSATION"]
if "--conversation" in args:
    assert args[args.index("--conversation") + 1] == conversation
with open(os.environ["FAKE_AGY_ARGS"], "a") as log:
    log.write(json.dumps(args) + "\n")

def emit(value):
    print(json.dumps(value), flush=True)

emit({"event": "init", "conversation_id": conversation,
      "init": {"permission_mode": "always-proceed", "model": "fixture", "tools": []}})
for index, line in enumerate(sys.stdin):
    message = json.loads(line)
    assert message["event"] == "user" and message["message"]["role"] == "user"
    prompt = message["message"]["content"]
    if prompt == "late acknowledgement":
        time.sleep(10)
    emit({"event": "step_update", "step_update": {"conversation_id": conversation,
          "step_type": "user_input", "step_index": index * 2, "state": "DONE"}})
    if prompt == "busy":
        time.sleep(0.5)
    if prompt == "harness crash":
        sys.exit(17)
    result = {"conversation_id": conversation, "status": "SUCCESS",
              "response": "echo: " + prompt, "duration_seconds": 0.1, "num_turns": index + 1}
    if prompt == "quota":
        result = {"conversation_id": conversation, "status": "FAILED", "num_turns": index + 1,
                  "error": {"code": "RESOURCE_EXHAUSTED", "http_status": 429, "message": "quota exceeded"}}
    emit({"event": "result", "result": result})
"#;

fn agy_fixture(label: &str) -> Fixture {
    use crate::headless::agy::AgyHarness;

    let mut fixture = Fixture::new(label, "normal");
    let native = claude::random_uuid().unwrap();
    let script = fixture.root.join("fake_agy.py");
    let argv = fixture.root.join("agy-argv.jsonl");
    fs::write(&script, FAKE_AGY_STREAM).unwrap();
    fixture.config.command = vec!["python3".to_owned(), script.display().to_string()];
    fixture.config.environment = vec![
        format!("FAKE_AGY_CONVERSATION={native}"),
        format!("FAKE_AGY_ARGS={}", argv.display()),
    ];
    fixture.config.adapter = Arc::new(AgyHarness::default());
    fixture.config.startup_grace = Duration::from_secs(5);
    fixture.config.config_directory = None;
    fixture
}

#[test]
fn agy_ack_timeout_retires_the_input_and_fences_the_stream() {
    let mut fixture = agy_fixture("agy-ack-timeout");
    fixture.config.startup_grace = Duration::from_secs(2);
    fixture.config.ack_deadline = Duration::from_millis(400);
    let handle = fixture.start();
    fixture.enqueue("agy-late", "late acknowledgement", json!({}));
    fixture.wait("first input in flight", || {
        fixture.queue().join("inflight/agy-late.json").exists()
    });
    fixture.enqueue("agy-next", "next", json!({}));
    fixture.wait("timed-out stream closed", || handle.is_finished());
    let error = handle.join().unwrap().unwrap_err().to_string();
    assert!(
        error.contains("restarting the positional harness stream"),
        "{error}"
    );
    let sidecar = fs::read_to_string(fixture.queue().join("failed/agy-late.json.error")).unwrap();
    assert!(sidecar.contains("possibly_submitted"), "{sidecar}");
    assert!(!fixture.has_event("input.started", |data| data["queue_id"] == "agy-next"));

    let handle = fixture.start();
    fixture.wait("next input on restarted stream", || {
        fixture.has_event("assistant.text", |data| data["text"] == "echo: next")
    });
    assert!(!fixture.has_event("input.started", |data| data["queue_id"] == "agy-late"));
    assert_eq!(
        fixture.state("agy-next"),
        Some(queue::MessageState::Processed)
    );
    fixture.stop(handle);
}

#[test]
fn agy_stream_keeps_fifo_and_recovers_its_bound_conversation() {
    let fixture = agy_fixture("agy-stream");
    let argv = fixture.root.join("agy-argv.jsonl");
    let native = fixture.config.environment[0]
        .strip_prefix("FAKE_AGY_CONVERSATION=")
        .unwrap();
    let handle = fixture.start();

    fixture.enqueue("agy-busy", "busy", json!({}));
    fixture.wait("busy user step", || {
        fixture.has_event("input.started", |data| data["queue_id"] == "agy-busy")
    });
    for (id, text) in [("agy-1", "first"), ("agy-2", "second"), ("agy-3", "third")] {
        fixture.enqueue(id, text, json!({}));
    }
    fixture.wait("three pending turns settled independently", || {
        fixture.has_event("assistant.text", |data| data["text"] == "echo: third")
    });
    let starts: Vec<Value> = fixture
        .events()
        .into_iter()
        .filter(|event| event.kind == "input.started")
        .map(|event| event.data["queue_id"].clone())
        .collect();
    assert_eq!(
        starts,
        [
            json!("agy-busy"),
            json!("agy-1"),
            json!("agy-2"),
            json!("agy-3")
        ]
    );

    fixture.enqueue("agy-quota", "quota", json!({}));
    fixture.wait("typed quota", || {
        fixture.has_event("turn.completed", |data| data["error"]["class"] == "quota")
    });
    fixture.enqueue("agy-crash", "harness crash", json!({}));
    fixture.wait("harness exit", || {
        fixture.has_event("lifecycle.harness_exited", |data| data["code"] == 17)
    });
    fixture.enqueue("agy-recovered", "after crash", json!({}));
    fixture.wait("first turn after crash", || {
        fixture.has_event("assistant.text", |data| data["text"] == "echo: after crash")
    });
    fixture.stop(handle);

    let handle = fixture.start();
    fixture.enqueue("agy-restarted", "after wrapper restart", json!({}));
    fixture.wait("turn after wrapper restart", || {
        fixture.has_event("assistant.text", |data| {
            data["text"] == "echo: after wrapper restart"
        })
    });
    fixture.stop(handle);
    let launches: Vec<Vec<String>> = fs::read_to_string(argv)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(launches.len(), 3);
    assert!(!launches[0]
        .iter()
        .any(|argument| argument == "--conversation"));
    for launch in &launches[1..] {
        assert!(launch
            .windows(2)
            .any(|pair| pair[0] == "--conversation" && pair[1] == native));
    }
}

/// A stand-in for the Codex exec relay (`#1233 headless-codex`): no init
/// until the first turn mints the thread, then the relay's lines for one
/// exec a turn. `SLOW` holds a started turn on a release file,
/// `STARTSLOW` holds it before it starts, `FAILSTART` then fails it
/// unstarted, and `DEAF` never acknowledges at all. It records its
/// argv, so the test can see that the wrapper launched a pending relay.
const FAKE_CODEX_RELAY: &str = r#"
import json, os, sys, time
with open(os.environ["FAKE_CODEX_LOG"], "a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\n")
thread = os.environ.get("FAKE_CODEX_THREAD", "01a29a1c-a248-7ab1-aa49-1c3f61e5dbd2")
def out(value):
    sys.stdout.write(json.dumps(value) + "\n")
    sys.stdout.flush()
def wait_release():
    release = os.path.join(os.path.dirname(os.environ["FAKE_CODEX_LOG"]), "release")
    while not os.path.exists(release):
        time.sleep(0.01)
for line in sys.stdin:
    instruction = json.loads(line)
    if instruction.get("relay") == "interrupt":
        out({"codex_relay": "control", "id": instruction["id"],
             "error": "no codex exec process is running"})
        continue
    if instruction.get("relay") != "turn":
        continue
    turn = instruction["id"]
    if "DEAF" in instruction["text"]:
        while True:
            time.sleep(0.01)
    out({"codex_relay": "queued", "id": turn})
    if "STARTSLOW" in instruction["text"] or "FAILSTART" in instruction["text"]:
        wait_release()
    if "FAILSTART" in instruction["text"]:
        out({"codex_relay": "completed", "id": turn, "terminal": "failed",
             "duration_ms": 5, "usage": {}, "reason": "the exec gave up starting"})
        continue
    out({"codex_relay": "init", "session": thread, "model": "model-a"})
    out({"codex_relay": "started", "id": turn})
    if "SLOW" in instruction["text"] and "STARTSLOW" not in instruction["text"]:
        wait_release()
    out({"codex_relay": "tool_started", "id": turn + "-i1", "tool": "Bash",
         "summary": "cargo test", "command": "cargo test"})
    out({"codex_relay": "tool_completed", "id": turn + "-i1", "ok": True,
         "output": "ok\n"})
    out({"codex_relay": "text", "text": "fake codex: " + instruction["text"]})
    out({"codex_relay": "completed", "id": turn, "terminal": "completed",
         "duration_ms": 5, "usage": {"input_tokens": 2, "output_tokens": 1},
         "reason": ""})
    if "DIE" in instruction["text"]:
        sys.exit(3)
"#;

#[test]
fn a_codex_turn_mints_the_thread_the_wrapper_then_owns() {
    // #1233: a pending lane takes its first prompt with no init
    // standing, learns the thread from that turn, persists it through
    // the hooks before the turn settles, and reports it as its session.
    struct RecordHooks {
        discovered: Arc<std::sync::Mutex<Vec<String>>>,
    }
    impl Hooks for RecordHooks {
        fn harness_spawned(&self, _pid: u32) -> std::result::Result<(), String> {
            Ok(())
        }
        fn session_discovered(
            &self,
            session: &str,
        ) -> std::result::Result<(), SessionPersistError> {
            self.discovered.lock().unwrap().push(session.to_owned());
            Ok(())
        }
    }
    let mut fixture = Fixture::new("codex-echo", "normal");
    let script = fixture.root.join("fake_codex_relay.py");
    fs::write(&script, FAKE_CODEX_RELAY).unwrap();
    fixture.config.command = vec![
        "env".to_owned(),
        format!(
            "FAKE_CODEX_LOG={}",
            fixture.root.join("codex.log").display()
        ),
        "python3".to_owned(),
        script.display().to_string(),
    ];
    fixture.config.adapter = std::sync::Arc::new(crate::headless::codex::CodexHarness::new(true));
    fixture.config.config_directory = Some(fixture.root.join("codex-home"));
    fixture.config.approvals = false;
    let discovered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hooks = RecordHooks {
        discovered: Arc::clone(&discovered),
    };
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &hooks));
    fixture.wait("socket", || {
        control::socket_path(&fixture.agent_directory).exists()
    });
    fixture.enqueue("m1", "hello codex", json!({}));
    fixture.enqueue("m2", "and again", json!({}));
    fixture.wait("both processed", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
            && fixture.state("m2") == Some(queue::MessageState::Processed)
    });
    fixture.wait("assistant text", || {
        fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("and again"))
        })
    });
    assert!(fixture.has_event("tool.started", |_| true));
    assert_eq!(
        discovered.lock().unwrap().as_slice(),
        ["01a29a1c-a248-7ab1-aa49-1c3f61e5dbd2"],
        "the thread was persisted once, not on every turn's init"
    );
    let status = fixture.request("status");
    assert_eq!(
        status["session"], "01a29a1c-a248-7ab1-aa49-1c3f61e5dbd2",
        "{status}"
    );
    let argv: Vec<String> = serde_json::from_str(
        fs::read_to_string(fixture.root.join("codex.log"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert!(argv.contains(&"--pending-session".to_owned()), "{argv:?}");
    fixture.stop(handle);
}

/// A pending Codex fixture on the scripted relay, with a thread of its
/// own: a wrapper ends the writers of its session when its harness
/// exits, which would end a concurrent test's relay on a shared one.
fn codex_fixture(name: &str) -> (Fixture, String) {
    let mut fixture = Fixture::new(name, "normal");
    let script = fixture.root.join("fake_codex_relay.py");
    fs::write(&script, FAKE_CODEX_RELAY).unwrap();
    let thread = claude::random_uuid().unwrap();
    fixture.config.command = vec![
        "env".to_owned(),
        format!(
            "FAKE_CODEX_LOG={}",
            fixture.root.join("codex.log").display()
        ),
        format!("FAKE_CODEX_THREAD={thread}"),
        "python3".to_owned(),
        script.display().to_string(),
    ];
    fixture.config.adapter = Arc::new(crate::headless::codex::CodexHarness::new(true));
    fixture.config.config_directory = Some(fixture.root.join("codex-home"));
    fixture.config.approvals = false;
    (fixture, thread)
}

/// Hooks whose record write fails transiently a set number of times.
struct FlakySessionHooks {
    attempts: Arc<std::sync::Mutex<Vec<String>>>,
    failures: Arc<std::sync::Mutex<usize>>,
}

impl Hooks for FlakySessionHooks {
    fn harness_spawned(&self, _pid: u32) -> std::result::Result<(), String> {
        Ok(())
    }
    fn session_discovered(&self, session: &str) -> std::result::Result<(), SessionPersistError> {
        self.attempts.lock().unwrap().push(session.to_owned());
        let mut failures = self.failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return Err(SessionPersistError::Transient(
                "lock the record: busy".to_owned(),
            ));
        }
        Ok(())
    }
}

fn relay_argv(fixture: &Fixture) -> Vec<Vec<String>> {
    fs::read_to_string(fixture.root.join("codex.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|row| serde_json::from_str(row).ok())
        .collect()
}

#[test]
fn a_failed_thread_persist_keeps_the_real_thread_across_restarts() {
    // #1233 review: the record write fails on the first init and again
    // at the harness restart, and the relaunched relay still resumes
    // the thread Codex minted — never the placeholder, and never with
    // its pending flag gone missing. The next init lands the write.
    let (fixture, thread) = codex_fixture("codex-persist");
    let attempts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hooks = FlakySessionHooks {
        attempts: Arc::clone(&attempts),
        failures: Arc::new(std::sync::Mutex::new(2)),
    };
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &hooks));
    fixture.wait("socket", || {
        control::socket_path(&fixture.agent_directory).exists()
    });
    fixture.enqueue("m1", "DIE after this turn", json!({}));
    fixture.wait("the relay restarted", || relay_argv(&fixture).len() >= 2);
    let runs = relay_argv(&fixture);
    assert!(
        runs[0].contains(&"--pending-session".to_owned()),
        "{runs:?}"
    );
    assert!(
        runs[1]
            .windows(2)
            .any(|pair| pair[0] == "--session" && pair[1] == thread),
        "{runs:?}"
    );
    assert!(
        !runs[1].contains(&"--pending-session".to_owned()),
        "{runs:?}"
    );
    assert!(
        fixture
            .agent_directory
            .join(DISCOVERED_SESSION_FILE)
            .exists(),
        "the sidecar stands while the write is owed"
    );
    fixture.enqueue("m2", "and again", json!({}));
    fixture.wait("the second turn processed", || {
        fixture.state("m2") == Some(queue::MessageState::Processed)
    });
    fixture.wait("the write landed", || {
        !fixture
            .agent_directory
            .join(DISCOVERED_SESSION_FILE)
            .exists()
    });
    assert_eq!(attempts.lock().unwrap().len(), 3, "init, launch, init");
    assert!(attempts.lock().unwrap().iter().all(|seen| seen == &thread));
    let status = fixture.request("status");
    assert_eq!(status["session"], thread, "{status}");
    assert_eq!(status["session_unpersisted"], false, "{status}");
    fixture.stop(handle);
}

#[test]
fn a_wrapper_restart_adopts_the_discovered_thread_from_its_sidecar() {
    // The write never lands in the first wrapper at all, so only the
    // sidecar can keep the restart from minting a second conversation.
    let (mut fixture, thread) = codex_fixture("codex-sidecar");
    let hooks = FlakySessionHooks {
        attempts: Arc::new(std::sync::Mutex::new(Vec::new())),
        failures: Arc::new(std::sync::Mutex::new(usize::MAX)),
    };
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &hooks));
    fixture.wait("socket", || {
        control::socket_path(&fixture.agent_directory).exists()
    });
    fixture.enqueue("m1", "hello", json!({}));
    fixture.wait("processed", || {
        fixture.state("m1") == Some(queue::MessageState::Processed)
    });
    fixture.stop(handle);
    assert!(fixture
        .agent_directory
        .join(DISCOVERED_SESSION_FILE)
        .exists());

    // A fresh wrapper process in every way that matters: the record
    // still names the placeholder, and the adapter starts pending.
    fixture.config.adapter = Arc::new(crate::headless::codex::CodexHarness::new(true));
    let attempts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hooks = FlakySessionHooks {
        attempts: Arc::clone(&attempts),
        failures: Arc::new(std::sync::Mutex::new(0)),
    };
    let config = fixture.config.clone();
    let handle = thread::spawn(move || run(config, Arc::new(AtomicBool::new(false)), &hooks));
    fixture.wait("the relay launched again", || {
        relay_argv(&fixture).len() >= 2
    });
    let runs = relay_argv(&fixture);
    assert!(
        runs[1]
            .windows(2)
            .any(|pair| pair[0] == "--session" && pair[1] == thread),
        "{runs:?}"
    );
    assert!(
        !runs[1].contains(&"--pending-session".to_owned()),
        "{runs:?}"
    );
    assert_eq!(attempts.lock().unwrap().as_slice(), [thread.as_str()]);
    fixture.stop(handle);
}

#[test]
fn a_busy_codex_lane_keeps_urgent_work_in_the_durable_queue() {
    // #1233 review: nothing is written mid-turn, so a tombstone during
    // a long turn still cancels the urgent item it names. Handed to
    // the relay at the turn's start, that item couldn't have been
    // recalled by a cancel, a TTL, a supersede or an interrupt hold.
    let (fixture, _thread) = codex_fixture("codex-queue");
    let handle = fixture.start();
    fixture.enqueue("m1", "SLOW turn", json!({}));
    fixture.wait("the turn started", || {
        fixture.has_event("turn.started", |_| true)
    });
    fixture.enqueue(
        "m2",
        "cancel me",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    // The wake has had its scan; the item is still the queue's.
    assert_eq!(fixture.state("m2"), Some(queue::MessageState::Pending));
    queue::cancel(&fixture.queue(), "m2", "test tombstone").unwrap();
    fixture.enqueue("m3", "after the turn", json!({}));
    fs::write(fixture.root.join("release"), "").unwrap();
    fixture.wait("the later turn processed", || {
        fixture.state("m3") == Some(queue::MessageState::Processed)
    });
    assert_eq!(fixture.state("m2"), Some(queue::MessageState::Cancelled));
    assert!(
        !fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("cancel me"))
        }),
        "the cancelled item never reached the harness"
    );
    fixture.stop(handle);
}

#[test]
fn the_ack_deadline_does_not_reopen_mid_turn_delivery() {
    // #1233 review: the deadline files a still-starting exec's input
    // failed while `busy` is false and `current` empties, which used
    // to reopen the gate and hand the next input to a relay that
    // already had a turn running. Urgent work stays the queue's
    // until that turn's result, so its tombstone still cancels it.
    let (mut fixture, _thread) = codex_fixture("codex-unsettled");
    // Generous: the held exec meets any deadline, while the turn
    // behind it must start inside the same one on a hot host.
    fixture.config.ack_deadline = Duration::from_secs(2);
    let handle = fixture.start();
    fixture.enqueue("m1", "STARTSLOW turn", json!({}));
    fixture.wait("the deadline filed it", || {
        fixture.state("m1") == Some(queue::MessageState::Failed)
    });
    fixture.enqueue(
        "m2",
        "cancel me",
        json!({"priority": "urgent", "deliver": "now"}),
    );
    // A status round trip runs after the wake's delivery scan, so
    // the pending state below is the scan's verdict, not a race.
    let status = fixture.request("status");
    assert!(
        status["unsettled_turn"]
            .as_str()
            .is_some_and(|turn| !turn.is_empty()),
        "{status}"
    );
    assert_eq!(status["busy"], false, "{status}");
    assert_eq!(fixture.state("m2"), Some(queue::MessageState::Pending));
    queue::cancel(&fixture.queue(), "m2", "test tombstone").unwrap();
    fixture.enqueue("m3", "after the turn", json!({}));
    fs::write(fixture.root.join("release"), "").unwrap();
    fixture.wait("the later turn processed", || {
        fixture.state("m3") == Some(queue::MessageState::Processed)
    });
    assert_eq!(fixture.state("m2"), Some(queue::MessageState::Cancelled));
    assert!(
        !fixture.has_event("assistant.text", |data| {
            data["text"]
                .as_str()
                .is_some_and(|text| text.contains("cancel me"))
        }),
        "the cancelled item never reached the harness"
    );
    assert_eq!(fixture.request("status")["unsettled_turn"], Value::Null);
    fixture.stop(handle);
}

#[test]
fn an_unsettled_turn_that_fails_before_starting_reopens_delivery() {
    // The other shape of the same window: the exec never starts, so
    // its result arrives while the wrapper is idle with nothing
    // current. That result is real rather than stale — it's what
    // releases the queue — and it files nothing a second time.
    let (mut fixture, _thread) = codex_fixture("codex-unsettled-fails");
    fixture.config.ack_deadline = Duration::from_secs(2);
    let handle = fixture.start();
    fixture.enqueue("m1", "FAILSTART turn", json!({}));
    fixture.wait("the deadline filed it", || {
        fixture.state("m1") == Some(queue::MessageState::Failed)
    });
    fixture.enqueue("m2", "after the failure", json!({}));
    let status = fixture.request("status");
    assert!(status["unsettled_turn"].is_string(), "{status}");
    assert_eq!(fixture.state("m2"), Some(queue::MessageState::Pending));
    fs::write(fixture.root.join("release"), "").unwrap();
    fixture.wait("the later turn processed", || {
        fixture.state("m2") == Some(queue::MessageState::Processed)
    });
    assert!(
        fixture.has_event("turn.completed", |data| data["before_start"] == true),
        "the failed start was logged: {:?}",
        fixture.kinds()
    );
    assert!(
        !fixture.has_event("error", |data| data["class"] == "stale_turn_completion"),
        "the unsettled result wasn't stale"
    );
    assert_eq!(fixture.state("m1"), Some(queue::MessageState::Failed));
    fixture.stop(handle);
}

#[test]
fn a_relay_that_never_acknowledges_is_ended_by_the_deadline() {
    // No queued line means no turn anybody proved, so there's no
    // result to hold delivery for: the harness ends, restarts clean,
    // and the next input runs there.
    let (mut fixture, _thread) = codex_fixture("codex-deaf");
    // The fresh relay is a new interpreter, so its first turn gets
    // real startup room inside the same deadline.
    fixture.config.ack_deadline = Duration::from_secs(5);
    let handle = fixture.start();
    fixture.enqueue("m1", "DEAF turn", json!({}));
    fixture.wait("the deadline filed it", || {
        fixture.state("m1") == Some(queue::MessageState::Failed)
    });
    fixture.enqueue("m2", "on the fresh relay", json!({}));
    fixture.wait("the later turn processed", || {
        fixture.state("m2") == Some(queue::MessageState::Processed)
    });
    assert!(
        relay_argv(&fixture).len() >= 2,
        "a fresh relay launched: {:?}",
        relay_argv(&fixture)
    );
    fixture.stop(handle);
}

#[test]
fn duplicate_copies_settle_hold_and_merge_in_the_headless_scan() {
    fn plant(fixture: &Fixture, lane: &str, id: &str, extra: Value) {
        let directory = fixture.queue().join(lane);
        fs::create_dir_all(&directory).unwrap();
        let mut document = json!({"id": id, "text": "teaching", "queued_at": 2,
            "delivery_attempts": 0, "from": "agentctl", "priority": "normal",
            "deliver": "turn-boundary"});
        document
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        atomic_json(&directory.join(format!("{id}.json")), &document).unwrap();
    }
    let barrier = json!({"delivery_order": {"kind": "barrier", "sequence": 0}});
    let filing = |order: Value| {
        let mut extra = json!({"delivery_attempts": 1, "possibly_submitted": true,
            "typing_began": true, "paste_written_at": 2.0,
            "delivery_error": "possibly submitted", "reached_target": "unproven"});
        extra
            .as_object_mut()
            .unwrap()
            .extend(order.as_object().unwrap().clone());
        extra
    };

    // A processed record beside a failed barrier settles in the scan
    // itself: a headless queue runs no proof scan, so anything else
    // holds it until an operator cancels typed work.
    let fixture = Fixture::new("dup-wrapper-processed", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n1",
        "one",
        json!({"queued_at": 1}),
    );
    plant(&fixture, "processed", "orientation-1", barrier.clone());
    plant(&fixture, "failed", "orientation-1", filing(barrier.clone()));
    let mut wrapper = bare_wrapper(&fixture);
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["n1".to_owned()]));
    assert!(!fixture.queue().join("failed/orientation-1.json").exists());

    // A pending copy its filing holds never reaches selection, so
    // the rescan loop moves on to ordinary work instead of spinning;
    // a teaching that follows it waits with it.
    let fixture = Fixture::new("dup-wrapper-held", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n1",
        "one",
        json!({"queued_at": 1}),
    );
    plant(&fixture, "inbox", "orientation-1", json!({"queued_at": 2}));
    plant(&fixture, "failed", "orientation-1", filing(json!({})));
    plant_ordered(
        &fixture,
        queue::Lane::Inbox,
        "notice-1",
        "after it",
        json!({"queued_at": 3, "delivery_order": {"kind": "after", "id": "orientation-1"}}),
    );
    let mut wrapper = bare_wrapper(&fixture);
    let pending = wrapper.pending().unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|(_, d)| d["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["n1"],
        "the held copy and its dependent both wait"
    );
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["n1".to_owned()]));
    assert_eq!(drive_idle(&mut wrapper), None);

    // Two lanes merge at the scan and go once. A filing that arrives
    // between a snapshot and its claim refuses the single delivery
    // and the batch alike, and the rescan no longer offers it.
    let fixture = Fixture::new("dup-wrapper-lanes", "normal");
    plant(&fixture, "inbox", "orientation-1", json!({"queued_at": 2}));
    plant(
        &fixture,
        "inbox.v2",
        "orientation-1",
        json!({"queued_at": 2, "delivery_attempts": 1}),
    );
    let mut wrapper = bare_wrapper(&fixture);
    assert_eq!(wrapper.pending().unwrap().len(), 1);
    assert!(!fixture.queue().join("inbox/orientation-1.json").exists());
    assert_eq!(
        drive_idle(&mut wrapper),
        Some(vec!["orientation-1".to_owned()])
    );

    let fixture = Fixture::new("dup-wrapper-claim", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n1",
        "one",
        json!({"queued_at": 1}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n2",
        "two",
        json!({"queued_at": 2}),
    );
    let mut wrapper = bare_wrapper(&fixture);
    let snapshot = wrapper.pending().unwrap();
    let mut document = json!({"id": "n1", "text": "one", "queued_at": 1,
        "delivery_attempts": 1, "possibly_submitted": true,
        "delivery_error": "possibly submitted", "reached_target": "unproven"});
    document["from"] = json!("agentctl");
    atomic_json(&fixture.queue().join("failed/n1.json"), &document).unwrap();
    assert!(!wrapper
        .deliver(&snapshot[0].0, snapshot[0].1.clone())
        .unwrap());
    assert!(!wrapper.deliver_batch(snapshot, false).unwrap());
    assert_eq!(drive_idle(&mut wrapper), Some(vec!["n2".to_owned()]));

    // A clear second lane at claim time replaces the snapshot
    // instead: the batch goes at the canonical copy.
    let fixture = Fixture::new("dup-wrapper-batch", "normal");
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n1",
        "one",
        json!({"queued_at": 1}),
    );
    plant_ordered(
        &fixture,
        queue::Lane::InboxV2,
        "n2",
        "two",
        json!({"queued_at": 2}),
    );
    let mut wrapper = bare_wrapper(&fixture);
    let snapshot = wrapper.pending().unwrap();
    let copy = queue::load_message(&fixture.queue().join("inbox.v2/n2.json")).unwrap();
    atomic_json(&fixture.queue().join("inbox/n2.json"), &Value::Object(copy)).unwrap();
    assert!(wrapper.deliver_batch(snapshot, false).unwrap());
    assert!(!fixture.queue().join("inbox/n2.json").exists());
    assert!(fixture.queue().join("inflight/n2.json").exists());
}
